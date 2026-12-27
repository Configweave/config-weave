//! `fs::write` and its siblings as a script calls them: the replacement is
//! all or nothing, `mode` holds from the creation on, and a value that is
//! not a byte is refused.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

/// A playbook of one step whose apply runs `body`, with `path` bound to
/// `<root>/out/target`. Returns that path.
fn playbook(root: &Path, body: &str) -> std::path::PathBuf {
    std::fs::create_dir_all(root.join("out")).unwrap();
    let target = root.join("out/target");
    let pkg = root.join("pkgs/writer");
    std::fs::create_dir_all(pkg.join("resources")).unwrap();
    std::fs::write(
        root.join("playbook.wcl"),
        r#"playbook "Write" {
  description = "One write"
  version = "0.1.0"

  play "p" {
    description = "One write"
    step "write" {
      description = "Runs the body"
      resource = "writer.run"
    }
  }
}
"#,
    )
    .unwrap();
    std::fs::write(
        pkg.join("package.wcl"),
        r#"package "writer" {
  description = "Writes one file"

  resource "run" {
    description = "Runs the body"
    script = "resources/run.jrh"
  }
}
"#,
    )
    .unwrap();
    std::fs::write(
        pkg.join("resources/run.jrh"),
        format!(
            r#"use fs

fn check(params: Value) -> Result[CheckResult, string] {{
    Ok(CheckResult::NotConfigured)
}}

fn apply(params: Value) -> Result[ApplyResult, string] {{
    let path = "{}"
{body}
    Ok(ApplyResult::Success)
}}
"#,
            target.display()
        ),
    )
    .unwrap();
    target
}

/// Run `apply` after `setup` in one shell, and return its whole output.
fn apply(root: &Path, setup: &str) -> String {
    let out = Command::new("sh")
        .arg("-c")
        .arg(format!("{setup}\nexec \"$0\" apply . p"))
        .arg(env!("CARGO_BIN_EXE_config-weave"))
        .current_dir(root)
        .output()
        .unwrap();
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// The file size limit stops the write halfway, as a full disk does.
#[test]
fn a_write_that_fails_halfway_leaves_the_old_file() {
    let dir = tempfile::tempdir().unwrap();
    let target = playbook(
        dir.path(),
        r#"    let source = fs::read(path + ".source")?
    fs::write(path, source)?"#,
    );
    std::fs::write(&target, "old contents").unwrap();
    let source = dir.path().join("out/target.source");
    std::fs::write(&source, "x".repeat(1 << 20)).unwrap();

    let out = apply(dir.path(), "trap '' XFSZ; ulimit -f 64");
    assert!(out.contains("File too large"), "{out}");
    // Not assert_eq: a failure would print the whole new contents.
    let kept = std::fs::read_to_string(&target).unwrap() == "old contents";
    assert!(kept, "the old contents are gone: {out}");
    let left = std::fs::read_dir(dir.path().join("out")).unwrap().count();
    assert_eq!(left, 2, "no temporary file stays");
}

#[test]
fn a_new_file_gets_the_mode_option() {
    let dir = tempfile::tempdir().unwrap();
    let target = playbook(
        dir.path(),
        r#"    fs::write_with(path, "secret", Value::Map(#{"mode": Value::String("0600")}))?
    fs::write_bytes_with(path + ".bytes", [65], Value::Map(#{"mode": Value::Int(384)}))?"#,
    );
    let out = apply(dir.path(), "umask 022");
    for path in [target.clone(), target.with_extension("bytes")] {
        let meta = std::fs::metadata(&path).unwrap_or_else(|e| panic!("{e}: {out}"));
        assert_eq!(meta.permissions().mode() & 0o7777, 0o600, "{out}");
    }
}

#[test]
fn write_bytes_refuses_values_that_are_not_bytes() {
    for call in [
        "fs::write_bytes(path, [65, 256, 321])?",
        "fs::write_bytes_with(path, [65, 256, 321], Value::Null)?",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let target = playbook(dir.path(), &format!("    {call}"));
        std::fs::write(&target, "old").unwrap();
        let out = apply(dir.path(), "");
        assert!(out.contains("byte 1 is 256, outside 0..=255"), "{out}");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "old");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_write_that_never_follows_a_link_sets_mode_and_owner() {
    let dir = tempfile::tempdir().unwrap();
    // The relative path starts at the working directory, the playbook's.
    let target = playbook(
        dir.path(),
        r#"    let mine = fs::metadata("out")?.get("uid").unwrap()
    let opts = Value::Map(#{
        "follow_symlinks": Value::String("never"),
        "mode": Value::String("0600"),
        "owner": mine,
    })
    fs::write_with("out/target", "new", opts)?
    fs::write_bytes_with("out/target.bytes", [65], opts)?
    if let Err(e) = fs::write_with("link/target", "x", opts) { fs::write("out/error", e)? }"#,
    );
    std::fs::write(&target, "old").unwrap();
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).unwrap();
    std::os::unix::fs::symlink("out", dir.path().join("link")).unwrap();
    let out = apply(dir.path(), "umask 022");
    for (path, want) in [
        (target.clone(), "new"),
        (target.with_extension("bytes"), "A"),
    ] {
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{e}: {out}"));
        assert_eq!(text, want, "{out}");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o7777, 0o600, "{out}");
    }
    assert_eq!(
        std::fs::read_to_string(dir.path().join("out/error")).unwrap(),
        "cannot write link/target: link is a symlink and follow_symlinks is \"never\""
    );
}

/// As above for the default write: the size limit stops it halfway.
#[cfg(target_os = "linux")]
#[test]
fn a_failed_write_that_never_follows_a_link_leaves_the_old_file() {
    let dir = tempfile::tempdir().unwrap();
    let target = playbook(
        dir.path(),
        r#"    let source = fs::read(path + ".source")?
    let never = Value::Map(#{"follow_symlinks": Value::String("never")})
    fs::write_with("out/target", source, never)?"#,
    );
    std::fs::write(&target, "old contents").unwrap();
    std::fs::write(target.with_extension("source"), "x".repeat(1 << 20)).unwrap();
    let out = apply(dir.path(), "trap '' XFSZ; ulimit -f 64");
    assert!(out.contains("File too large"), "{out}");
    let kept = std::fs::read_to_string(&target).unwrap() == "old contents";
    assert!(kept, "the old contents are gone: {out}");
    let left = std::fs::read_dir(dir.path().join("out")).unwrap().count();
    assert_eq!(left, 2, "no temporary file stays");
}

#[test]
fn owner_needs_a_rule_for_links() {
    let dir = tempfile::tempdir().unwrap();
    let target = playbook(
        dir.path(),
        r#"    fs::write_with(path, "x", Value::Map(#{"owner": Value::Int(0)}))?"#,
    );
    let out = apply(dir.path(), "");
    assert!(
        out.contains("'owner' and 'group' need follow_symlinks"),
        "{out}"
    );
    assert!(!target.exists());
}
