//! Authoring support (PRD §13): `jrhi` dumps the host API as a `.jrhi`
//! interface file plus a starter `jarrah.toml`; `init` scaffolds a working
//! skeleton playbook so the new-playbook path is init → edit → validate →
//! check.

use std::path::Path;

use jarrah::core::file_names::{MANIFEST, OLD_MANIFEST};

use crate::diag::Diag;

/// The interface file that `jrhi` writes.
pub const INTERFACE: &str = "weave.jrhi";
/// Its name before the rename of the language.
const OLD_INTERFACE: &str = "weave.wscripti";

/// `config-weave jrhi [outdir]`: emit the complete host API interface
/// (all modules, both platforms, CheckResult/ApplyResult, ComObject,
/// CmdOutput, …) and a starter jarrah.toml referencing it.
///
/// A manifest with the old name stays as it is and gets no second one beside
/// it. The message that comes back then says what to rename.
pub fn jrhi(outdir: &Path) -> Result<Option<String>, Diag> {
    std::fs::create_dir_all(outdir)
        .map_err(|e| Diag::bare(format!("cannot create {}: {e}", outdir.display())))?;
    let ctx = crate::hostapi::context();
    let interface = outdir.join(INTERFACE);
    ctx.write_interface(&interface)
        .map_err(|e| Diag::bare(format!("cannot write {}: {e}", interface.display())))?;

    // Don't clobber an existing manifest; authors may have customised it.
    let manifest = outdir.join(MANIFEST);
    if manifest.exists() {
        return Ok(None);
    }
    let old = outdir.join(OLD_MANIFEST);
    if old.exists() {
        return Ok(Some(format!(
            "`{}` has an old name and was not changed; rename it to `{MANIFEST}`, write \
             `{INTERFACE}` for `{OLD_INTERFACE}` in its `interfaces`, and delete `{OLD_INTERFACE}`",
            old.display()
        )));
    }
    std::fs::write(&manifest, format!("interfaces = [\"{INTERFACE}\"]\n"))
        .map_err(|e| Diag::bare(format!("cannot write {}: {e}", manifest.display())))?;
    Ok(None)
}

/// `config-weave init <dir>`: scaffold a skeleton playbook. The message that
/// can come back is the one of [`jrhi`].
pub fn init(dir: &Path) -> Result<Option<String>, Diag> {
    if dir.join("playbook.wcl").exists() {
        return Err(Diag::bare(format!(
            "{} already contains a playbook.wcl",
            dir.display()
        )));
    }
    let write = |rel: &str, content: &str| -> Result<(), Diag> {
        let path = dir.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| Diag::bare(format!("cannot create {}: {e}", parent.display())))?;
        }
        std::fs::write(&path, content)
            .map_err(|e| Diag::bare(format!("cannot write {}: {e}", path.display())))
    };

    write("playbook.wcl", PLAYBOOK)?;
    write("pkgs/example/package.wcl", PACKAGE)?;
    write("pkgs/example/resources/file_present.jrh", RESOURCE)?;
    write("pkgs/example/gatherers/os_info.jrh", GATHERER)?;
    write("pkgs/example/tests/greeting_verify.jrh", VERIFY)?;
    write("lib/README.md", LIB_README)?;
    write("pkgs/example/lib/README.md", LIB_README)?;
    // `config-weave pkg` clones package repos here.
    write(".gitignore", ".repo-cache/\n")?;

    // Authoring support: the LSP and `jarrah check` pick these up.
    jrhi(dir)
}

pub(crate) const PLAYBOOK: &str = r#"playbook "My Playbook" {
  description = "Describe what this playbook converges"
  version = "0.1.0"

  gather "os" {
    description = "Operating system facts"
    from = "example.os_info"
  }

  vars {
    work_root = "/tmp/my-playbook"
    greeting_file = $"${work_root}/hello.txt"
  }

  // A composite bundles several steps behind one name, and is invoked
  // from a step exactly like a resource. Its `arg` declarations bind
  // inside the body as `args.dir` — and bare, as `who` below. Prefer the
  // `args.` spelling: a property field shadows a bare name of its own, so
  // `path = path` would refer to itself.
  //
  // Declared here it is local to this playbook; move the same block into a
  // package.wcl and it becomes shareable, referenced as `pkg.name`.
  composite "greeting_pair" {
    description = "Write a matching hello and goodbye into one directory"

    arg "dir" {
      description = "Directory to write both files into"
      type = "string"
      required = true
    }
    arg "who" {
      description = "Who to address"
      type = "string"
      default = "world"
    }

    step "hello" {
      description = "Write the greeting"
      resource = "example.file_present"
      properties {
        path = $"${args.dir}/pair-hello.txt"
        content = $"hello ${who}"
      }
    }

    step "goodbye" {
      description = "Write the farewell, after the greeting"
      resource = "example.file_present"
      requires = ["hello"]
      properties {
        path = $"${args.dir}/pair-goodbye.txt"
        content = $"goodbye ${who}"
      }
    }
  }

  play "baseline" {
    description = "A starter play with one step"

    step "greeting" {
      description = "Ensure the greeting file exists"
      resource = "example.file_present"
      condition = os.family != "plan9"
      properties {
        path = greeting_file
        content = "hello from config-weave"
      }
    }

    // Invoking a composite reports one row per step inside it, named
    // `pair/hello` and `pair/goodbye`.
    step "pair" {
      description = "Write the greeting pair"
      resource = "greeting_pair"
      requires = ["greeting"]
      properties {
        dir = work_root
        who = "config-weave"
      }
    }
  }
}
"#;

pub(crate) const PACKAGE: &str = r#"package "example" {
  description = "Example package scaffolded by config-weave init"

  gatherer "os_info" {
    description = "Report basic operating system facts"
    script = "gatherers/os_info.jrh"
    returns "family"  { description = "OS family (linux, windows, macos)" type = "string" }
    returns "name"    { description = "OS name" type = "string" }
    returns "version" { description = "OS version" type = "string" }
    returns "arch"    { description = "CPU architecture" type = "string" }
    returns "cpus"    { description = "Logical CPU count" type = "int" }
  }

  resource "file_present" {
    description = "Ensure a file exists with the given content"
    script = "resources/file_present.jrh"
    concurrency = "parallel"

    param "path" {
      description = "Absolute path of the file"
      type = "string"
      required = true
    }
    param "content" {
      description = "Desired file content"
      type = "string"
      default = ""
    }
    // A `symbol` param may enumerate its legal values with `symbol`
    // blocks. Declaring any closes the set: validation rejects anything
    // else, and the generated docs list the values. Declaring none leaves
    // the param open to any token.
    param "ensure" {
      description = "Desired state of the file"
      type = "symbol"
      default = :present

      symbol "present" { description = "Create the file and converge its content" }
      symbol "absent"  { description = "Remove the file if it exists" }
    }
  }

  // Run with `config-weave test <playbook-dir>` (needs vmlab). `image`
  // runs the test in a container built from an OCI image; swap it for
  // `template = "x86_64/ubuntu-24.04"` when the test needs a real init
  // system, its own kernel, a reboot, or a windows guest. Steps default
  // to expect = "converge": check reports not_configured, apply
  // succeeds, and a second apply proves idempotence. Other expectations:
  // already_configured, error, skip, reboot_required. The optional
  // verify script runs inside the instance for custom assertions.
  test "greeting_converges" {
    description = "file_present creates the greeting file and is idempotent"
    image = "debian:12"
    verify = "tests/greeting_verify.jrh"

    step "greet" {
      description = "Create the greeting file"
      resource = "file_present"
      properties {
        path = "/tmp/my-playbook/hello.txt"
        content = "hello from config-weave"
      }
    }
  }
}
"#;

pub(crate) const RESOURCE: &str = r#"use value
use fs
use path
use log

fn param_str(params: Value, key: string, fallback: string) -> string {
    if let Some(v) = params.get(key) {
        if let Some(s) = v.as_string() {
            return s
        }
    }
    fallback
}

// A `symbol` param arrives as a plain string: `ensure = :absent` in the
// playbook reaches the script as "absent".
fn check(params: Value) -> Result[CheckResult, string] {
    let p = param_str(params, "path", "")
    if p == "" {
        return Err("missing 'path' parameter")
    }
    if param_str(params, "ensure", "present") == "absent" {
        if fs::exists(p) {
            return Ok(CheckResult::NotConfigured)
        }
        return Ok(CheckResult::AlreadyConfigured)
    }
    if !fs::exists(p) {
        return Ok(CheckResult::NotConfigured)
    }
    if fs::read(p)? == param_str(params, "content", "") {
        Ok(CheckResult::AlreadyConfigured)
    } else {
        Ok(CheckResult::NotConfigured)
    }
}

fn apply(params: Value) -> Result[ApplyResult, string] {
    let p = param_str(params, "path", "")
    if param_str(params, "ensure", "present") == "absent" {
        log::info("removing " + p)
        fs::delete(p)?
        return Ok(ApplyResult::Success)
    }
    log::info("writing " + p)
    fs::mkdir(path::parent(p))?
    fs::write(p, param_str(params, "content", ""))?
    Ok(ApplyResult::Success)
}
"#;

pub(crate) const GATHERER: &str = r#"use value
use sys

fn gather(params: Value) -> Value {
    Value::Map(#{
        "family": Value::String(sys::family()),
        "name": Value::String(sys::os_name()),
        "version": Value::String(sys::os_version()),
        "arch": Value::String(sys::arch()),
        "cpus": Value::Int(sys::cpu_count())
    })
}
"#;

pub(crate) const VERIFY: &str = r#"use value
use fs

// Custom test assertions, run inside the test container after the apply
// runs. `facts` holds the results of the test's gather checks (empty
// here). Returning Ok(false) or Err fails the test with the message.
fn verify(facts: Value) -> Result[bool, string] {
    Ok(fs::read("/tmp/my-playbook/hello.txt")? == "hello from config-weave")
}
"#;

const LIB_README: &str = "Shared Jarrah helpers live here (`*.jrh`). Import one from a resource\n\
or gatherer script by its file stem:\n\
\n\
    use helpers\n\
\n\
A package's own `lib/` is searched first, then the playbook's, so a\n\
package can shadow a playbook-wide helper. Path imports work too\n\
(`use \"./helpers.jrh\"`, relative to the importing script). Host API\n\
modules always win over a file, so `use fs` still means the host `fs`.\n";
