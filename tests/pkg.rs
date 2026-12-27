//! `config-weave pkg` end-to-end against a local file:// fixture repo —
//! no network. The fixture repo is registered FIRST, so the stdlib
//! seeding path (which would clone GitHub) never triggers.

use std::path::{Path, PathBuf};
use std::process::Command;

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_config-weave"))
}

fn git(args: &[&str], cwd: &Path) {
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A bare "remote" with pkgs/demo seeded through a work clone.
/// Returns (bare url, seed clone path).
fn fixture_remote(root: &Path) -> (String, PathBuf) {
    let bare = root.join("remote.git");
    let seed = root.join("seed");
    git(
        &["init", "--bare", "-b", "main", bare.to_str().unwrap()],
        root,
    );
    git(
        &["clone", bare.to_str().unwrap(), seed.to_str().unwrap()],
        root,
    );
    std::fs::create_dir_all(seed.join("pkgs/demo/resources")).unwrap();
    std::fs::write(
        seed.join("pkgs/demo/package.wcl"),
        r#"package "demo" {
  description = "Manages demonstration widgets"

  resource "widget" {
    description = "Ensure a widget exists"
    script = "resources/widget.jrh"
    concurrency = "parallel"
    param "name" { description = "Widget name" type = "string" required = true }
  }
}
"#,
    )
    .unwrap();
    std::fs::write(seed.join("pkgs/demo/resources/widget.jrh"), "// stub\n").unwrap();
    push(&seed, "seed");
    (format!("file://{}", bare.display()), seed)
}

fn push(seed: &Path, msg: &str) {
    git(&["add", "-A"], seed);
    git(
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@test",
            "commit",
            "-m",
            msg,
        ],
        seed,
    );
    git(&["push", "origin", "main"], seed);
}

/// Run `config-weave pkg …` in `dir`; returns (exit code, stdout, stderr).
fn pkg(dir: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(bin())
        .arg("pkg")
        .args(args)
        .args(["--dir", dir.to_str().unwrap()])
        .output()
        .unwrap();
    (
        out.status.code().unwrap(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn repo_wcl(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("pkgs/repo.wcl")).unwrap()
}

#[test]
fn pkg_lifecycle_against_a_local_fixture_repo() {
    let tmp = tempfile::tempdir().unwrap();
    let (url, seed) = fixture_remote(tmp.path());
    let pb = tmp.path().join("pb");
    std::fs::create_dir_all(&pb).unwrap();

    // Register the fixture repo — this also syncs it immediately.
    let (code, stdout, stderr) = pkg(&pb, &["repo", "add", "fixture", &url, "--subdir", "pkgs"]);
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.contains("registered repo 'fixture'"), "{stdout}");
    assert!(stdout.contains("synced ("), "{stdout}");
    assert!(pb.join(".repo-cache/fixture/.git").exists());

    // list shows the cache state.
    let (code, stdout, _) = pkg(&pb, &["repo", "list"]);
    assert_eq!(code, 0);
    assert!(
        stdout.contains("fixture") && stdout.contains("pkgs"),
        "{stdout}"
    );

    // add installs, records provenance, and never seeds the stdlib
    // (the fixture repo already exists).
    let (code, stdout, stderr) = pkg(&pb, &["add", "demo"]);
    assert_eq!(code, 0, "{stderr}");
    assert!(
        stdout.contains("installed 'demo' from 'fixture'"),
        "{stdout}"
    );
    assert!(!stdout.contains("seeded"), "{stdout}");
    assert!(pb.join("pkgs/demo/package.wcl").exists());
    assert!(pb.join("pkgs/demo/resources/widget.jrh").exists());
    let recorded = repo_wcl(&pb);
    assert!(recorded.contains("package \"demo\""), "{recorded}");
    assert!(recorded.contains("repo = \"fixture\""), "{recorded}");
    let commit_line = recorded
        .lines()
        .find(|l| l.trim_start().starts_with("commit ="))
        .expect("commit recorded");
    let commit = commit_line.split('"').nth(1).unwrap();
    assert_eq!(commit.len(), 40, "full sha recorded: {commit_line}");

    // Second add errors.
    let (code, _, stderr) = pkg(&pb, &["add", "demo"]);
    assert_eq!(code, 2);
    assert!(stderr.contains("already installed"), "{stderr}");

    // Update with nothing new.
    let (code, stdout, _) = pkg(&pb, &["update"]);
    assert_eq!(code, 0);
    assert!(stdout.contains("demo: up to date"), "{stdout}");

    // Remote moves; update re-copies and re-records.
    std::fs::write(seed.join("pkgs/demo/resources/widget.jrh"), "// improved\n").unwrap();
    push(&seed, "improve widget");
    let (code, stdout, stderr) = pkg(&pb, &["update", "demo"]);
    assert_eq!(code, 0, "{stderr}");
    assert!(
        stdout.contains("demo: ") && stdout.contains(" -> "),
        "{stdout}"
    );
    let script = std::fs::read_to_string(pb.join("pkgs/demo/resources/widget.jrh")).unwrap();
    assert_eq!(script, "// improved\n");
    assert!(!repo_wcl(&pb).contains(commit), "commit was re-recorded");

    // Search matches names and descriptions, marks installed.
    let (code, stdout, _) = pkg(&pb, &["search", "widget"]);
    assert_eq!(code, 0);
    assert!(
        stdout.contains("demo") && stdout.contains("[installed]"),
        "{stdout}"
    );
    let (code, stdout, _) = pkg(&pb, &["search", "zzz-nomatch"]);
    assert_eq!(code, 0);
    assert!(stdout.contains("no packages matching"), "{stdout}");

    // Remove deletes the dir and the entry; a second remove errors.
    let (code, _, stderr) = pkg(&pb, &["remove", "demo"]);
    assert_eq!(code, 0, "{stderr}");
    assert!(!pb.join("pkgs/demo").exists());
    assert!(!repo_wcl(&pb).contains("package \"demo\""));
    let (code, _, stderr) = pkg(&pb, &["remove", "demo"]);
    assert_eq!(code, 2);
    assert!(stderr.contains("not installed"), "{stderr}");

    // Unknown package lists the searched repos.
    let (code, _, stderr) = pkg(&pb, &["add", "nosuch"]);
    assert_eq!(code, 2);
    assert!(
        stderr.contains("not found") && stderr.contains("fixture"),
        "{stderr}"
    );
}

#[test]
fn untracked_dirs_are_never_touched() {
    let tmp = tempfile::tempdir().unwrap();
    let (url, _seed) = fixture_remote(tmp.path());
    let pb = tmp.path().join("pb");
    std::fs::create_dir_all(pb.join("pkgs/demo")).unwrap();
    std::fs::write(pb.join("pkgs/demo/handmade.txt"), "mine\n").unwrap();

    let (code, _, stderr) = pkg(&pb, &["repo", "add", "fixture", &url, "--subdir", "pkgs"]);
    assert_eq!(code, 0, "{stderr}");

    // add refuses to overwrite an untracked pkgs/demo.
    let (code, _, stderr) = pkg(&pb, &["add", "demo"]);
    assert_eq!(code, 2);
    assert!(stderr.contains("already exists"), "{stderr}");
    assert!(pb.join("pkgs/demo/handmade.txt").exists());

    // remove refuses to delete a dir it does not track.
    let (code, _, stderr) = pkg(&pb, &["remove", "demo"]);
    assert_eq!(code, 2);
    assert!(stderr.contains("delete it manually"), "{stderr}");
    assert!(pb.join("pkgs/demo/handmade.txt").exists());
}

// ------------------------------------------------ failed updates, links

/// A playbook whose only package, `example`, comes from the fixture repo
/// and is installed. Beside it the repo holds the packages `demo` and
/// `other`. Returns (playbook dir, seed clone path).
#[cfg(unix)]
fn playbook_with_installed_example(root: &Path) -> (PathBuf, PathBuf) {
    let (url, seed) = fixture_remote(root);
    let pb = root.join("pb");
    let out = Command::new(bin()).arg("init").arg(&pb).output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::rename(pb.join("pkgs/example"), seed.join("pkgs/example")).unwrap();
    std::fs::create_dir_all(seed.join("pkgs/other")).unwrap();
    std::fs::write(
        seed.join("pkgs/other/package.wcl"),
        "package \"other\" {\n  description = \"Another package\"\n}\n",
    )
    .unwrap();
    push(&seed, "more packages");
    pkg_ok(&pb, &["repo", "add", "fixture", &url, "--subdir", "pkgs"]);
    pkg_ok(&pb, &["add", "example"]);
    (pb, seed)
}

#[cfg(unix)]
fn pkg_ok(dir: &Path, args: &[&str]) {
    let (code, stdout, stderr) = pkg(dir, args);
    assert_eq!(code, 0, "pkg {args:?}: {stdout}{stderr}");
}

#[cfg(unix)]
fn assert_validates(dir: &Path) {
    let out = Command::new(bin())
        .arg("validate")
        .arg(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The commit `repo.wcl` records for a package.
#[cfg(unix)]
fn recorded_commit(dir: &Path, package: &str) -> String {
    let text = repo_wcl(dir);
    let block = text
        .split(&format!("package \"{package}\""))
        .nth(1)
        .unwrap_or_else(|| panic!("{package} is not recorded: {text}"));
    let line = block.lines().find(|l| l.contains("commit =")).unwrap();
    line.split('"').nth(1).unwrap().to_string()
}

/// No staging folder is left in `pkgs/`.
#[cfg(unix)]
fn assert_no_leftovers(dir: &Path) {
    for entry in std::fs::read_dir(dir.join("pkgs")).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        assert!(!name.starts_with('.'), "left behind: pkgs/{name}");
    }
}

#[cfg(unix)]
fn link(target: impl AsRef<Path>, at: impl AsRef<Path>) {
    std::os::unix::fs::symlink(target, at).unwrap();
}

#[cfg(unix)]
#[test]
fn a_failed_update_keeps_the_old_package_and_the_other_updates() {
    let tmp = tempfile::tempdir().unwrap();
    let (pb, seed) = playbook_with_installed_example(tmp.path());
    // `demo` is updated before `example`, `other` after it.
    pkg_ok(&pb, &["remove", "example"]);
    for name in ["demo", "example", "other"] {
        pkg_ok(&pb, &["add", name]);
    }
    let before = recorded_commit(&pb, "example");
    let old_wcl = std::fs::read_to_string(pb.join("pkgs/example/package.wcl")).unwrap();

    for name in ["demo", "example", "other"] {
        std::fs::write(seed.join(format!("pkgs/{name}/new.txt")), "new\n").unwrap();
    }
    std::fs::write(
        seed.join("pkgs/example/package.wcl"),
        format!("{old_wcl}// next version\n"),
    )
    .unwrap();
    link("missing", seed.join("pkgs/example/dangling"));
    push(&seed, "one broken package");

    let (code, stdout, stderr) = pkg(&pb, &["update"]);
    assert_eq!(code, 2, "{stdout}{stderr}");
    assert!(
        stderr.contains("example: error:") && stderr.contains("pkgs/example/dangling"),
        "{stderr}"
    );

    // The broken package is untouched, on disk and in repo.wcl.
    let now = std::fs::read_to_string(pb.join("pkgs/example/package.wcl")).unwrap();
    assert_eq!(now, old_wcl);
    assert!(pb.join("pkgs/example/resources/file_present.jrh").is_file());
    assert!(!pb.join("pkgs/example/new.txt").exists());
    assert_eq!(recorded_commit(&pb, "example"), before);

    // The others are updated, on disk and in repo.wcl.
    for name in ["demo", "other"] {
        assert!(pb.join(format!("pkgs/{name}/new.txt")).is_file(), "{name}");
        assert_ne!(recorded_commit(&pb, name), before, "{name}");
    }
    assert_no_leftovers(&pb);

    // `demo` has only a stub script; without it the playbook validates.
    pkg_ok(&pb, &["remove", "demo"]);
    assert_validates(&pb);

    // Once the source is repaired the same command finishes the job.
    std::fs::remove_file(seed.join("pkgs/example/dangling")).unwrap();
    push(&seed, "repaired");
    pkg_ok(&pb, &["update"]);
    assert!(pb.join("pkgs/example/new.txt").is_file());
    assert_ne!(recorded_commit(&pb, "example"), before);
    assert_validates(&pb);
}

#[cfg(unix)]
#[test]
fn a_repo_wcl_that_cannot_be_saved_puts_the_old_files_back() {
    let tmp = tempfile::tempdir().unwrap();
    let (pb, seed) = playbook_with_installed_example(tmp.path());
    let before = repo_wcl(&pb);
    std::fs::write(seed.join("pkgs/example/new.txt"), "new\n").unwrap();
    push(&seed, "next");

    // A folder where the save writes its temporary file: it fails, also
    // for root.
    let blocker = pb.join("pkgs/repo.wcl.weave-tmp");
    std::fs::create_dir(&blocker).unwrap();
    let (code, _, stderr) = pkg(&pb, &["update"]);
    assert_eq!(code, 2, "{stderr}");
    assert!(stderr.contains("cannot write"), "{stderr}");
    assert!(!pb.join("pkgs/example/new.txt").exists());

    let (code, _, stderr) = pkg(&pb, &["add", "demo"]);
    assert_eq!(code, 2, "{stderr}");
    assert!(!pb.join("pkgs/demo").exists());

    assert_eq!(repo_wcl(&pb), before);
    assert_no_leftovers(&pb);
    std::fs::remove_dir(&blocker).unwrap();
    assert_validates(&pb);
}

#[cfg(unix)]
#[test]
fn a_run_killed_in_the_swap_is_repaired_by_the_next_update() {
    let tmp = tempfile::tempdir().unwrap();
    let (pb, seed) = playbook_with_installed_example(tmp.path());

    // A staging folder is not a package.
    let staging = pb.join("pkgs/.weave-pkg-example");
    std::fs::create_dir_all(staging.join("new")).unwrap();
    assert_validates(&pb);

    // Killed between the two renames: the old copy is only in staging. The
    // next update fails too, and still brings it back.
    std::fs::rename(pb.join("pkgs/example"), staging.join("old")).unwrap();
    link("missing", seed.join("pkgs/example/dangling"));
    push(&seed, "broken");
    let (code, _, stderr) = pkg(&pb, &["update"]);
    assert_eq!(code, 2, "{stderr}");
    assert!(pb.join("pkgs/example/package.wcl").is_file());
    assert_no_leftovers(&pb);
    assert_validates(&pb);
}

#[cfg(unix)]
#[test]
fn links_out_of_the_repo_are_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let (pb, seed) = playbook_with_installed_example(tmp.path());
    let host = tmp.path().join("host");
    std::fs::create_dir_all(&host).unwrap();
    std::fs::write(host.join("private.txt"), "host file\n").unwrap();
    std::fs::write(
        host.join("package.wcl"),
        "package \"demo\" {\n  description = \"Host package\"\n}\n",
    )
    .unwrap();
    let recorded = repo_wcl(&pb);

    // To a file, to a folder, relative, and into the clone's own `.git`.
    let targets = [
        host.join("private.txt"),
        host.clone(),
        PathBuf::from("../../../../../host/private.txt"),
        PathBuf::from("../../.git/config"),
    ];
    for target in &targets {
        for name in ["demo", "example"] {
            let at = seed.join(format!("pkgs/{name}/leak"));
            let _ = std::fs::remove_file(&at);
            link(target, &at);
        }
        push(&seed, "a link out");

        for args in [["add", "demo"], ["update", "example"]] {
            let (code, stdout, stderr) = pkg(&pb, &args);
            assert_eq!(code, 2, "{args:?} {target:?}: {stdout}{stderr}");
            assert!(
                stderr.contains(&format!("pkgs/{}/leak' -> ", args[1]))
                    && stderr.contains(target.to_str().unwrap())
                    && stderr.contains("links out of the repository"),
                "{args:?} {target:?}: {stderr}"
            );
        }
        assert!(!pb.join("pkgs/demo").exists());
        assert!(!pb.join("pkgs/example/leak").exists());
        assert_eq!(repo_wcl(&pb), recorded);
        assert_no_leftovers(&pb);
    }

    // The package folder itself is a link out.
    std::fs::remove_dir_all(seed.join("pkgs/demo")).unwrap();
    link(&host, seed.join("pkgs/demo"));
    push(&seed, "the package is a link out");
    let (code, _, stderr) = pkg(&pb, &["add", "demo"]);
    assert_eq!(code, 2, "{stderr}");
    assert!(stderr.contains("links out of the repository"), "{stderr}");
    assert!(!pb.join("pkgs/demo").exists());
}

#[cfg(unix)]
#[test]
fn links_inside_the_repo_are_copied_as_what_they_point_to() {
    let tmp = tempfile::tempdir().unwrap();
    let (pb, seed) = playbook_with_installed_example(tmp.path());
    std::fs::create_dir_all(seed.join("shared/deep")).unwrap();
    std::fs::write(seed.join("shared/deep/lib.txt"), "shared\n").unwrap();
    link("../../shared", seed.join("pkgs/demo/shared"));
    link(
        "../../shared/deep/lib.txt",
        seed.join("pkgs/demo/lib_link.txt"),
    );
    link(
        "resources/widget.jrh",
        seed.join("pkgs/demo/widget_link.jrh"),
    );
    // A link with a skipped name is skipped, wherever it points.
    link(tmp.path(), seed.join("pkgs/demo/target"));
    push(&seed, "links inside");

    pkg_ok(&pb, &["add", "demo"]);
    let demo = pb.join("pkgs/demo");
    for (file, content) in [
        ("shared/deep/lib.txt", "shared\n"),
        ("lib_link.txt", "shared\n"),
        ("widget_link.jrh", "// stub\n"),
    ] {
        assert_eq!(std::fs::read_to_string(demo.join(file)).unwrap(), content);
    }
    for name in ["shared", "lib_link.txt", "widget_link.jrh"] {
        assert!(!demo.join(name).is_symlink(), "{name} was copied flat");
    }
    assert!(!demo.join("target").exists());
}
