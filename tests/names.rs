//! Names that nothing binds: `validate` reports them, `apply` stops before
//! its first step when one makes a plan fail, and a `--var` that the
//! playbook does not declare gives a warning. A value that is only missing
//! until an earlier step ran is not an unknown name.

use std::path::{Path, PathBuf};
use std::process::Command;

fn run_in(dir: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_config-weave"))
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        without_old_names(&out.stderr),
    )
}

/// `stderr` without the warnings about old file names, which name every
/// script of these fixtures. `tests/old_names.rs` covers them.
fn without_old_names(stderr: &[u8]) -> String {
    String::from_utf8_lossy(stderr)
        .split_inclusive('\n')
        .filter(|l| !l.contains("[W0003]") && !l.contains("lists the old names"))
        .collect()
}

/// A playbook with a `probe.file` resource that writes `body` to `path`, a
/// `probe.facts` gatherer whose `version` key exists only once the file
/// `<root>/tool` does, and `package_extra` in the package.
fn playbook_with(body: &str, package_extra: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let pkg = root.join("pkgs/probe");
    std::fs::create_dir_all(&pkg).unwrap();
    std::fs::write(
        root.join("playbook.wcl"),
        format!(
            "playbook \"Names\" {{\n  description = \"Names\"\n  version = \"0.1.0\"\n\n  \
             gather \"facts\" {{\n    from = \"probe.facts\"\n    params {{ tool = \"{}\" }}\n  \
             }}\n\n{body}\n}}\n",
            root.join("tool").display()
        ),
    )
    .unwrap();
    std::fs::write(
        pkg.join("package.wcl"),
        format!(
            r#"package "probe" {{
  description = "Name probes"

  gatherer "facts" {{
    description = "Facts about a tool"
    script = "facts.jrh"
    param "tool" {{ description = "Tool path" type = "string" required = true }}
  }}

  resource "file" {{
    description = "Writes a file"
    script = "file.jrh"
    param "path" {{ description = "Path" type = "string" required = true }}
    param "body" {{ description = "Content" type = "string" default = "" }}
    param "mode" {{
      description = "Unused"
      type = "symbol"
      default = :normal
      symbol "normal" {{ description = "The one legal value" }}
    }}
  }}

{package_extra}
}}
"#
        ),
    )
    .unwrap();
    std::fs::write(
        pkg.join("facts.jrh"),
        r#"use value
use fs

fn p(params: Value, key: string) -> string {
    if let Some(v) = params.get(key) {
        if let Some(s) = v.as_string() { return s }
    }
    ""
}

fn gather(params: Value) -> Value {
    if fs::exists(p(params, "tool")) {
        return Value::Map(#{"family": Value::String("linux"), "version": Value::String("1.2")})
    }
    Value::Map(#{"family": Value::String("linux")})
}
"#,
    )
    .unwrap();
    std::fs::write(
        pkg.join("file.jrh"),
        r#"use value
use fs

fn p(params: Value, key: string) -> string {
    if let Some(v) = params.get(key) {
        if let Some(s) = v.as_string() { return s }
    }
    ""
}

fn check(params: Value) -> CheckResult {
    if fs::exists(p(params, "path")) { CheckResult::AlreadyConfigured }
    else { CheckResult::NotConfigured }
}

fn apply(params: Value) -> Result[ApplyResult, string] {
    fs::write(p(params, "path"), p(params, "body"))?
    Ok(ApplyResult::Success)
}
"#,
    )
    .unwrap();
    dir
}

fn playbook(body: &str) -> tempfile::TempDir {
    playbook_with(body, "")
}

/// A step that writes the relative path `file`, with further properties.
fn step(name: &str, file: &str, props: &str) -> String {
    format!(
        "    step \"{name}\" {{\n      description = \"{name}\"\n      \
         resource = \"probe.file\"\n      properties {{\n        path = \"{file}\"\n        \
         {props}\n      }}\n    }}\n"
    )
}

fn play(steps: &str) -> String {
    format!("  play \"p\" {{\n    description = \"p\"\n{steps}  }}\n")
}

/// Rendered diagnostics wrap at the terminal width and mark each line.
fn flat(text: &str) -> String {
    text.replace('│', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// `validate` with the given flags: the exit code and each message.
fn messages(dir: &Path, flags: &[&str]) -> (i32, Vec<String>) {
    let mut args = vec!["validate", ".", "--json"];
    args.extend(flags);
    let (code, stdout, stderr) = run_in(dir, &args);
    let out: serde_json::Value = serde_json::from_str(&stdout)
        .unwrap_or_else(|e| panic!("{e}\nstdout: {stdout}\nstderr: {stderr}"));
    let found = out["diags"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["message"].as_str().unwrap().to_string())
        .collect();
    (code, found)
}

fn touched(dir: &Path, file: &str) -> bool {
    dir.join(file).exists()
}

/// The status and message of each step in a `--json` report.
fn steps_of(stdout: &str) -> Vec<(String, String)> {
    let report: serde_json::Value =
        serde_json::from_str(stdout).unwrap_or_else(|e| panic!("{e}\n{stdout}"));
    report["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            (
                s["status"].as_str().unwrap().to_string(),
                s["message"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

// ------------------------------------------------------------- validate

#[test]
fn validate_reports_an_unknown_name_in_a_property() {
    let dir = playbook(&play(
        &(step("one", "one", "") + &step("two", "two", "body = no_such_var")),
    ));
    let (code, _, stderr) = run_in(dir.path(), &["validate", "."]);
    assert_eq!(code, 2, "{stderr}");
    let out = flat(&stderr);
    assert!(
        out.contains("unknown name 'no_such_var' in property 'body' of step 'two'"),
        "{stderr}"
    );
    assert!(out.contains("playbook.wcl:"), "{stderr}");
    assert!(out.contains("validation failed with 1 error"), "{stderr}");
}

#[test]
fn validate_reports_every_place_that_a_run_evaluates() {
    let dir = playbook(
        r#"  gather "more" {
    from = "probe.facts"
    params { tool = no_param }
  }

  vars {
    broken = $"${no_var}/x"
    uses_broken = broken
  }

  probe "up" {
    description = "Never ready"
    script = "pkgs/probe/up.jrh"
  }

  play "p" {
    description = "p"
    container "c" {
      description = "c"
      condition = no_container
      step "s" {
        description = "s"
        resource = "probe.file"
        condition = no_condition
        properties { path = uses_broken }
      }
      step "w" {
        description = "w"
        wait_for = "up"
        timeout = no_timeout
      }
    }
  }
"#,
    );
    std::fs::write(
        dir.path().join("pkgs/probe/up.jrh"),
        "use value\n\nfn ready(params: Value) -> bool { false }\n",
    )
    .unwrap();
    let (code, found) = messages(dir.path(), &[]);
    assert_eq!(code, 2);
    // One error for each name, where it is written: `broken` is read by a
    // variable and a property, and both would only repeat `no_var`.
    let names: Vec<&str> = found
        .iter()
        .map(|m| m.split('\'').nth(1).unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "no_var",
            "no_param",
            "no_container",
            "no_condition",
            "no_timeout"
        ],
        "{found:#?}"
    );
}

/// A gathered value is unknown during validation, and evaluation stops at
/// the first one. The names behind it are reported all the same.
#[test]
fn validate_finds_a_name_behind_a_gathered_value() {
    for props in [
        r#"body = $"${facts.family} ${typo}""#,
        r#"body = if facts.family == "linux" { typo } else { "b" }"#,
        r#"body = { let a = facts.family; let b = typo; b }"#,
        r#"body = facts.family + typo.name"#,
    ] {
        let dir = playbook(&play(&step("one", "one", props)));
        let (code, found) = messages(dir.path(), &[]);
        assert_eq!(code, 2, "{props}: {found:#?}");
        assert_eq!(found.len(), 1, "{props}: {found:#?}");
        assert!(
            found[0].contains("unknown name 'typo'"),
            "{props}: {found:#?}"
        );
    }
}

#[test]
fn validate_accepts_every_name_that_something_binds() {
    let dir = playbook(&format!(
        r#"  vars {{
    a = $"${{facts.family}}-x"
    b = $"${{a}}-${{shared}}"
    site = {{ name: "web" }}
  }}

{}"#,
        play(
            &[
                // Only the run knows which keys a gatherer returns.
                step("one", "one", "body = facts.version"),
                step("two", "two", r#"body = $"${facts.family} ${b}""#),
                step(
                    "three",
                    "three",
                    r#"body = { let x = facts.family; $"${x} ${site.name}" }"#,
                ),
                step(
                    "four",
                    "four",
                    r#"body = try $"${facts.family} ${no_such}" catch why => why"#,
                ),
                step("five", "five", r#"body = $"${facts.family} ${path}""#),
                step(
                    "six",
                    "six",
                    r#"body = join(map([facts.family], fn(f: utf8) -> utf8 { f }), ",")"#,
                ),
            ]
            .concat()
        )
    ));
    let file = dir.path().join("playbook.wcl");
    let src = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, format!("let shared = \"s\"\n{src}")).unwrap();
    let (code, found) = messages(dir.path(), &[]);
    assert_eq!((code, found), (0, vec![]));
}

/// The names of the command line count as known, so a playbook that is
/// always run with an override validates with the same flags.
#[test]
fn validate_knows_the_overrides_of_the_command_line() {
    let dir = playbook(&play(&step("one", "one", "body = site_name")));
    std::fs::write(dir.path().join("site.wcl"), "site_name = \"web\"\n").unwrap();

    assert_eq!(messages(dir.path(), &[]).0, 2);
    assert_eq!(messages(dir.path(), &["--var", "site_name=web"]).0, 0);
    assert_eq!(messages(dir.path(), &["--var-file", "site.wcl"]).0, 0);
}

const COMPOSITE: &str = r#"  composite "site" {
    description = "One file"
    arg "path" { description = "Path" type = "string" required = true }
    arg "body" { description = "Content" type = "string" }
    step "write" {
      description = "Write it"
      resource = "probe.file"
      properties {
        path = args.path
        body = BODY
      }
    }
  }
"#;

/// A composite body is checked where it is declared, invoked or not. It
/// sees its own arguments and nothing of the playbook.
#[test]
fn validate_reports_an_unknown_name_in_a_composite_body() {
    let vars = "  vars { outer = \"x\" }\n";
    for (body, unknown) in [
        ("args.body", None),
        ("$\"${args.path}${args.body}\"", None),
        ("args.bdy", Some("args.bdy")),
        ("no_such", Some("no_such")),
        ("outer", Some("outer")),
        ("facts.family", Some("facts")),
    ] {
        let composite = COMPOSITE.replace("BODY", body);
        let ok = play(&step("one", "one", ""));
        for dir in [
            playbook(&format!("{vars}{composite}{ok}")),
            playbook_with(&format!("{vars}{ok}"), &composite),
        ] {
            let (code, found) = messages(dir.path(), &[]);
            match unknown {
                None => assert_eq!((code, found), (0, vec![]), "{body}"),
                Some(name) => {
                    assert_eq!((code, found.len()), (2, 1), "{body}: {found:#?}");
                    assert!(
                        found[0].contains(&format!("unknown name '{name}'")),
                        "{body}: {found:#?}"
                    );
                }
            }
        }
    }
}

// ---------------------------------------------------------------- apply

/// The failure is known before the first step starts, so nothing changes.
#[test]
fn apply_stops_before_the_first_step_on_an_unknown_name() {
    let dir = playbook(&play(
        &(step("one", "one", "") + &step("two", "two", "body = no_such_var")),
    ));
    let (code, stdout, stderr) = run_in(dir.path(), &["apply", ".", "p", "--json"]);
    assert_eq!(code, 1, "{stdout}{stderr}");
    assert!(!touched(dir.path(), "one"), "step one ran: {stdout}");
    let steps = steps_of(&stdout);
    assert_eq!(steps[0].0, "not_run", "{stdout}");
    assert!(steps[0].1.contains("did not start"), "{stdout}");
    assert_eq!(steps[1].0, "error", "{stdout}");
    assert!(steps[1].1.contains("no_such_var"), "{stdout}");
}

#[test]
fn step_results_in_events_include_masked_planning_errors() {
    let dir = playbook(&format!(
        "  vars {{ hidden = \"placeholder\" }}\n{}",
        play(&step("two", "two", "body = no_such_var"))
    ));
    std::fs::write(dir.path().join("vars.wcl"), "hidden = \"no_such_var\"\n").unwrap();
    for command in ["apply", "check"] {
        let (code, stdout, stderr) = run_in(
            dir.path(),
            &[
                command,
                ".",
                "p",
                "--json",
                "--events-ndjson",
                "--secret-var-file",
                "vars.wcl",
            ],
        );
        assert_eq!(code, 1, "{stdout}{stderr}");
        let reason = &steps_of(&stdout)[0].1;
        assert!(reason.contains("***"), "{stdout}");
        assert!(!stderr.contains("no_such_var"), "{stderr}");
        let event = stderr
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .find(|v| v["event"] == "step_resolved")
            .unwrap();
        assert_eq!(event["status"], "error");
        assert_eq!(event["message"], reason.as_str());
    }
}

#[test]
fn step_results_in_log_include_planning_errors_and_unrun_steps() {
    let dir = playbook(&play(
        &(step("one", "one", "") + &step("two", "two", "body = no_such_var")),
    ));
    let (code, stdout, stderr) = run_in(
        dir.path(),
        &["apply", ".", "p", "--json", "--log-file", "run.ndjson"],
    );
    assert_eq!(code, 1, "{stdout}{stderr}");
    let log = std::fs::read_to_string(dir.path().join("run.ndjson")).unwrap();
    let results: Vec<serde_json::Value> = log
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .filter(|v: &serde_json::Value| v["fields"]["status"].is_string())
        .collect();
    assert_eq!(results.len(), 2, "{log}");
    assert_eq!(results[1]["level"], "ERROR");
    for (record, (status, message)) in results.iter().zip(steps_of(&stdout)) {
        assert_eq!(record["fields"]["status"], status);
        assert_eq!(record["fields"]["message"], message);
    }
}

/// Not only names: a property that breaks its declaration through a
/// variable fails on every run too. So does an unknown name that a gathered
/// value decides about.
#[test]
fn apply_stops_before_the_first_step_on_any_certain_failure() {
    for (vars, props) in [
        ("chosen = :other", "mode = chosen"),
        ("count = 3", "body = count"),
        ("site = { name: \"web\" }", "body = site.nme"),
        (
            "x = 1",
            "body = if facts.family == \"linux\" { typo } else { \"b\" }",
        ),
    ] {
        let dir = playbook(&format!(
            "  vars {{ {vars} }}\n{}",
            play(&(step("one", "one", "") + &step("two", "two", props)))
        ));
        let (code, stdout, stderr) = run_in(dir.path(), &["apply", ".", "p", "--json"]);
        assert_eq!(code, 1, "{props}: {stdout}{stderr}");
        assert!(!touched(dir.path(), "one"), "{props}: {stdout}");
        assert_eq!(steps_of(&stdout)[1].0, "error", "{props}: {stdout}");
    }
}

/// A fact that an earlier step creates is missing on the first run. Were
/// that a reason not to start, the earlier step would never run.
#[test]
fn a_value_that_an_earlier_step_creates_does_not_stop_the_run() {
    let dir = playbook(&format!(
        "{}{}",
        COMPOSITE.replace("BODY", "args.body"),
        play(
            &(step("install", "tool", "")
                + &step("use", "used", "body = facts.version")
                + &step("site", "site", "body = facts.version").replace("probe.file", "site"))
        )
    ));
    assert_eq!(messages(dir.path(), &[]), (0, vec![]));

    let (code, stdout, stderr) = run_in(dir.path(), &["apply", ".", "p", "--jobs", "1"]);
    assert_eq!(code, 1, "{stdout}{stderr}");
    assert!(touched(dir.path(), "tool"), "{stdout}{stderr}");
    assert!(!touched(dir.path(), "used"), "{stdout}");

    let (code, stdout, stderr) = run_in(dir.path(), &["apply", ".", "p"]);
    assert_eq!(code, 0, "{stdout}{stderr}");
    for file in ["used", "site"] {
        let body = std::fs::read_to_string(dir.path().join(file)).unwrap();
        assert_eq!(body, "1.2", "{file}");
    }
}

/// `--continue-on-error` asks for every step that can run.
#[test]
fn continue_on_error_still_runs_the_other_steps() {
    let dir = playbook(&play(
        &(step("one", "one", "")
            + &step("two", "two", "body = no_such_var")
            + &step("three", "three", "")),
    ));
    let (code, stdout, _) = run_in(dir.path(), &["apply", ".", "p", "--continue-on-error"]);
    assert_eq!(code, 1, "{stdout}");
    assert!(touched(dir.path(), "one") && touched(dir.path(), "three"));
    assert!(!touched(dir.path(), "two"));
}

/// A run judges only what it evaluates: a skipped step, another play and an
/// unused variable are for `validate`.
#[test]
fn a_run_is_not_stopped_by_a_name_that_it_does_not_read() {
    let skipped = step("skipped", "skipped", "body = no_such").replace(
        "resource =",
        "condition = facts.family == \"plan9\"\n      resource =",
    );
    let dir = playbook(&format!(
        "  vars {{ unused = nothing }}\n{}{}",
        play(&(step("one", "one", "") + &skipped)),
        play(&step("other", "other", "body = given_later")).replace("\"p\"", "\"q\"")
    ));
    assert_eq!(messages(dir.path(), &[]).1.len(), 3);
    let (code, stdout, stderr) = run_in(dir.path(), &["apply", ".", "p"]);
    assert_eq!(code, 0, "{stdout}{stderr}");
    assert!(touched(dir.path(), "one"));
}

// ---------------------------------------------------------------- --var

#[test]
fn an_undeclared_var_flag_gives_a_warning_and_no_error() {
    let dir = playbook(&format!(
        "  vars {{ title = \"a\" }}\n{}",
        play(&step("one", "one", "body = title"))
    ));
    for command in [
        &["validate", "."][..],
        &["check", ".", "p"],
        &["apply", ".", "p"],
    ] {
        let run = |vars: &[&str]| {
            let mut args = command.to_vec();
            args.extend(vars);
            run_in(dir.path(), &args)
        };
        let (code, _, stderr) = run(&["--var", "titel=b"]);
        assert_eq!(code, 0, "{command:?}: {stderr}");
        assert!(stderr.contains("warning: --var titel:"), "{stderr}");

        // A variable and a gathered name are both declared.
        let (code, _, stderr) = run(&["--var", "title=b", "--var", "facts={ family: \"x\" }"]);
        assert_eq!(code, 0, "{command:?}: {stderr}");
        assert!(!stderr.contains("warning"), "{command:?}: {stderr}");
    }
}

/// A playbook may read a name that only the command line supplies.
#[test]
fn an_undeclared_var_flag_still_binds() {
    let dir = playbook(&play(&step("one", "one", "body = site_name")));
    let (code, stdout, stderr) = run_in(dir.path(), &["apply", ".", "p", "--var", "site_name=web"]);
    assert_eq!(code, 0, "{stdout}{stderr}");
    assert!(stderr.contains("warning: --var site_name:"), "{stderr}");
    let body = std::fs::read_to_string(dir.path().join("one")).unwrap();
    assert_eq!(body, "web");
}

/// With `--events-ndjson` every line on stderr is one JSON object.
#[test]
fn the_warning_is_an_event_in_the_event_stream() {
    let dir = playbook(&play(&step("one", "one", "")));
    let log = PathBuf::from("run.ndjson");
    let (code, _, stderr) = run_in(
        dir.path(),
        &[
            "check",
            ".",
            "p",
            "--events-ndjson",
            "--var",
            "typo=1",
            "--log-file",
            log.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0, "{stderr}");
    let events: Vec<serde_json::Value> = stderr
        .lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{e}: {l}")))
        .collect();
    assert_eq!(events[0]["event"], "warning", "{stderr}");
    assert!(events[0]["message"].as_str().unwrap().contains("typo"));
    assert!(events[0]["ts"].is_u64(), "{stderr}");
    assert_eq!(events[1]["event"], "run_started", "{stderr}");
    let logged = std::fs::read_to_string(dir.path().join(log)).unwrap();
    assert!(logged.contains("--var typo"), "{logged}");
}
