//! The endings of a script: `.jrh`, and the old ones `.ws` and `.wscript`.
//! An old name works as before and gives a warning: `validate` names each
//! file, every other command that compiles the playbook gives one line.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value as Json;

const ENDINGS: [&str; 3] = ["jrh", "ws", "wscript"];
/// Scripts in [`fixture`].
const SCRIPTS: usize = 9;

fn run_in(dir: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_config-weave"))
        .args(args)
        .current_dir(dir)
        .env("CONFIG_WEAVE_VMLAB_CMD", "/nonexistent/vmlab")
        .env("CONFIG_WEAVE_WCL", "/nonexistent/wcl")
        .output()
        .unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn write(root: &Path, rel: &str, body: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
}

/// The lines of `stderr` about old names. The one of `validate` for a file
/// has the code, the one for a whole run has not.
fn warnings(stderr: &str) -> Vec<&str> {
    stderr
        .lines()
        .filter(|l| l.contains("[W0003]") || l.contains("an old name"))
        .collect()
}

/// A playbook with each kind of script, all of them with the ending `ext`.
/// Each one imports a helper from both `lib/` directories, and all but the
/// playbook's own probe import one by its path.
fn fixture(ext: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let put = |rel: &str, body: &str| {
        let body = body.replace("EXT", ext);
        write(root, &rel.replace("EXT", ext), &body);
    };
    put(
        "playbook.wcl",
        r#"playbook "Endings" {
  description = "Each kind of script"
  gather "facts" {
    description = "Facts"
    from = "all.facts"
  }
  vars { out = "out.txt" }
  probe "up" {
    description = "A probe of the playbook"
    script = "probes/up.EXT"
  }
  play "p" {
    description = "Each kind of script"
    step "local" {
      description = "Wait for the probe of the playbook"
      wait_for = "up"
      timeout = 5s
    }
    step "package" {
      description = "Wait for the probe of the package"
      wait_for = "all.ready"
      timeout = 5s
    }
    step "marker" {
      description = "Write the marker"
      resource = "all.marker"
      condition = facts.text == "lib shared near"
      properties { path = out }
    }
  }
}
"#,
    );
    put(
        "pkgs/all/package.wcl",
        r#"package "all" {
  description = "Each kind of script"
  gatherer "facts" {
    description = "Facts"
    script = "scripts/facts.EXT"
  }
  resource "marker" {
    description = "Writes the text"
    script = "scripts/marker.EXT"
    param "path" {
      description = "The file"
      type = "string"
      required = true
    }
  }
  probe "ready" {
    description = "Always ready"
    script = "scripts/ready.EXT"
  }
  test "t" {
    description = "Has a verify script"
    image = "debian:12"
    verify = "scripts/verify.EXT"
    step "s" {
      description = "Write the marker"
      resource = "marker"
      properties { path = "/tmp/marker" }
    }
  }
  scenario "s" {
    description = "Has a driver"
    lab = "lab-dir"
    script = "scripts/drive.EXT"
  }
}
"#,
    );
    put("pkgs/all/lab-dir/vmlab.wcl", "");
    put("lib/shared.EXT", "fn s() -> string { \" shared\" }\n");
    put("pkgs/all/lib/helper.EXT", "fn h() -> string { \"lib\" }\n");
    put(
        "pkgs/all/scripts/near.EXT",
        "fn n() -> string { \" near\" }\n",
    );
    put(
        "probes/up.EXT",
        "use shared\nuse value\nfn ready(params: Value) -> bool { shared::s() == \" shared\" }\n",
    );
    let uses = "use value\nuse fs\nuse helper\nuse shared\nuse \"./near.EXT\" as near\n\
                fn text() -> string { helper::h() + shared::s() + near::n() }\n";
    for (name, body) in [
        (
            "facts",
            "fn gather(params: Value) -> Value { Value::Map(#{ \"text\": Value::String(text()) }) }\n",
        ),
        (
            "marker",
            "fn p(params: Value) -> string { params.get(\"path\").unwrap().as_string().unwrap() }\n\
             fn check(params: Value) -> Result[CheckResult, string] {\n    \
             if fs::exists(p(params)) {\n        \
             if fs::read(p(params))? == text() { return Ok(CheckResult::AlreadyConfigured) }\n    }\n    \
             Ok(CheckResult::NotConfigured)\n}\n\
             fn apply(params: Value) -> Result[ApplyResult, string] {\n    \
             fs::write(p(params), text())?\n    Ok(ApplyResult::Success)\n}\n",
        ),
        (
            "ready",
            "fn ready(params: Value) -> bool { text() == \"lib shared near\" }\n",
        ),
        (
            "verify",
            "fn verify(facts: Value) -> bool { text() == \"lib shared near\" }\n",
        ),
        (
            "drive",
            "use testlab\nfn run(lab: Lab) -> bool { text() == \"\" }\n",
        ),
    ] {
        put(
            &format!("pkgs/all/scripts/{name}.EXT"),
            &format!("{uses}{body}"),
        );
    }
    dir
}

#[test]
fn each_ending_works_for_each_kind_of_script() {
    for ext in ENDINGS {
        let dir = fixture(ext);
        let old = ext != "jrh";

        let (code, stdout, stderr) = run_in(dir.path(), &["validate", "."]);
        assert_eq!(code, 0, "{ext}: {stdout}{stderr}");
        let listed = warnings(&stderr);
        assert_eq!(listed.len(), if old { SCRIPTS } else { 0 }, "{stderr}");
        for script in [
            "lib/shared",
            "probes/up",
            "pkgs/all/lib/helper",
            "pkgs/all/scripts/near",
            "pkgs/all/scripts/facts",
            "pkgs/all/scripts/marker",
            "pkgs/all/scripts/ready",
            "pkgs/all/scripts/verify",
            "pkgs/all/scripts/drive",
        ] {
            let line = |l: &&&str| {
                l.contains(&format!("{script}.{ext}`")) && l.contains(&format!("{script}.jrh`"))
            };
            let found = listed.iter().filter(line).count();
            assert_eq!(found, usize::from(old), "{script}.{ext}: {stderr}");
        }

        let (code, stdout, stderr) = run_in(dir.path(), &["apply", ".", "p"]);
        assert_eq!(code, 0, "{ext}: {stdout}{stderr}");
        let written = std::fs::read_to_string(dir.path().join("out.txt")).unwrap();
        assert_eq!(written, "lib shared near", "{ext}");
        assert_one_summary(&stderr, old);

        let verify = format!("pkgs/all/scripts/verify.{ext}");
        let (code, stdout, stderr) = run_in(dir.path(), &["__verify", &verify]);
        assert_eq!(code, 0, "{ext}: {stdout}{stderr}");
        assert_eq!(stderr, "", "{ext}");

        let (code, stdout, stderr) = run_in(dir.path(), &["__gather", ".", "all.facts"]);
        assert_eq!(code, 0, "{ext}: {stdout}{stderr}");
        let value: Json = serde_json::from_str(&stdout).unwrap();
        assert_eq!(value["value"]["text"], "lib shared near", "{ext}");
        assert_eq!(stderr, "", "{ext}");
    }
}

/// One line for the run, with the count, an example and where the list is.
fn assert_one_summary(stderr: &str, old: bool) {
    let lines = warnings(stderr);
    assert_eq!(lines.len(), usize::from(old), "{stderr}");
    for line in lines {
        assert!(line.contains(&format!("{SCRIPTS} script files")), "{line}");
        assert!(line.contains("lib/shared."), "{line}");
        assert!(line.contains("`config-weave validate`"), "{line}");
    }
}

/// `check`, `test` and `docs` warn one time too. The last two stop after the
/// validation here, because there is no vmlab and no wcl.
#[test]
fn each_command_that_compiles_warns_one_time() {
    for ext in ENDINGS {
        let dir = fixture(ext);
        for (args, expect) in [
            (&["check", ".", "p"][..], 0),
            (&["test", "."], 2),
            (&["docs", ".", "site"], 2),
        ] {
            let (code, stdout, stderr) = run_in(dir.path(), args);
            assert_eq!(code, expect, "{args:?}: {stdout}{stderr}");
            assert_one_summary(&stderr, ext != "jrh");
        }
        // `list` compiles nothing.
        let (code, _, stderr) = run_in(dir.path(), &["list", "."]);
        assert_eq!((code, stderr.as_str()), (0, ""));
    }
}

#[test]
fn validate_reports_entry_and_shared_compiler_warnings_once() {
    let dir = fixture("jrh");
    let root = dir.path();
    let (code, clean, stderr) = run_in(root, &["validate", ".", "--json"]);
    assert_eq!(code, 0, "{stderr}");
    write(
        root,
        "probes/up.jrh",
        "use shared\nuse value\nfn ready(params: Value) -> bool {\n    \
         if let text = shared::s() { text == \" shared\" } else { false }\n}\n",
    );
    write(
        root,
        "lib/shared.jrh",
        "fn s() -> string {\n    if let text = \" shared\" { text } else { \"\" }\n}\n",
    );

    let (code, stdout, stderr) = run_in(root, &["validate", ".", "--json"]);
    assert_eq!(code, 0, "{stderr}");
    assert_eq!(stdout, clean);
    let (code, _, plain) = run_in(root, &["validate", "."]);
    assert_eq!(code, 0, "{plain}");
    assert_eq!(plain, stderr);
    for location in ["up.jrh:4:", "shared.jrh:2:"] {
        let count = stderr
            .lines()
            .filter(|line| line.contains(location) && line.contains("[W0001]"))
            .count();
        assert_eq!(count, 1, "{stderr}");
    }

    let (code, stdout, events) = run_in(root, &["validate", ".", "--json", "--events-ndjson"]);
    assert_eq!(code, 0, "{events}");
    assert_eq!(stdout, clean);
    let messages: Vec<_> = events
        .lines()
        .map(|line| {
            let event: Json = serde_json::from_str(line).unwrap();
            assert_eq!(event["event"], "warning");
            format!("warning: {}", event["message"].as_str().unwrap())
        })
        .collect();
    assert_eq!(messages, stderr.lines().collect::<Vec<_>>());

    let (code, _, stderr) = run_in(root, &["check", ".", "p", "--json"]);
    assert_eq!(code, 0, "{stderr}");
    assert!(stderr.is_empty(), "{stderr}");
}

#[test]
fn json_on_stdout_does_not_change_and_the_warning_is_an_event() {
    let steps = |stdout: &str| {
        let report: Json = serde_json::from_str(stdout).unwrap();
        let mut steps = report["steps"].clone();
        for step in steps.as_array_mut().unwrap() {
            step.as_object_mut().unwrap().remove("duration_secs");
        }
        let mut keys: Vec<String> = report.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        (keys, steps)
    };
    let new = fixture("jrh");
    let (_, new_validate, _) = run_in(new.path(), &["validate", ".", "--json"]);
    let (_, new_check, _) = run_in(new.path(), &["check", ".", "p", "--json"]);
    for ext in ["ws", "wscript"] {
        let dir = fixture(ext);
        let (code, stdout, stderr) = run_in(dir.path(), &["validate", ".", "--json"]);
        assert_eq!((code, &stdout), (0, &new_validate), "{stderr}");
        assert_eq!(warnings(&stderr).len(), SCRIPTS, "{stderr}");

        let args = ["check", ".", "p", "--json", "--events-ndjson"];
        let (code, stdout, stderr) = run_in(dir.path(), &args);
        assert_eq!(code, 0, "{stdout}{stderr}");
        assert_eq!(steps(&stdout), steps(&new_check));
        let events: Vec<Json> = stderr
            .lines()
            .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{e}: {l}")))
            .collect();
        assert_eq!(events[0]["event"], "warning", "{stderr}");
        let message = events[0]["message"].as_str().unwrap();
        assert!(message.contains("9 script files"), "{message}");
        assert_eq!(events[1]["event"], "run_started", "{stderr}");
        let count = events.iter().filter(|e| e["event"] == "warning").count();
        assert_eq!(count, 1, "{stderr}");
    }
}

/// `text()` of the helper that `use helper` takes, as `check` sees it.
fn text_of(dir: &Path) -> (String, String) {
    let (code, stdout, stderr) = run_in(dir, &["__gather", ".", "all.facts"]);
    assert_eq!(code, 0, "{stdout}{stderr}");
    let value: Json = serde_json::from_str(&stdout).unwrap();
    let text = value["value"]["text"].as_str().unwrap().to_string();
    let (code, stdout, stderr) = run_in(dir, &["validate", "."]);
    assert_eq!(code, 0, "{stdout}{stderr}");
    (text, stderr)
}

#[test]
fn a_bare_use_takes_the_new_ending_first_in_each_directory() {
    let dir = fixture("jrh");
    let root = dir.path();
    std::fs::remove_file(root.join("pkgs/all/lib/helper.jrh")).unwrap();
    // The package's directory comes before the playbook's, whatever the ending.
    write(
        root,
        "lib/helper.jrh",
        "fn h() -> string { \"playbook\" }\n",
    );
    let put = |ext: &str| {
        let body = format!("fn h() -> string {{ \"{ext}\" }}\n");
        write(root, &format!("pkgs/all/lib/helper.{ext}"), &body);
    };

    put("wscript");
    let (text, stderr) = text_of(root);
    assert_eq!(text, "wscript shared near");
    assert_eq!(warnings(&stderr).len(), 1, "{stderr}");
    assert!(warnings(&stderr)[0].contains("rename it to"), "{stderr}");

    put("ws");
    let (text, stderr) = text_of(root);
    assert_eq!(text, "ws shared near");
    let lines = warnings(&stderr);
    assert_eq!(lines.len(), 2, "{stderr}");
    assert!(lines[0].contains("helper.ws` has"), "{stderr}");
    assert!(lines[1].contains("helper.wscript` beside it is ignored"));

    put("jrh");
    let (text, stderr) = text_of(root);
    assert_eq!(text, "jrh shared near");
    let lines = warnings(&stderr);
    assert_eq!(lines.len(), 2, "{stderr}");
    for (line, old) in lines.iter().zip(["ws", "wscript"]) {
        assert!(line.contains("helper.jrh` is used"), "{line}");
        let ignored = format!("helper.{old}` beside it is ignored");
        assert!(line.contains(&ignored), "{line}");
    }
}

/// The same outside of `lib/`, where only the `use` shows the old file.
#[test]
fn an_ignored_file_beside_the_script_is_named() {
    let dir = fixture("jrh");
    let root = dir.path();
    write(
        root,
        "pkgs/all/scripts/helper.jrh",
        "fn h() -> string { \"beside\" }\n",
    );
    write(root, "pkgs/all/scripts/helper.ws", "not even a script");
    let (text, stderr) = text_of(root);
    assert_eq!(text, "beside shared near");
    let lines = warnings(&stderr);
    assert_eq!(lines.len(), 1, "{stderr}");
    assert!(
        lines[0].contains("helper.ws` beside it is ignored"),
        "{stderr}"
    );
}

#[test]
fn a_written_path_loads_exactly_that_file() {
    let dir = fixture("ws");
    let root = dir.path();
    // Neither `use "./near.ws"` nor `script = "scripts/facts.ws"` looks at these.
    write(root, "pkgs/all/scripts/near.jrh", "not a script");
    write(root, "pkgs/all/scripts/facts.jrh", "not a script");
    let (text, stderr) = text_of(root);
    assert_eq!(text, "lib shared near");
    assert_eq!(warnings(&stderr).len(), SCRIPTS, "{stderr}");
    assert!(!stderr.contains("ignored"), "{stderr}");
}

#[test]
fn a_lib_file_is_checked_with_each_ending() {
    for ext in ENDINGS {
        let dir = fixture(ext);
        write(
            dir.path(),
            &format!("lib/orphan.{ext}"),
            "fn f() -> int { nope() }\n",
        );
        write(
            dir.path(),
            &format!("pkgs/all/lib/fs.{ext}"),
            "fn f() -> int { 1 }\n",
        );
        let (code, stdout, stderr) = run_in(dir.path(), &["check", ".", "p"]);
        assert_eq!(code, 2, "{stdout}{stderr}");
        let errors = |l: &str| !l.starts_with("warning: ") && l.contains(&format!("orphan.{ext}"));
        assert!(stderr.lines().any(errors), "{stderr}");
        assert!(
            stderr.contains("shadowed by the host module 'fs'"),
            "{stderr}"
        );
        assert!(stderr.contains("failed with 2 errors"), "{stderr}");
        let count = warnings(&stderr).len();
        assert_eq!(count, usize::from(ext != "jrh"), "{stderr}");
    }
}

/// `testdata/old_names` is a copy of the test data from before the rename.
/// It must stay on `.ws`.
#[test]
fn a_playbook_from_before_the_rename_gives_the_same_result() {
    let old = tempfile::tempdir().unwrap();
    let new = tempfile::tempdir().unwrap();
    let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/old_names");
    let mut scripts = 0;
    copy(&from, old.path(), &mut |_, _| {});
    copy(&from, new.path(), &mut |path, body| {
        if path.extension().is_some_and(|e| e == "ws") {
            path.set_extension("jrh");
            scripts += 1;
        }
        *body = body.replace(".ws\"", ".jrh\"");
    });
    assert_eq!(scripts, 10);

    let marker = |root: &Path| std::fs::read_to_string(root.join("work/b.txt")).unwrap();
    for (args, expect) in [
        (&["validate", "."][..], 0),
        (&["validate", ".", "--json"], 0),
        (&["list", ".", "--json"], 0),
        (&["check", ".", "noop"], 0),
        (&["check", ".", "none"], 2),
    ] {
        let (code, stdout, stderr) = run_in(old.path(), args);
        assert_eq!(code, expect, "{args:?}: {stdout}{stderr}");
        let (new_code, new_stdout, new_stderr) = run_in(new.path(), args);
        assert_eq!(code, new_code, "{args:?}: {new_stderr}");
        if args[0] != "check" {
            assert_eq!(stdout, new_stdout, "{args:?}");
        }
        assert_eq!(warnings(&new_stderr).len(), 0, "{new_stderr}");
    }
    let args = [
        "apply",
        ".",
        "baseline",
        "--var",
        "work_root=work",
        "--json",
    ];
    for status in ["configured", "already_configured"] {
        for root in [old.path(), new.path()] {
            let (code, stdout, stderr) = run_in(root, &args);
            assert_eq!(code, 0, "{stdout}{stderr}");
            let report: Json = serde_json::from_str(&stdout).unwrap();
            let steps = report["steps"].as_array().unwrap();
            assert_eq!(steps.len(), 2, "{stdout}");
            assert!(steps.iter().all(|s| s["status"] == status), "{stdout}");
            assert_eq!(marker(root), "beta");
        }
    }
}

fn copy(from: &Path, to: &Path, edit: &mut impl FnMut(&mut PathBuf, &mut String)) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let mut dest = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy(&entry.path(), &dest, edit);
        } else {
            let mut body = std::fs::read_to_string(entry.path()).unwrap();
            edit(&mut dest, &mut body);
            std::fs::write(dest, body).unwrap();
        }
    }
}
