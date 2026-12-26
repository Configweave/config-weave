//! Who may read a file: copying that from one file to another.
//!
//! A rewrite replaces a file by a new one, and a new file has the rights
//! its directory and the umask give it, not those of the file it replaces.

use std::fs::File;
use std::io;
use std::path::Path;

/// Give `to` the owner, the group, the mode and the POSIX ACL of `from`.
///
/// The mode comes last. Until then `to` keeps the mode it was created
/// with, and a change of owner would clear the setuid and setgid bits.
#[cfg(unix)]
pub fn copy(from: &Path, to: &File, _to_path: &Path) -> io::Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt, fchown};
    let from = File::open(from)?;
    let (want, have) = (from.metadata()?, to.metadata()?);
    // Only a real change needs the right to make one.
    let uid = (want.uid() != have.uid()).then_some(want.uid());
    let gid = (want.gid() != have.gid()).then_some(want.gid());
    if uid.is_some() || gid.is_some() {
        fchown(to, uid, gid).map_err(|e| {
            io::Error::new(e.kind(), format!("its owner and group cannot be kept: {e}"))
        })?;
    }
    #[cfg(target_os = "linux")]
    posix_acl::copy(&from, to)?;
    to.set_permissions(std::fs::Permissions::from_mode(want.mode() & 0o7777))
}

/// The mode alone is not enough: the group bits of a file with an ACL are
/// the mask of the ACL, so copying only the mode can let the group in. And
/// a new file can get entries from the default ACL of its directory, which
/// the mode would then enable.
#[cfg(target_os = "linux")]
mod posix_acl {
    use std::ffi::CStr;
    use std::fs::File;
    use std::io;
    use std::os::fd::AsRawFd;

    const NAME: &CStr = c"system.posix_acl_access";

    pub fn copy(from: &File, to: &File) -> io::Result<()> {
        let rc = match read(from)? {
            // SAFETY: `NAME` is NUL-terminated and the length is that of `acl`.
            Some(acl) => unsafe {
                libc::fsetxattr(
                    to.as_raw_fd(),
                    NAME.as_ptr(),
                    acl.as_ptr().cast(),
                    acl.len(),
                    0,
                )
            },
            // SAFETY: `NAME` is NUL-terminated.
            None => match unsafe { libc::fremovexattr(to.as_raw_fd(), NAME.as_ptr()) } {
                0 => 0,
                _ if no_acl(&io::Error::last_os_error()) => 0,
                rc => rc,
            },
        };
        if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    /// The ACL in the form the kernel stores it, or None without one.
    fn read(file: &File) -> io::Result<Option<Vec<u8>>> {
        // The largest value an extended attribute can have on Linux.
        let mut buf = vec![0u8; 64 * 1024];
        // SAFETY: `NAME` is NUL-terminated and the length is that of `buf`.
        let n = unsafe {
            libc::fgetxattr(
                file.as_raw_fd(),
                NAME.as_ptr(),
                buf.as_mut_ptr().cast(),
                buf.len(),
            )
        };
        if let Ok(n) = usize::try_from(n) {
            buf.truncate(n);
            return Ok(Some(buf));
        }
        let e = io::Error::last_os_error();
        if no_acl(&e) { Ok(None) } else { Err(e) }
    }

    /// The file has no ACL, or its filesystem has none.
    fn no_acl(e: &io::Error) -> bool {
        matches!(e.raw_os_error(), Some(libc::ENODATA | libc::EOPNOTSUPP))
    }
}

/// Give the file at `to_path` the DACL of `from`, inherited entries and
/// protection included. The owner stays the user who runs the command.
#[cfg(windows)]
pub fn copy(from: &Path, _to: &File, to_path: &Path) -> io::Result<()> {
    use windows::Win32::Security::{
        DACL_SECURITY_INFORMATION, GetFileSecurityW, PSECURITY_DESCRIPTOR, SetFileSecurityW,
    };
    use windows::core::HSTRING;

    let from = HSTRING::from(from);
    let to = HSTRING::from(to_path);
    let mut len = 0u32;
    // SAFETY: a sizing call: no buffer with length zero. It fails and sets
    // `len`, which stays zero on any other error.
    let _ = unsafe { GetFileSecurityW(&from, DACL_SECURITY_INFORMATION.0, None, 0, &mut len) };
    if len == 0 {
        return Err(io::Error::last_os_error());
    }
    // u64 units: a descriptor must be aligned.
    let mut buf = vec![0u64; (len as usize).div_ceil(8)];
    let sd = PSECURITY_DESCRIPTOR(buf.as_mut_ptr().cast());
    // SAFETY: `sd` points at `buf`, which holds at least `len` bytes and
    // outlives both calls. The second one reads what the first one wrote.
    unsafe {
        if !GetFileSecurityW(&from, DACL_SECURITY_INFORMATION.0, Some(sd), len, &mut len).as_bool()
            || !SetFileSecurityW(&to, DACL_SECURITY_INFORMATION, sd).as_bool()
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}
