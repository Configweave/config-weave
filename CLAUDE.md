# config-weave

Follow [AGENTS.md](AGENTS.md) for branches, pull requests, commit subjects,
validation and releases.

## Project purpose

**config-weave** is a single-binary Rust configuration management tool
driven by WCL playbooks and wscript check/apply scripts. Read
[the PRD](docs/PRD.md) first for design and scope.

## Status

v1 complete: all seven PRD milestones (M1–M7) implemented and tested —
validation pipeline, sequential + parallel execution with concurrency
classes, full host API (Linux + Windows modules), three output modes with
NDJSON file logging, and authoring/docs (`wscripti`, `init`, `docs`).
Post-v1: `config-weave test` (the testlab, `src/testlab/`) runs package
convergence tests in disposable vmlab instances (shelling out to the
`vmlab` CLI) — a `test` block declares either `image` (an OCI
ref, run as a vmlab container: linux, seconds) or `template` (a vmlab
template ref, run as a full VM: linux or windows, real init, reboots).
vmlab is the only backend; the docker/podman one was removed 2026-07-26.
Plus a three-run idempotence protocol, `just test-lab` for the
vmlab-gated suite, and `just test-lab-vm` for a full-VM smoke. `config-weave docs` renders a static
wdoc site from the playbook/package metadata (emits `_weave_docs.wcl`,
shells out to `wcl wdoc build`; `--serve` hands off to `wcl wdoc serve`)
— the sibling `../config-weave-pkgs` stdlib repo uses it for its package
docs. The DocJson pipeline (structural package/playbook extraction and
AST-preserving round-tripping) lives in the `docjson/` crate
(`weave-docjson`), re-exported through `src/model/mod.rs`.
A web GUI (`weave-server`) and CI/CD daemon (`config-weave-pipeline`)
were built and later removed to refocus on the CLI — see git history
before 2026-07 for that code.
`config-weave secrets` (`src/secrets/`) encrypts values in place: an
author writes `secret("plaintext")` anywhere an expression is legal,
`secrets encrypt|decrypt|rekey` rewrites the call's byte span in
`playbook.wcl` and every file it imports (Argon2id +
XChaCha20-Poly1305, `CWENC1` blobs), and check/apply/test decrypt
with a password from `$CONFIG_WEAVE_PASSWORD` / `--password-stdin` /
`--password-file`. An un-encrypted `secret()` fails validation;
decrypted values are scrubbed from all output, as are the values of a
caller-supplied `--secret-var-file`.
A **composite** is a named, parameterised block of steps declared in a
package or a playbook and invoked from a step like a resource. Its `arg`
declarations bind into the body bare and as `args.name`; the loader
expands an invocation statically into a synthetic container of real steps,
so the DAG, planner and every report shape see ordinary steps
(`container/…/invocation/inner`). A body sees only its own arguments.
The **built-in `weave` package** ships inside the binary (`src/builtin/`,
reserved name): `weave.execute` pairs a guard script (exit 0 = already
converged) with an action, and the re-check enforces convergence;
`weave.execute_once` runs a script once per host and records it under
`/var/lib/config-weave/once/` (Windows: `HKLM\Software\config-weave\Once`,
override with `$CONFIG_WEAVE_STATE_DIR`) — the only persistent state
config-weave owns, a deliberate PRD §17 exception scoped as a migration
aid; the `weave.command` probe waits until a shell script exits 0.
`docs/notes.md` records the bindings for all three.
A **probe** is a declared readiness script (`fn ready(params: Value) ->
bool`) in a package or a playbook; a **wait step** names one with
`wait_for` instead of `resource` and needs a `timeout` (`interval`
defaults to 30s; minutes are `min`, never `m`). `check` runs the probe
once and never waits; `apply` polls it. Wait steps run off the `--jobs`
pool, are always `parallel`, are drained by `global` steps, and are
cancelled when the run halts — a deliberate PRD §9 exception recorded in
`docs/adr/0002-probes-and-wait-steps.md`; the wait-step code is
`src/engine/wait.rs`.
`config-weave pkg` (`src/pkgrepo/`) installs packages from git repos:
`pkgs/repo.wcl` records registered repos + installed packages with
their source commit; add/remove/update/search plus `pkg repo
add/remove/list` shell out to the `git` binary (private repos work via
ambient credentials), caching shallow clones in `.repo-cache/`.
`docs/notes.md` records how the PRD's illustrative
sketches were bound to the real WCL and wscript APIs, plus the testlab's
bindings — read it before changing the vocabulary,
the variable scheme, the host API surface, or the test protocol.

## Layout

Binary crate per PRD §14: `model/` (WCL loading + schema validation),
`engine/` (gatherers, DAG scheduler, worker pool, lifecycle), `hostapi/`
(wscript host modules; Windows impls behind cfg), `comdispatch/` (IDispatch +
VARIANT marshalling), `docsgen`, `scaffold` (wscripti/init), `vocab/` (the
embedded WCL schema served as system imports).

`wcl_lang`, `wscript` and `wscript-std` are **GitHub git dependencies**, not
sibling path deps — declared once in `[workspace.dependencies]` so the CLI and
`docjson/` cannot disagree about which `wcl_lang` they build against.
`wcl_lang` is pinned to a release tag in `Cargo.toml`; bump it by editing the
tag. `wscript` tracks `main`, pinned by `Cargo.lock`; bump it deliberately with
`cargo update -p wscript`. A build needs no sibling checkout.
For local development across repositories, put git URL overrides in a
`[patch]` section of `.cargo/config.toml` and exclude that file locally
from Git.

## Development conventions

Use `just build` for a debug build. Include tests for changed behavior
and update the relevant reference docs when changing a public interface.

- For a built-in resource, declare it in `src/builtin/package.wcl`, implement
  `check` and `apply` in a script alongside it and add the script to
  `SCRIPTS` in `src/builtin.rs`. Follow `src/builtin/execute.ws` for the
  result types. The engine checks convergence again after applying.
- For a wscript host module, implement `module()` under `src/hostapi/`,
  declare the module in `src/hostapi/mod.rs` and register it in
  `base_context()`. Register the same API on every platform so validation
  and generated `.wscripti` files agree. Gate platform-specific implementations
  with `cfg` and return a runtime error on unsupported platforms.

## Agent skills

### Issue tracker

Issues live in GitHub Issues on `Configweave/config-weave`, driven via the `gh`
CLI. See `docs/agents/issue-tracker.md`.

### Triage labels

The five canonical triage roles, each label string equal to its name. See
`docs/agents/triage-labels.md`.

### Domain docs

Single-context: `CONTEXT.md` and `docs/adr/` at the repo root, created lazily.
See `docs/agents/domain.md`.
