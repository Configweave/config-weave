//! The `fs` module: file IO for scripts (PRD §7). Richer than wscript-std's
//! `fs` — metadata, glob, temp files/dirs, symlinks — so Config Weave
//! registers this module instead of the stdlib one.

use std::collections::HashMap;
use std::path::Path;

use wscript::Module;
use wscript_std::DynValue;

fn err(e: std::io::Error) -> String {
    e.to_string()
}

pub fn module() -> Module {
    let mut m = Module::new("fs");
    m.doc("File IO (capability: filesystem access)");

    m.doc_next("Read a file as text");
    m.fn_("read", |path: &str| -> Result<String, String> {
        std::fs::read_to_string(path).map_err(err)
    });
    m.doc_next("Read a file as bytes");
    m.fn_("read_bytes", |path: &str| -> Result<Vec<i64>, String> {
        std::fs::read(path)
            .map(|b| b.into_iter().map(|x| x as i64).collect())
            .map_err(err)
    });
    m.doc_next(
        "Read a file as text, with options {follow_symlinks: bool}. follow_symlinks false \
         refuses a final symlink instead of reading through it",
    );
    m.fn_(
        "read_with",
        |path: &str, opts: DynValue| -> Result<String, String> {
            let bytes = read_with(path, &opts)?;
            String::from_utf8(bytes).map_err(|_| format!("cannot read {path}: not valid UTF-8"))
        },
    );
    m.doc_next(
        "Read a file as bytes, with options {follow_symlinks: bool}. follow_symlinks false \
         refuses a final symlink instead of reading through it",
    );
    m.fn_(
        "read_bytes_with",
        |path: &str, opts: DynValue| -> Result<Vec<i64>, String> {
            read_with(path, &opts).map(|b| b.into_iter().map(|x| x as i64).collect())
        },
    );
    m.doc_next(
        "Write text to a file, replacing its contents. The replacement is atomic where the \
         target allows it; an existing file keeps its owner and mode",
    );
    m.fn_("write", |path: &str, content: &str| -> Result<(), String> {
        write_with(path, content.as_bytes(), &DynValue::Null)
    });
    m.doc_next(
        "Write bytes to a file, replacing its contents, as write does. A value outside 0..=255 \
         is an error and leaves the file unchanged",
    );
    m.fn_(
        "write_bytes",
        |path: &str, content: Vec<i64>| -> Result<(), String> {
            write_bytes_with(path, &content, &DynValue::Null)
        },
    );
    m.doc_next(
        "Write text to a file, replacing its contents, with options {follow_symlinks: bool, \
         \"never\" or \"trusted\", mode: int or octal string, owner, group: name or id}. \
         follow_symlinks false refuses a final symlink instead of writing through it. \"never\" \
         (Linux only) refuses a symlink in any part of the path; \"trusted\" (Linux only) \
         follows one of root or of the running account, and one of another user only into a \
         directory of that user. mode (Unix only) sets the permission bits of a file that the \
         call creates; an existing file keeps its mode. With \"never\" and \"trusted\", mode, \
         owner and group also apply to an existing file",
    );
    m.fn_(
        "write_with",
        |path: &str, content: &str, opts: DynValue| -> Result<(), String> {
            write_with(path, content.as_bytes(), &opts)
        },
    );
    m.doc_next(
        "Write bytes to a file, replacing its contents, with options {follow_symlinks: bool, \
         \"never\" or \"trusted\", mode: int or octal string, owner, group: name or id}. \
         follow_symlinks false refuses a final symlink instead of writing through it. \"never\" \
         (Linux only) refuses a symlink in any part of the path; \"trusted\" (Linux only) \
         follows one of root or of the running account, and one of another user only into a \
         directory of that user. mode (Unix only) sets the permission bits of a file that the \
         call creates; an existing file keeps its mode. With \"never\" and \"trusted\", mode, \
         owner and group also apply to an existing file",
    );
    m.fn_(
        "write_bytes_with",
        |path: &str, content: Vec<i64>, opts: DynValue| -> Result<(), String> {
            write_bytes_with(path, &content, &opts)
        },
    );
    m.doc_next("Append text to a file, creating it if absent");
    m.fn_(
        "append",
        |path: &str, content: &str| -> Result<(), String> {
            use std::io::Write;
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .and_then(|mut f| f.write_all(content.as_bytes()))
                .map_err(err)
        },
    );
    m.doc_next("Copy a file");
    m.fn_("copy", |from: &str, to: &str| -> Result<(), String> {
        std::fs::copy(from, to).map(|_| ()).map_err(err)
    });
    m.doc_next("Move (rename) a file or directory");
    m.fn_("move", |from: &str, to: &str| -> Result<(), String> {
        std::fs::rename(from, to).map_err(err)
    });
    m.doc_next("Delete a file or symlink");
    m.fn_("delete", |path: &str| -> Result<(), String> {
        std::fs::remove_file(path).map_err(err)
    });
    m.doc_next("Delete a directory and everything in it");
    m.fn_("delete_dir", |path: &str| -> Result<(), String> {
        std::fs::remove_dir_all(path).map_err(err)
    });
    m.doc_next("Create a directory, including missing parents");
    m.fn_("mkdir", |path: &str| -> Result<(), String> {
        std::fs::create_dir_all(path).map_err(err)
    });
    m.doc_next(
        "Whether a path exists. Follows symlinks: a dangling symlink answers false (see lexists)",
    );
    m.fn_("exists", |path: &str| Path::new(path).exists());
    m.doc_next(
        "Whether a path exists without following a final symlink: a dangling symlink answers true",
    );
    m.fn_("lexists", |path: &str| lexists(path));
    m.doc_next("Whether a path is a file");
    m.fn_("is_file", |path: &str| Path::new(path).is_file());
    m.doc_next("Whether a path is a directory");
    m.fn_("is_dir", |path: &str| Path::new(path).is_dir());
    m.doc_next("List entries of a directory (sorted names)");
    m.fn_("list_dir", |path: &str| -> Result<Vec<String>, String> {
        let mut entries: Vec<String> = std::fs::read_dir(path)
            .map_err(err)?
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        entries.sort();
        Ok(entries)
    });
    m.doc_next(
        "File metadata as a map: size, modified (unix secs), readonly, is_file, is_dir, \
         is_symlink, mode (unix permission bits, st_mode & 0o7777; 0 elsewhere), uid and gid \
         (unix owner ids; null elsewhere). Does not follow a final symlink: for a link it \
         describes the link itself",
    );
    m.fn_("metadata", |path: &str| metadata(path));
    m.doc_next("Expand a glob pattern to matching paths (sorted)");
    m.fn_("glob", |pattern: &str| -> Result<Vec<String>, String> {
        let paths = glob::glob(pattern).map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for p in paths {
            out.push(p.map_err(|e| e.to_string())?.display().to_string());
        }
        out.sort();
        Ok(out)
    });
    m.doc_next("Check directory write access by creating, writing and deleting a temporary file");
    m.fn_("probe_write", |dir: &str| -> Result<(), String> {
        use std::io::Write;
        let failure = |e: std::io::Error| format!("cannot test writing in {dir}: {e}");
        // The double dot keeps the probe distinct from every valid execute_once id.
        let mut probe = tempfile::Builder::new()
            .prefix(".probe..")
            .tempfile_in(dir)
            .map_err(failure)?;
        probe.write_all(b"x").map_err(failure)?;
        probe.close().map_err(failure)
    });
    m.doc_next("Create a fresh temporary file and return its path");
    m.fn_("temp_file", || -> Result<String, String> {
        let f = tempfile::NamedTempFile::new().map_err(err)?;
        let (_, path) = f.keep().map_err(|e| e.to_string())?;
        Ok(path.display().to_string())
    });
    m.doc_next("Create a fresh temporary directory and return its path");
    m.fn_("temp_dir", || -> Result<String, String> {
        let d = tempfile::TempDir::new().map_err(err)?;
        Ok(d.keep().display().to_string())
    });
    m.doc_next("Create a symlink at `link` pointing to `target`");
    m.fn_(
        "symlink",
        |target: &str, link: &str| -> Result<(), String> {
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(target, link).map_err(err)
            }
            #[cfg(windows)]
            {
                if Path::new(target).is_dir() {
                    std::os::windows::fs::symlink_dir(target, link).map_err(err)
                } else {
                    std::os::windows::fs::symlink_file(target, link).map_err(err)
                }
            }
        },
    );
    m.doc_next("Read the target of a symlink");
    m.fn_("read_link", |path: &str| -> Result<String, String> {
        std::fs::read_link(path)
            .map(|p| p.display().to_string())
            .map_err(err)
    });
    m.doc_next(
        "Change a path's owner and group (Unix only). Each is a user/group name, a numeric id, \
         or Value::Null to leave it unchanged. Does not follow a final symlink",
    );
    m.fn_(
        "chown",
        |path: &str, owner: DynValue, group: DynValue| -> Result<(), String> {
            chown(path, &owner, &group)
        },
    );
    m.doc_next(
        "Change a path's permission bits (Unix only). mode is an int (448 for 0o700) or a \
         string of octal digits (\"0700\"), at most 0o7777. Refuses a final symlink rather \
         than following it",
    );
    m.fn_(
        "chmod",
        |path: &str, mode: DynValue| -> Result<(), String> { chmod(path, &mode) },
    );
    m
}

fn lexists(path: &str) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

/// The values of `follow_symlinks` that hold for each part of the path.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum LinkRule {
    Never,
    /// A link of root or of the running account is followed, a link of
    /// another user only when it leads to a directory of that same user.
    Trusted,
}

#[derive(Debug)]
pub(super) struct WriteOpts {
    /// Whether a final symlink is followed, when `rule` is not set.
    follow: bool,
    rule: Option<LinkRule>,
    /// The permission bits of a file that the write creates. With `rule`,
    /// these three also apply to a file that exists.
    pub(super) mode: Option<u32>,
    pub(super) owner: Option<u32>,
    pub(super) group: Option<u32>,
}

pub(super) fn parse_write_opts(opts: &DynValue) -> Result<WriteOpts, String> {
    let mut out = WriteOpts {
        follow: true,
        rule: None,
        mode: None,
        owner: None,
        group: None,
    };
    for (key, value) in opts_map(opts, "write")? {
        match key.as_str() {
            "follow_symlinks" => match value {
                DynValue::Bool(b) => out.follow = *b,
                DynValue::String(s) if s == "never" => out.rule = Some(LinkRule::Never),
                DynValue::String(s) if s == "trusted" => out.rule = Some(LinkRule::Trusted),
                other => {
                    return Err(format!(
                        "follow_symlinks must be a bool, \"never\" or \"trusted\", got {other:?}"
                    ));
                }
            },
            "owner" => out.owner = parse_owner(value)?,
            "group" => out.group = parse_group(value)?,
            "mode" => out.mode = Some(parse_mode(value)?),
            other => {
                return Err(format!(
                    "unknown write option '{other}' (expected follow_symlinks, mode, owner or group)"
                ));
            }
        }
    }
    if cfg!(not(unix)) && out.mode.is_some() {
        return Err("the write option 'mode' is only available on Unix".to_string());
    }
    if out.rule.is_none() && (out.owner.is_some() || out.group.is_some()) {
        return Err(
            "the write options 'owner' and 'group' need follow_symlinks \"never\" or \"trusted\""
                .to_string(),
        );
    }
    Ok(out)
}

#[cfg(unix)]
fn parse_owner(value: &DynValue) -> Result<Option<u32>, String> {
    resolve_id(value, "owner", lookup_uid)
}

#[cfg(unix)]
fn parse_group(value: &DynValue) -> Result<Option<u32>, String> {
    resolve_id(value, "group", lookup_gid)
}

#[cfg(not(unix))]
fn parse_owner(_value: &DynValue) -> Result<Option<u32>, String> {
    Err("the write option 'owner' is only available on Unix".to_string())
}

#[cfg(not(unix))]
fn parse_group(_value: &DynValue) -> Result<Option<u32>, String> {
    Err("the write option 'group' is only available on Unix".to_string())
}

fn parse_read_opts(opts: &DynValue) -> Result<bool, String> {
    let mut follow = true;
    for (key, value) in opts_map(opts, "read")? {
        match key.as_str() {
            "follow_symlinks" => follow = parse_follow(value)?,
            other => {
                return Err(format!(
                    "unknown read option '{other}' (expected follow_symlinks)"
                ));
            }
        }
    }
    Ok(follow)
}

/// The entries of an options map; null has none. `what` names the
/// operation in errors: "write" or "read".
fn opts_map<'a>(
    opts: &'a DynValue,
    what: &str,
) -> Result<impl Iterator<Item = (&'a String, &'a DynValue)>, String> {
    match opts {
        DynValue::Null => Ok(None.into_iter().flatten()),
        DynValue::Map(m) => Ok(Some(m).into_iter().flatten()),
        other => Err(format!(
            "{what} options must be a map or null, got {other:?}"
        )),
    }
}

fn parse_follow(value: &DynValue) -> Result<bool, String> {
    match value {
        DynValue::Bool(b) => Ok(*b),
        other => Err(format!("follow_symlinks must be a bool, got {other:?}")),
    }
}

/// With `follow_symlinks: false` a root-run write into a user-owned tree
/// cannot be redirected by a planted link, as with `chown`.
pub(super) fn write_with(path: &str, content: &[u8], opts: &DynValue) -> Result<(), String> {
    let opts = parse_write_opts(opts)?;
    match opts.rule {
        Some(rule) => write_checked(path, content, rule, &opts),
        None => write_file(path, content, &opts),
    }
}

#[cfg(target_os = "linux")]
fn write_checked(
    path: &str,
    content: &[u8],
    rule: LinkRule,
    opts: &WriteOpts,
) -> Result<(), String> {
    super::fswalk::write(path, content, rule, opts)
}

/// Without a way to open a path part by part, a check could only come before
/// the open. That is less than these values promise, so they are an error.
#[cfg(not(target_os = "linux"))]
fn write_checked(
    path: &str,
    _content: &[u8],
    rule: LinkRule,
    _opts: &WriteOpts,
) -> Result<(), String> {
    let value = match rule {
        LinkRule::Never => "never",
        LinkRule::Trusted => "trusted",
    };
    Err(format!(
        "cannot write {path}: follow_symlinks \"{value}\" is not supported on this platform, only on Linux"
    ))
}

/// The bytes are checked before the target is touched.
fn write_bytes_with(path: &str, content: &[i64], opts: &DynValue) -> Result<(), String> {
    let bytes =
        super::encoding::to_bytes(content).map_err(|e| format!("cannot write {path}: {e}"))?;
    write_with(path, &bytes, opts)
}

/// With `follow_symlinks: false` a root-run read cannot be pointed at a
/// file the caller should not see (`/etc/shadow`) by a planted link.
fn read_with(path: &str, opts: &DynValue) -> Result<Vec<u8>, String> {
    if parse_read_opts(opts)? {
        return std::fs::read(path).map_err(err);
    }
    read_no_follow(path)
}

fn refuse_symlink_read(path: &str) -> String {
    format!("cannot read {path}: it is a symlink and follow_symlinks is false")
}

/// O_NOFOLLOW makes the open itself fail on a final symlink, so there is
/// no window between a check and the read.
#[cfg(unix)]
fn read_no_follow(path: &str) -> Result<Vec<u8>, String> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path);
    match file {
        Ok(mut f) => {
            let mut buf = Vec::new();
            f.read_to_end(&mut buf).map_err(err)?;
            Ok(buf)
        }
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => Err(refuse_symlink_read(path)),
        Err(e) => Err(err(e)),
    }
}

/// Check-then-open, not atomic: a link swapped in between the check and
/// the open is followed. Any reparse point (symlink or junction) counts.
#[cfg(windows)]
fn read_no_follow(path: &str) -> Result<Vec<u8>, String> {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    if let Ok(meta) = std::fs::symlink_metadata(path)
        && (meta.file_type().is_symlink()
            || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
    {
        return Err(refuse_symlink_read(path));
    }
    std::fs::read(path).map_err(err)
}

fn refuse_symlink_write(path: &str) -> String {
    format!("cannot write {path}: it is a symlink and follow_symlinks is false")
}

/// Replace the contents of `path`, or create it. An existing target is
/// opened for writing first, without truncating it, so the kernel's own
/// checks decide what a script may write, although a rename would need none
/// of them. `fs.protected_regular` and `fs.protected_fifos` refuse another
/// user's file in a sticky directory only for an open with O_CREAT.
#[cfg(unix)]
fn write_file(path: &str, content: &[u8], opts: &WriteOpts) -> Result<(), String> {
    use std::os::unix::fs::OpenOptionsExt;
    // Not a trial open: closing it would end the input of a FIFO's reader.
    let found = if opts.follow {
        std::fs::metadata(path)
    } else {
        std::fs::symlink_metadata(path)
    };
    if found.is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
        return create(Path::new(path), content, opts).map_err(err);
    }
    let mut open = std::fs::OpenOptions::new();
    // The mode is for a target deleted since the check, which this creates:
    // the umask can narrow it, but it is never wider than asked for.
    open.write(true)
        .create(true)
        .truncate(false)
        .mode(opts.mode.unwrap_or(0o666));
    if !opts.follow {
        open.custom_flags(libc::O_NOFOLLOW);
    }
    match open.open(path) {
        Ok(file) => overwrite(Path::new(path), file, content, opts.follow).map_err(err),
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) && !opts.follow => {
            Err(refuse_symlink_write(path))
        }
        Err(e) => Err(err(e)),
    }
}

/// `file` is `path`, open for writing. The direct write goes through it, so
/// a path swapped in the meantime does not redirect the write.
#[cfg(unix)]
fn overwrite(
    path: &Path,
    mut file: std::fs::File,
    content: &[u8],
    follow: bool,
) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata()?;
    // A device or a FIFO has no contents to replace.
    if !meta.is_file() {
        return file.write_all(content);
    }
    let target = if follow {
        resolve_final_symlink(path)?
    } else {
        path.to_path_buf()
    };
    // Under /proc/self/fd a link's text need not name the file it opens.
    let same = std::fs::symlink_metadata(&target)
        .is_ok_and(|m| (m.dev(), m.ino()) == (meta.dev(), meta.ino()));
    // A rename would detach the file from its other hard links.
    if same && meta.nlink() == 1 && replace(&target, content, Some((&file, &meta)), None)? {
        return Ok(());
    }
    file.set_len(0)?;
    file.write_all(content)
}

#[cfg(unix)]
fn create(path: &Path, content: &[u8], opts: &WriteOpts) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    // Following a dangling symlink creates the file it points to.
    let target = if opts.follow {
        resolve_final_symlink(path)?
    } else {
        path.to_path_buf()
    };
    if replace(&target, content, None, opts.mode)? {
        return Ok(());
    }
    let mut open = std::fs::OpenOptions::new();
    open.write(true).create_new(true);
    if opts.mode.is_some() {
        open.mode(0o600);
    }
    let mut file = open.open(&target)?;
    if let Some(mode) = opts.mode
        && let Err(e) = file.set_permissions(std::fs::Permissions::from_mode(mode))
    {
        // Left behind, it would count as an existing file next time and be
        // written with the wrong mode.
        let _ = std::fs::remove_file(&target);
        return Err(e);
    }
    file.write_all(content)
}

/// Write a temporary file beside `target` and rename it over `target`.
/// `old` is the file that is there now, whose owner, mode and extended
/// attributes the new one takes. `mode` is for a new file; without it the
/// umask and the directory's default ACL decide, as for any created file.
///
/// `false` means that `target` cannot be replaced this way (a bind mount, a
/// directory without write access, an owner that cannot be kept) and is
/// unchanged: the caller writes directly. A full disk or a failed write is
/// an error instead, because the direct write would cut the file.
#[cfg(unix)]
fn replace(
    target: &Path,
    content: &[u8],
    old: Option<(&std::fs::File, &std::fs::Metadata)>,
    mode: Option<u32>,
) -> std::io::Result<bool> {
    use std::io::{ErrorKind, Write};
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let not_here = |e: std::io::Error| match e.kind() {
        ErrorKind::StorageFull | ErrorKind::QuotaExceeded => Err(e),
        _ => Ok(false),
    };
    let dir = match target.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let mut builder = tempfile::Builder::new();
    builder.prefix(".weave-");
    // Otherwise 0600 until the contents and the owner are in place.
    if old.is_none() && mode.is_none() {
        builder.permissions(std::fs::Permissions::from_mode(0o666));
    }
    let mut tmp = match builder.tempfile_in(dir) {
        Ok(tmp) => tmp,
        Err(e) => return not_here(e),
    };
    if let Some((old_file, old_meta)) = old {
        let keep = || -> std::io::Result<()> {
            copy_xattrs(old_file, tmp.as_file(), true)?;
            let new = tmp.as_file().metadata()?;
            if (new.uid(), new.gid()) != (old_meta.uid(), old_meta.gid()) {
                std::os::unix::fs::fchown(
                    tmp.as_file(),
                    Some(old_meta.uid()),
                    Some(old_meta.gid()),
                )?;
            }
            Ok(())
        };
        if let Err(e) = keep() {
            return not_here(e);
        }
    }
    tmp.write_all(content)?;
    // Last: a chown or a write can clear the setuid and setgid bits.
    if let Some(mode) = old.map(|(_, m)| m.mode() & 0o7777).or(mode)
        && let Err(e) = tmp
            .as_file()
            .set_permissions(std::fs::Permissions::from_mode(mode))
    {
        return not_here(e);
    }
    sync_file(tmp.as_file())?;
    match tmp.persist(target) {
        Ok(_) => Ok(true),
        Err(e) => not_here(e.error),
    }
}

/// Without the sync some file systems keep the rename but not the contents
/// after a power loss. Some cannot sync at all.
#[cfg(unix)]
pub(super) fn sync_file(file: &std::fs::File) -> std::io::Result<()> {
    use std::io::ErrorKind;
    match file.sync_all() {
        Err(e) if !matches!(e.kind(), ErrorKind::InvalidInput | ErrorKind::Unsupported) => Err(e),
        _ => Ok(()),
    }
}

/// The path that a write to `path` reaches: each final symlink is read in
/// turn, and the last target need not exist. The limit is the kernel's.
#[cfg(unix)]
fn resolve_final_symlink(path: &Path) -> std::io::Result<std::path::PathBuf> {
    let mut path = path.to_path_buf();
    for _ in 0..40 {
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let link = std::fs::read_link(&path)?;
                path = path.parent().unwrap_or(Path::new("")).join(link);
            }
            _ => return Ok(path),
        }
    }
    Err(std::io::Error::from_raw_os_error(libc::ELOOP))
}

#[cfg(target_os = "linux")]
pub(super) const ACL: &std::ffi::CStr = c"system.posix_acl_access";

/// Give `to` the extended attributes of `from`: ACLs, the SELinux label and
/// user attributes, all of which a write in place keeps. Without `acl`, `to`
/// has no ACL afterwards, neither of `from` nor of its directory.
#[cfg(target_os = "linux")]
pub(super) fn copy_xattrs(
    from: &std::fs::File,
    to: &std::fs::File,
    acl: bool,
) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    // A write in place drops file capabilities, and the kernel keeps the
    // integrity hashes itself.
    const SKIP: [&std::ffi::CStr; 3] = [c"security.capability", c"security.ima", c"security.evm"];
    let mut names = xattr_names(from)?;
    if !acl {
        // Each kind of ACL is in this namespace, also the one of NFSv4.
        names.retain(|n| !n.as_bytes().starts_with(b"system."));
    }
    let new_names = xattr_names(to)?;
    // From the directory's default ACL: access that the old file denied.
    if !names.iter().any(|n| n.as_c_str() == ACL) {
        remove_acl(to)?;
    }
    for name in names.iter().filter(|n| !SKIP.contains(&n.as_c_str())) {
        let value = xattr_value(from, name)?;
        // Setting a label needs a privilege, also when it does not change.
        if new_names.contains(name) && xattr_value(to, name)? == value {
            continue;
        }
        // SAFETY: an open descriptor, a NUL-terminated name, and a buffer
        // of the length given.
        let rc = unsafe {
            libc::fsetxattr(
                to.as_raw_fd(),
                name.as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
            )
        };
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(all(unix, not(target_os = "linux")))]
fn copy_xattrs(_from: &std::fs::File, _to: &std::fs::File, _acl: bool) -> std::io::Result<()> {
    Ok(())
}

/// The permission bits stay, and the group bits are then those of the group
/// itself. With an ACL they are its mask.
#[cfg(target_os = "linux")]
pub(super) fn remove_acl(file: &std::fs::File) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    if !xattr_names(file)?.iter().any(|n| n.as_c_str() == ACL) {
        return Ok(());
    }
    // SAFETY: an open descriptor and a NUL-terminated name.
    if unsafe { libc::fremovexattr(file.as_raw_fd(), ACL.as_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Empty on a file system without extended attributes.
#[cfg(target_os = "linux")]
pub(super) fn xattr_names(file: &std::fs::File) -> std::io::Result<Vec<std::ffi::CString>> {
    use std::os::fd::AsRawFd;
    let list = read_xattr(|buf, len| {
        // SAFETY: `buf` is null with length 0, or valid for `len` bytes.
        unsafe { libc::flistxattr(file.as_raw_fd(), buf.cast(), len) }
    });
    match list {
        Ok(list) => Ok(list
            .split(|b| *b == 0)
            .filter(|n| !n.is_empty())
            .filter_map(|n| std::ffi::CString::new(n).ok())
            .collect()),
        Err(e) if e.kind() == std::io::ErrorKind::Unsupported => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

#[cfg(target_os = "linux")]
pub(super) fn xattr_value(file: &std::fs::File, name: &std::ffi::CStr) -> std::io::Result<Vec<u8>> {
    use std::os::fd::AsRawFd;
    read_xattr(|buf, len| {
        // SAFETY: as in `xattr_names`; `name` is NUL-terminated.
        unsafe { libc::fgetxattr(file.as_raw_fd(), name.as_ptr(), buf.cast(), len) }
    })
}

/// Ask for the size, then read. A value that grows in between is ERANGE.
#[cfg(target_os = "linux")]
fn read_xattr(call: impl Fn(*mut u8, usize) -> libc::ssize_t) -> std::io::Result<Vec<u8>> {
    let size = |n: libc::ssize_t| usize::try_from(n).map_err(|_| std::io::Error::last_os_error());
    let len = size(call(std::ptr::null_mut(), 0))?;
    if len == 0 {
        return Ok(Vec::new());
    }
    let mut buf = vec![0; len];
    let len = size(call(buf.as_mut_ptr(), len))?;
    buf.truncate(len);
    Ok(buf)
}

/// A direct write, not atomic. The link check comes before the open, so a
/// link swapped in between is followed. Any reparse point (symlink or
/// junction) counts.
#[cfg(windows)]
fn write_file(path: &str, content: &[u8], opts: &WriteOpts) -> Result<(), String> {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    if !opts.follow
        && let Ok(meta) = std::fs::symlink_metadata(path)
        && (meta.file_type().is_symlink()
            || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
    {
        return Err(refuse_symlink_write(path));
    }
    std::fs::write(path, content).map_err(err)
}

/// `mode` keeps its `0` off Unix so existing `as_int()` readers still
/// work; `uid`/`gid` are `Null` there because `0` would claim root.
fn metadata(path: &str) -> Result<DynValue, String> {
    let meta = std::fs::symlink_metadata(path).map_err(err)?;
    let mut map = HashMap::new();
    map.insert("size".into(), DynValue::Int(meta.len() as i64));
    let modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    map.insert("modified".into(), DynValue::Int(modified));
    map.insert(
        "readonly".into(),
        DynValue::Bool(meta.permissions().readonly()),
    );
    map.insert("is_file".into(), DynValue::Bool(meta.is_file()));
    map.insert("is_dir".into(), DynValue::Bool(meta.is_dir()));
    map.insert(
        "is_symlink".into(),
        DynValue::Bool(meta.file_type().is_symlink()),
    );
    #[cfg(unix)]
    let (mode, uid, gid) = {
        use std::os::unix::fs::MetadataExt;
        (
            DynValue::Int((meta.mode() & 0o7777) as i64),
            DynValue::Int(meta.uid() as i64),
            DynValue::Int(meta.gid() as i64),
        )
    };
    #[cfg(not(unix))]
    let (mode, uid, gid) = (DynValue::Int(0), DynValue::Null, DynValue::Null);
    map.insert("mode".into(), mode);
    map.insert("uid".into(), uid);
    map.insert("gid".into(), gid);
    Ok(DynValue::Map(map))
}

/// `lchown`, not `chown`: config-weave runs as root and writes into
/// user-owned trees (a home directory), where following a link the user
/// planted would hand them ownership of an arbitrary file.
#[cfg(unix)]
fn chown(path: &str, owner: &DynValue, group: &DynValue) -> Result<(), String> {
    let uid = resolve_id(owner, "owner", lookup_uid)?;
    let gid = resolve_id(group, "group", lookup_gid)?;
    std::os::unix::fs::lchown(path, uid, gid).map_err(|e| format!("cannot chown {path}: {e}"))
}

#[cfg(not(unix))]
fn chown(_path: &str, _owner: &DynValue, _group: &DynValue) -> Result<(), String> {
    Err("fs::chown is only available on Unix".to_string())
}

/// Linux has no lchmod, so a final symlink is refused, for chown's reason.
/// The lstat gives the error a clear message; `fchmodat` with
/// `AT_SYMLINK_NOFOLLOW` closes the race if a link is swapped in after it.
#[cfg(unix)]
fn chmod(path: &str, mode: &DynValue) -> Result<(), String> {
    let mode = parse_mode(mode)?;
    let refuse = || format!("cannot chmod {path}: it is a symlink, which chmod does not follow");
    let meta = std::fs::symlink_metadata(path).map_err(|e| format!("cannot chmod {path}: {e}"))?;
    if meta.file_type().is_symlink() {
        return Err(refuse());
    }
    let cpath = std::ffi::CString::new(path).map_err(|_| format!("invalid path '{path}'"))?;
    // SAFETY: `cpath` is a valid NUL-terminated string for the call's duration.
    let rc = unsafe {
        libc::fchmodat(
            libc::AT_FDCWD,
            cpath.as_ptr(),
            mode as libc::mode_t,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if rc == 0 {
        return Ok(());
    }
    let e = std::io::Error::last_os_error();
    // libc's fallback also says EOPNOTSUPP when /proc is not mounted.
    let swapped = std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink());
    if e.raw_os_error() == Some(libc::EOPNOTSUPP) && swapped {
        return Err(refuse());
    }
    Err(format!("cannot chmod {path}: {e}"))
}

#[cfg(not(unix))]
fn chmod(_path: &str, _mode: &DynValue) -> Result<(), String> {
    Err("fs::chmod is only available on Unix".to_string())
}

/// An int is the mode itself; a string is octal digits, as chmod(1) reads
/// them, so "700" and "0700" agree.
fn parse_mode(v: &DynValue) -> Result<u32, String> {
    let (mode, shown) = match v {
        DynValue::Int(n) => (u32::try_from(*n).ok(), n.to_string()),
        DynValue::String(s) if !s.is_empty() && s.bytes().all(|b| (b'0'..=b'7').contains(&b)) => {
            (u32::from_str_radix(s, 8).ok(), format!("\"{s}\""))
        }
        other => {
            return Err(format!(
                "mode must be an int or a string of octal digits, got {other:?}"
            ));
        }
    };
    match mode {
        Some(m) if m <= 0o7777 => Ok(m),
        _ => Err(format!("mode {shown} is outside 0o7777")),
    }
}

/// A name is looked up first; an all-digit string that names no account
/// is taken as a numeric id, as chown(1) does.
#[cfg(unix)]
fn resolve_id(
    v: &DynValue,
    what: &str,
    lookup: fn(&str) -> Result<Option<u32>, String>,
) -> Result<Option<u32>, String> {
    match v {
        DynValue::Null => Ok(None),
        DynValue::Int(n) => u32::try_from(*n)
            .map(Some)
            .map_err(|_| format!("{what} id {n} is out of range")),
        DynValue::String(name) => match lookup(name)? {
            Some(id) => Ok(Some(id)),
            None => name
                .parse::<u32>()
                .map(Some)
                .map_err(|_| format!("unknown {what} '{name}'")),
        },
        other => Err(format!(
            "{what} must be a name, a numeric id or null, got {other:?}"
        )),
    }
}

/// Run a reentrant `get*nam_r` lookup, growing the scratch buffer on
/// ERANGE. Workers run scripts on parallel threads, so the non-reentrant
/// `getpwnam` is off the table.
#[cfg(unix)]
fn lookup_with<T>(
    name: &str,
    call: impl Fn(
        *const libc::c_char,
        *mut T,
        *mut libc::c_char,
        libc::size_t,
        *mut *mut T,
    ) -> libc::c_int,
    id: impl Fn(&T) -> u32,
) -> Result<Option<u32>, String> {
    let cname = std::ffi::CString::new(name).map_err(|_| format!("invalid name '{name}'"))?;
    let mut buf = vec![0 as libc::c_char; 1024];
    loop {
        // SAFETY: an all-zero passwd/group is a valid out-parameter; the
        // call only writes into it and into `buf`.
        let mut entry: T = unsafe { std::mem::zeroed() };
        let mut found: *mut T = std::ptr::null_mut();
        let rc = call(
            cname.as_ptr(),
            &mut entry,
            buf.as_mut_ptr(),
            buf.len(),
            &mut found,
        );
        if rc == libc::ERANGE && buf.len() < 1 << 20 {
            buf.resize(buf.len() * 2, 0);
            continue;
        }
        if rc != 0 {
            return Err(format!(
                "cannot look up '{name}': {}",
                std::io::Error::from_raw_os_error(rc)
            ));
        }
        return Ok((!found.is_null()).then(|| id(&entry)));
    }
}

#[cfg(unix)]
fn lookup_uid(name: &str) -> Result<Option<u32>, String> {
    lookup_with(
        name,
        // SAFETY: arguments are valid pointers sized as passed.
        |n, e, b, l, r| unsafe { libc::getpwnam_r(n, e, b, l, r) },
        |p: &libc::passwd| p.pw_uid,
    )
}

#[cfg(unix)]
fn lookup_gid(name: &str) -> Result<Option<u32>, String> {
    lookup_with(
        name,
        // SAFETY: arguments are valid pointers sized as passed.
        |n, e, b, l, r| unsafe { libc::getgrnam_r(n, e, b, l, r) },
        |g: &libc::group| g.gr_gid,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lexists_sees_a_dangling_symlink() {
        let dir = tempfile::TempDir::new().unwrap();
        let link = dir.path().join("dangling");
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.path().join("missing"), &link).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_file(dir.path().join("missing"), &link).unwrap();
        let link = link.to_str().unwrap();
        assert!(!Path::new(link).exists(), "exists follows the link");
        assert!(lexists(link));
        assert!(!lexists(dir.path().join("missing").to_str().unwrap()));
    }

    #[cfg(unix)]
    fn meta_int(path: &str, key: &str) -> i64 {
        match metadata(path).unwrap() {
            DynValue::Map(m) => match m.get(key) {
                Some(DynValue::Int(n)) => *n,
                other => panic!("{key}: {other:?}"),
            },
            other => panic!("not a map: {other:?}"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn metadata_reports_permission_bits_and_owner() {
        use std::os::unix::fs::PermissionsExt;
        let f = tempfile::NamedTempFile::new().unwrap();
        let path = f.path().to_str().unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o4751)).unwrap();
        // Only the permission bits: no S_IFREG (0o100000) file-type bits.
        assert_eq!(meta_int(path, "mode"), 0o4751);
        // SAFETY: plain id queries with no arguments.
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        assert_eq!(meta_int(path, "uid"), uid as i64);
        assert_eq!(meta_int(path, "gid"), gid as i64);
    }

    #[cfg(unix)]
    #[test]
    fn chmod_applies_int_and_octal_string_modes() {
        let f = tempfile::NamedTempFile::new().unwrap();
        let path = f.path().to_str().unwrap();
        chmod(path, &DynValue::Int(0o700)).unwrap();
        assert_eq!(meta_int(path, "mode"), 0o700);
        chmod(path, &DynValue::String("0440".into())).unwrap();
        assert_eq!(meta_int(path, "mode"), 0o440);
        chmod(path, &DynValue::String("644".into())).unwrap();
        assert_eq!(meta_int(path, "mode"), 0o644);
    }

    #[test]
    fn parse_mode_rejects_bad_modes() {
        for (mode, want) in [
            (DynValue::Int(0o10000), "mode 4096 is outside 0o7777"),
            (DynValue::Int(-1), "mode -1 is outside 0o7777"),
            (
                DynValue::String("10000".into()),
                "mode \"10000\" is outside 0o7777",
            ),
        ] {
            assert_eq!(parse_mode(&mode).unwrap_err(), want);
        }
        for mode in [
            DynValue::String("0o700".into()),
            DynValue::String("789".into()),
            DynValue::String("".into()),
            DynValue::Null,
            DynValue::Bool(true),
        ] {
            let err = parse_mode(&mode).unwrap_err();
            assert!(err.starts_with("mode must be"), "{mode:?}: {err}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn chmod_refuses_a_final_symlink() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::TempDir::new().unwrap();
        let target = dir.path().join("target");
        std::fs::write(&target, "x").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let link = link.to_str().unwrap();
        let err = chmod(link, &DynValue::Int(0o777)).unwrap_err();
        assert!(err.contains("is a symlink"), "{err}");
        assert!(err.contains(link), "{err}");
        assert_eq!(meta_int(target.to_str().unwrap(), "mode"), 0o600);
    }

    #[cfg(unix)]
    fn planted_link(dir: &Path) -> (std::path::PathBuf, String) {
        let target = dir.join("target");
        std::fs::write(&target, "original").unwrap();
        let link = dir.join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        (target, link.to_str().unwrap().to_string())
    }

    #[cfg(unix)]
    #[test]
    fn write_with_no_follow_refuses_a_planted_symlink() {
        let dir = tempfile::TempDir::new().unwrap();
        let (target, link) = planted_link(dir.path());
        let opts = DynValue::Map(HashMap::from([(
            "follow_symlinks".to_string(),
            DynValue::Bool(false),
        )]));
        let err = write_with(&link, b"evil", &opts).unwrap_err();
        assert_eq!(err, refuse_symlink_write(&link));
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "original");
        // A regular file is written normally, created when absent.
        let plain = dir.path().join("plain");
        let plain = plain.to_str().unwrap();
        write_with(plain, b"one", &opts).unwrap();
        write_with(plain, b"two", &opts).unwrap();
        assert_eq!(std::fs::read_to_string(plain).unwrap(), "two");
    }

    #[cfg(unix)]
    #[test]
    fn write_with_null_opts_writes_through_a_symlink() {
        let dir = tempfile::TempDir::new().unwrap();
        let (target, link) = planted_link(dir.path());
        write_with(&link, b"through", &DynValue::Null).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "through");
    }

    #[test]
    fn write_bytes_refuses_a_value_that_is_not_a_byte() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("f");
        let path = path.to_str().unwrap();
        write_bytes_with(path, &[0, 65, 255], &DynValue::Null).unwrap();
        for bad in [256, -1] {
            assert_eq!(
                write_bytes_with(path, &[65, bad], &DynValue::Null).unwrap_err(),
                format!("cannot write {path}: byte 1 is {bad}, outside 0..=255")
            );
        }
        assert_eq!(std::fs::read(path).unwrap(), [0, 65, 255]);
    }

    #[cfg(unix)]
    fn mode_opts(mode: &str) -> DynValue {
        DynValue::Map(HashMap::from([(
            "mode".to_string(),
            DynValue::String(mode.into()),
        )]))
    }

    #[cfg(unix)]
    fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    /// A reader that has the old file open keeps the whole old contents.
    #[cfg(unix)]
    #[test]
    fn write_replaces_the_file_in_one_step() {
        use std::io::Read;
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("f");
        std::fs::write(&path, "old contents").unwrap();
        let mut reader = std::fs::File::open(&path).unwrap();
        write_with(path.to_str().unwrap(), b"new", &DynValue::Null).unwrap();
        let mut seen = String::new();
        reader.read_to_string(&mut seen).unwrap();
        assert_eq!(seen, "old contents");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
        assert_eq!(names_in(dir.path()), ["f"], "no temporary file stays");
    }

    #[cfg(unix)]
    #[test]
    fn write_mode_applies_only_to_a_new_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("f");
        let path = path.to_str().unwrap();
        // 0666 shows that the umask does not narrow the mode.
        write_with(path, b"one", &mode_opts("0666")).unwrap();
        assert_eq!(meta_int(path, "mode"), 0o666);
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o4751)).unwrap();
        write_with(path, b"two", &mode_opts("0600")).unwrap();
        assert_eq!(meta_int(path, "mode"), 0o4751);
        assert_eq!(std::fs::read_to_string(path).unwrap(), "two");
    }

    #[cfg(unix)]
    #[test]
    fn write_without_a_mode_creates_the_file_as_the_umask_says() {
        let dir = tempfile::TempDir::new().unwrap();
        let ours = dir.path().join("ours");
        let std = dir.path().join("std");
        write_with(ours.to_str().unwrap(), b"x", &DynValue::Null).unwrap();
        std::fs::write(&std, "x").unwrap();
        assert_eq!(
            meta_int(ours.to_str().unwrap(), "mode"),
            meta_int(std.to_str().unwrap(), "mode")
        );
    }

    /// Only root can give a file away, so the check is empty for others.
    #[cfg(unix)]
    #[test]
    fn write_keeps_the_owner_of_an_existing_file() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("f");
        std::fs::write(&path, "one").unwrap();
        // SAFETY: a plain id query with no arguments.
        if unsafe { libc::geteuid() } != 0 {
            return;
        }
        std::os::unix::fs::chown(&path, Some(1234), Some(2345)).unwrap();
        let path = path.to_str().unwrap();
        write_with(path, b"two", &DynValue::Null).unwrap();
        assert_eq!(meta_int(path, "uid"), 1234);
        assert_eq!(meta_int(path, "gid"), 2345);
        assert_eq!(std::fs::read_to_string(path).unwrap(), "two");
    }

    #[cfg(unix)]
    #[test]
    fn write_keeps_symlinks_and_creates_a_dangling_target() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        // Two links in a chain, the second relative to its own directory.
        let outer = dir.path().join("outer");
        std::os::unix::fs::symlink("sub/inner", &outer).unwrap();
        std::os::unix::fs::symlink("../real", dir.path().join("sub/inner")).unwrap();
        for content in ["created", "replaced"] {
            write_with(outer.to_str().unwrap(), content.as_bytes(), &DynValue::Null).unwrap();
            let real = dir.path().join("real");
            assert!(!real.is_symlink());
            assert_eq!(std::fs::read_to_string(real).unwrap(), content);
        }
        assert!(outer.is_symlink());
        assert!(dir.path().join("sub/inner").is_symlink());

        let around = dir.path().join("around");
        std::os::unix::fs::symlink("around", &around).unwrap();
        assert!(write_with(around.to_str().unwrap(), b"x", &DynValue::Null).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn write_keeps_hard_links_together() {
        let dir = tempfile::TempDir::new().unwrap();
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        std::fs::write(&a, "old contents").unwrap();
        std::fs::hard_link(&a, &b).unwrap();
        write_with(a.to_str().unwrap(), b"new", &DynValue::Null).unwrap();
        assert_eq!(std::fs::read_to_string(&b).unwrap(), "new");
    }

    /// `comm` is a regular file whose directory takes no temporary file.
    #[cfg(target_os = "linux")]
    #[test]
    fn write_falls_back_where_no_file_can_be_renamed() {
        let comm = "/proc/thread-self/comm";
        write_with(comm, b"weave-direct", &DynValue::Null).unwrap();
        assert_eq!(std::fs::read_to_string(comm).unwrap(), "weave-direct\n");
        write_with("/dev/null", b"x", &DynValue::Null).unwrap();
        assert!(!Path::new("/dev/null").is_file());
    }

    /// A user can plant a file or a FIFO of their own in a sticky directory
    /// and wait for root to write a secret into it. The kernel refuses that
    /// where the setting is on. The check needs root and is empty elsewhere.
    #[cfg(target_os = "linux")]
    #[test]
    fn write_refuses_a_file_planted_in_a_sticky_directory() {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let on = |setting: &str| {
            std::fs::read_to_string(format!("/proc/sys/fs/{setting}"))
                .is_ok_and(|v| v.trim() != "0")
        };
        // SAFETY: a plain id query with no arguments.
        if unsafe { libc::geteuid() } != 0 {
            eprintln!("skipped: not root");
            return;
        }
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o1777)).unwrap();
        let no_follow = DynValue::Map(HashMap::from([(
            "follow_symlinks".to_string(),
            DynValue::Bool(false),
        )]));
        let refused = |path: &Path| {
            std::os::unix::fs::chown(path, Some(1234), Some(1234)).unwrap();
            for opts in [&DynValue::Null, &no_follow, &mode_opts("0600")] {
                let err = write_with(path.to_str().unwrap(), b"secret", opts).unwrap_err();
                assert!(err.contains("Permission denied"), "{err}");
            }
        };
        if on("protected_regular") {
            let file = dir.path().join("file");
            std::fs::write(&file, "planted").unwrap();
            refused(&file);
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "planted");
        } else {
            eprintln!("skipped: fs.protected_regular is off");
        }
        if on("protected_fifos") {
            let fifo = dir.path().join("fifo");
            let name = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
            // SAFETY: a NUL-terminated path.
            assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o644) }, 0);
            // With a reader, a write that is not refused does not block.
            let _reader = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&fifo)
                .unwrap();
            refused(&fifo);
        } else {
            eprintln!("skipped: fs.protected_fifos is off");
        }
    }

    /// `false` on a file system without this kind of attribute.
    #[cfg(target_os = "linux")]
    fn set_xattr(path: &Path, name: &std::ffi::CStr, value: &[u8]) -> bool {
        use std::os::fd::AsRawFd;
        let file = std::fs::File::open(path).unwrap();
        // SAFETY: an open descriptor, a NUL-terminated name, and a buffer
        // of the length given.
        let rc = unsafe {
            libc::fsetxattr(
                file.as_raw_fd(),
                name.as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
            )
        };
        rc == 0
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn write_keeps_extended_attributes() {
        let dir = tempfile::TempDir::new_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let path = dir.path().join("f");
        std::fs::write(&path, "old").unwrap();
        if !set_xattr(&path, c"user.weave", b"abc") {
            eprintln!("skipped: no user attributes here");
            return;
        }
        write_with(path.to_str().unwrap(), b"new", &DynValue::Null).unwrap();
        let new = std::fs::File::open(&path).unwrap();
        assert_eq!(xattr_value(&new, c"user.weave").unwrap(), b"abc");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
    }

    /// The temporary file inherits the directory's default ACL. A file that
    /// had no ACL must not get one, or a named user gains access to it.
    #[cfg(target_os = "linux")]
    #[test]
    fn write_adds_no_default_acl_to_an_existing_file() {
        let dir = tempfile::TempDir::new_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let path = dir.path().join("f");
        std::fs::write(&path, "old").unwrap();
        // Version 2, then (tag, permissions, id): the owner, user 1234, the
        // group, the mask and others.
        let none = u32::MAX;
        let mut acl = 2u32.to_le_bytes().to_vec();
        for (tag, perm, id) in [
            (0x01u16, 6u16, none),
            (0x02, 6, 1234),
            (0x04, 4, none),
            (0x10, 6, none),
            (0x20, 0, none),
        ] {
            acl.extend(tag.to_le_bytes());
            acl.extend(perm.to_le_bytes());
            acl.extend(id.to_le_bytes());
        }
        if !set_xattr(dir.path(), c"system.posix_acl_default", &acl) {
            eprintln!("skipped: no ACLs here");
            return;
        }
        let acl_of = |path: &Path| {
            let file = std::fs::File::open(path).unwrap();
            let names = xattr_names(&file).unwrap();
            names
                .iter()
                .any(|n| n.as_c_str() == c"system.posix_acl_access")
        };
        write_with(path.to_str().unwrap(), b"new", &DynValue::Null).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
        assert!(!acl_of(&path));
        // A new file does inherit it, as any created file.
        let created = dir.path().join("created");
        write_with(created.to_str().unwrap(), b"x", &DynValue::Null).unwrap();
        assert!(acl_of(&created));
    }

    #[cfg(unix)]
    #[test]
    fn read_with_no_follow_refuses_a_planted_symlink() {
        let dir = tempfile::TempDir::new().unwrap();
        let (target, link) = planted_link(dir.path());
        let opts = DynValue::Map(HashMap::from([(
            "follow_symlinks".to_string(),
            DynValue::Bool(false),
        )]));
        assert_eq!(
            read_with(&link, &opts).unwrap_err(),
            refuse_symlink_read(&link)
        );
        // The target itself, and the link with default options, read normally.
        assert_eq!(
            read_with(target.to_str().unwrap(), &opts).unwrap(),
            b"original"
        );
        assert_eq!(read_with(&link, &DynValue::Null).unwrap(), b"original");
    }

    #[test]
    fn read_opts_name_the_read_operation() {
        let err = parse_read_opts(&DynValue::Map(HashMap::from([(
            "follow".to_string(),
            DynValue::Bool(false),
        )])))
        .unwrap_err();
        assert_eq!(
            err,
            "unknown read option 'follow' (expected follow_symlinks)"
        );
        assert!(parse_read_opts(&DynValue::Null).unwrap());
    }

    #[test]
    fn write_opts_reject_unknown_keys_and_bad_values() {
        let bad = |k: &str, v: DynValue| {
            parse_write_opts(&DynValue::Map(HashMap::from([(k.to_string(), v)]))).unwrap_err()
        };
        assert_eq!(
            bad("follow_symlink", DynValue::Bool(false)),
            "unknown write option 'follow_symlink' (expected follow_symlinks, mode, owner or group)"
        );
        assert!(bad("follow_symlinks", DynValue::Int(0)).starts_with("follow_symlinks must be"));
        assert!(
            bad("follow_symlinks", DynValue::String("no".into()))
                .starts_with("follow_symlinks must be")
        );
        assert!(bad("mode", DynValue::String("rw".into())).starts_with("mode must be"));
        assert!(parse_write_opts(&DynValue::Int(1)).is_err());
        assert!(parse_write_opts(&DynValue::Null).unwrap().follow);
    }

    #[cfg(unix)]
    fn id_name(flag: &str) -> String {
        let out = std::process::Command::new("id").arg(flag).output().unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[cfg(unix)]
    #[test]
    fn chown_to_self_by_id_and_by_name() {
        use std::os::unix::fs::MetadataExt;
        let f = tempfile::NamedTempFile::new().unwrap();
        let path = f.path().to_str().unwrap();
        // SAFETY: plain id queries with no arguments.
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        chown(path, &DynValue::Int(uid as i64), &DynValue::Int(gid as i64)).unwrap();
        chown(
            path,
            &DynValue::String(id_name("-un")),
            &DynValue::String(id_name("-gn")),
        )
        .unwrap();
        chown(path, &DynValue::Null, &DynValue::Null).unwrap();
        let meta = std::fs::metadata(path).unwrap();
        assert_eq!((meta.uid(), meta.gid()), (uid, gid));
    }

    #[cfg(unix)]
    #[test]
    fn chown_unknown_user_errors() {
        let f = tempfile::NamedTempFile::new().unwrap();
        let path = f.path().to_str().unwrap();
        let err = chown(
            path,
            &DynValue::String("no-such-user-cw".into()),
            &DynValue::Null,
        )
        .unwrap_err();
        assert_eq!(err, "unknown owner 'no-such-user-cw'");
        let err = chown(path, &DynValue::Null, &DynValue::Bool(true)).unwrap_err();
        assert!(err.starts_with("group must be"), "got: {err}");
    }

    #[cfg(unix)]
    #[test]
    fn chown_does_not_follow_a_final_symlink() {
        let dir = tempfile::TempDir::new().unwrap();
        let link = dir.path().join("dangling");
        std::os::unix::fs::symlink(dir.path().join("missing"), &link).unwrap();
        // SAFETY: plain id query with no arguments.
        let uid = unsafe { libc::getuid() };
        chown(
            link.to_str().unwrap(),
            &DynValue::Int(uid as i64),
            &DynValue::Null,
        )
        .unwrap();
    }
}
