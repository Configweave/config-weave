//! The write of `fs::write_with` for `follow_symlinks` `"never"` and
//! `"trusted"`. The path is opened one part at a time, each relative to the
//! open directory before it, and everything after that works on the open
//! directory. So a path that changes during the call cannot lead the write
//! to a place that was not checked.

use std::ffi::{CStr, CString, OsStr};
use std::fs::{File, Metadata, OpenOptions, Permissions};
use std::io::{Error, ErrorKind, Result, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use super::fs::{
    ACL, LinkRule, WriteOpts, copy_xattrs, remove_acl, sync_file, xattr_names, xattr_value,
};

/// The kernel's own limit.
const MAX_LINKS: usize = 40;

/// The file to write, as a name in an open directory.
struct Target {
    dir: File,
    name: CString,
    exists: bool,
}

pub(super) fn write(
    path: &str,
    content: &[u8],
    rule: LinkRule,
    opts: &WriteOpts,
) -> std::result::Result<(), String> {
    let target = resolve(path, rule).map_err(|e| format!("cannot write {path}: {e}"))?;
    replace(&target, content, opts, random_name).map_err(|e| format!("cannot write {path}: {e}"))
}

/// Walk `path` to the directory that holds its last part. That part is not a
/// link when this returns, and it need not exist.
fn resolve(path: &str, rule: LinkRule) -> std::result::Result<Target, String> {
    // SAFETY: a plain id query with no arguments.
    let me = unsafe { libc::geteuid() };
    let mut todo = Vec::new();
    push_parts(&mut todo, path.as_bytes());
    let (mut dir, mut at) = start(path.as_bytes()).map_err(|e| e.to_string())?;
    // The followed links that need the directory's owner to be their own.
    let mut links: Vec<(PathBuf, u32)> = Vec::new();
    let mut hops = 0;
    while let Some(part) = todo.pop() {
        let last = todo.is_empty();
        let here = at.join(OsStr::from_bytes(&part));
        let fail = |e: Error| format!("{}: {e}", here.display());
        if last && (part == b"." || part == b"..") {
            return Err(fail(Error::from_raw_os_error(libc::EISDIR)));
        }
        if part == b"." {
            continue;
        }
        let name = CString::new(part).map_err(|e| fail(e.into()))?;
        if !last {
            // O_DIRECTORY also makes the kernel mount an automount point.
            match open_at(&dir, &name, libc::O_PATH | libc::O_DIRECTORY, 0) {
                Ok(next) => {
                    dir = next;
                    at = here;
                    continue;
                }
                Err(e) if e.raw_os_error() == Some(libc::ENOTDIR) => {}
                Err(e) => return Err(fail(e)),
            }
        }
        // O_PATH opens nothing but the name, so a FIFO or a device is not
        // touched, and a link is opened as itself.
        let entry = match open_at(&dir, &name, libc::O_PATH, 0) {
            Ok(entry) => entry,
            Err(e) if last && e.kind() == ErrorKind::NotFound => {
                check_owner(&links, &dir, &at)?;
                return Ok(Target {
                    dir,
                    name,
                    exists: false,
                });
            }
            Err(e) => return Err(fail(e)),
        };
        let meta = entry.metadata().map_err(fail)?;
        if !meta.file_type().is_symlink() {
            if !last {
                return Err(fail(Error::from_raw_os_error(libc::ENOTDIR)));
            }
            if meta.is_dir() {
                return Err(fail(Error::from_raw_os_error(libc::EISDIR)));
            }
            if !meta.is_file() {
                return Err(not_regular(&here));
            }
            check_owner(&links, &dir, &at)?;
            return Ok(Target {
                dir,
                name,
                exists: true,
            });
        }
        if rule == LinkRule::Never {
            return Err(format!(
                "{} is a symlink and follow_symlinks is \"never\"",
                here.display()
            ));
        }
        hops += 1;
        if hops > MAX_LINKS {
            return Err(fail(Error::from_raw_os_error(libc::ELOOP)));
        }
        let holder = dir.metadata().map_err(fail)?;
        // As fs.protected_symlinks: that check of the kernel does not run
        // here, because the kernel follows no link for this walk.
        if holder.mode() & 0o1002 == 0o1002 && meta.uid() != me && meta.uid() != holder.uid() {
            return Err(format!(
                "{} is a symlink of uid {} in a sticky, world-writable directory",
                here.display(),
                meta.uid()
            ));
        }
        if meta.uid() != 0 && meta.uid() != me {
            links.push((here.clone(), meta.uid()));
        }
        let text = link_text(&entry).map_err(fail)?;
        if text.starts_with(b"/") {
            (dir, at) = start(&text).map_err(fail)?;
        }
        push_parts(&mut todo, &text);
    }
    Err(Error::from_raw_os_error(libc::ENOENT).to_string())
}

/// Where the walk of `path` begins: the directory and its name in errors.
fn start(path: &[u8]) -> Result<(File, PathBuf)> {
    let (open, shown) = if path.starts_with(b"/") {
        ("/", "/")
    } else {
        (".", "")
    };
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_DIRECTORY)
        .open(open)?;
    Ok((dir, PathBuf::from(shown)))
}

/// Put the parts of `path` on `todo`, the first one last, where pop takes
/// it. A slash at the end asks for a directory, as a final `.` does.
fn push_parts(todo: &mut Vec<Vec<u8>>, path: &[u8]) {
    if path.ends_with(b"/") {
        todo.push(b".".to_vec());
    }
    let parts = path.split(|b| *b == b'/').filter(|p| !p.is_empty());
    todo.extend(parts.rev().map(<[u8]>::to_vec));
}

/// Each link of another user must lead to a directory of that same user.
/// The owner comes from the open directory, the one that gets the file.
fn check_owner(links: &[(PathBuf, u32)], dir: &File, at: &Path) -> std::result::Result<(), String> {
    if links.is_empty() {
        return Ok(());
    }
    let holder = dir.metadata().map_err(|e| e.to_string())?.uid();
    match links.iter().find(|(_, owner)| *owner != holder) {
        Some((link, owner)) => Err(format!(
            "{} is a symlink of uid {owner} that leads to {}, a directory of uid {holder}",
            link.display(),
            at.display()
        )),
        None => Ok(()),
    }
}

fn not_regular(path: &Path) -> String {
    format!("{} is not a regular file", path.display())
}

/// Open `name` in `dir`, never through a link.
fn open_at(dir: &File, name: &CStr, flags: libc::c_int, mode: u32) -> Result<File> {
    let flags = flags | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: an open descriptor and a NUL-terminated name.
    let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags, mode) };
    if fd < 0 {
        return Err(Error::last_os_error());
    }
    // SAFETY: a descriptor that was just opened and has no other owner.
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// The target of a link that is open itself (`O_PATH`).
fn link_text(link: &File) -> Result<Vec<u8>> {
    let mut buf = vec![0u8; libc::PATH_MAX as usize];
    // SAFETY: an open descriptor, an empty NUL-terminated name (the link
    // itself), and a buffer of the length given.
    let len = unsafe {
        libc::readlinkat(
            link.as_raw_fd(),
            c"".as_ptr(),
            buf.as_mut_ptr().cast(),
            buf.len(),
        )
    };
    let len = usize::try_from(len).map_err(|_| Error::last_os_error())?;
    buf.truncate(len);
    Ok(buf)
}

fn random_name() -> Result<CString> {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).map_err(|e| Error::other(e.to_string()))?;
    Ok(CString::new(format!(
        ".weave-{:016x}",
        u64::from_ne_bytes(bytes)
    ))?)
}

/// Write a temporary file in the target's directory and rename it over the
/// target. There is no direct write when that fails.
fn replace(
    target: &Target,
    content: &[u8],
    opts: &WriteOpts,
    names: impl FnMut() -> Result<CString>,
) -> Result<()> {
    let old = if target.exists {
        Some(open_old(target)?)
    } else {
        None
    };
    // Without a mode the umask and the directory's default ACL decide, as
    // for any created file.
    let mode = if old.is_none() && opts.mode.is_none() {
        0o666
    } else {
        0o600
    };
    let (temp, file) = create_temp(&target.dir, mode, names)?;
    let done = fill(file, content, old.as_ref(), opts).and_then(|()| rename(&temp, target));
    if done.is_err() {
        // SAFETY: an open descriptor and a NUL-terminated name.
        unsafe { libc::unlinkat(target.dir.as_raw_fd(), temp.as_ptr(), 0) };
    }
    done
}

/// The file that is replaced. It is opened for writing, and with O_CREAT,
/// for the kernel's own checks: see `write_file` in `fs`.
fn open_old(target: &Target) -> Result<(File, Metadata)> {
    // O_NONBLOCK: a FIFO that took the name since the walk must not block.
    let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_NONBLOCK | libc::O_NOCTTY;
    let file = open_at(&target.dir, &target.name, flags, 0o600)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(Error::other("it is not a regular file"));
    }
    Ok((file, meta))
}

/// O_EXCL: whatever has the name already is not opened, and the next name is
/// tried.
fn create_temp(
    dir: &File,
    mode: u32,
    mut names: impl FnMut() -> Result<CString>,
) -> Result<(CString, File)> {
    let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL;
    for _ in 0..100 {
        let name = names()?;
        match open_at(dir, &name, flags, mode) {
            Ok(file) => return Ok((name, file)),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(Error::other("every name for a temporary file is taken"))
}

/// Owner and mode come before the contents. What the options leave open is
/// taken from the old file. Its ACL is not, when an option is given: the ACL
/// would let its users in beside the owner and mode that the caller asks for.
fn fill(
    mut file: File,
    content: &[u8],
    old: Option<&(File, Metadata)>,
    opts: &WriteOpts,
) -> Result<()> {
    let keep_acl = opts.mode.is_none() && opts.owner.is_none() && opts.group.is_none();
    match old {
        Some((old_file, _)) => copy_xattrs(old_file, &file, keep_acl)?,
        // From the directory's default ACL. Without a mode it stays, as for
        // any created file.
        None if opts.mode.is_some() => remove_acl(&file)?,
        None => {}
    }
    let new = file.metadata()?;
    let base = old.map_or(&new, |(_, meta)| meta);
    let uid = opts.owner.unwrap_or(base.uid());
    let gid = opts.group.unwrap_or(base.gid());
    if (uid, gid) != (new.uid(), new.gid()) {
        std::os::unix::fs::fchown(&file, Some(uid), Some(gid))?;
    }
    // A new owner does not take over the setuid and setgid bits of the old
    // file, as with chown.
    let kept = if (uid, gid) == (base.uid(), base.gid()) {
        0o7777
    } else {
        0o1777
    };
    let mode = match (opts.mode, old) {
        (Some(mode), _) => Some(mode),
        (None, Some((_, meta))) if keep_acl => Some(meta.mode() & kept),
        (None, Some((file, meta))) => Some(mode_without_acl(file, meta.mode())? & kept),
        (None, None) => None,
    };
    let set_mode = |file: &File| match mode {
        Some(mode) => file.set_permissions(Permissions::from_mode(mode)),
        None => Ok(()),
    };
    set_mode(&file)?;
    file.write_all(content)?;
    // A write can clear the setuid and setgid bits.
    if mode.is_some_and(|mode| mode & 0o6000 != 0) {
        set_mode(&file)?;
    }
    sync_file(&file)
}

/// `mode` of a file as it must be once the ACL is gone. With an ACL the group
/// bits are its mask, which can allow more than the group itself has.
fn mode_without_acl(file: &File, mode: u32) -> Result<u32> {
    const GROUP: u16 = 0x04;
    const MASK: u16 = 0x10;
    if !xattr_names(file)?.iter().any(|n| n.as_c_str() == ACL) {
        return Ok(mode);
    }
    let acl = xattr_value(file, ACL)?;
    // A version of 4 bytes, then entries of tag, permissions and id.
    let perm = |tag: u16| {
        acl.get(4..)?
            .as_chunks::<8>()
            .0
            .iter()
            .find(|e| u16::from_le_bytes([e[0], e[1]]) == tag)
            .map(|e| u32::from(u16::from_le_bytes([e[2], e[3]])))
    };
    let group = perm(GROUP).unwrap_or(0) & perm(MASK).unwrap_or(0o7);
    Ok(mode & !0o070 | group << 3)
}

fn rename(temp: &CStr, target: &Target) -> Result<()> {
    let dir = target.dir.as_raw_fd();
    // SAFETY: an open descriptor and NUL-terminated names.
    let rc = unsafe { libc::renameat(dir, temp.as_ptr(), dir, target.name.as_ptr()) };
    if rc == 0 {
        Ok(())
    } else {
        Err(Error::last_os_error())
    }
}

#[cfg(test)]
mod tests {
    use super::super::fs::write_with;
    use super::*;
    use std::collections::HashMap;
    use std::os::unix::fs::{chown, symlink};
    use wscript_std::DynValue;

    const USER: u32 = 1234;
    const OTHER: u32 = 2345;

    struct Dir {
        _temp: tempfile::TempDir,
        path: PathBuf,
    }

    /// The path has no link itself, whatever TMPDIR says.
    fn temp_dir() -> Dir {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().canonicalize().unwrap();
        Dir { _temp: temp, path }
    }

    fn opts(rule: &str, more: &[(&str, DynValue)]) -> DynValue {
        let mut map = HashMap::from([(
            "follow_symlinks".to_string(),
            DynValue::String(rule.to_string()),
        )]);
        map.extend(more.iter().map(|(k, v)| (k.to_string(), v.clone())));
        DynValue::Map(map)
    }

    fn put(path: &Path, content: &str, opts: &DynValue) -> std::result::Result<(), String> {
        write_with(path.to_str().unwrap(), content.as_bytes(), opts)
    }

    fn text(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap()
    }

    fn mode(path: &Path) -> u32 {
        std::fs::symlink_metadata(path).unwrap().mode() & 0o7777
    }

    fn set_mode(path: &Path, mode: u32) {
        std::fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
    }

    fn ids(path: &Path) -> (u32, u32) {
        let meta = std::fs::symlink_metadata(path).unwrap();
        (meta.uid(), meta.gid())
    }

    fn count(dir: &Path) -> usize {
        std::fs::read_dir(dir).unwrap().count()
    }

    fn mkfifo(path: &Path) {
        let name = CString::new(path.to_str().unwrap()).unwrap();
        // SAFETY: a NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o644) }, 0);
    }

    /// Only root can make files of another user.
    fn is_root() -> bool {
        // SAFETY: a plain id query with no arguments.
        let root = unsafe { libc::geteuid() } == 0;
        if !root {
            eprintln!("skipped: not root");
        }
        root
    }

    /// A directory of `uid`.
    fn dir_of(path: PathBuf, uid: u32) -> PathBuf {
        std::fs::create_dir(&path).unwrap();
        chown(&path, Some(uid), Some(uid)).unwrap();
        path
    }

    fn link_of(target: &Path, link: PathBuf, uid: u32) -> PathBuf {
        symlink(target, &link).unwrap();
        std::os::unix::fs::lchown(&link, Some(uid), Some(uid)).unwrap();
        link
    }

    #[test]
    fn never_refuses_a_link_in_each_part() {
        let dir = temp_dir();
        let real = dir.path.join("real");
        std::fs::create_dir_all(real.join("sub")).unwrap();
        std::fs::write(real.join("f"), "original").unwrap();
        let link = |name: &str, target: &str| {
            let link = dir.path.join(name);
            symlink(target, &link).unwrap();
            link
        };
        let last = link("last", "real/f");
        let middle = link("middle", "real");
        let dangling = link("dangling", "real/missing");
        for (path, named) in [
            (last.clone(), &last),
            (middle.join("f"), &middle),
            (middle.join("new"), &middle),
            (middle.join("sub/new"), &middle),
            (dangling.clone(), &dangling),
            (dangling.join("new"), &dangling),
        ] {
            let err = put(&path, "x", &opts("never", &[])).unwrap_err();
            assert_eq!(
                err,
                format!(
                    "cannot write {}: {} is a symlink and follow_symlinks is \"never\"",
                    path.display(),
                    named.display()
                )
            );
        }
        assert_eq!(text(&real.join("f")), "original");
        assert_eq!(count(&real), 2);
        assert_eq!(count(&real.join("sub")), 0);
        assert_eq!(count(&dir.path), 4);
    }

    #[test]
    fn never_writes_new_and_existing_files() {
        let dir = temp_dir();
        std::fs::create_dir(dir.path.join("sub")).unwrap();
        let path = dir.path.join("sub/../sub/./f");
        put(&path, "one", &opts("never", &[])).unwrap();
        let std = dir.path.join("std");
        std::fs::write(&std, "x").unwrap();
        assert_eq!(mode(&path), mode(&std), "the umask decides");
        set_mode(&path, 0o4751);
        put(&path, "two", &opts("never", &[])).unwrap();
        assert_eq!(text(&path), "two");
        assert_eq!(mode(&path), 0o4751, "an existing file keeps its mode");
        let wanted = opts("never", &[("mode", DynValue::String("0666".into()))]);
        put(&path, "three", &wanted).unwrap();
        assert_eq!(mode(&path), 0o666, "the option holds for it too");
        let new = dir.path.join("sub/new");
        put(&new, "", &wanted).unwrap();
        assert_eq!(mode(&new), 0o666, "the umask does not narrow the option");
        assert_eq!(count(&dir.path.join("sub")), 2, "no temporary file stays");
    }

    /// The other name keeps the old contents: the old file is not written.
    #[test]
    fn never_replaces_one_name_of_a_hard_link() {
        let dir = temp_dir();
        let (a, b) = (dir.path.join("a"), dir.path.join("b"));
        std::fs::write(&a, "old").unwrap();
        std::fs::hard_link(&a, &b).unwrap();
        put(&a, "new", &opts("never", &[])).unwrap();
        assert_eq!((text(&a), text(&b)), ("new".into(), "old".into()));
    }

    #[test]
    fn a_path_that_names_no_file_is_an_error() {
        let dir = temp_dir();
        std::fs::create_dir(dir.path.join("sub")).unwrap();
        std::fs::write(dir.path.join("f"), "x").unwrap();
        symlink("missing/", dir.path.join("link")).unwrap();
        for (path, want) in [
            ("sub", "Is a directory"),
            ("sub/", "Is a directory"),
            ("sub/..", "Is a directory"),
            ("new/", "No such file"),
            ("link", "No such file"),
            ("missing/f", "No such file"),
            ("f/f", "Not a directory"),
        ] {
            let path = format!("{}/{path}", dir.path.display());
            let err = write_with(&path, b"x", &opts("trusted", &[])).unwrap_err();
            assert!(err.starts_with(&format!("cannot write {path}: ")), "{err}");
            assert!(err.contains(want), "{path}: {err}");
        }
        assert!(write_with("", b"x", &opts("never", &[])).is_err());
        assert!(write_with("/", b"x", &opts("never", &[])).is_err());
        assert_eq!(count(&dir.path), 3);
    }

    /// Without a reader, an open for writing would block.
    #[test]
    fn a_target_that_is_not_a_regular_file_is_refused() {
        let dir = temp_dir();
        let fifo = dir.path.join("fifo");
        mkfifo(&fifo);
        for path in [fifo.as_path(), Path::new("/dev/null")] {
            for rule in ["never", "trusted"] {
                let err = put(path, "x", &opts(rule, &[])).unwrap_err();
                assert!(err.ends_with("is not a regular file"), "{err}");
            }
        }
        assert_eq!(count(&dir.path), 1);
    }

    #[test]
    fn trusted_follows_the_links_of_the_running_account() {
        let dir = temp_dir();
        std::fs::create_dir_all(dir.path.join("real/sub")).unwrap();
        // A chain: relative, absolute, and one that climbs.
        symlink(dir.path.join("real"), dir.path.join("absolute")).unwrap();
        symlink("absolute/sub", dir.path.join("middle")).unwrap();
        symlink("../../middle/f", dir.path.join("real/sub/last")).unwrap();
        let path = dir.path.join("middle/last");
        for content in ["created", "replaced"] {
            put(&path, content, &opts("trusted", &[])).unwrap();
            assert_eq!(text(&dir.path.join("real/sub/f")), content);
        }
        assert!(path.is_symlink());
        assert_eq!(count(&dir.path.join("real/sub")), 2);

        let around = dir.path.join("around");
        symlink("around", &around).unwrap();
        let err = put(&around, "x", &opts("trusted", &[])).unwrap_err();
        assert!(err.contains("symbolic links"), "{err}");
    }

    #[test]
    fn trusted_follows_a_link_of_another_user_only_to_their_directory() {
        if !is_root() {
            return;
        }
        let dir = temp_dir();
        let home = dir_of(dir.path.join("home"), USER);
        let own = dir_of(home.join("own"), USER);
        let other = dir_of(dir.path.join("other"), OTHER);
        let system = dir_of(dir.path.join("system"), 0);
        std::fs::write(system.join("f"), "original").unwrap();
        let trusted = opts("trusted", &[]);

        // A directory, a file, and a file that does not exist yet.
        let to_own = link_of(&own, home.join("to_own"), USER);
        put(&to_own.join("f"), "one", &trusted).unwrap();
        assert_eq!(text(&own.join("f")), "one");
        let to_file = link_of(Path::new("own/f"), home.join("to_file"), USER);
        put(&to_file, "two", &trusted).unwrap();
        assert_eq!(text(&own.join("f")), "two");
        let to_new = link_of(Path::new("own/new"), home.join("to_new"), USER);
        put(&to_new, "three", &trusted).unwrap();
        assert_eq!(text(&own.join("new")), "three");

        // Root decides for itself where its links lead.
        let by_root = link_of(&system, home.join("by_root"), 0);
        put(&by_root.join("by_root"), "four", &trusted).unwrap();
        assert_eq!(text(&system.join("by_root")), "four");

        let to_system = link_of(&system, home.join("to_system"), USER);
        let to_other = link_of(&other, home.join("to_other"), USER);
        let to_f = link_of(&system.join("f"), home.join("to_f"), USER);
        let dangling = link_of(&system.join("new"), home.join("dangling"), USER);
        let mixed = link_of(&by_root, home.join("mixed"), USER);
        for (path, link, holder) in [
            (to_system.join("f"), &to_system, 0),
            (to_system.join("new"), &to_system, 0),
            (to_other.join("new"), &to_other, OTHER),
            (to_f.clone(), &to_f, 0),
            (dangling.clone(), &dangling, 0),
            (mixed.join("new"), &mixed, 0),
        ] {
            let err = put(&path, "x", &trusted).unwrap_err();
            let start = format!(
                "cannot write {}: {} is a symlink of uid {USER} that leads to ",
                path.display(),
                link.display()
            );
            assert!(err.starts_with(&start), "{err}");
            let end = format!(", a directory of uid {holder}");
            assert!(err.ends_with(&end), "{err}");
        }
        assert_eq!(text(&system.join("f")), "original");
        assert_eq!(count(&system), 2);
        assert_eq!(count(&other), 0);
    }

    #[test]
    fn trusted_refuses_a_link_of_another_user_in_a_shared_directory() {
        if !is_root() {
            return;
        }
        let dir = temp_dir();
        let own = dir_of(dir.path.join("own"), USER);
        let shared = dir_of(dir.path.join("shared"), 0);
        set_mode(&shared, 0o1777);
        let planted = link_of(&own, shared.join("planted"), USER);
        let err = put(&planted.join("f"), "x", &opts("trusted", &[])).unwrap_err();
        assert!(err.contains("sticky, world-writable"), "{err}");
        assert_eq!(count(&own), 0);
        let by_root = link_of(&own, shared.join("by_root"), 0);
        put(&by_root.join("f"), "x", &opts("trusted", &[])).unwrap();
        assert_eq!(count(&own), 1);
    }

    #[test]
    fn owner_and_group_hold_for_new_and_existing_files() {
        if !is_root() {
            return;
        }
        let dir = temp_dir();
        let path = dir.path.join("f");
        let to_user = [
            ("owner", DynValue::Int(USER.into())),
            ("group", DynValue::String(OTHER.to_string())),
        ];
        put(&path, "one", &opts("never", &to_user)).unwrap();
        assert_eq!(ids(&path), (USER, OTHER));
        // Without the options the file keeps its owner.
        set_mode(&path, 0o4750);
        put(&path, "two", &opts("never", &[])).unwrap();
        assert_eq!((ids(&path), mode(&path)), ((USER, OTHER), 0o4750));
        // A new owner does not take over the setuid bit.
        let to_root = [("owner", DynValue::Int(0)), ("group", DynValue::Null)];
        put(&path, "three", &opts("never", &to_root)).unwrap();
        assert_eq!((ids(&path), mode(&path)), ((0, OTHER), 0o750));
        assert_eq!(text(&path), "three");
    }

    /// The owner, user 1234, the group (nothing), the mask and others.
    fn set_acl(path: &Path, name: &CStr) -> bool {
        let none = u32::MAX;
        let mut acl = 2u32.to_le_bytes().to_vec();
        for (tag, perm, id) in [
            (0x01u16, 6u16, none),
            (0x02, 6, USER),
            (0x04, 0, none),
            (0x10, 6, none),
            (0x20, 0, none),
        ] {
            acl.extend(tag.to_le_bytes());
            acl.extend(perm.to_le_bytes());
            acl.extend(id.to_le_bytes());
        }
        let file = File::open(path).unwrap();
        // SAFETY: an open descriptor, a NUL-terminated name, and a buffer
        // of the length given.
        let rc = unsafe {
            libc::fsetxattr(
                file.as_raw_fd(),
                name.as_ptr(),
                acl.as_ptr().cast(),
                acl.len(),
                0,
            )
        };
        if rc != 0 {
            eprintln!("skipped: no ACLs here");
        }
        rc == 0
    }

    fn has_acl(path: &Path) -> bool {
        let names = xattr_names(&File::open(path).unwrap()).unwrap();
        names.iter().any(|n| n.as_c_str() == ACL)
    }

    #[test]
    fn an_acl_of_the_old_file_stays_only_without_options() {
        let dir = tempfile::TempDir::new_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let dir = dir.path().canonicalize().unwrap();
        // SAFETY: plain id queries with no arguments.
        let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
        let given = |key, value| vec![(key, value)];
        // The mask makes the old mode 0660, though the group has no access.
        for (i, (more, acl, want)) in [
            (vec![], true, 0o660),
            (given("mode", DynValue::String("0640".into())), false, 0o640),
            (given("mode", DynValue::String("0600".into())), false, 0o600),
            (given("owner", DynValue::Int(uid.into())), false, 0o600),
            (given("group", DynValue::Int(gid.into())), false, 0o600),
        ]
        .into_iter()
        .enumerate()
        {
            let path = dir.join(format!("f{i}"));
            std::fs::write(&path, "old").unwrap();
            if !set_acl(&path, ACL) {
                return;
            }
            assert_eq!(mode(&path), 0o660);
            put(&path, "new", &opts("never", &more)).unwrap();
            assert_eq!(text(&path), "new");
            assert_eq!((has_acl(&path), mode(&path)), (acl, want), "{more:?}");
        }
    }

    #[test]
    fn a_default_acl_does_not_add_to_a_requested_mode() {
        let dir = tempfile::TempDir::new_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let dir = dir.path().canonicalize().unwrap();
        let old = dir.join("old");
        std::fs::write(&old, "old").unwrap();
        if !set_acl(&dir, c"system.posix_acl_default") {
            return;
        }
        let private = opts("never", &[("mode", DynValue::String("0640".into()))]);
        for path in [dir.join("new"), old.clone()] {
            put(&path, "x", &private).unwrap();
            assert_eq!((has_acl(&path), mode(&path)), (false, 0o640));
        }
        put(&old, "x", &opts("never", &[])).unwrap();
        assert!(!has_acl(&old), "the old file had none");
        let plain = dir.join("plain");
        put(&plain, "x", &opts("never", &[])).unwrap();
        assert!(has_acl(&plain), "as for any created file");
    }

    /// Whatever has a temporary name already is left alone.
    #[test]
    fn a_taken_temporary_name_is_not_opened() {
        let dir = temp_dir();
        let victim = dir.path.join("victim");
        std::fs::write(&victim, "original").unwrap();
        mkfifo(&dir.path.join("fifo"));
        std::fs::write(dir.path.join("regular"), "original").unwrap();
        symlink("victim", dir.path.join("link")).unwrap();
        symlink("missing", dir.path.join("dangling")).unwrap();
        let taken = ["fifo", "regular", "link", "dangling"];
        let target = resolve(dir.path.join("f").to_str().unwrap(), LinkRule::Never).unwrap();
        let opts = super::super::fs::parse_write_opts(&DynValue::Null).unwrap();

        let mut names = taken.iter().chain(&["free"]);
        replace(&target, b"new", &opts, || {
            Ok(CString::new(*names.next().unwrap()).unwrap())
        })
        .unwrap();
        assert!(names.next().is_none(), "each name was tried");
        assert_eq!(text(&dir.path.join("f")), "new");
        assert!(!dir.path.join("free").exists(), "it became the target");

        for name in taken {
            let always = || Ok(CString::new(name).unwrap());
            let err = replace(&target, b"newer", &opts, always).unwrap_err();
            assert!(err.to_string().contains("is taken"), "{name}: {err}");
        }
        assert_eq!(text(&dir.path.join("f")), "new");
        assert_eq!(text(&victim), "original");
        assert_eq!(text(&dir.path.join("regular")), "original");
        assert!(!dir.path.join("missing").exists());
        assert_eq!(count(&dir.path), 6);
    }

    /// The walk holds the directory open, so what takes its name later does
    /// not get the file.
    #[test]
    fn a_directory_that_is_replaced_after_the_walk_does_not_move_the_write() {
        let dir = temp_dir();
        let (d, moved, victim) = (
            dir.path.join("d"),
            dir.path.join("moved"),
            dir.path.join("victim"),
        );
        std::fs::create_dir(&d).unwrap();
        std::fs::create_dir(&victim).unwrap();
        let target = resolve(d.join("f").to_str().unwrap(), LinkRule::Never).unwrap();
        std::fs::rename(&d, &moved).unwrap();
        symlink(&victim, &d).unwrap();
        let opts = super::super::fs::parse_write_opts(&DynValue::Null).unwrap();
        replace(&target, b"x", &opts, random_name).unwrap();
        assert_eq!(count(&victim), 0);
        assert_eq!(text(&moved.join("f")), "x");
    }

    /// The same for the last part: the rename replaces a link, and does not
    /// follow it.
    #[test]
    fn a_link_that_takes_the_name_after_the_walk_is_not_followed() {
        let dir = temp_dir();
        let (f, victim) = (dir.path.join("f"), dir.path.join("victim"));
        std::fs::write(&victim, "original").unwrap();
        let opts = super::super::fs::parse_write_opts(&DynValue::Null).unwrap();
        let new = resolve(f.to_str().unwrap(), LinkRule::Never).unwrap();
        symlink(&victim, &f).unwrap();
        replace(&new, b"x", &opts, random_name).unwrap();
        assert!(!f.is_symlink());
        // The name existed at the walk: the open refuses the link.
        let existing = resolve(f.to_str().unwrap(), LinkRule::Never).unwrap();
        std::fs::remove_file(&f).unwrap();
        symlink(&victim, &f).unwrap();
        let err = replace(&existing, b"x", &opts, random_name).unwrap_err();
        assert_eq!(err.raw_os_error(), Some(libc::ELOOP));
        assert_eq!(text(&victim), "original");
        assert_eq!(count(&dir.path), 2);
    }
}
