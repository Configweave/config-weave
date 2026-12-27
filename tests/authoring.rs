//! M7 gate: init → validate → docs produces a browsable site; jrhi emits
//! the full host API for the LSP/jarrah-check authoring loop.

use std::path::{Path, PathBuf};
use std::process::Command;

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_config-weave"))
}

/// Resolve a runnable `wcl` binary (for the docs render step): `CONFIG_WEAVE_WCL`
/// if set, otherwise `wcl` from PATH. Returns `None` when neither can be spawned.
fn wcl_bin() -> Option<String> {
    let candidate = std::env::var("CONFIG_WEAVE_WCL").unwrap_or_else(|_| "wcl".into());
    Command::new(&candidate)
        .arg("--version")
        .output()
        .ok()
        .map(|_| candidate)
}

#[test]
fn jrhi_emits_full_host_api() {
    let dir = tempfile::tempdir().unwrap();
    let out = Command::new(bin())
        .args(["jrhi", dir.path().to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));

    let interface = std::fs::read_to_string(dir.path().join("weave.jrhi")).unwrap();
    // Every module is present on every platform (PRD §7), including the
    // Windows-only ones, plus the contract types.
    for module in [
        "mod log",
        "mod fs",
        "mod path",
        "mod shell",
        "mod http",
        "mod hash",
        "mod archive",
        "mod env",
        "mod sys",
        "mod data",
        "mod json",
        "mod toml",
        "mod xml",
        "mod regex",
        "mod time",
        "mod value",
        "mod registry",
        "mod service",
        "mod com",
    ] {
        assert!(
            interface.contains(module),
            "missing `{module}` in weave.jrhi"
        );
    }
    for ty in [
        "enum CheckResult",
        "enum ApplyResult",
        "struct CmdOutput",
        "ComObject",
    ] {
        assert!(interface.contains(ty), "missing `{ty}` in weave.jrhi");
    }

    let manifest = std::fs::read_to_string(dir.path().join("jarrah.toml")).unwrap();
    assert!(manifest.contains("weave.jrhi"));
    assert_eq!(names_in(dir.path()), ["jarrah.toml", "weave.jrhi"]);
    assert_eq!(String::from_utf8_lossy(&out.stderr), "");
}

fn names_in(dir: &Path) -> Vec<String> {
    let entries = std::fs::read_dir(dir).unwrap();
    let mut names: Vec<String> = entries
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn emit(command: &str, dir: &Path) -> (String, String) {
    let out = Command::new(bin())
        .args([command, dir.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn the_old_command_wscripti_does_the_same_with_a_warning() {
    let dir = tempfile::tempdir().unwrap();
    let (_, stderr) = emit("wscripti", dir.path());
    assert_eq!(names_in(dir.path()), ["jarrah.toml", "weave.jrhi"]);
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    assert!(stderr.contains("`config-weave jrhi`"), "{stderr}");

    let help = Command::new(bin()).arg("--help").output().unwrap();
    let help = String::from_utf8_lossy(&help.stdout).into_owned();
    assert!(help.contains("  jrhi "), "{help}");
    assert!(!help.contains("wscript"), "{help}");
}

#[test]
fn an_old_manifest_is_kept_and_gets_no_second_one() {
    let old = "interfaces = [\"weave.wscripti\"]\n# mine\n";
    for command in ["jrhi", "wscripti"] {
        let dir = tempfile::tempdir().unwrap();
        let manifest = dir.path().join("wscript.toml");
        std::fs::write(&manifest, old).unwrap();
        let (stdout, stderr) = emit(command, dir.path());
        assert_eq!(names_in(dir.path()), ["weave.jrhi", "wscript.toml"]);
        assert_eq!(std::fs::read_to_string(&manifest).unwrap(), old);
        assert!(!stdout.contains("jarrah.toml"), "{stdout}");
        assert!(stderr.contains("rename it to `jarrah.toml`"), "{stderr}");
        assert!(stderr.contains("write `weave.jrhi`"), "{stderr}");

        // With the new manifest there is nothing to say, and it is kept too.
        std::fs::rename(&manifest, dir.path().join("jarrah.toml")).unwrap();
        let (_, stderr) = emit("jrhi", dir.path());
        assert_eq!(stderr, "");
        let kept = std::fs::read_to_string(dir.path().join("jarrah.toml")).unwrap();
        assert_eq!(kept, old);
    }
}

#[test]
fn init_validate_apply_docs() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("pb");

    // init
    let out = Command::new(bin())
        .args(["init", root.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(root.join("playbook.wcl").exists());
    assert!(root.join("weave.jrhi").exists());
    assert!(root.join("jarrah.toml").exists());
    assert!(root.join("pkgs/example/package.wcl").exists());
    assert!(root.join("lib").is_dir());
    assert_eq!(
        names_in(&root),
        [
            ".gitignore",
            "jarrah.toml",
            "lib",
            "pkgs",
            "playbook.wcl",
            "weave.jrhi"
        ]
    );

    // init refuses to clobber
    let out = Command::new(bin())
        .args(["init", root.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));

    // validate
    let out = Command::new(bin())
        .args(["validate", root.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "",
        "a fresh playbook gives no warning"
    );

    // the scaffold actually converges (write into the temp dir)
    let target = dir.path().join("work");
    let out = Command::new(bin())
        .args([
            "apply",
            root.to_str().unwrap(),
            "baseline",
            "--var",
            &format!("work_root={}", target.display()),
        ])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{stdout}");
    assert!(target.join("hello.txt").exists());
    // The scaffolded composite expands into two steps, reported under the
    // invoking step's name.
    assert!(target.join("pair-goodbye.txt").exists());
    assert!(stdout.contains("pair/hello"), "{stdout}");
    assert!(stdout.contains("pair/goodbye"), "{stdout}");

    // …and converges: a second apply must find every step already
    // configured. This is what catches two scaffolded steps writing
    // different content to the same path, which would leave the starter
    // playbook flapping forever.
    let out = Command::new(bin())
        .args([
            "apply",
            root.to_str().unwrap(),
            "baseline",
            "--var",
            &format!("work_root={}", target.display()),
        ])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{stdout}");
    assert!(
        !stdout.contains("[         configured]"),
        "the scaffolded playbook is not idempotent:\n{stdout}"
    );

    // docs — `config-weave docs` shells out to the `wcl` CLI to render the
    // emitted wdoc source. Skip the rendered-HTML assertions when no `wcl`
    // binary is available, so `cargo test` does not hard-fail on machines
    // without it installed.
    let Some(wcl) = wcl_bin() else {
        eprintln!("skipping docs assertions: no `wcl` on PATH or CONFIG_WEAVE_WCL");
        return;
    };
    let docs = dir.path().join("site");
    let out = Command::new(bin())
        .args(["docs", root.to_str().unwrap(), docs.to_str().unwrap()])
        .env("CONFIG_WEAVE_WCL", &wcl)
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let index = std::fs::read_to_string(docs.join("index.html")).unwrap();
    assert!(index.contains("My Playbook"), "index missing title");
    assert!(
        index.contains("href=\"play_baseline.html\""),
        "index missing play link"
    );
    assert!(
        index.contains("href=\"pkg_example.html\""),
        "index missing package link"
    );

    // The playbook's own composite gets a page, with its arguments and the
    // steps it expands into.
    let comp = std::fs::read_to_string(docs.join("comp__greeting_pair.html")).unwrap();
    assert!(
        comp.contains("Arguments"),
        "composite page missing arg table"
    );
    assert!(comp.contains("Steps"), "composite page missing step table");
    assert!(
        comp.contains("goodbye"),
        "composite page missing inner step"
    );

    // The built-in package is documented like any other.
    let builtin = std::fs::read_to_string(docs.join("pkg_weave.html")).unwrap();
    assert!(
        builtin.contains("href=\"res_weave_execute.html\""),
        "built-in package page missing execute link"
    );

    // Per-play page carries the step table and the DAG diagram (SVG).
    let play = std::fs::read_to_string(docs.join("play_baseline.html")).unwrap();
    assert!(play.contains("greeting"), "play page missing step");
    assert!(
        play.contains("href=\"res_example_file_present.html\""),
        "play page missing resource link"
    );
    assert!(play.contains("svg"), "play page missing DAG diagram");

    let pkg = std::fs::read_to_string(docs.join("pkg_example.html")).unwrap();
    assert!(
        pkg.contains("href=\"res_example_file_present.html\""),
        "package page missing resource link"
    );
    assert!(
        pkg.contains("href=\"gath_example_os_info.html\""),
        "package page missing gatherer link"
    );
    // Tests are deliberately not documented.
    assert!(
        !pkg.contains("test_example_greeting_converges.html"),
        "package page should not link test pages"
    );
    assert!(
        !docs.join("test_example_greeting_converges.html").exists(),
        "test pages should not be rendered"
    );

    // Per-resource page carries the parameter table from the schema; the
    // heading is unqualified — the package is evident from the sidebar.
    let res = std::fs::read_to_string(docs.join("res_example_file_present.html")).unwrap();
    assert!(
        !res.contains("Resource: example.file_present"),
        "resource heading should not repeat the package name"
    );
    assert!(
        res.contains("Parameters"),
        "resource page missing param table"
    );
    assert!(
        res.contains("Absolute path of the file"),
        "param description missing"
    );
    assert!(
        res.contains("required") || res.contains("yes"),
        "requiredness missing"
    );
    // A symbol param that enumerates its legal values lists them, with
    // their descriptions, under "Symbol values".
    assert!(
        res.contains("Symbol values"),
        "resource page missing the symbol values section"
    );
    assert!(
        res.contains(":present") && res.contains(":absent"),
        "declared symbols missing from the resource page"
    );
    assert!(
        res.contains("Remove the file if it exists"),
        "symbol description missing from the resource page"
    );

    // Generated usage examples — asserted on the emitted wdoc source
    // (the rendered HTML is syntax-highlighted, so raw substrings of the
    // code block are unstable there).
    assert!(res.contains("Example"), "resource page missing example");
    let src = std::fs::read_to_string(docs.join("_weave_docs.wcl")).unwrap();
    assert!(
        src.contains("step \"file_present\"")
            && src.contains("resource = \"example.file_present\""),
        "resource example step missing from emitted source"
    );
    assert!(
        src.contains("path = \"...\""),
        "required param placeholder missing"
    );
    assert!(
        src.contains("// content = \"\""),
        "optional param should be commented out with its default"
    );
    assert!(
        src.contains("// ensure = :present"),
        "symbol param should render its default as a `:symbol` literal"
    );
    // The gatherer page has no enumerated params, so it gets no section.
    assert!(
        !std::fs::read_to_string(docs.join("gath_example_os_info.html"))
            .unwrap()
            .contains("Symbol values"),
        "symbol values section should be omitted when nothing enumerates"
    );
    assert!(
        src.contains("gather \"os_info\"") && src.contains("from = \"example.os_info\""),
        "gatherer example missing from emitted source"
    );
    // The gatherer's declared return keys render as a Returns table.
    let gath = std::fs::read_to_string(docs.join("gath_example_os_info.html")).unwrap();
    assert!(gath.contains("Returns"), "gatherer page missing Returns");
    assert!(
        gath.contains("Logical CPU count"),
        "returns row missing from gatherer page"
    );

    // --pkg-only: only the packages are documented — the playbook's
    // plays, variables and gathered facts are skipped.
    let docs2 = dir.path().join("site-pkg-only");
    let out = Command::new(bin())
        .args([
            "docs",
            root.to_str().unwrap(),
            docs2.to_str().unwrap(),
            "--pkg-only",
        ])
        .env("CONFIG_WEAVE_WCL", &wcl)
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !docs2.join("play_baseline.html").exists(),
        "--pkg-only should not render play pages"
    );
    let index = std::fs::read_to_string(docs2.join("index.html")).unwrap();
    assert!(
        !index.contains("play_baseline"),
        "--pkg-only index should not link plays"
    );
    assert!(
        index.contains("href=\"pkg_example.html\""),
        "--pkg-only index missing package link"
    );
    assert!(
        docs2.join("res_example_file_present.html").exists(),
        "--pkg-only should still render resource pages"
    );
}
