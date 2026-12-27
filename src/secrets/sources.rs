//! Every file a `secret()` can sit in: `playbook.wcl`, the files it
//! imports, the files those import, and so on.
//!
//! WCL splices an imported file into the document that names it, so a
//! `secret()` in one is evaluated exactly like a `secret()` in
//! `playbook.wcl`. Validation, unlocking and `config-weave secrets` all
//! take their files from here, so none of them can miss one the others see.
//!
//! The walk works on the parsed text and never evaluates, so it needs no
//! password and works on a playbook that does not validate.

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};

use wcl_lang::ast::{ImportDecl, Item};
use wcl_lang::{Document, Environment};

use crate::diag::{Diag, wcl_span};

use super::scan::{self, SecretCall};
use super::{mask, rewrite};

/// One WCL file and the `secret()` calls in it.
pub struct SourceFile {
    pub path: PathBuf,
    pub source: String,
    pub calls: Vec<SecretCall>,
}

/// The root file and everything it imports, each file once, root first.
/// `diags` holds each file that could not be found, read or parsed: a
/// caller that needs *every* secret must stop when it is not empty.
#[derive(Default)]
pub struct Sources {
    pub files: Vec<SourceFile>,
    pub diags: Vec<Diag>,
}

impl Sources {
    /// The files, or the diagnostics when one of them could not be read.
    pub fn complete(self) -> Result<Vec<SourceFile>, Vec<Diag>> {
        if self.diags.is_empty() {
            Ok(self.files)
        } else {
            Err(self.diags)
        }
    }
}

/// Scan `source`, the text of the file at `path`, and every file it
/// imports from disk. System imports (`import <…>`) are the vocabulary
/// built into the binary, and hold no secrets.
///
/// From here on no diagnostic quotes what a wrongly written `secret()` in
/// one of the files holds.
pub fn collect(path: &Path, source: &str) -> Sources {
    let mut out = Sources::default();
    // Canonical paths, so a file reached twice is scanned (and rewritten)
    // once, and a cycle ends.
    let mut seen: HashSet<PathBuf> = wcl_lang::canonical_path(path).into_iter().collect();
    let mut queue = VecDeque::from([(path.to_path_buf(), source.to_string())]);
    while let Some((path, source)) = queue.pop_front() {
        mask::withhold(&source);
        let ast = match wcl_lang::parse_for_edit(&source, path.display().to_string()) {
            Ok(ast) => ast,
            Err(e) => {
                out.diags.push(Diag::from_parse(e));
                continue;
            }
        };
        let mut imports = Vec::new();
        find_imports(&ast.items, &mut imports);
        for import in imports {
            let mut fail = |message: String| {
                out.diags.push(Diag::spanned(
                    message,
                    "cannot read this import",
                    &path,
                    &source,
                    wcl_span(import.path_span),
                ));
            };
            let targets = match resolve(&path, import) {
                Ok(targets) => targets,
                Err(e) => {
                    fail(e);
                    continue;
                }
            };
            for target in targets {
                if !seen.insert(target.clone()) {
                    continue;
                }
                match std::fs::read_to_string(&target) {
                    Ok(text) => queue.push_back((target, text)),
                    Err(e) => fail(format!("cannot read {}: {e}", target.display())),
                }
            }
        }
        out.files.push(SourceFile {
            calls: scan::scan(&ast),
            path,
            source,
        });
    }
    out
}

/// Every disk import in `items`, at the top level or inside a block.
fn find_imports<'a>(items: &'a [Item], out: &mut Vec<&'a ImportDecl>) {
    for item in items {
        match item {
            Item::Import(import) if !import.system => out.push(import),
            Item::Block(block) => find_imports(&block.items, out),
            // Only a file and a block hold items of their own.
            _ => {}
        }
    }
}

/// The files that `import`, written in the file `importer`, names.
///
/// One import can name several files (`import "./conf/*.wcl"`). WCL does
/// not export its rules for that, so this opens a document that holds only
/// this import and asks which files it loaded. Each one loads as empty
/// text, so nothing in them is parsed or followed here.
fn resolve(importer: &Path, import: &ImportDecl) -> Result<Vec<PathBuf>, String> {
    let doc = Document::open_at_with_loader(
        &format!("import {}\n", rewrite::quote(&import.path)),
        &importer.display().to_string(),
        importer.parent().map(Path::to_path_buf),
        &Environment::new(),
        std::sync::Arc::new(|_| Ok(String::new())),
    )
    .map_err(|e| e.to_string())?;
    Ok(doc
        .imported_paths()
        .into_iter()
        .map(Path::to_path_buf)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(sources: &Sources) -> Vec<String> {
        sources
            .files
            .iter()
            .map(|f| f.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect()
    }

    fn write(dir: &Path, name: &str, text: &str) {
        let path = dir.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn follows_imports_from_the_directory_of_each_file() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "a/one.wcl", "import \"b/two.wcl\"\n");
        write(dir.path(), "a/b/two.wcl", "let x = secret(\"deep\")\n");
        let got = collect(
            &dir.path().join("playbook.wcl"),
            "import <weave/playbook.wcl>\nimport \"a/one.wcl\"\n",
        );
        assert!(got.diags.is_empty());
        assert_eq!(names(&got), ["playbook.wcl", "one.wcl", "two.wcl"]);
        assert_eq!(got.files[2].calls.len(), 1);
    }

    #[test]
    fn a_cycle_ends_and_scans_each_file_once() {
        let dir = tempfile::tempdir().unwrap();
        let root = "import \"one.wcl\"\n";
        write(dir.path(), "playbook.wcl", root);
        write(
            dir.path(),
            "one.wcl",
            "import \"playbook.wcl\"\nimport \"./one.wcl\"\n",
        );
        let got = collect(&dir.path().join("playbook.wcl"), root);
        assert!(got.diags.is_empty());
        assert_eq!(names(&got), ["playbook.wcl", "one.wcl"]);
    }

    #[test]
    fn a_file_that_cannot_be_read_or_parsed_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "broken.wcl", "let = = {\n");
        write(dir.path(), "good.wcl", "let x = secret(\"pw\")\n");
        let got = collect(
            &dir.path().join("playbook.wcl"),
            "import \"missing.wcl\"\nimport \"broken.wcl\"\nimport \"good.wcl\"\n",
        );
        assert_eq!(got.diags.len(), 2);
        assert!(got.diags[0].message.contains("missing.wcl"));
        // The rest is still scanned, for a caller that reports.
        assert_eq!(names(&got), ["playbook.wcl", "good.wcl"]);
        assert!(got.complete().is_err());
    }
}
