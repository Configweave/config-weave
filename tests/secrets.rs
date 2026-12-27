//! Encrypted playbook values: the `secret("…")` marker, the
//! `secrets encrypt|decrypt|rekey` rewrite, password handling and
//! redaction of decrypted values from output.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const PW: &str = "correct horse battery staple";
const PW2: &str = "a different password entirely";
const SECRET: &str = "hunter2-the-database-password";

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_config-weave"))
}

/// Run with no password in the environment at all.
fn run_in(dir: &Path, args: &[&str]) -> (i32, String, String) {
    run_env(dir, args, &[])
}

fn run_env(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> (i32, String, String) {
    let mut cmd = Command::new(bin());
    cmd.args(args)
        .current_dir(dir)
        .env_remove("CONFIG_WEAVE_PASSWORD")
        .env_remove("CONFIG_WEAVE_NEW_PASSWORD");
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// Run with the password piped in on stdin.
fn run_stdin(dir: &Path, args: &[&str], password: &str) -> (i32, String, String) {
    let mut child = Command::new(bin())
        .args(args)
        .current_dir(dir)
        .env_remove("CONFIG_WEAVE_PASSWORD")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(format!("{password}\n").as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn pw(dir: &Path) -> [(&'static str, String); 1] {
    let _ = dir;
    [("CONFIG_WEAVE_PASSWORD", PW.to_string())]
}

fn with_pw<'a>(p: &'a [(&'static str, String); 1]) -> Vec<(&'a str, &'a str)> {
    p.iter().map(|(k, v)| (*k, v.as_str())).collect()
}

/// A package whose one resource writes whatever `value` it is given to
/// `path`, and logs it — so a test can prove both that the decrypted
/// plaintext reached the script and that it is scrubbed from output.
fn write_package(root: &Path) {
    let pkg = root.join("pkgs/probe");
    std::fs::create_dir_all(pkg.join("resources")).unwrap();
    std::fs::write(
        pkg.join("package.wcl"),
        r#"package "probe" {
  description = "Records the value it is handed"

  resource "echo" {
    description = "Writes `value` to `path`"
    script = "resources/echo.jrh"

    param "path" {
      description = "Where to write the value"
      type = "string"
      required = true
    }
    param "value" {
      description = "The value to write"
      type = "string"
      required = true
    }
  }
}
"#,
    )
    .unwrap();
    std::fs::write(
        pkg.join("resources/echo.jrh"),
        r#"use value
use fs
use log

fn p(params: Value, key: string) -> string {
    if let Some(v) = params.get(key) {
        if let Some(s) = v.as_string() { return s }
    }
    ""
}

fn check(params: Value) -> Result[CheckResult, string] {
    let want = p(params, "value")
    log::info("echo saw value=" + want)
    let path = p(params, "path")
    if fs::exists(path) {
        let got = fs::read(path)?
        if got == want { return Ok(CheckResult::AlreadyConfigured) }
    }
    Ok(CheckResult::NotConfigured)
}

fn apply(params: Value) -> Result[ApplyResult, string] {
    fs::write(p(params, "path"), p(params, "value"))?
    Ok(ApplyResult::Success)
}
"#,
    )
    .unwrap();
}

/// A playbook whose single step feeds a `secret()` value to `probe.echo`.
/// The comment and the odd spacing are load-bearing: they prove the
/// rewrite is a byte splice, not a reformat.
fn write_playbook(root: &Path, secrets: &str) {
    write_package(root);
    let out = root.join("out.txt");
    std::fs::write(
        root.join("playbook.wcl"),
        format!(
            r#"playbook "Secretive" {{
  description = "Uses an encrypted value"
  version = "0.1.0"

  // A comment that must survive `secrets encrypt` verbatim.
  vars {{
{secrets}
  }}

  play "p" {{
    description = "one step"
    step "s" {{
      description = "feed the secret to the resource"
      resource = "probe.echo"
      properties {{
        path  = "{}"
        value = db_password
      }}
    }}
  }}
}}
"#,
            out.display()
        ),
    )
    .unwrap();
}

fn playbook_src(root: &Path) -> String {
    std::fs::read_to_string(root.join("playbook.wcl")).unwrap()
}

fn fixture(secrets: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    write_playbook(dir.path(), secrets);
    dir
}

fn plain_fixture() -> tempfile::TempDir {
    fixture(&format!("    db_password = secret(\"{SECRET}\")"))
}

/// Encrypt with `PW` and return the resulting source.
fn encrypt(dir: &Path) -> String {
    let (code, stdout, stderr) = run_env(
        dir,
        &["secrets", "encrypt", "."],
        &[("CONFIG_WEAVE_PASSWORD", PW)],
    );
    assert_eq!(code, 0, "{stdout}{stderr}");
    playbook_src(dir)
}

// ------------------------------------------------------------ validation

#[test]
fn an_unencrypted_secret_fails_check_and_names_the_fix() {
    let dir = plain_fixture();
    let (code, _, stderr) = run_in(dir.path(), &["check", ".", "p"]);
    assert_eq!(code, 2, "{stderr}");
    assert!(stderr.contains("has not been encrypted yet"), "{stderr}");
    assert!(stderr.contains("config-weave secrets encrypt"), "{stderr}");
}

#[test]
fn an_unencrypted_secret_fails_apply_and_validate_too() {
    let dir = plain_fixture();
    for args in [["apply", ".", "p"], ["validate", ".", ""]] {
        let args: Vec<&str> = args.iter().copied().filter(|a| !a.is_empty()).collect();
        let (code, _, stderr) = run_in(dir.path(), &args);
        assert_eq!(code, 2, "{:?}: {stderr}", args);
        assert!(stderr.contains("has not been encrypted yet"), "{stderr}");
    }
}

/// The report quotes the source line of the secret. It must not quote the
/// value, however short it is and however it is escaped.
#[test]
fn the_unencrypted_secret_error_does_not_quote_the_value() {
    for literal in [SECRET, "zq7", r#"zq7\"x\\y"#] {
        let dir = fixture(&format!("    db_password = secret(\"{literal}\")"));
        for args in [&["validate", "."][..], &["validate", ".", "--json"][..]] {
            let (code, stdout, stderr) = run_in(dir.path(), args);
            let out = format!("{stdout}{stderr}");
            assert_eq!(code, 2, "{out}");
            assert!(out.contains("has not been encrypted yet"), "{out}");
            assert!(out.contains("playbook.wcl:7:19"), "{out}");
            assert!(!out.contains(SECRET), "{out}");
            assert!(!out.contains("zq7"), "{out}");
        }
        let (_, _, stderr) = run_in(dir.path(), &["validate", "."]);
        assert!(stderr.contains("db_password = secret(\"***\")"), "{stderr}");
    }

    for reach in REACHES {
        let (dir, _) = plain_import_fixture(reach);
        let (code, _, stderr) = run_in(dir.path(), &["validate", "."]);
        assert_eq!(code, 2, "{stderr}");
        assert!(stderr.contains("shared_pw = secret(\"***\")"), "{stderr}");
        assert!(!stderr.contains(SECRET), "{stderr}");
    }
}

/// Another error on a nearby line quotes the line of the secret too.
#[test]
fn an_error_beside_an_unencrypted_secret_does_not_quote_the_value() {
    for (line, want) in [
        // A schema error, and text that does not parse.
        ("  no_such_field = 1", "no_such_field"),
        ("  let = = 1", "let = = 1"),
    ] {
        let dir = plain_fixture();
        let src = playbook_src(dir.path()).replace("  vars {\n", &format!("{line}\n  vars {{\n"));
        // One line between the two, so both are in the quoted context.
        let src = src.replace("  vars {\n    db", "  vars { db");
        std::fs::write(dir.path().join("playbook.wcl"), src).unwrap();
        for args in [&["validate", "."][..], &["validate", ".", "--json"][..]] {
            let (code, stdout, stderr) = run_in(dir.path(), args);
            let out = format!("{stdout}{stderr}");
            assert_eq!(code, 2, "{out}");
            assert!(out.contains(want), "{out}");
            assert!(out.contains("***"), "{out}");
            assert!(!out.contains(SECRET), "{out}");
        }
    }
}

/// A call that is not written correctly is an error of its own. Neither its
/// source line nor its message shows the argument, and both still name the
/// place and the kind of the error.
#[test]
fn an_error_for_a_wrongly_written_secret_does_not_quote_the_value() {
    for (call, kind) in [
        ("secret('hunter2x')", "unexpected character"),
        ("secret(hunter2x)", "plain string literal"),
        ("secret(hunter2x.y)", "plain string literal"),
        ("secret(hunter2x y)", "found identifier '***'"),
        ("secret \"hunter2x\"", "expected"),
        ("secret 'hunter2x'", "unexpected character"),
        ("secret hunter2x", "unknown name 'secret'"),
        ("secret(\"hunter2x)", "newline in string literal"),
        ("secret(hunter2x", "expected"),
        ("secret(hunter2x\n    other = \"public\"", "expected"),
        ("\"secret(\" other = secret(\"hunter2x\")", "encrypted yet"),
        (
            "\"secret(\" other = secret('hunter2x')",
            "unexpected character",
        ),
    ] {
        let dir = fixture(&format!("    db_password = {call}"));
        for args in [&["validate", "."][..], &["validate", ".", "--json"][..]] {
            let (code, stdout, stderr) = run_in(dir.path(), args);
            let out = format!("{stdout}{stderr}");
            assert_eq!(code, 2, "{call}: {out}");
            assert!(out.contains(kind), "{call}: {out}");
            assert!(out.contains("playbook.wcl:"), "{call}: {out}");
            assert!(out.contains("db_password = "), "{call}: {out}");
            assert!(out.contains("***"), "{call}: {out}");
            assert!(!out.contains("hunter2x"), "{call}: {out}");
        }
    }
}

/// Text that only looks like a call does not stop a playbook.
#[test]
fn a_valid_playbook_that_only_mentions_secret_still_validates() {
    for line in [
        "// Old form: secret(name",
        "// the db secret (rotated monthly",
        "// secret \"name\", secret 'name', secret(name)",
        "other = \"use secret(name\"",
        "other = \"use secret(\"",
    ] {
        let dir = fixture(&format!("    {line}\n    db_password = \"public\""));
        for args in [&["validate", "."][..], &["validate", ".", "--json"][..]] {
            let (code, stdout, stderr) = run_in(dir.path(), args);
            assert_eq!(code, 0, "{line}: {stdout}{stderr}");
        }
    }
}

/// An error in `playbook.wcl` can name a word of the file it imports.
#[test]
fn an_error_does_not_quote_a_wrongly_written_secret_of_an_import() {
    for reach in REACHES {
        let (dir, _) = import_fixture(reach, "secret(hunter2x)");
        for args in [&["validate", "."][..], &["validate", ".", "--json"][..]] {
            let (code, stdout, stderr) = run_in(dir.path(), args);
            let out = format!("{stdout}{stderr}");
            assert_eq!(code, 2, "{out}");
            assert!(out.contains("plain string literal"), "{out}");
            assert!(!out.contains("hunter2x"), "{out}");
        }
    }
}

#[test]
fn a_secret_call_that_cannot_be_rewritten_is_rejected() {
    let dir = fixture("    other = \"x\"\n    db_password = secret(other)");
    let (code, _, stderr) = run_in(dir.path(), &["validate", "."]);
    assert_eq!(code, 2, "{stderr}");
    assert!(stderr.contains("plain string literal"), "{stderr}");
}

#[test]
fn secret_is_rejected_inside_a_package() {
    let dir = plain_fixture();
    encrypt(dir.path());
    let pkg = dir.path().join("pkgs/probe/package.wcl");
    // `default` is a declared field, so the only complaint is the one
    // under test.
    let src = std::fs::read_to_string(&pkg).unwrap().replace(
        r#"      required = true
    }
  }
}"#,
        r#"      default = secret("nope")
    }
  }
}"#,
    );
    std::fs::write(&pkg, src).unwrap();
    let (code, _, stderr) = run_env(
        dir.path(),
        &["validate", "."],
        &[("CONFIG_WEAVE_PASSWORD", PW)],
    );
    assert_eq!(code, 2, "{stderr}");
    assert!(stderr.contains("secret() is not allowed here"), "{stderr}");
    assert!(
        stderr.contains("validation failed with 1 error"),
        "{stderr}"
    );
}

#[test]
fn a_playbook_with_no_secrets_never_asks_for_a_password() {
    let dir = tempfile::tempdir().unwrap();
    write_package(dir.path());
    let out = dir.path().join("out.txt");
    std::fs::write(
        dir.path().join("playbook.wcl"),
        format!(
            r#"playbook "Plain" {{
  description = "no secrets here"
  play "p" {{
    description = "one step"
    step "s" {{
      description = "plain value"
      resource = "probe.echo"
      properties {{ path = "{}" value = "public" }}
    }}
  }}
}}
"#,
            out.display()
        ),
    )
    .unwrap();
    let (code, stdout, stderr) = run_in(dir.path(), &["apply", ".", "p"]);
    assert_eq!(code, 0, "{stdout}{stderr}");
    assert_eq!(std::fs::read_to_string(&out).unwrap(), "public");
}

// --------------------------------------------------------------- encrypt

#[test]
fn encrypt_rewrites_in_place_and_changes_nothing_else() {
    let dir = plain_fixture();
    let before = playbook_src(dir.path());
    let after = encrypt(dir.path());

    assert!(!after.contains(SECRET), "plaintext survived:\n{after}");
    assert!(after.contains("secret(\"CWENC1."), "{after}");
    assert!(
        after.contains("// A comment that must survive `secrets encrypt` verbatim."),
        "the comment was reformatted:\n{after}"
    );

    // Everything outside the one call is byte-identical.
    let strip = |s: &str| {
        let at = s.find("secret(\"").unwrap();
        let end = s[at..].find("\")").unwrap() + at + 2;
        format!("{}{}", &s[..at], &s[end..])
    };
    assert_eq!(strip(&before), strip(&after));
}

#[test]
fn encrypt_is_idempotent_and_verifies_the_password() {
    let dir = plain_fixture();
    let once = encrypt(dir.path());
    let (code, stdout, stderr) = run_env(
        dir.path(),
        &["secrets", "encrypt", "."],
        &[("CONFIG_WEAVE_PASSWORD", PW)],
    );
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.contains("already encrypted"), "{stdout}");
    assert!(stdout.contains("password verified"), "{stdout}");
    assert_eq!(playbook_src(dir.path()), once, "a no-op rewrote the file");
}

#[test]
fn encrypting_a_new_secret_requires_the_same_password() {
    let dir = plain_fixture();
    encrypt(dir.path());

    // Author adds a second secret by hand.
    let src = playbook_src(dir.path()).replace(
        "  }\n\n  play",
        "    api_token = secret(\"tok-abcdefgh\")\n  }\n\n  play",
    );
    std::fs::write(dir.path().join("playbook.wcl"), &src).unwrap();

    // Wrong password: refused, nothing written, and the fix is named.
    let (code, _, stderr) = run_env(
        dir.path(),
        &["secrets", "encrypt", "."],
        &[("CONFIG_WEAVE_PASSWORD", PW2)],
    );
    assert_eq!(code, 2, "{stderr}");
    assert!(stderr.contains("does not match"), "{stderr}");
    assert!(stderr.contains("secrets rekey"), "{stderr}");
    assert_eq!(
        playbook_src(dir.path()),
        src,
        "a refused encrypt wrote anyway"
    );

    // Right password: the new one is encrypted, the old one untouched.
    let after = encrypt(dir.path());
    assert!(!after.contains("tok-abcdefgh"), "{after}");
    assert_eq!(after.matches("secret(\"CWENC1.").count(), 2, "{after}");
}

#[test]
fn encrypt_reuses_the_existing_salt() {
    let dir = plain_fixture();
    encrypt(dir.path());
    let src = playbook_src(dir.path()).replace(
        "  }\n\n  play",
        "    api_token = secret(\"tok-abcdefgh\")\n  }\n\n  play",
    );
    std::fs::write(dir.path().join("playbook.wcl"), src).unwrap();
    let after = encrypt(dir.path());

    let salts: Vec<&str> = after
        .match_indices("secret(\"CWENC1.")
        .map(|(at, m)| {
            let rest = &after[at + m.len()..];
            &rest[..rest.find('.').unwrap()]
        })
        .collect();
    assert_eq!(salts.len(), 2);
    assert_eq!(salts[0], salts[1], "a second pass minted a new salt");
}

// ------------------------------------------------------------ check/apply

#[test]
fn the_decrypted_value_reaches_the_resource() {
    let dir = plain_fixture();
    encrypt(dir.path());
    let env = pw(dir.path());
    let (code, stdout, stderr) = run_env(dir.path(), &["apply", ".", "p"], &with_pw(&env));
    assert_eq!(code, 0, "{stdout}{stderr}");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("out.txt")).unwrap(),
        SECRET
    );

    // And the run converges: a re-check sees the same decrypted value.
    let (code, stdout, _) = run_env(dir.path(), &["check", ".", "p"], &with_pw(&env));
    assert_eq!(code, 0);
    assert!(stdout.contains("already configured"), "{stdout}");
}

#[test]
fn the_password_can_come_from_stdin_or_a_file() {
    let dir = plain_fixture();
    encrypt(dir.path());

    let (code, stdout, stderr) =
        run_stdin(dir.path(), &["apply", ".", "p", "--password-stdin"], PW);
    assert_eq!(code, 0, "{stdout}{stderr}");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("out.txt")).unwrap(),
        SECRET
    );

    let pw_file = dir.path().join("pw.txt");
    std::fs::write(&pw_file, format!("{PW}\n")).unwrap();
    let (code, stdout, stderr) = run_in(
        dir.path(),
        &[
            "check",
            ".",
            "p",
            "--password-file",
            pw_file.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0, "{stdout}{stderr}");
    assert!(stdout.contains("already configured"), "{stdout}");
}

#[test]
fn a_missing_password_names_every_source() {
    let dir = plain_fixture();
    encrypt(dir.path());
    let (code, _, stderr) = run_in(dir.path(), &["check", ".", "p"]);
    assert_eq!(code, 2, "{stderr}");
    assert!(stderr.contains("CONFIG_WEAVE_PASSWORD"), "{stderr}");
    assert!(stderr.contains("--password-stdin"), "{stderr}");
    assert!(stderr.contains("--password-file"), "{stderr}");
}

#[test]
fn a_wrong_password_fails_the_run() {
    let dir = plain_fixture();
    encrypt(dir.path());
    let (code, stdout, stderr) = run_env(
        dir.path(),
        &["check", ".", "p"],
        &[("CONFIG_WEAVE_PASSWORD", PW2)],
    );
    assert_ne!(code, 0, "{stdout}{stderr}");
    assert!(
        stderr.contains("wrong password") || stdout.contains("wrong password"),
        "{stdout}{stderr}"
    );
}

/// WCL evaluates lazily, so a secret no step references is never
/// decrypted by the evaluator. The password is verified up front instead,
/// or a wrong one would produce a clean run and only bite later.
#[test]
fn a_wrong_password_fails_even_when_the_secret_is_unused() {
    let dir = fixture(&format!(
        "    db_password = \"public\"\n    unused = secret(\"{SECRET}\")"
    ));
    encrypt(dir.path());

    let (code, stdout, stderr) = run_env(
        dir.path(),
        &["check", ".", "p"],
        &[("CONFIG_WEAVE_PASSWORD", PW2)],
    );
    assert_eq!(code, 2, "{stdout}{stderr}");
    assert!(stderr.contains("wrong password"), "{stderr}");

    let (code, stdout, stderr) = run_env(
        dir.path(),
        &["check", ".", "p"],
        &[("CONFIG_WEAVE_PASSWORD", PW)],
    );
    assert_eq!(code, 0, "{stdout}{stderr}");
}

#[test]
fn two_password_sources_at_once_are_refused() {
    let dir = plain_fixture();
    encrypt(dir.path());
    let pw_file = dir.path().join("pw.txt");
    std::fs::write(&pw_file, PW).unwrap();
    let (code, _, stderr) = run_env(
        dir.path(),
        &[
            "check",
            ".",
            "p",
            "--password-file",
            pw_file.to_str().unwrap(),
        ],
        &[("CONFIG_WEAVE_PASSWORD", PW)],
    );
    assert_eq!(code, 2, "{stderr}");
    assert!(stderr.contains("more than one password source"), "{stderr}");
}

// -------------------------------------------------------------- redaction

#[test]
fn a_decrypted_value_is_scrubbed_from_the_log_and_reports() {
    let dir = plain_fixture();
    encrypt(dir.path());
    let log = dir.path().join("run.ndjson");
    let env = pw(dir.path());
    let (code, stdout, stderr) = run_env(
        dir.path(),
        &[
            "check",
            ".",
            "p",
            "--json",
            "--log-file",
            log.to_str().unwrap(),
        ],
        &with_pw(&env),
    );
    assert_eq!(code, 0, "{stdout}{stderr}");

    // The script logged `echo saw value=<secret>`; the log must show the
    // mask instead.
    let logged = std::fs::read_to_string(&log).unwrap();
    assert!(
        logged.contains("echo saw value="),
        "log has no script line:\n{logged}"
    );
    assert!(
        !logged.contains(SECRET),
        "the log leaked the secret:\n{logged}"
    );
    assert!(logged.contains("***"), "{logged}");

    assert!(
        !stdout.contains(SECRET),
        "--json output leaked the secret:\n{stdout}"
    );
    assert!(
        !stderr.contains(SECRET),
        "stderr leaked the secret:\n{stderr}"
    );
}

/// A made-up PEM key. The last line is shorter than the eight bytes from
/// which a line of a secret is masked on its own.
const PEM_BODY: [&str; 3] = [
    "TUlJRXZRSUJBREFOQmdrcWhraUc5dzBCQVFFRkFBU0NCS2N3",
    "Z2dTakFnRUFBb0lCQVFDN1ZKVFV0OVVzOGNL",
    "Qe0=",
];

fn pem() -> String {
    let label = "PRIVATE KEY";
    format!(
        "-----BEGIN {label}-----\n{}\n-----END {label}-----\n",
        PEM_BODY.join("\n")
    )
}

/// `check` prints the key as one text, then line by line, then as JSON, and
/// fails with a message that holds it indented.
const LEAKY_CHECK: &str = r##"use value
use log
use json

fn check(params: Value) -> Result[CheckResult, string] {
    let key = ""
    if let Some(v) = params.get("value") {
        if let Some(s) = v.as_string() { key = s }
    }
    println("whole:\n" + key)
    let message = "bad key:"
    for line in key.split("\n") {
        if line.len() >= 8 {
            println("  line=" + line)
            log::warn(line)
            message = message + "\n    " + line
        }
    }
    println("json=" + json::to_string(params))
    println("ordinary text")
    Err(message)
}

fn apply(params: Value) -> Result[ApplyResult, string] {
    Ok(ApplyResult::Success)
}
"##;

#[test]
fn a_printed_pem_key_is_masked_in_every_output() {
    let pem = pem();
    let dir = fixture(&format!(
        "    db_password = secret(\"{}\")",
        pem.replace('\n', "\\n")
    ));
    std::fs::write(
        dir.path().join("pkgs/probe/resources/echo.jrh"),
        LEAKY_CHECK,
    )
    .unwrap();
    encrypt(dir.path());
    let env = pw(dir.path());

    for flags in [&[][..], &["--json", "--events-ndjson"][..]] {
        let log = dir.path().join(format!("run-{}.ndjson", flags.len()));
        let mut args = vec!["check", ".", "p", "--log-file", log.to_str().unwrap()];
        args.extend(flags);
        let (code, stdout, stderr) = run_env(dir.path(), &args, &with_pw(&env));
        assert_eq!(code, 1, "{stdout}{stderr}");
        let logged = read(&log);

        // The script ran and every output carries its text.
        for output in [&stderr, &logged] {
            assert!(output.contains("line=***"), "{flags:?}: {output}");
            assert!(output.contains("ordinary text"), "{flags:?}: {output}");
        }
        assert!(stdout.contains("bad key:"), "{flags:?}: {stdout}");
        assert!(logged.contains("bad key:"), "{flags:?}: {logged}");
        if !flags.is_empty() {
            assert!(stderr.contains("step_finished"), "{stderr}");
            assert!(stderr.contains("bad key:"), "{stderr}");
        }

        for (name, output) in [("stdout", &stdout), ("stderr", &stderr), ("log", &logged)] {
            for line in pem.lines() {
                assert!(
                    !output.contains(line),
                    "{flags:?}: {name} leaked `{line}`:\n{output}"
                );
            }
        }
    }
}

#[test]
fn generated_docs_never_carry_a_blob() {
    let dir = plain_fixture();
    encrypt(dir.path());
    let out = dir.path().join("docs");
    let env = pw(dir.path());
    // `docs` shells out to `wcl`, which may not be installed; the emitted
    // source is written first either way.
    let _ = run_env(
        dir.path(),
        &["docs", ".", out.to_str().unwrap()],
        &with_pw(&env),
    );
    let emitted = out.join("_weave_docs.wcl");
    if let Ok(src) = std::fs::read_to_string(&emitted) {
        assert!(!src.contains(SECRET), "{src}");
        assert!(!src.contains("CWENC1."), "docs published the blob:\n{src}");
        assert!(src.contains("secret(…)"), "{src}");
    }
}

// ------------------------------------------------------------ decrypt/rekey

#[test]
fn decrypt_round_trips_back_to_the_original_source() {
    let dir = plain_fixture();
    let before = playbook_src(dir.path());
    encrypt(dir.path());
    let (code, stdout, stderr) = run_env(
        dir.path(),
        &["secrets", "decrypt", "."],
        &[("CONFIG_WEAVE_PASSWORD", PW)],
    );
    assert_eq!(code, 0, "{stdout}{stderr}");
    assert_eq!(playbook_src(dir.path()), before);
}

#[test]
fn decrypt_refuses_a_wrong_password() {
    let dir = plain_fixture();
    let encrypted = encrypt(dir.path());
    let (code, _, stderr) = run_env(
        dir.path(),
        &["secrets", "decrypt", "."],
        &[("CONFIG_WEAVE_PASSWORD", PW2)],
    );
    assert_eq!(code, 2, "{stderr}");
    assert!(stderr.contains("wrong password"), "{stderr}");
    assert_eq!(
        playbook_src(dir.path()),
        encrypted,
        "a failed decrypt wrote anyway"
    );
}

#[test]
fn rekey_swaps_the_password() {
    let dir = plain_fixture();
    encrypt(dir.path());

    let (code, stdout, stderr) = run_env(
        dir.path(),
        &["secrets", "rekey", "."],
        &[
            ("CONFIG_WEAVE_PASSWORD", PW),
            ("CONFIG_WEAVE_NEW_PASSWORD", PW2),
        ],
    );
    assert_eq!(code, 0, "{stdout}{stderr}");
    assert!(stdout.contains("re-encrypted 1"), "{stdout}");

    // Old password no longer works, new one does.
    let (code, _, _) = run_env(
        dir.path(),
        &["check", ".", "p"],
        &[("CONFIG_WEAVE_PASSWORD", PW)],
    );
    assert_ne!(code, 0, "the old password still decrypts after a rekey");

    let (code, stdout, stderr) = run_env(
        dir.path(),
        &["apply", ".", "p"],
        &[("CONFIG_WEAVE_PASSWORD", PW2)],
    );
    assert_eq!(code, 0, "{stdout}{stderr}");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("out.txt")).unwrap(),
        SECRET
    );
}

#[test]
fn rekey_also_sweeps_up_a_still_plaintext_value() {
    let dir = plain_fixture();
    encrypt(dir.path());
    let src = playbook_src(dir.path()).replace(
        "  }\n\n  play",
        "    api_token = secret(\"tok-abcdefgh\")\n  }\n\n  play",
    );
    std::fs::write(dir.path().join("playbook.wcl"), src).unwrap();

    let (code, stdout, stderr) = run_env(
        dir.path(),
        &["secrets", "rekey", "."],
        &[
            ("CONFIG_WEAVE_PASSWORD", PW),
            ("CONFIG_WEAVE_NEW_PASSWORD", PW2),
        ],
    );
    assert_eq!(code, 0, "{stdout}{stderr}");
    assert!(stdout.contains("re-encrypted 2"), "{stdout}");
    let after = playbook_src(dir.path());
    assert!(!after.contains("tok-abcdefgh"), "{after}");
    assert_eq!(after.matches("secret(\"CWENC1.").count(), 2, "{after}");
}

#[test]
fn rekey_without_a_new_password_is_an_error() {
    let dir = plain_fixture();
    encrypt(dir.path());
    let (code, _, stderr) = run_env(
        dir.path(),
        &["secrets", "rekey", "."],
        &[("CONFIG_WEAVE_PASSWORD", PW)],
    );
    assert_eq!(code, 2, "{stderr}");
    assert!(stderr.contains("CONFIG_WEAVE_NEW_PASSWORD"), "{stderr}");
    assert!(stderr.contains("--new-password-file"), "{stderr}");
}

#[test]
fn secrets_commands_work_on_a_playbook_that_does_not_validate() {
    // `secrets encrypt` must not be blocked by the very error it clears,
    // so it reads the raw source rather than loading the model.
    let dir = plain_fixture();
    let src = playbook_src(dir.path())
        .replace(r#"resource = "probe.echo""#, r#"resource = "probe.nope""#);
    std::fs::write(dir.path().join("playbook.wcl"), src).unwrap();

    let (code, _, _) = run_env(
        dir.path(),
        &["validate", "."],
        &[("CONFIG_WEAVE_PASSWORD", PW)],
    );
    assert_eq!(code, 2, "the fixture should not validate");

    let after = encrypt(dir.path());
    assert!(!after.contains(SECRET), "{after}");
}

// ---------------------------------------------------- --secret-var-file

/// A value a caller marks secret through `--secret-var-file` joins the
/// redaction set: it reaches the resource intact but is scrubbed from the
/// log file, the run report and the event stream, inside longer strings
/// too. The same value through `--var-file` is not.
#[test]
fn a_secret_var_file_value_is_scrubbed_everywhere() {
    let dir = fixture("    db_password = \"placeholder\"");
    let vars = dir.path().join("vars.wcl");
    std::fs::write(&vars, format!("db_password = \"{SECRET}\"\n")).unwrap();
    let log = dir.path().join("run.ndjson");

    for (flag, secret) in [("--var-file", false), ("--secret-var-file", true)] {
        let _ = std::fs::remove_file(&log);
        let _ = std::fs::remove_file(dir.path().join("out.txt"));
        let (code, stdout, stderr) = run_in(
            dir.path(),
            &[
                "apply",
                ".",
                "p",
                "--json",
                "--events-ndjson",
                flag,
                vars.to_str().unwrap(),
                "--log-file",
                log.to_str().unwrap(),
            ],
        );
        assert_eq!(code, 0, "{stdout}{stderr}");
        // The resource got the real value either way.
        let written = std::fs::read_to_string(dir.path().join("out.txt")).unwrap();
        assert_eq!(written, SECRET);

        let logged = std::fs::read_to_string(&log).unwrap();
        let seen = |text: &str| text.contains(SECRET);
        if secret {
            assert!(!seen(&logged), "{flag} leaked into the log:\n{logged}");
            assert!(logged.contains("echo saw value=***"), "{logged}");
            assert!(!seen(&stdout), "{flag} leaked into the report:\n{stdout}");
            assert!(!seen(&stderr), "{flag} leaked into events:\n{stderr}");
        } else {
            assert!(seen(&logged), "--var-file is not secret:\n{logged}");
        }
    }
}

#[test]
fn var_files_reject_non_fields_without_quoting_values() {
    let dir = fixture("    db_password = \"placeholder\"");
    let source = format!(
        "db_password = \"{SECRET}\"\nvars {{ a = \"{SECRET}\" }}\n\nlet b = \"{SECRET}\"\n"
    );
    std::fs::write(dir.path().join("vars.wcl"), source).unwrap();
    for flag in ["--var-file", "--secret-var-file"] {
        let (code, stdout, stderr) = run_in(dir.path(), &["check", ".", "p", flag, "vars.wcl"]);
        assert_eq!(code, 2, "{flag}: {stdout}{stderr}");
        let (block, binding) = if flag == "--var-file" {
            ("block 'vars'", "let binding 'b'")
        } else {
            ("block", "let binding")
        };
        for (line, item) in [(2, block), (4, binding)] {
            let expected = format!("vars.wcl:{line}: unexpected {item}, expected name = value");
            assert!(stderr.contains(&expected), "{stderr}");
        }
        assert!(stderr.contains("name = value"), "{stderr}");
        assert!(!stdout.contains(SECRET) && !stderr.contains(SECRET));
    }
}

#[test]
fn secret_var_file_does_not_echo_parts_of_an_unquoted_value() {
    let dir = fixture("    db_password = \"placeholder\"");
    for (value, location) in [
        ("orchid meadow willow", "1: unexpected block"),
        ("orchid\nmeadow", "2: unexpected block"),
        ("orchid meadow:willow", "1: unexpected block"),
        ("orchid\nmeadow: \n  | 42 |", "2: unexpected table"),
    ] {
        let source = format!("db_password = {value}\n");
        std::fs::write(dir.path().join("vars.wcl"), source).unwrap();
        let (code, stdout, stderr) = run_in(
            dir.path(),
            &["check", ".", "p", "--secret-var-file", "vars.wcl"],
        );
        assert_eq!(code, 2, "{stdout}{stderr}");
        let expected = format!("vars.wcl:{location}, expected name = value");
        assert!(stderr.contains(&expected), "expected {expected}: {stderr}");
        for word in ["orchid", "meadow", "willow"] {
            assert!(!stdout.contains(word) && !stderr.contains(word));
        }
    }
}

#[test]
fn a_broken_secret_var_file_does_not_quote_its_values() {
    let dir = fixture("    db_password = \"placeholder\"");
    let vars = dir.path().join("vars.wcl");
    std::fs::write(&vars, format!("db_password = \"{SECRET}\n")).unwrap();
    let (code, stdout, stderr) = run_in(
        dir.path(),
        &[
            "check",
            ".",
            "p",
            "--secret-var-file",
            vars.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 2, "{stdout}{stderr}");
    assert!(!stderr.contains(SECRET), "{stderr}");
    assert!(stderr.contains("not shown"), "{stderr}");
}

#[test]
fn a_name_in_both_var_files_is_refused() {
    let dir = fixture("    db_password = \"placeholder\"");
    let plain = dir.path().join("plain.wcl");
    let secret = dir.path().join("secret.wcl");
    std::fs::write(&plain, "db_password = \"plain-value\"\n").unwrap();
    std::fs::write(&secret, format!("db_password = \"{SECRET}\"\n")).unwrap();
    let (code, stdout, stderr) = run_in(
        dir.path(),
        &[
            "check",
            ".",
            "p",
            "--var-file",
            plain.to_str().unwrap(),
            "--secret-var-file",
            secret.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 2, "{stdout}{stderr}");
    assert!(
        stderr.contains("set by both --var-file and --secret-var-file"),
        "{stderr}"
    );
}

// ------------------------------------------------------- imported files

/// How the playbook reaches the file that holds the secret.
#[derive(Clone, Copy, Debug)]
enum Reach {
    /// `playbook.wcl` imports it.
    Direct,
    /// `playbook.wcl` imports a file that imports it.
    Nested,
}

const REACHES: [Reach; 2] = [Reach::Direct, Reach::Nested];

/// A playbook with no `secret()` of its own: the step takes `shared_pw`,
/// which an imported file declares. Returns the path of that file.
fn import_fixture(reach: Reach, value: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = fixture("    unrelated = \"public\"");
    let src = playbook_src(dir.path()).replace("value = db_password", "value = shared_pw");
    let (import, file) = match reach {
        Reach::Direct => ("common.wcl", dir.path().join("common.wcl")),
        Reach::Nested => {
            let conf = dir.path().join("conf");
            std::fs::create_dir_all(conf.join("deep")).unwrap();
            std::fs::write(conf.join("middle.wcl"), "import \"deep/keys.wcl\"\n").unwrap();
            ("./conf/middle.wcl", conf.join("deep/keys.wcl"))
        }
    };
    std::fs::write(
        dir.path().join("playbook.wcl"),
        format!("import \"{import}\"\n{src}"),
    )
    .unwrap();
    std::fs::write(&file, shared_let(value)).unwrap();
    (dir, file)
}

fn shared_let(value: &str) -> String {
    format!("// Shared by every play.\nlet   shared_pw = {value}\n")
}

fn plain_import_fixture(reach: Reach) -> (tempfile::TempDir, PathBuf) {
    import_fixture(reach, &format!("secret(\"{SECRET}\")"))
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

fn file_name(path: &Path) -> &str {
    path.file_name().unwrap().to_str().unwrap()
}

fn secrets_cmd(dir: &Path, action: &str, env: &[(&str, &str)]) -> (i32, String, String) {
    run_env(dir, &["secrets", action, "."], env)
}

#[test]
fn validate_rejects_an_unencrypted_secret_in_an_import() {
    for reach in REACHES {
        let (dir, file) = plain_import_fixture(reach);
        let (code, _, stderr) = run_in(dir.path(), &["validate", "."]);
        assert_eq!(code, 2, "{reach:?}: {stderr}");
        assert!(stderr.contains("has not been encrypted yet"), "{stderr}");
        assert!(stderr.contains(file_name(&file)), "{stderr}");
        assert!(
            stderr.contains("validation failed with 1 error"),
            "{stderr}"
        );
    }
}

#[test]
fn apply_never_runs_with_an_unencrypted_secret_in_an_import() {
    for reach in REACHES {
        let (dir, _) = plain_import_fixture(reach);
        let (code, _, stderr) = run_in(dir.path(), &["apply", ".", "p"]);
        assert_eq!(code, 2, "{reach:?}: {stderr}");
        assert!(stderr.contains("has not been encrypted yet"), "{stderr}");
        assert!(
            !dir.path().join("out.txt").exists(),
            "{reach:?}: a step ran"
        );
    }
}

#[test]
fn apply_decrypts_a_secret_in_an_import() {
    for reach in REACHES {
        let (dir, _) = plain_import_fixture(reach);
        let out = dir.path().join("out.txt");
        let (code, stdout, stderr) =
            secrets_cmd(dir.path(), "encrypt", &[("CONFIG_WEAVE_PASSWORD", PW)]);
        assert_eq!(code, 0, "{reach:?}: {stdout}{stderr}");

        let (code, _, stderr) = run_in(dir.path(), &["validate", "."]);
        assert_eq!(code, 0, "{reach:?}: validate needs no password: {stderr}");

        let (code, _, stderr) = run_in(dir.path(), &["apply", ".", "p"]);
        assert_eq!(code, 2, "{reach:?}: {stderr}");
        assert!(stderr.contains("CONFIG_WEAVE_PASSWORD"), "{stderr}");
        assert!(!out.exists(), "{reach:?}: a step ran with no password");

        let (code, _, stderr) = run_env(
            dir.path(),
            &["apply", ".", "p"],
            &[("CONFIG_WEAVE_PASSWORD", PW2)],
        );
        assert_eq!(code, 2, "{reach:?}: {stderr}");
        assert!(stderr.contains("wrong password"), "{stderr}");
        assert!(!out.exists(), "{reach:?}: a step ran on a wrong password");

        let log = dir.path().join("run.ndjson");
        let (code, stdout, stderr) = run_env(
            dir.path(),
            &["apply", ".", "p", "--log-file", log.to_str().unwrap()],
            &[("CONFIG_WEAVE_PASSWORD", PW)],
        );
        assert_eq!(code, 0, "{reach:?}: {stdout}{stderr}");
        assert_eq!(read(&out), SECRET, "{reach:?}");
        let logged = read(&log);
        assert!(logged.contains("echo saw value=***"), "{logged}");
        assert!(!logged.contains(SECRET), "{reach:?}: leaked:\n{logged}");
    }
}

#[test]
fn secrets_encrypt_and_decrypt_rewrite_an_import_in_place() {
    for reach in REACHES {
        let (dir, file) = plain_import_fixture(reach);
        let playbook = playbook_src(dir.path());
        let before = read(&file);
        let env = [("CONFIG_WEAVE_PASSWORD", PW)];

        let (code, stdout, stderr) = secrets_cmd(dir.path(), "encrypt", &env);
        assert_eq!(code, 0, "{reach:?}: {stdout}{stderr}");
        assert!(stdout.contains("encrypted 1 secret(s)"), "{stdout}");
        assert!(stdout.contains(file_name(&file)), "{stdout}");
        let encrypted = read(&file);
        assert!(!encrypted.contains(SECRET), "{encrypted}");
        assert!(
            encrypted.starts_with("// Shared by every play.\nlet   shared_pw = secret(\"CWENC1."),
            "{encrypted}"
        );
        assert_eq!(playbook_src(dir.path()), playbook, "nothing to change here");

        // A second pass proves the password and writes nothing.
        let (code, stdout, _) = secrets_cmd(dir.path(), "encrypt", &env);
        assert_eq!(code, 0);
        assert!(stdout.contains("password verified"), "{stdout}");
        assert_eq!(read(&file), encrypted);

        let (code, _, stderr) =
            secrets_cmd(dir.path(), "decrypt", &[("CONFIG_WEAVE_PASSWORD", PW2)]);
        assert_eq!(code, 2, "{reach:?}: {stderr}");
        assert_eq!(read(&file), encrypted);

        let (code, stdout, stderr) = secrets_cmd(dir.path(), "decrypt", &env);
        assert_eq!(code, 0, "{reach:?}: {stdout}{stderr}");
        assert!(stdout.contains("decrypted 1 secret(s)"), "{stdout}");
        assert_eq!(read(&file), before);
    }
}

#[test]
fn secrets_rekey_reaches_an_import() {
    for reach in REACHES {
        let (dir, file) = plain_import_fixture(reach);
        let (code, _, stderr) =
            secrets_cmd(dir.path(), "encrypt", &[("CONFIG_WEAVE_PASSWORD", PW)]);
        assert_eq!(code, 0, "{reach:?}: {stderr}");
        let old = read(&file);

        let (code, stdout, stderr) = secrets_cmd(
            dir.path(),
            "rekey",
            &[
                ("CONFIG_WEAVE_PASSWORD", PW),
                ("CONFIG_WEAVE_NEW_PASSWORD", PW2),
            ],
        );
        assert_eq!(code, 0, "{reach:?}: {stdout}{stderr}");
        assert!(stdout.contains("re-encrypted 1"), "{stdout}");
        assert_ne!(read(&file), old);

        let (code, _, _) = run_env(
            dir.path(),
            &["check", ".", "p"],
            &[("CONFIG_WEAVE_PASSWORD", PW)],
        );
        assert_eq!(code, 2, "{reach:?}: the old password still works");
        let (code, stdout, stderr) = run_env(
            dir.path(),
            &["apply", ".", "p"],
            &[("CONFIG_WEAVE_PASSWORD", PW2)],
        );
        assert_eq!(code, 0, "{reach:?}: {stdout}{stderr}");
        assert_eq!(read(&dir.path().join("out.txt")), SECRET);
    }
}

/// The playbook and its imports share one password and one salt, and a
/// refused command changes none of them.
#[test]
fn a_playbook_and_its_imports_are_one_set_of_secrets() {
    let (dir, file) = plain_import_fixture(Reach::Nested);
    let src = playbook_src(dir.path()).replace(
        "unrelated = \"public\"",
        "unrelated = secret(\"tok-abcdefgh\")",
    );
    std::fs::write(dir.path().join("playbook.wcl"), src).unwrap();
    encrypt(dir.path());

    let salt = |s: &str| {
        let at = s.find("CWENC1.").unwrap() + "CWENC1.".len();
        s[at..].split('.').next().unwrap().to_string()
    };
    assert_eq!(salt(&playbook_src(dir.path())), salt(&read(&file)));

    // A new value in the import cannot come in under another password.
    let grown = read(&file) + "let more = secret(\"another-one\")\n";
    std::fs::write(&file, &grown).unwrap();
    let playbook = playbook_src(dir.path());
    let (code, _, stderr) = secrets_cmd(dir.path(), "encrypt", &[("CONFIG_WEAVE_PASSWORD", PW2)]);
    assert_eq!(code, 2, "{stderr}");
    assert_eq!(read(&file), grown);

    let (code, stdout, stderr) = secrets_cmd(
        dir.path(),
        "rekey",
        &[
            ("CONFIG_WEAVE_PASSWORD", PW),
            ("CONFIG_WEAVE_NEW_PASSWORD", PW2),
        ],
    );
    assert_eq!(code, 0, "{stdout}{stderr}");
    assert_ne!(playbook_src(dir.path()), playbook);
    assert_eq!(read(&file).matches("secret(\"CWENC1.").count(), 2);
    assert_eq!(salt(&playbook_src(dir.path())), salt(&read(&file)));
}

#[test]
fn a_pattern_import_and_a_file_imported_twice_are_scanned() {
    let (dir, _) = import_fixture(Reach::Direct, "secret(\"first-secret\")");
    let conf = dir.path().join("conf");
    std::fs::create_dir_all(&conf).unwrap();
    std::fs::write(conf.join("a.wcl"), "let a_pw = secret(\"second-secret\")\n").unwrap();
    std::fs::write(conf.join("b.wcl"), "import \"../common.wcl\"\n").unwrap();
    let src = format!("import \"./conf/*.wcl\"\n{}", playbook_src(dir.path()));
    std::fs::write(dir.path().join("playbook.wcl"), src).unwrap();

    encrypt(dir.path());
    for (file, plain) in [
        (conf.join("a.wcl"), "second-secret"),
        (dir.path().join("common.wcl"), "first-secret"),
    ] {
        let text = read(&file);
        assert!(!text.contains(plain), "{text}");
        assert_eq!(text.matches("secret(\"CWENC1.").count(), 1, "{text}");
    }
    let env = pw(dir.path());
    let (code, stdout, stderr) = run_env(dir.path(), &["apply", ".", "p"], &with_pw(&env));
    assert_eq!(code, 0, "{stdout}{stderr}");
    assert_eq!(read(&dir.path().join("out.txt")), "first-secret");
}

#[test]
fn an_import_inside_a_block_is_scanned() {
    let dir = fixture("    unrelated = \"public\"");
    let src = playbook_src(dir.path()).replace("value = db_password", "import \"props.wcl\"");
    std::fs::write(dir.path().join("playbook.wcl"), src).unwrap();
    let props = dir.path().join("props.wcl");
    std::fs::write(&props, format!("value = secret(\"{SECRET}\")\n")).unwrap();

    let (code, _, stderr) = run_in(dir.path(), &["apply", ".", "p"]);
    assert_eq!(code, 2, "{stderr}");
    assert!(stderr.contains("has not been encrypted yet"), "{stderr}");

    encrypt(dir.path());
    assert!(!read(&props).contains(SECRET));
    let env = pw(dir.path());
    let (code, stdout, stderr) = run_env(dir.path(), &["apply", ".", "p"], &with_pw(&env));
    assert_eq!(code, 0, "{stdout}{stderr}");
    assert_eq!(read(&dir.path().join("out.txt")), SECRET);
}

#[test]
fn secrets_commands_write_nothing_when_an_import_cannot_be_read() {
    let (dir, file) = plain_import_fixture(Reach::Direct);
    let before = read(&file);
    let src = format!("import \"missing.wcl\"\n{}", playbook_src(dir.path()));
    std::fs::write(dir.path().join("playbook.wcl"), src).unwrap();
    let (code, stdout, stderr) =
        secrets_cmd(dir.path(), "encrypt", &[("CONFIG_WEAVE_PASSWORD", PW)]);
    assert_eq!(code, 2, "{stdout}{stderr}");
    assert!(stderr.contains("missing.wcl"), "{stderr}");
    assert_eq!(read(&file), before);
}

#[test]
fn secret_is_rejected_in_a_file_that_a_package_imports() {
    let dir = fixture("    db_password = \"public\"");
    let pkg = dir.path().join("pkgs/probe");
    let src = read(&pkg.join("package.wcl"));
    std::fs::write(
        pkg.join("package.wcl"),
        format!("import \"shared.wcl\"\n{src}"),
    )
    .unwrap();
    std::fs::write(pkg.join("shared.wcl"), "let k = secret(\"CWENC1.a.b.c\")\n").unwrap();
    let (code, _, stderr) = run_in(dir.path(), &["validate", "."]);
    assert_eq!(code, 2, "{stderr}");
    assert!(stderr.contains("secret() is not allowed here"), "{stderr}");
    assert!(stderr.contains("shared.wcl"), "{stderr}");
}

// ------------------------------------------- fields read while locked

/// The loader reads these before a run has the password, so a secret in
/// one of them can never have its value there. It used to be `""`.
#[test]
fn a_secret_in_a_field_read_before_the_password_is_an_error() {
    for (from, to) in [
        (
            "description = \"one step\"",
            "description = secret(\"CWENC1.a.b.c\")",
        ),
        (
            "description = \"one step\"",
            "description = $\"x ${secret(\"CWENC1.a.b.c\")}\"",
        ),
        ("step \"s\" {", "step $\"s${secret(\"CWENC1.a.b.c\")}\" {"),
        (
            "  play \"p\" {",
            r#"  composite "c" {
    description = "has a default"
    arg "pw" {
      description = "the password"
      type = "string"
      default = secret("CWENC1.a.b.c")
    }
    step "inner" {
      description = "writes it"
      resource = "probe.echo"
      properties {
        path = "/nonexistent/out"
        value = args.pw
      }
    }
  }

  play "p" {"#,
        ),
    ] {
        let dir = fixture("    db_password = \"public\"");
        let src = playbook_src(dir.path());
        let changed = src.replacen(from, to, 1);
        assert_ne!(src, changed, "the fixture has no `{from}`");
        std::fs::write(dir.path().join("playbook.wcl"), changed).unwrap();
        let (code, _, stderr) = run_in(dir.path(), &["validate", "."]);
        assert_eq!(code, 2, "{to}: {stderr}");
        // The report wraps long messages at the width of the terminal.
        let words: Vec<&str> = stderr.split_whitespace().filter(|w| *w != "│").collect();
        assert!(
            words
                .join(" ")
                .contains("read before the secrets are unlocked"),
            "{stderr}"
        );
        assert!(
            stderr.contains("validation failed with 1 error"),
            "{stderr}"
        );
    }
}

/// A secret written straight into a property is still type-checked as the
/// string it always is, with no password.
#[test]
fn a_secret_for_a_number_parameter_fails_validation() {
    let dir = fixture("    db_password = \"public\"");
    let pkg = dir.path().join("pkgs/probe/package.wcl");
    let at = read(&pkg).rfind("type = \"string\"").unwrap();
    let mut manifest = read(&pkg);
    manifest.replace_range(at..at + "type = \"string\"".len(), "type = \"int\"");
    std::fs::write(&pkg, manifest).unwrap();
    let src =
        playbook_src(dir.path()).replace("value = db_password", "value = secret(\"CWENC1.a.b.c\")");
    std::fs::write(dir.path().join("playbook.wcl"), src).unwrap();
    let (code, _, stderr) = run_in(dir.path(), &["validate", "."]);
    assert_eq!(code, 2, "{stderr}");
    assert!(stderr.contains("expects int"), "{stderr}");
}

// ---------------------------------------------------------- file rights

/// Run `action` on a playbook and an import that both hold a secret.
#[cfg(unix)]
fn rewrite_both(dir: &Path, action: &str) {
    let env = [
        ("CONFIG_WEAVE_PASSWORD", PW),
        ("CONFIG_WEAVE_NEW_PASSWORD", PW2),
    ];
    let env = if action == "rekey" {
        &env[..]
    } else {
        &env[..1]
    };
    let (code, stdout, stderr) = secrets_cmd(dir, action, env);
    assert_eq!(code, 0, "{action}: {stdout}{stderr}");
}

/// A playbook with a `secret()` of its own that imports another one.
/// Returns the directory and both files.
#[cfg(unix)]
fn two_secret_files() -> (tempfile::TempDir, [PathBuf; 2]) {
    let (dir, import) = plain_import_fixture(Reach::Direct);
    let playbook = dir.path().join("playbook.wcl");
    let src = read(&playbook).replace("\"public\"", "secret(\"another-password\")");
    std::fs::write(&playbook, src).unwrap();
    (dir, [playbook, import])
}

#[cfg(unix)]
#[test]
fn secrets_commands_keep_the_mode_of_each_file() {
    use std::os::unix::fs::PermissionsExt;
    for mode in [0o600, 0o640] {
        let (dir, files) = two_secret_files();
        for file in &files {
            std::fs::set_permissions(file, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        for action in ["encrypt", "rekey", "encrypt", "decrypt"] {
            // The rekey left the values under the second password.
            if action == "encrypt" && read(&files[0]).contains("CWENC1") {
                let (code, _, stderr) =
                    secrets_cmd(dir.path(), "decrypt", &[("CONFIG_WEAVE_PASSWORD", PW2)]);
                assert_eq!(code, 0, "{stderr}");
            }
            let before = files.each_ref().map(|f| read(f));
            rewrite_both(dir.path(), action);
            for (file, before) in files.iter().zip(before) {
                assert_ne!(read(file), before, "{action} did not rewrite the file");
                let got = std::fs::metadata(file).unwrap().permissions().mode() & 0o7777;
                assert_eq!(got, mode, "{action} {}: {got:o}", file.display());
            }
        }
    }
}

/// A link planted at a name that can be guessed must not receive the
/// plaintext.
#[cfg(unix)]
#[test]
fn decrypt_does_not_write_through_a_planted_temp_file() {
    let dir = plain_fixture();
    encrypt(dir.path());
    let victim = dir.path().join("victim");
    std::fs::write(&victim, "untouched").unwrap();
    std::os::unix::fs::symlink(&victim, dir.path().join("playbook.wcl.weave-tmp")).unwrap();
    rewrite_both(dir.path(), "decrypt");
    assert_eq!(read(&victim), "untouched");
    let playbook = dir.path().join("playbook.wcl");
    assert!(std::fs::symlink_metadata(&playbook).unwrap().is_file());
    assert!(read(&playbook).contains(SECRET));
}
