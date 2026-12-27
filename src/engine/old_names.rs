//! Scripts whose file still has a name from when Jarrah was called wscript.
//! They work as before. `validate` names each one, and every other command
//! that compiles the playbook gives one warning for the whole run.
//!
//! The Jarrah compiler has the warning `W0003` for `.wscript`, but it does
//! not know `.ws`, the ending that only config-weave had, and it warns again
//! in each compilation that loads the file. So its warnings stay filtered
//! out, and this module gives them with the same text, one for each file.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use jarrah::core::file_names::{self, OLD_SCRIPT_EXT, SCRIPT_EXT};

/// The old ending that config-weave had of its own.
const OLD_WEAVE_EXT: &str = "ws";

/// The endings of a script, in the order a bare `use name` tries them.
pub const SCRIPT_EXTS: [&str; 3] = [SCRIPT_EXT, OLD_WEAVE_EXT, OLD_SCRIPT_EXT];

/// The end of [`OldNames::summary`], which [`without_summary`] knows it by.
const SUMMARY_END: &str = "`config-weave validate` lists the old names and the new ones";

/// Whether `path` ends like a script.
pub fn is_script(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| SCRIPT_EXTS.iter().any(|e| ext == *e))
}

fn has_old_name(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext == OLD_WEAVE_EXT || ext == OLD_SCRIPT_EXT)
}

/// The files beside `used` that a bare `use` of the same name passes over. A
/// link to `used` is the same file, not another one.
pub fn passed_over(used: &Path) -> Vec<PathBuf> {
    SCRIPT_EXTS
        .iter()
        .skip_while(|ext| used.extension().is_none_or(|e| e != **ext))
        .skip(1)
        .map(|ext| used.with_extension(ext))
        .filter(|old| old.is_file() && !same_file(used, old))
        .collect()
}

fn same_file(a: &Path, b: &Path) -> bool {
    matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

/// The text of the warning for the use of `path`: the one of Jarrah, with the
/// same text for the ending that Jarrah does not know.
fn old_name_warning(path: &Path) -> String {
    let shown = path.to_string_lossy();
    file_names::old_name_warning(&shown).unwrap_or_else(|| {
        let new = path.with_extension(SCRIPT_EXT);
        format!(
            "`{shown}` has a file name of wscript, the old name of jarrah; rename it to `{}`",
            new.display()
        )
    })
}

struct OldName {
    /// The path as the playbook leads to it.
    path: PathBuf,
    /// The file that is taken in its place, when nothing loads this one.
    ignored_for: Option<PathBuf>,
}

/// The scripts with an old name that a compilation of the playbook met.
#[derive(Default)]
pub struct OldNames {
    /// Keyed by the real directory and the name in it, so that a file which
    /// is reached by two paths counts one time.
    files: BTreeMap<PathBuf, OldName>,
}

impl OldNames {
    /// The script at `path` is in use. Nothing happens when its name is new.
    pub fn loaded(&mut self, path: &Path) {
        if has_old_name(path) {
            self.files
                .entry(key(path))
                .and_modify(|old| old.ignored_for = None)
                .or_insert_with(|| OldName {
                    // `use "./x.ws"` leaves a `.` in the middle, which
                    // `components` drops.
                    path: path.components().collect(),
                    ignored_for: None,
                });
        }
    }

    /// A bare `use` passes over `old` for `used`. A path can still load it,
    /// and then it counts as loaded.
    pub fn ignored(&mut self, old: &Path, used: &Path) {
        self.files.entry(key(old)).or_insert_with(|| OldName {
            path: old.to_path_buf(),
            ignored_for: Some(used.to_path_buf()),
        });
    }

    /// The script at `path` lies in a `lib/` directory, and maybe nothing
    /// loads it. A file with an old name that is only a link to the one with
    /// the new name is not worth a warning.
    pub fn in_lib(&mut self, path: &Path) {
        let link = SCRIPT_EXTS
            .iter()
            .map(|ext| path.with_extension(ext))
            .take_while(|other| other != path)
            .any(|other| same_file(&other, path));
        if !link && !self.files.contains_key(&key(path)) {
            self.loaded(path);
        }
    }

    /// One warning for each file.
    pub fn warnings(&self) -> impl Iterator<Item = String> {
        self.files.values().map(|old| {
            let text = match &old.ignored_for {
                Some(used) => file_names::both_names_warning(
                    &used.to_string_lossy(),
                    &old.path.to_string_lossy(),
                ),
                None => old_name_warning(&old.path),
            };
            format!("[W0003] {text}")
        })
    }

    /// One warning for all the files, or `None` when there are none.
    pub fn summary(&self) -> Option<String> {
        let first = self.files.values().next()?.path.display();
        Some(match self.files.len() {
            1 => format!("1 script file has an old name, `{first}`; {SUMMARY_END}"),
            n => format!("{n} script files have an old name, for example `{first}`; {SUMMARY_END}"),
        })
    }
}

fn key(path: &Path) -> PathBuf {
    let dir = path.parent().and_then(|dir| dir.canonicalize().ok());
    match (dir, path.file_name()) {
        (Some(dir), Some(name)) => dir.join(name),
        _ => path.to_path_buf(),
    }
}

/// The stderr of a run inside a test machine, without the line of
/// [`OldNames::summary`]. The run on the host has given that warning, and
/// three runs for each test would repeat it. Filtered here and not switched
/// off by a flag, because the binary in the machine can be an older one.
pub fn without_summary(stderr: &str) -> String {
    stderr
        .split_inclusive('\n')
        .filter(|line| !line.trim_end().ends_with(SUMMARY_END))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_text_for_ws_is_the_one_for_wscript() {
        assert_eq!(
            old_name_warning(Path::new("a/x.ws")),
            old_name_warning(Path::new("a/x.wscript")).replace("x.wscript", "x.ws")
        );
    }

    #[test]
    fn a_file_counts_one_time_and_loaded_wins() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("lib")).unwrap();
        for name in ["x.jrh", "x.ws", "x.wscript"] {
            std::fs::write(root.join("lib").join(name), "").unwrap();
        }
        let (new, ws) = (root.join("lib/x.jrh"), root.join("lib/x.ws"));
        assert_eq!(passed_over(&new), [ws.clone(), root.join("lib/x.wscript")]);
        assert_eq!(passed_over(&ws), [root.join("lib/x.wscript")]);

        let mut names = OldNames::default();
        names.loaded(&new);
        assert_eq!(names.summary(), None);
        names.ignored(&ws, &new);
        assert!(names.warnings().next().unwrap().contains("is ignored"));
        names.loaded(&root.join("lib/../lib/x.ws"));
        names.ignored(&ws, &new);
        let all: Vec<String> = names.warnings().collect();
        assert_eq!(all.len(), 1, "{all:?}");
        assert!(all[0].contains("rename it to"), "{all:?}");
    }

    #[test]
    fn only_the_summary_line_is_removed() {
        let mut names = OldNames::default();
        names.loaded(Path::new("a.ws"));
        let one = names.summary().unwrap();
        names.loaded(Path::new("b.wscript"));
        let two = names.summary().unwrap();
        assert!(two.starts_with("2 "), "{two}");
        let stderr = format!("warning: {one}\r\nwarning: other\nwarning: {two}\nerror: x");
        assert_eq!(without_summary(&stderr), "warning: other\nerror: x");
    }
}
