//! Putting a package's files into `pkgs/`. The copy is made in a staging
//! folder and swapped in by rename, so `pkgs/<name>` is always either the
//! whole old package or the whole new one.

use std::path::{Path, PathBuf};

use crate::diag::Diag;

/// Name prefix of the staging folders. They sit in `pkgs/`, beside the
/// package, so a rename never crosses a filesystem. The model loader skips
/// them: a killed `pkg` run can leave one behind.
pub const STAGING_PREFIX: &str = ".weave-pkg-";

/// Directories never copied into an installed package.
const EXCLUDED_DIRS: [&str; 4] = [".git", "node_modules", "target", ".vmlab"];

fn staging_dir(dir: &Path, package: &str) -> PathBuf {
    dir.join("pkgs").join(format!("{STAGING_PREFIX}{package}"))
}

/// Whether anything is at `path`, a dangling symlink included.
pub fn present(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

/// Remove what an interrupted run left in the staging folder.
pub fn clear_staging(dir: &Path, package: &str) -> Result<(), Diag> {
    let staging = staging_dir(dir, package);
    if !present(&staging) {
        return Ok(());
    }
    std::fs::remove_dir_all(&staging)
        .map_err(|e| Diag::bare(format!("cannot clear {}: {e}", staging.display())))
}

fn rename(from: &Path, to: &Path) -> Result<(), Diag> {
    std::fs::rename(from, to).map_err(|e| {
        Diag::bare(format!(
            "cannot move {} to {}: {e}",
            from.display(),
            to.display()
        ))
    })
}

/// Install the package folder `src` of the checkout `checkout` as
/// `pkgs/<package>`, replacing what is there, so files removed upstream
/// vanish too. `record` saves `repo.wcl`; when it or an earlier step
/// fails, `pkgs/<package>` is put back as it was.
pub fn install(
    dir: &Path,
    package: &str,
    src: &Path,
    checkout: &Path,
    record: impl FnOnce() -> Result<(), Diag>,
) -> Result<(), Diag> {
    let dest = dir.join("pkgs").join(package);
    let staging = staging_dir(dir, package);
    let new = staging.join("new");
    let old = staging.join("old");

    // A run killed in the middle of the swap left the only copy here.
    if !present(&dest) && present(&old) {
        rename(&old, &dest)?;
    }
    clear_staging(dir, package)?;

    let replaces = present(&dest);
    let staged = copy_package(src, &new, checkout)
        .map_err(|e| Diag::bare(format!("cannot copy into {}: {e}", dest.display())))
        .and_then(|()| {
            if replaces {
                rename(&dest, &old)
            } else {
                Ok(())
            }
        });
    if let Err(e) = staged {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(e);
    }

    if let Err(e) = rename(&new, &dest).and_then(|()| record()) {
        let restored = if present(&dest) {
            rename(&dest, &new)
        } else {
            Ok(())
        }
        .and_then(|()| {
            if replaces {
                rename(&old, &dest)
            } else {
                Ok(())
            }
        });
        if let Err(r) = restored {
            // Keep the staging folder: it may hold the only good copy.
            return Err(Diag::bare(format!(
                "{} (and {} could not be put back: {}; its files are in {})",
                e.message,
                dest.display(),
                r.message,
                staging.display()
            )));
        }
        let _ = std::fs::remove_dir_all(&staging);
        return Err(e);
    }

    // The package is installed and recorded; leftovers are harmless.
    if let Err(e) = clear_staging(dir, package) {
        eprintln!("warning: {}", e.rendered);
    }
    Ok(())
}

fn copy_package(src: &Path, dest: &Path, checkout: &Path) -> Result<(), String> {
    let root = checkout
        .canonicalize()
        .map_err(|e| format!("cannot resolve {}: {e}", checkout.display()))?;
    // The package folder, or the subdir above it, can be a link itself.
    check_inside(src, checkout, &root)?;
    copy_dir_filtered(src, dest, checkout, &root)
}

/// Refuse `path` when it resolves to a place outside the repository's own
/// files. `.git` counts as outside: its config can hold credentials.
fn check_inside(path: &Path, checkout: &Path, root: &Path) -> Result<(), String> {
    let shown = path.strip_prefix(checkout).unwrap_or(path).display();
    let target = std::fs::read_link(path)
        .map(|t| format!(" -> '{}'", t.display()))
        .unwrap_or_default();
    let real = path
        .canonicalize()
        .map_err(|e| format!("cannot resolve '{shown}'{target} in the repository: {e}"))?;
    let inside = real
        .strip_prefix(root)
        .is_ok_and(|rel| rel.components().all(|c| c.as_os_str() != ".git"));
    if inside {
        Ok(())
    } else {
        Err(format!(
            "'{shown}'{target} links out of the repository; only files of the repository \
             are copied"
        ))
    }
}

/// Recursive copy that skips VCS/build directories and dot-dirs. A link to
/// a place inside the repository is copied as the file or directory it
/// points to; a link out of the repository is an error.
fn copy_dir_filtered(src: &Path, dest: &Path, checkout: &Path, root: &Path) -> Result<(), String> {
    let at = |path: &Path, e: std::io::Error| format!("{}: {e}", path.display());
    std::fs::create_dir_all(dest).map_err(|e| at(dest, e))?;
    for entry in std::fs::read_dir(src).map_err(|e| at(src, e))? {
        let entry = entry.map_err(|e| at(src, e))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        let is_dir = path.is_dir();
        if is_dir && (EXCLUDED_DIRS.contains(&name.as_str()) || name.starts_with('.')) {
            continue;
        }
        // `file_type` describes the link, not its target.
        if entry.file_type().map_err(|e| at(&path, e))?.is_symlink() {
            check_inside(&path, checkout, root)?;
        }
        if is_dir {
            copy_dir_filtered(&path, &dest.join(&name), checkout, root)?;
        } else {
            std::fs::copy(&path, dest.join(&name)).map_err(|e| at(&path, e))?;
        }
    }
    Ok(())
}
