# Implementation notes

Decisions made while binding the PRD to the real WCL and wscript APIs. The
PRD (docs/PRD.md) marks several syntax sketches as illustrative; this file
records the actual bindings.

## windows-rs gnu-target verification (PRD §2, M1 spike) — PASSED

A probe crate using `windows` 0.62 with features `Win32_System_Com`,
`Win32_System_Ole`, `Win32_System_Variant`, `Win32_System_Services`,
`Win32_System_Registry` — covering IDispatch + DISPATCH_* flags, VARIANT
VTs, SAFEARRAY functions, the Service Control Manager and the registry
APIs — **compiles and links to a .exe for `x86_64-pc-windows-gnu` via
`cross`** (Docker image provides the mingw toolchain; the local box lacks
`x86_64-w64-mingw32-dlltool`, so plain `cargo build` cannot link — use
`cross` as the PRD intends). The MSVC fallback is not needed.

One API drift note: `DISPATCH_METHOD` / `DISPATCH_PROPERTYGET` /
`DISPATCH_PROPERTYPUT` live in `Win32::System::Com` (not `::Ole`) in
windows 0.6x.

## WCL binding (PRD §4/§5 sketches → real WCL)

- The vocabulary ships as WCL **system imports** embedded in the binary
  (`import <weave/playbook.wcl>` / `<weave/package.wcl>` /
  `<weave/repo.wcl>`), exactly how wdoc ships its stdlib. The engine
  appends the import line at the *end* of user sources, so user spans
  are untouched and authors never write import lines.
- `pkgs/repo.wcl` (`<weave/repo.wcl>`, PRD §17's "config-weave fetch")
  is **tooling metadata, not playbook semantics**: `repo` blocks list
  registered git package repos, `package` blocks record installed
  packages with source repo + exact commit. The model loader never
  reads it (`load_packages` skips non-dir entries under `pkgs/`); only
  `config-weave pkg` does, which shells out to the `git` binary
  (ambient credentials → private repos work) and caches shallow clones
  under `{playbook}/.repo-cache/<repo>`. The file is regenerated from
  structs on every pkg command — hand edits to values survive, comments
  do not. `pkg add` and `pkg update` copy into `pkgs/.weave-pkg-<name>`
  and swap by rename, and `repo.wcl` is saved for each package: when the
  copy or the save fails, the old files are put back. The staging folder
  is beside the package so the rename stays on one filesystem, and
  `load_packages` skips it, because a killed run can leave it behind. A
  symlink in a package is resolved first: inside the checkout it is copied
  as what it points to, outside it (or in `.git`, whose config can hold
  credentials) the package is refused.
- `var x = expr` (PRD sketch) became a `vars { x = expr }` block.
- `params schema { version: string { … } }` (PRD sketch) became
  `param "version" { type = "string" … }` blocks; coarse types are
  `string|int|float|bool|list|map|symbol|duration`. §8 validation behaviour is
  engine-side and unchanged from the PRD contract. `symbol` is for
  enumerated tokens (the `ensure = :present|:absent` idiom): WCL symbols
  and strings both convert to the same script-side string, so scripts see
  `"present"` for `default = :present`. Because the two spellings are
  indistinguishable after conversion, validation enforces the `:symbol`
  form at the source: `ensure = "absent"` is an error telling you to write
  `:absent`. `is_symbol_literal` in the loader is the only place the
  distinction survives, so every path that checks a symbol property has to
  carry it — which is why `StaticPair` records `symbol_literal`. A value
  that only resolves at run time (from a variable) cannot be checked this
  way; the set membership still is.
- A symbol param may enumerate its legal values with `symbol "name" {
  description }` child blocks. Declaring any *closes* the set: the
  declared `default`, every step `properties` / gather `params` value,
  and every value that only resolves at run time (from a variable) are
  checked against it, and the generated resource/gatherer pages list the
  values under a "Symbol values" heading. Declaring none leaves the param
  open to any token, which is what every symbol param did before the
  blocks existed — so the feature is opt-in and adding it broke no
  existing package. Only `symbol` params may enumerate; the blocks are an
  error on any other coarse type. Symbols name themselves in their
  WCL-spellable form (`symbol "on_demand"`, not `"on-demand"` — the lexer
  stops a `:symbol` at `[A-Za-z0-9_]`), and a script that needs the
  hyphenated spelling translates it itself.
- Step `properties = { … }` became a `properties { … }` child block;
  gather `params = { … }` likewise a `params { … }` block.
- Gatherers document their gathered value with `returns "key" {
  description type }` child blocks (same coarse types as params). Mostly
  documentation metadata: the docs render a Returns table, and the engine
  does not check that a gathered map carries these keys, or only these
  (gathered maps may legitimately carry dynamic ones).
  A key declared `type = "symbol"` is the exception, and is *typed*: its
  value binds into the variable space as a real `Value::Symbol` (via
  `convert::dyn_to_wcl_returns`, which the gather phase uses in place of
  `dyn_to_wcl`), and its declared set is enforced against what the script
  actually returned. So `init_system` declares `returns "init" { type =
  "symbol" symbol "systemd" { … } … }`, the script keeps emitting the bare
  token `"systemd"` (the leading `:` is a WCL-source spelling, not a script
  one), and a playbook writes `condition = init.init == :systemd`.
  The asymmetry this buys is deliberate but sharp-edged: WCL's `values_eq`
  says `Symbol("systemd") != Utf8("systemd")`, so comparing a symbol fact
  against `"systemd"` is silently *false* rather than an error, and
  interpolation renders `:systemd` rather than `systemd`. Test `expect`
  blocks are checked for the `:symbol` spelling and for set membership
  (`check_expect_static`) precisely so the string form can't be copied into
  a test and quietly stop matching. Only top-level keys are typed —
  `returns` documents one level, so nested maps stay plain data.
- A `duration` param is written as a bare WCL unit literal (`max_age =
  30min`, suffixes `ns|us|ms|s|min|h|d` — note WCL spells minutes `min`,
  since `m` is metres in `std.Distance`) and reaches scripts as a plain
  `Int` of **nanoseconds**, `std.Duration`'s own base unit. The quoted
  spelling is a type error: hand-rolled `"30m"` parsing inside scripts is
  exactly what the unit type exists to delete.
  Getting there needed one addition to WCL. A unit literal resolves against
  a *declared* type, and `properties` / `params` are `@schemaless`, so
  plain `Field::value()` can only report `UnitWithoutType` for them.
  `@schemaless` turns out to suppress only WCL's *membership* check, not
  type resolution — but with no declared field there is no type to resolve
  against either, and no public API hands back the unresolved
  `Value::PendingUnit`. So WCL gained `Field::value_typed(type_fqn)`, a
  thin public wrapper over the existing `coerce_value_to_type` that
  resolves against a caller-supplied type and ignores the schema's.
  `convert::field_value_dyn` is the single choke point that uses it: it
  retries an `UnitWithoutType` failure against `std.Duration` and reports
  the *original* error if that fails too, so `max_age = 4GiB` complains
  about the unit rather than about a coarse type. Every site that reads a
  property or param field goes through it. The one exception is a param's
  own `default`, which the vocab declares `utf8?` — a duration literal
  there is coerced against `utf8` and fails before the retry could fire, so
  `load_params` consults the already-parsed coarse type and calls
  `value_typed` directly.
- Variables (gatherer results, declared vars, `--var`/`--var-file`
  overrides) bind by generating an in-memory system import
  `<weave/vars.wcl>` containing `let` declarations. Gatherer results are
  injected through an `Environment` builtin (`__weave_var`), so any value
  shape round-trips without literal serialization. Conditions and
  properties evaluate lazily against that scope at run time.
- `validate` finds unknown names by opening the documents as a run does,
  with each gathered name bound to a `__weave_var` that fails with a known
  text (`VarStore::without_facts`, `vars::is_pending`). WCL's own scoping
  then decides what is unresolved. Evaluation stops at the first name
  without a value, so an expression that stops there is also walked in the
  syntax tree (`engine/names.rs`). The walk reports only a name that nothing
  can bind. It treats every field, child kind and schema field of the
  enclosing blocks as bound, so a typo that is also one of those names is
  left to the planner. A missing *key* (`facts.versoin`) is not an unknown
  name: only the gatherer knows its keys.
- This check is a stage of `validate` alone. `check` and `apply` evaluate
  only their own play, with the overrides that belong to it, so a name that
  another play or a skipped step needs does not stop them.
- WCL's block check flags unknown fields but not missing ones, so the
  loader enforces required fields (including the PRD's mandatory
  `description`s) from each block schema's `effective_fields()`.

## Encrypted values (`secret("…")` — post-v1 extension)

Password-encrypted values live **in** `playbook.wcl` and the files it
imports, encrypted in place by a CLI command. Bindings fixed here:

- **A builtin, not a block.** `secret("…")` is a WCL `Environment`
  builtin registered next to `__weave_var`, so it works anywhere an
  expression does — a `vars` entry, step `properties`, gather `params`, a
  `condition` — with **no vocabulary change**. That also means DocJson
  round-trips it for free: `inspect_ast` classifies a call as
  `Val::Expr(source)` and `emit` re-parses it, so `docjson/` needed no
  managed-kind entry. A dedicated `secret "name" { … }` block was the
  alternative and would have been simpler to validate, but it would have
  confined secrets to named variables.
- **Every imported file counts.** WCL splices an imported file into the
  document, so a `secret()` in one evaluates like any other. Validation,
  unlocking and `secrets encrypt|decrypt|rekey` take their files from one
  walker, `secrets::sources`, which follows quoted imports at any depth, at
  the top level or inside a block, and visits each file once by canonical
  path. It is syntactic, so it works on a playbook that does not validate.
  Paths are resolved by WCL itself: the walker opens a document that holds
  one import, with a loader that serves empty files, and reads
  `imported_paths()`, so patterns (`"./conf/*.wcl"`) agree with the run. A
  file that cannot be read or parsed stops the caller, because it could hold
  a secret. The rewrites stage every temp file before the first rename and
  put the old text back if a later rename fails: a rekey that stopped
  halfway would leave a playbook that no one password opens.
- **Two resolver modes.** `model::load`, and a run whose playbook has no
  secrets, register a *locked* builtin; a run with a password registers an
  *unlocked* one that decrypts. Evaluating a locked `secret()` is an error,
  never a stand-in value, so a call the scan missed stops the run instead of
  passing `""` to a resource. The loader treats that error in a property or
  param like an unresolved variable and defers it to run time, which keeps
  `validate` and `docs` password-free. The one exception is a value that is
  nothing but a `secret()` call: `static_value` type-checks it as a string.
  A field the loader keeps (a label, a `description`, an `arg` or `param`
  `default`) reports the error, because its value could never be right.
  Whether a value is actually encrypted is never decided by evaluation: that
  is a separate syntactic scan (`secrets::scan`) over the `parse_for_edit`
  AST, so the "not encrypted yet" error needs no key. A new `wcl_lang` AST
  variant must be reviewed in that walker, or it could hide a call site,
  which would be committed in the clear.
- **Blob format.** `CWENC1.<b64url salt>.<b64url nonce>.<b64url ct||tag>`,
  Argon2id (m=19456 KiB, t=2, p=1 — OWASP's minimum, deliberately light
  because derivation also runs in testlab containers) into
  XChaCha20-Poly1305. The version tag pins both primitives *and* their
  parameters; changing either means `CWENC2`. The AAD is the constant
  `config-weave/secret/v1`, **not** the variable's name: binding a blob to
  its name would turn "you renamed a variable" into an indistinguishable
  "wrong password", and an AEAD failure carries no detail to tell them
  apart. The salt is carried per blob but *reused across the playbook and its
  imports*, so one playbook derives one key however many secrets it has.
- **"Same password" is the AEAD, not a stored verifier.**
  `secrets encrypt` decrypts every already-encrypted value before writing
  anything; any failure aborts and points at `secrets rekey`. So a new
  secret can only be added by someone who can already read the ones in the
  playbook, and no separate salt/verifier header is needed. `rekey` decrypts
  with the old password, mints a fresh salt, and re-encrypts everything —
  sweeping up any still-plaintext calls in the same pass.
- **Splice, don't reformat.** The rewrite replaces the byte span of the
  whole `Expr::Call` (`Expr::Utf8` carries no span of its own, so the call
  is the smallest re-writable unit) and re-parses before writing.
  Deliberately *not* the `format::to_source` round-trip `docjson` uses:
  `wcl_lang` has no CST, so re-printing canonicalises the file (indentation,
  blank lines, one-liners) and `encrypt` would reformat a hand-authored
  playbook as a side effect of changing one string. Safety rails are
  `wcl set`'s: re-parse, then temp-file + rename.
- **A rewritten file keeps its rights.** The rename puts a new file in
  place, so `secrets::rights` first gives the temp file the owner, group,
  mode and POSIX ACL of the original (on Windows: its DACL, not its owner).
  The temp file has a random name, starts with mode 0600, and gets its text
  after its rights, because `decrypt` writes plaintext into it. When the
  owner or group cannot be kept (a user who is not root rewrites a file of
  another user), the command fails and changes no file.
- **Passwords: `$CONFIG_WEAVE_PASSWORD`, `--password-stdin`,
  `--password-file`** — exactly one, never a prompt. A missing password is
  always exit 2 so an automated run fails loudly instead of blocking on a
  terminal that isn't there. One trailing newline is stripped. A playbook
  with no `secret()` calls never asks. `rekey`'s new password comes from
  `--new-password-file` or `$CONFIG_WEAVE_NEW_PASSWORD`.
- **Verified up front.** A run decrypts every value before executing
  rather than leaving it to the evaluator. WCL is lazy, so a secret no step
  references is never evaluated — a wrong password would otherwise produce
  a clean, successful run and only bite later, when some other step began
  using the value. Doing it eagerly also warms the key cache and registers
  every plaintext with the redactor.
- **Playbook-only.** `secret()` in a `package.wcl`, or in a file one
  imports, is a validation error:
  packages are shared and distributed via git, so a package cannot hold a
  value encrypted under one playbook's password. That also covers `test`
  and `scenario` blocks, which live in packages and run in disposable
  instances with no password.
- **Redaction.** Decrypted plaintexts land in a process-global registry
  and are scrubbed to `***` at four choke points: `Diag` construction
  (`diag::finish` — the pre-existing leak vector, since a spanned
  diagnostic attaches the surrounding source), `hostapi::log::emit` (the
  single path for both `log::*` and redirected `print`), `StepReport`
  construction in `engine/run.rs` (step messages come straight from
  scripts), and the docs generator, which elides a blob to `secret(…)`.
  Values under 4 bytes are not registered — masking them would corrupt
  unrelated output more than it protects. A script can print a value in
  pieces, so `redact::forms` also registers the value without its
  surrounding whitespace, each trimmed line of a multi-line value, and the
  JSON, `{:?}` and single-quoted shell form of each. A line needs 8 bytes:
  a multi-line secret is often a whole file, whose short lines (`{`,
  `data:`) are ordinary text. A shorter line, such as the end of a PEM body,
  is masked only as part of the whole value, which is why redirected
  `print` scrubs its text before it splits it into lines. Other encodings
  (base64, hex, URL) and parts of a line are not recognised.
- **Unencrypted values in diagnostics.** The registry does not know a value
  that nobody encrypted yet, and the error that reports it quotes its line.
  `secrets::mask` replaces the string literals in every `secret()` call with
  `***` in the source text before `Diag` renders it, and moves the labels to
  match. It scans text rather than the AST, because a file that does not
  parse is quoted too. Line numbers stay right; a column after a masked
  value on the same line counts the mask, not the value. A `CWENC1` blob
  stays visible.
  A call that is not written correctly is masked as well: `secret('x')`,
  `secret(x)`, `secret "x"`. Where the end of the argument is not clear, the
  rest of the line is hidden, because too much hidden is better than too
  little; that also applies to text that only looks like a call. Every call
  is masked from its own start, so an earlier `secret(` in a string cannot
  shift the quotes of a later one. A message can name a word of such an
  argument (`found identifier '…'`), also when it points into another file:
  `secrets::sources` gives each file it reads to `mask::withhold`, and `Diag`
  replaces the quoted words with `***`. A bare `secret x` counts as a call
  only where an expression starts.

## Composites (post-v1 extension)

A `composite` is a named, parameterised block of steps declared in a
package or a playbook and invoked from a step's ordinary `resource` field
— the unit of reuse between "one resource" and "copy-paste five steps".
Bindings fixed here:

- **Expansion is static, and happens in the loader.** The body declares
  its steps, so nothing about the set of steps depends on the host. The
  loader turns an invocation into a synthetic `PlayItem::Container` of
  real `Step`s, which is why the DAG, the planner, the scheduler, every
  report shape and the NDJSON feed needed no new concept: they only ever
  see ordinary steps in ordinary containers. An expanded step's
  `container_path` gains one segment per enclosing invocation, so a report
  path reads `container/…/invocation/inner`.
  `Step::frames` records the invocation chain, and — the trick that keeps
  it cheap — every scope the resolver and planner need derives from
  `container_path` and `frames.len()` together, because the last
  `frames.len()` segments of the path *are* the invocation names.
- **Declarations are `arg` blocks, not `param` blocks**, and the whole
  argument map binds as `args`. Both halves of that are forced. WCL puts
  a block's own kinds *and* its schema's field names in scope, and either
  shadows a `let` of the same name: with the declarations spelled `param`,
  `param.path` inside the body resolved against the declarations and came
  back `UnresolvedReference`, and the same happened with the schema field
  named `args`. Singular kind + plural map + a schema field called
  `declared_args` is the combination that leaves the binding readable.
  `SHADOWED_ARG_NAMES` in `model/load.rs` turns away argument names that
  would hit the same wall.
- **Arguments bind twice**: bare (`body`) and under the map
  (`args.body`). Prefer `args.` and say so in the docs — a property field
  shadows a bare outer variable of the same name, so the pass-through
  `properties { path = path }` is a self-reference cycle (the same edge
  recorded under "Host API decisions" below), while `args.path` always
  works.
- **A body sees only its own arguments.** Not gatherer results, not
  declared vars, not `--var` overrides. `VarStore::open_composite` starts
  from an empty store rather than `self` deliberately: a composite is a
  function, not a macro, and a fact it needs is passed in as a property.
  That is exactly what lets the same block be moved from a playbook into
  a package unchanged.
- **`requires` is scoped to match.** Inside a body a name reaches only a
  sibling of the same invocation, checked where the body is declared; from
  the playbook a name reaches only playbook-declared steps, so an inner
  step is not addressable from outside. Naming an invocation depends on
  *every* step it expanded into — "after the whole block". Playbook scope
  stays flat across containers, as it always was. `dag::resolve` is the
  one place these rules live.
- **The planner walks the chain, reopening documents.** A composite's
  properties live in the document that declared it, so `plan_step` walks
  the frames outward-in: frame 0's arguments come from the invoking step's
  block in the playbook document, then each composite's document is
  reopened with those arguments bound and the next frame's block read from
  it. Argument maps are memoized per invocation path, so a body of *n*
  steps reopens the declaring document *n* times but evaluates each
  invocation once. Nesting is capped at 8 and a cycle is rejected by name.
- **Composites and resources share one namespace.** A package may not
  declare both under one name; a step's `resource` field names either. An
  unqualified reference means a playbook-local composite from a playbook,
  and the *declaring package's own* namespace from inside a package body
  (matching what an unqualified test-step reference already meant).
- `step` is one schema shared with `test`, because WCL allows one type per
  block kind per namespace. The loader rejects the fields that belong only
  to the other: `expect` in a composite, `concurrency` in a test.

## Built-in resources (the `weave` package)

`weave` is a package config-weave carries in its own binary — reserved, so
a `pkgs/weave/` folder is rejected rather than allowed to shadow it.

- **It loads through the ordinary package path.** `ScriptSource` lets a
  resource's script come from memory instead of a file, and `Package.dir`
  is empty (`Package::is_builtin`). That was the whole cost: `validate`,
  `list`, `docs` and the run path work unchanged, and only the testlab's
  package-copying had to learn to skip a package with no directory. A
  `WeaveResolver::embedded` serves the shared `lib.jrh` to the built-ins
  and to nothing else.
- **`weave.execute` is the guarded escape hatch** the `command_run`
  question in `config-weave-pkgs-proposals.md` left open. Two scripts: a
  guard whose **exit status 0 means already converged**, and an action.
  The convergence contract then enforces itself for free — `run_lifecycle`
  re-runs the guard after the action, and a guard still unsatisfied fails
  the step with "apply claimed success but the re-check disagrees". That
  is the feature, not a side effect: it is what stops a fire-and-forget
  command passing as converged.
- Its concurrency class is `parallel` **deliberately**. A step may only
  tighten, never loosen, so defaulting to `exclusive` would permanently
  forbid running two unrelated scripts at once; a step that touches a
  shared lock declares `concurrency = "exclusive"` itself.
- Only `:bash` and `:powershell` (plus `:auto`) are offered, because those
  are the only script-body entry points the `shell` host module has. Unix
  truncates an exit status to 0–255, so `reboot_on` can only see the
  four-digit installer codes on Windows.
- **`weave.execute_once` owns the project's only persistent state**, and
  is a documented exception to PRD §17's "deliberately stateless". It
  exists to let a playbook adopt a pile of existing shell scripts without
  rewriting them all first; every script converted to a real resource, or
  to `weave.execute` with a genuine guard, is one less that needs it.
  - The record lives at `/var/lib/config-weave/once/<id>` on Linux/macOS
    and in `HKLM\Software\config-weave\Once` on Windows.
    `$CONFIG_WEAVE_STATE_DIR` overrides the root on either platform and
    selects the file form on Windows too, which is what makes the resource
    testable without touching the real machine.
  - Before starting the script, `apply` tests a temporary write in the
    record directory or opens the registry key with write access. It
    recreates the directory if the script removed it.
  - It is keyed by `id` **alone**, never by the script's text: editing
    `run` does not run it again. That is the point of the resource rather
    than an oversight, so the record also stores a sha256 of what actually
    ran — forensics only, gating nothing.
  - `apply` writes the record *before* reporting `RebootRequired`, so the
    reboot cannot cause a second run.

## Execution semantics (PRD §9 interpretations)

- Steps left undispatched when a run halts get the report status
  **not run** (the PRD's six statuses describe executed steps only; a
  halted run still reports every step deterministically).
- In **check** mode, RebootRequired is an ordinary report status and does
  not halt (check is report-only; halting would gain nothing). Error
  still halts unless `--continue-on-error`. Exit code 3 is apply-only.
- In **apply** mode a plan that is certain to fail stops the run before the
  first step, with exit 1 and a full report. Certain means: an unknown name,
  or a step that also fails to plan with every gathered value left out. A
  failure that depends on a fact does not stop the run, because the fact can
  be missing until an earlier step installs what it describes. The next run
  then plans the step, and refusing to start would keep the earlier step
  from ever running. `--continue-on-error` runs the other steps, as it does
  for every error. `check` changes nothing and reports as before.
- In apply mode a dependency that errored or did not run blocks its
  dependents (`not run` with a message); a *skipped* dependency does not —
  `requires` is ordering, not a success demand.
- `--var-file` files are flat `name = value` collections parsed without a
  document schema. Expressions evaluate standalone (they cannot reference
  other variables). Any other top-level item, including a `vars` block or
  a `let` binding, rejects the whole file. Each error names the file, line
  and unexpected item.
- `--secret-var-file` (issue #13, for vmlab's `secret = true` variables)
  loads exactly like `--var-file`, at the same precedence (`Origin::VarFile`).
  Every string and number leaf of every value is registered with
  `secrets::redact` before anything runs, so it is scrubbed at the same
  choke points as a decrypted `secret()`: diagnostics, the script log/print
  bridge (and so `--log-file`), step reports and events. Map keys are names
  and stay visible; values under `redact`'s 4-byte minimum are not
  masked. A name in both var files is an error rather than a precedence
  rule, because either file could be the one meant. For unexpected items,
  errors show only the file, line and item kind. Other load failures report
  only a count because a parse or evaluation diagnostic can quote the secret.
- `--var KEY=VALUE` parses VALUE as a WCL expression when possible
  (`--var count=3` is an int), falling back to a plain string. A KEY that
  is neither in `vars` nor a `gather` label gives a warning, not an error:
  the value still binds, and a playbook may read a name it does not declare.
  With `--events-ndjson` the warning is a `warning` event, so that stderr
  stays one JSON object per line. The names of a var file are not checked,
  because one file can serve several playbooks.
- Gather params must evaluate before variables resolve, so they may
  reference `--var`/`--var-file` overrides but not gatherer results or
  declared vars that depend on them.
- There is no "apply always" mode, decided 2026-10-20. A resource whose
  check always returns NotConfigured fails the post-apply re-check, and
  that is intended: the re-check and the testlab's three-run idempotence
  protocol are what make "converged" mean something. A resource that wants
  force semantics detects drift instead, or takes a revision param the
  author bumps to request a re-apply (the `password_revision` pattern in
  config-weave-pkgs). Neither a resource flag that skips the re-check nor
  an "applied, unverifiable" ApplyResult was added. Revisit only for a
  resource that can detect neither drift nor a revision.

## Lock groups (post-v1 extension to PRD §5's concurrency classes)

- A resource may declare `lock = "<name>"`. `exclusive` is per resource
  type, which cannot cover two resources contending for one external lock
  (apk's database behind `package` and `cache_updated`; apt's behind
  `package`, `cache_updated` and `hold`). A lock group serialises every
  resource naming it, across types.
- **Lock names are scoped to the declaring package.** The key is
  `(package, lock)`. A lock describes contention the package author knows
  about inside their own package; a global namespace would let two
  unrelated packages that happen to pick the same name (`db`) serialise
  each other, and no package could reason about its locks without knowing
  every other package installed. A lock genuinely shared between packages
  is a cross-package design problem a name collision should not solve.
- **It composes with the class**, it does not replace it: a step dispatches
  only when its class allows *and* its lock is free. Gating is the same
  `continue` in the scheduler's in-order scan as `exclusive`, so a step
  waiting on a lock is passed over and later ready steps still dispatch
  (no head-of-line blocking), and the ready-queue order is unchanged. A
  lock is released when its step's `Done` arrives, every dispatched step
  sends one, and a `global` step waits for `in_flight == 0` so it never
  starts while a lock is held — no deadlock. A sequential play
  (`parallel = false`, one worker) never has two steps in flight, so locks
  are inert there.
- **A lock belongs to the resource; a step cannot set one.** Tightening a
  step's class covers the playbook-side race. A composite's inner steps
  keep their template's `package`/`resource` after expansion, so they pick
  up the lock of the resource they name — an unqualified reference inside a
  package body resolves to that package, hence that package's lock scope.
  The built-in `weave` resources declare no lock.
- An empty lock name is a validation error.

## Probes and wait steps (post-v1 extension)

A playbook can wait for something it does not own (a database, an API, a
file another host writes) before continuing. A **probe** is a declared
readiness check; a **wait step** names one with `wait_for` instead of
`resource` and polls it until it is ready or the step's `timeout` passes.
The decision and the rejected alternatives are ADR 0002
(`docs/adr/0002-probes-and-wait-steps.md`). Bindings fixed here:

- **Vocabulary.** `probe "name" { description, script, param … }` is legal
  in a package and directly under `playbook { }`. Its `param` blocks are
  the resource `param` shape, and a wait step's `properties` are validated
  against them by the same code as a resource step's, which is what makes
  a probe generic: one `net.http_ok` with a `url` param serves every wait.
  In a package, probes share the one namespace with resources and
  composites. A playbook-local probe is referenced by bare name and shares
  the bare-name namespace with playbook composites; its `script` is
  relative to the playbook directory and its `use` imports resolve against
  the playbook's `lib/`. `Playbook::probe(package, name)` addresses both,
  with an empty package meaning playbook-local (the `composite` scheme).
- **The step.** `resource` became optional in both `WeaveStep` and the
  shared `WeaveStepDecl`; `step_target` in `model/load.rs` demands exactly
  one of `resource` / `wait_for` and records `Step::kind`
  (`StepKind::Resource` / `StepKind::Wait`). The probe reference reuses
  `Step::package` / `Step::resource`, so `Step::target()` and every report
  shape need no new field: a wait step's report `resource` is the probe
  reference. Naming a probe with `resource =` (or the reverse) gets a hint
  pointing at the other field.
- **Wait-only fields** (`WAIT_FIELDS`): `timeout` (required), `interval`
  (default 30s), `fail_on_error` (default false). On a resource step any
  of them is a validation error. `interval`/`timeout` are typed
  `std.Duration` in the schema, so the units are WCL's: `min`, never `m`
  (`1m` fails in WCL itself with `'m' is not a unit of type
  'std.Duration'`). Both floors are 1s. A static value is range-checked by
  `check_wait_fields` at validate; a dynamic one (a var, `args.patience`)
  by `plan_wait`, through the same `wait::check_field`, so both report one
  message. `fail_on_error` is `@schemaless` like `condition`.
- **Test steps cannot wait.** `step` is one schema shared by `test` and
  `composite`, so the loader rejects `wait_for` and the wait fields on a
  test step. A test asserts convergence; the test's own `ready` command
  already covers waiting for the instance.
- **The `ready` contract.** A probe script exports exactly
  `fn ready(params: Value) -> bool` or `-> Result[bool, string]`, checked
  at validate like every other entry point (`CompiledProbe` in
  `engine/scripts.rs`). `true` = ready, `false` = not ready, `Err` or a VM
  fault = a probe error. Each attempt runs in a fresh VM
  (`call_ready` builds one per call), so a probe cannot carry state from
  one attempt to the next. A probe is a declared, compiled script rather
  than an inline expression on the step, so a typo fails `validate`
  instead of surfacing hours into an apply.
- **Check never waits.** `wait::run` in check mode returns after one
  attempt: ready → `AlreadyConfigured`; not ready or a probe error →
  `NotConfigured` with `not ready; apply waits up to <timeout>` /
  `probe failed: <msg>; apply waits up to <timeout>`; a probe error under
  `fail_on_error` → `Error`. `check` stays a fast dry run.
- **Apply polls.** Ready on attempt 1 → `AlreadyConfigured`; ready later →
  `Configured` with `ready after <d> (<n> attempts)`; deadline passed →
  `Error` with `not ready after <d> (<n> attempts)`, plus `; last probe
  failed: <msg>` when the last attempt errored. A probe error counts as
  not ready unless `fail_on_error`, which fails at the first one. The last
  pause is cut to `deadline - now` so a final attempt lands on the
  deadline. Messages format durations with `wait::human` (`4m12s`), which
  is output only and not WCL syntax. No status was added; the existing
  set reads naturally, and `reboot_required` is never produced.
- **Off-pool scheduling.** `schedule` dispatches a `Plan::Wait` onto its
  own thread (`spawn_waiter`), never a `--jobs` worker, so `Done::worker`
  is `Option`. N waiters in a pool of N workers would otherwise block every
  resource step until one timed out. A waiter still increments
  `in_flight`, which gives the other rules for free: a `global` step's
  `in_flight == 0` barrier drains waiters, `global_running` holds new
  waiters back, and a sequential play (`parallel = false`, now passed to
  `schedule` as `sequential`) gates on `in_flight > 0` rather than on its
  single worker, since a waiter does not occupy that worker.
- **Always parallel.** A wait step accepts only `concurrency =
  "parallel"`, and a composite invocation's tightening skips wait steps in
  the body. A probe has no `concurrency` or `lock`. Holding an `exclusive`
  class or a lock for hours would stall every step that needs it.
- **Halt cancellation: an exception to PRD §9.** §9 says a halt lets
  in-flight steps finish, with no mid-flight cancellation, because killing
  a half-finished installer is worse than waiting. That still holds for
  resource steps. Wait steps are cancelled: the scheduler trips a shared
  `wait::Cancel` when the run halts (another step's Error without
  `--continue-on-error`, or RebootRequired in apply), every waiter wakes
  from its `Condvar` pause and reports `NotRun` with `wait cancelled after
  <d> because the run halted`. Cancelling between attempts mutates
  nothing, while letting a 3h wait run out would hold a halted run open for
  hours. A `ready` call already running is not interrupted; the cancel
  lands at the next pause. In apply, dependents of a wait step that errors
  or is cancelled are `not run`, as for any dependency.
- **Built-in probe `weave.command`** (`src/builtin/command.jrh`, sharing
  `lib.jrh` with the `execute` resources): `command` is run on every
  attempt, exit 0 = ready, any other exit = not ready. `shell`, `cwd`,
  `env` as for `weave.execute`. Its `timeout` property kills one attempt
  (a killed attempt is a probe error) and is distinct from the step's
  `timeout`, which bounds the whole wait. A script that cannot start (bad
  `cwd`, no interpreter) is a probe error, and so are exit 126 (not
  executable) and 127 (command not found): otherwise a typo in `command`
  reads as "not ready" and waits out the whole timeout with nothing naming
  the cause. PowerShell reports an unknown command as exit 1, so under
  `shell = :powershell` that case is still "not ready".
- **Output.** Events: `step_phase` with phase `waiting`, then
  `step_waiting` (`idx`, `name`, `attempt`, `elapsed_secs`,
  `timeout_secs`, `error`) after every unsuccessful attempt. The NDJSON
  file log gets a DEBUG `probe not ready` record per unsuccessful attempt
  (`step`, `probe`, `attempt`, `elapsed_secs`, `error`). Rich mode's live
  line shows `name (waiting, attempt 14, 7m of 3h)`. Probe errors are
  scrubbed of decrypted secrets before they reach an event, the log or a
  message. `list --json` gains a `probes` array (name, description,
  params) per package and at the top level, and a composite's step entry
  names `wait_for` instead of `resource` for a wait step.

## Host API decisions (PRD §7)

- `shell::run` splits its command with shell-words and executes the
  program **directly** (no shell interpretation); `bash`/`powershell` are
  the escape hatches when shell features are wanted. `powershell` tries
  `powershell` then `pwsh`, so it also works on Linux boxes with
  PowerShell Core.
- `CmdOutput.stdout`/`stderr` are read as bytes and decoded with
  `String::from_utf8_lossy` (streaming: per line). Windows PowerShell 5.1
  re-encodes native output to the OEM code page, and a strict decode turned
  one `é` into an empty stream. No raw-bytes field: no package needs one, and
  the streaming variant only holds decoded lines.
- One loop (`supervise` in `src/hostapi/shell.rs`) runs every command.
  Threads write stdin and read the pipes, and the calling thread watches the
  exit and the deadline. After the exit the pipes get 2s (`PIPE_GRACE`) to
  close. A daemon that inherited them holds them longer, so the call returns
  without it. The readers then go on reading and discarding, since a closed
  pipe would kill the daemon with SIGPIPE.
- A timeout kills the whole process group (`src/hostapi/procgroup.rs`; a job
  object on Windows, which the child joins just after its start). Only a
  command **with a timeout** gets a group: outside the terminal's foreground
  group a process cannot read from the terminal. Ctrl-C does not reach such a
  group either, so config-weave forwards SIGINT, SIGQUIT and SIGHUP to it
  before it dies from them. A process that calls `setsid` leaves the group
  and survives.
- `shell::bash` keeps the script off the command line too (any local user
  can read `/proc/<pid>/cmdline`, and Linux caps one argument at 128 KiB).
  The script goes to a 0600 file in a fresh 0700 temp dir, so the host needs
  a writable temp dir. bash runs `eval "$(<file)"`, the `sh` fallback runs
  `. file`. Measured on bash 5.2 and dash against `-c <script>`: exit codes,
  stdout, `$0`, line numbers and stdin match. Differences: bash names a
  syntax error `bash: eval:` instead of `bash: -c:` and traces with `++`
  under `set -x`, dash adds the file path to its messages, and a last command
  killed by a signal gives 128+n where the code was -1, since the shell no
  longer replaces itself with that command. `bash file` was rejected: it
  changes `$0` and puts the temp path into every error message. On Windows
  the bootstrap tries the path as Git's bash sees it, then as WSL does
  (`/mnt/c/…`). A config-weave that is killed leaves the file behind,
  readable by its own user only.
- `shell::powershell` keeps the script off the command line (secrets would
  show in the process list, event 4688 and EDR). It writes the script plus
  a trailer `if ($?) { exit 0 } else { exit 1 }` to `script.ps1` in a fresh
  temp dir (Unix 0700/0600; Windows relies on the per-user temp ACL) and
  runs `-Command ". ([scriptblock]::Create([IO.File]::ReadAllText('<path>')))"`,
  prefixed `$input | ` when the script names `$input`. Measured against
  `-Command <script>` on pwsh 7.4 this matches exit codes (explicit `exit`,
  failing last statement, throw, parse error), output and stdin; `-File`
  matched only with the trailer and is blocked by a GPO execution policy,
  and `-Command -` mis-parses multi-line input and costs `opts.stdin`.
  Re-measured on Windows PowerShell 5.1 and pwsh 7.4: exit codes match
  the old form in every case but one. A script-level `return` while `$?`
  is false — `try { Get-Service nope -ErrorAction Stop } catch { return }`
  — exited 1 under `-Command <script>` and exits **0** now, because
  `return` leaves the script block before the trailer runs. A script
  whose last statement is an empty `catch {}` after a caught error exits
  1 under both forms (ordinary `-Command` behaviour). Guard scripts
  (`weave.execute` checks, resource checks) must end with an explicit
  `exit 0`/`exit 1` and never rely on `return`; the author docs say so.
- The `data` module covers INI only; JSON, TOML and XML are wscript-std's
  `json`, `toml` and `xml` modules registered as-is (the PRD's "re-export,
  don't duplicate" note). `regex` is registered for the same reason: the
  alternative is `shell::run("grep …")`, which is a subprocess and
  platform-dependent. Two sharp edges worth knowing: every `regex`
  function takes **`(pattern, text)`** — the argument types are identical,
  so swapping them compiles and then silently never matches — and an
  invalid pattern is a *fault*, not an `Err`, surfacing as the step's
  Error status. `xml` maps elements to nested maps with attributes under
  `@attrs` and text under `#text`; mixed content concatenates into one
  `#text`, so a round trip moves text ahead of its sibling elements.
- The `template` module renders a Tera template string against a `vars`
  map on the target host: `template::render(template, vars) -> string`.
  Autoescape is **off** (config files, not HTML); a non-map `vars` (other
  than `Null`, treated as empty) errors. This is a deliberate reversal of
  the PRD §1 "no templating engine" non-goal — the host-side engine gives
  resources `{% for %}`/`{% if %}`/filters that WCL's `map`/`join` handles
  awkwardly. It backs `linux_files.template`; author template bodies as raw
  heredocs (`<<'TMPL'`) so WCL's own `$"…${}"` interpolation leaves Tera's
  `{{ }}`/`{% %}` untouched, and feed dynamic data through `vars`.
- wscript host functions have a fixed arity: no optional parameters and
  no overloading. Options are a required trailing `opts` argument that is
  `Null` (defaults) or a map, as in `shell::run` and `http::get`. Adding
  options to an existing function would break every caller, so it gets a
  `_with` sibling that takes the trailing `opts` and the original keeps
  its signature and default behaviour: `registry::read_with` and friends
  (`{view}`), `service::start_with` (`{timeout}`) / `stop_with`
  (`{timeout, stop_dependents}`). A function added new takes `opts` from
  the start (`registry::read_typed`, `registry::value_names`,
  `service::restart`). Unknown option keys are an `Err`, including
  `stop_dependents` on `start_with`.
- `http::get` and `http::post` default to a 60-second total `timeout`.
  `http::download` has no total deadline unless `timeout` is set per attempt.
  Its `idle_timeout` defaults to 60 seconds per DNS lookup, connection setup,
  network write or network read. Both options take seconds.
- `http::download` is atomic: it streams into `<dest>.part` beside `dest`,
  fsyncs, and renames onto `dest` only after the length, `size` and
  `sha256` checks pass (`rename` replaces on Linux and Windows). Any
  failure removes `.part` and leaves an existing `dest` alone; a stale
  `.part` from an earlier call is deleted, never resumed. It sends
  `Accept-Encoding: identity`, because ureq's default gzip decoding strips
  `Content-Length` and makes byte ranges meaningless. Its download-only
  opts (`idle_timeout`, `retries`, `size`, `sha256`) are unknown keys to `get`/`post`.
  Retried: ureq transport errors (Io, Timeout, HostNotFound,
  ConnectionFailed, Protocol, BodyStalled), 5xx, 429, a short body. Not
  retried: other statuses, an over-long body, a sha256 mismatch. Backoff
  1s doubling, capped at 30s. Resume happens only inside one call, only
  when the previous full response had `Accept-Ranges: bytes` and a
  `Content-Length`; it sends `Range` + `If-Range` (ETag, else
  Last-Modified) and keeps the bytes only on a `206` whose Content-Range
  starts at the offset, otherwise it restarts from byte 0. A body that is
  complete per the server but short of `size` restarts rather than
  resumes.
- `service` `stop_dependents` stops dependents in EnumDependentServicesW's
  order, not sorted: the SCM returns transitive dependents in reverse
  start order, which is the only safe stop order when dependents depend on
  each other. `restart` restarts the ones it stopped in the reverse of
  that. `service::dependents` sorts its result for determinism; it is for
  inspection, not for driving a stop order. Before touching a dependent
  it opens the service itself with stop rights, so a protected service
  (Windows Server 2025's `WinHttpAutoProxySvc` refuses SYSTEM) fails up
  front instead of leaving its dependents stopped. If stopping the service
  still fails, the dependents already stopped are started again, best
  effort, and the `Err` says which could not be.
- `registry::read_typed` returns `{kind, data}` with `kind` from `write`'s
  vocabulary (`sz`, `expand_sz`, `dword`, `qword`, `multi_sz`, `binary`,
  `none`), so a package can detect a value stored with the wrong kind.
  Binary data (REG_BINARY, REG_NONE) uses the `fs::read_bytes` shape, a
  list of byte ints. Any other type (REG_LINK, REG_RESOURCE_LIST, ...) is
  `{kind: "other", type, data}`: `type` is the REG_* number, `data` the raw
  bytes in the same list-of-ints shape. `other` is read-only: `write`
  rejects it, and `read`/`read_with` still return an `Err` for those types,
  since they have no kind field to carry the distinction.
- `registry` "absent" is decided by `codec::is_absent`: only
  ERROR_FILE_NOT_FOUND (2) and ERROR_PATH_NOT_FOUND (3) make `read`,
  `read_typed` return `None` or `key_exists` return `false`. Any other
  open or value-query failure (ERROR_ACCESS_DENIED, ...) is an `Err`
  naming the key and the Win32 error, so a check cannot mistake "cannot
  see" for "not configured" and an apply cannot then overwrite a key it
  was never allowed to read. `delete_value`/`delete_key` already failed on
  a missing key and are unchanged.
- `registry::value_names(key, opts)` lists a key's value names sorted
  case-insensitively (the registry's own comparison), so the order does
  not depend on how Windows stores them. The default value is `""`, the
  name `read`/`write` already use for it, and is listed only when set. A
  missing key is an `Err`, not an empty list: a list function has no
  `None` to carry "absent", and an empty list would make a mistyped key
  look like a key with no values. The name buffer is sized from
  RegQueryInfoKeyW's longest name and grown on ERROR_MORE_DATA (a value
  added mid-enumeration) up to the 16,383-unit name limit.
- `acl` (Windows only; Linux/macOS calls are `Err`, no POSIX ACLs) reads
  and sets the owner and DACL of files, directories and registry keys so
  packages stop paying 0.4-3 s per PowerShell `Get-Acl`/`Set-Acl`; a
  `__verify` run of `acl::read` on Server 2025 took 85 ms, process start
  included, against 2.3 s for `Get-Acl`. Three object functions, all
  taking `opts` from the start: `read(path, opts)`, `set(path, spec,
  opts)`, `diff(path, spec, opts) -> List[string]`, plus
  `lookup(principal)`. `opts` is `{target: file | registry, view}`; `view` reuses `registry::codec::parse_view` and is an
  `Err` for files, registry paths reuse `registry::win::split_hive`.
  Bindings:
  - Shape: `read` is `{owner: {sid, name}, protected, entries: [{sid,
    name, kind, rights, mask, inherit, inherited}]}` in stored order;
    `name` is `Null` when LookupAccountSidW fails for any reason (the SID
    stays authoritative). Object and callback ACEs read as `kind: "other"`
    with a `type`; `set` cannot write them and `diff` reports them. A NULL
    DACL reads as `entries: []` with `null_dacl: true` (an empty DACL has
    `null_dacl: false`; the two are opposites) and is always a `diff` line.
  - `set` replaces all explicit entries, writes deny before allow (each
    group in spec order, exact duplicates dropped), and never writes
    inherited entries: it always passes PROTECTED_ or
    UNPROTECTED_DACL_SECURITY_INFORMATION (the spec's `protected`, else
    the current flag), and unprotected SetSecurityInfo recomputes the
    inherited entries from the parent and propagates a directory's
    inheritable entries to its children (both observed on Server 2025).
    `protected: true` drops inherited entries rather than copying them in.
    `entries` is required, unlike `owner`/`protected`, so a spec cannot
    wipe the DACL by omission.
  - `diff` is the convergence test for `set`: owner by SID, `protected`
    when given, explicit entries as a set of (SID, kind, mask with
    GENERIC_* mapped, inherit flags). Inherited entries count only when
    the spec says `protected: true` and the DACL already is protected.
  - Inherit flags on a plain file are an `Err` in `set` and `diff`:
    Windows silently strips OI/CI from a non-container's ACEs (observed),
    so such a spec would never converge. Registry keys keep every flag.
  - Principals: SID strings are parsed in the codec (no
    ConvertStringSidToSidW, so SDDL aliases like `BA` are not accepted);
    anything else goes to LookupAccountNameW, with `.\user` rewritten to
    `<NetBIOS computer name>\user` because LookupAccountNameW does not
    understand `.`. SIDs and ACLs are encoded and decoded in the pure
    codec from their binary layouts, so the Win32 side only moves bytes.
  - `lookup(principal) -> {sid, name}` runs that same classification and
    resolution (one `principal_sid` helper serves `set`, `diff` and
    `lookup`), then LookupAccountSidW for the canonical `DOMAIN\name`;
    `name` is `Null` when the SID does not resolve, so a SID string for a
    deleted account returns its SID rather than an `Err`, while an
    unresolvable account name is the `Err` `set` gives. Added so
    config-weave-pkgs stops resolving names by running `set` then `read`
    on a private temp file.
  - Rights: named after .NET FileSystemRights / RegistryRights in
    snake_case, plus `mask` for unnamed bits; `rights` and `mask` unite.
    On read: composites largest first, each taken when all its bits are
    present and it covers a bit no earlier name did, then single-bit names
    for what is left, in bit order; aliases (`list_directory`, `traverse`,
    `execute_key`, ...) are accepted but never reported; unnamed bits stay
    only in `mask`. GENERIC_* bits are mapped to the target's specific
    rights on read and on spec parsing. `set` adds nothing to the mask:
    .NET adds `synchronize` to every file allow rule, `acl` does not, and
    the docs tell authors to list it.
  - Files are opened with FILE_FLAG_OPEN_REPARSE_POINT |
    FILE_FLAG_BACKUP_SEMANTICS; any reparse point (symlink, junction) is
    refused, and GetSecurityInfo/SetSecurityInfo work on that one handle,
    so there is no check-then-use race (`fs::chown`/`chmod`'s reasoning).
  - Owner changes call ImpersonateSelf and enable SeRestorePrivilege and
    SeTakeOwnershipPrivilege on the thread token only, reverted after the
    call, so other worker threads never hold them. A failure to enable
    them is an `Err` only when the owner actually differs.
- `version` (pure, all platforms) is a hand-written N-part generalisation
  of node-semver: the `semver` crate takes exactly three parts and Windows
  versions have four. Parts are `u64` (overflow is an `Err`); a missing part
  is 0 when comparing; build metadata is ignored for order and equality.
  Bindings where node-semver assumes three parts:
  - "Full" is three parts. A range version with fewer (`7`, `14.38`), or
    with a wildcard, is a partial and names the x-range of its prefix under
    every operator, as node-semver desugars it: bare `1.2` and `=1.2` are
    `>=1.2 <1.3`, `>1.2` is `>=1.3`, `>=1.2` and `<1.2` stay as written,
    `<=1.2` is `<1.3`; `>1.2` and `>1.2.x` agree. An author copying `<=1.4`
    from npm gets npm's meaning. Three or more parts are exact under every
    operator, so `15.0.4490.9` does not match `15.0.4490.9.1`; the
    version-side zero padding (`14.38` == `14.38.0.0`) is unchanged. A
    pre-release makes a version non-partial (`>=7.6-preview` is a single
    bound). A hyphen upper bound follows the same rule (`1.2.3 - 2.3` is
    `<2.4`). `<*`/`>*` match nothing.
  - `^` bumps the first non-zero part among those written and drops the
    rest (`^15.0.4490.9` is `<16`, `^0.0.3` is `<0.0.4`); when every written
    part is zero it bumps the last written (`^0.0` is `<0.1`). `~` bumps the
    second part when two or more are written, else the first (`~15.0.4490.9`
    is `<15.1`, `~1` is `<2`). `~>` is accepted as `~`, as in node-semver.
  - Upper bounds are plain `<N` rather than node's `<N-0`: the pre-release
    rule (a pre-release matches only when a comparator in the same `||`
    alternative names one on the same zero-padded parts) already keeps
    `2.0.0-alpha` out of `^1.2.3-beta`.
  - Stricter than node-semver: a number after a wildcard (`1.x.3`), a
    pre-release on a wildcard, a dangling `||`, an operator inside a hyphen
    range and any stray term beside one are `Err`s with a byte offset.
  - `max_matching` returns `Option[string]` (the binding layer carries
    `Option` like `env::get` and `registry::read`, so no `Value::Null`
    stand-in), the entry as written; of equal entries the first wins.
    Every entry must parse, so a bad version in a feed is an `Err` rather
    than a silently skipped candidate.
  - `parse` returns parts as script ints, so a part above `i64::MAX` is an
    `Err` there only; `compare`/`matches` handle the full `u64` range.
- `fs::metadata` reports `mode` as the permission bits only
  (`st_mode & 0o7777`); before 2026-10 it leaked the file-type bits
  (`33188` for a `0644` file) despite documenting permission bits. `uid`
  and `gid` are the owner ids on Unix and `Null` on Windows, where `0`
  would claim root; `mode` stays `0` there so existing `as_int()` readers
  keep working.
- `fs::chmod` refuses a final symlink rather than following it: Linux
  has no `lchmod`, and following would let a planted link redirect a
  root-run chmod (`chown`'s reason for `lchown`). It lstats for a clear
  error, then calls `fchmodat(…, AT_SYMLINK_NOFOLLOW)`, which returns
  `EOPNOTSUPP` if a link is swapped in between, so the refusal holds
  without a race. A string mode is octal digits only (`"0700"`, no `0o`).
- `fs::write`, `write_bytes`, `write_with` and `write_bytes_with` replace
  the file atomically on Unix: a `.weave-*` temporary file beside the
  target, synced, then renamed over it. A crash can leave that temporary
  file, never a cut target.
  - The target is opened for writing first, so the kernel's checks still
    apply, though a rename needs only access to the directory. A read-only
    file stays an `Err` for a non-root run, and `fs.protected_symlinks`
    and `O_NOFOLLOW` hold. The open has `O_CREAT` although the file exists:
    `fs.protected_regular` and `fs.protected_fifos`, which refuse a file
    that another user planted in a sticky directory such as `/tmp`, apply
    only to an open with that flag.
  - An existing file keeps its owner, mode and (Linux) extended
    attributes, thus its ACL and SELinux label. File capabilities go, as a
    write in place drops them.
  - The write is direct, thus not atomic, when the target cannot be renamed
    over (a bind mount), the directory takes no temporary file, the owner
    or an attribute cannot be kept, the file has other hard links, or the
    target is not a regular file. A full disk or a failed write is an
    `Err` and never falls back: the direct write would cut the file.
  - Windows writes directly: a rename there would drop the file's owner,
    ACL and alternate streams.
  - `mode` in the options (Unix only, `Err` on Windows, values as for
    `chmod`) is for a file that the call creates, and the umask does not
    narrow it. The file is `0600` until its contents are complete. An
    existing file keeps its mode.
  - A byte outside 0 to 255 is an `Err` before the target is touched, as in
    `encoding`. Earlier releases truncated it (`256` became `0`).
- `fs::write_with` / `write_bytes_with` take `{follow_symlinks, mode}`
  (`follow_symlinks` defaults to `true`, so `Null` is `write`). `false` opens with `O_NOFOLLOW`
  on Unix, so a final symlink fails the open itself (`ELOOP`, reported as
  a named refusal) with no race. Windows has no equivalent flag on
  `std::fs::OpenOptions` that still writes the file, so it lstats and
  refuses any symlink or reparse point, then opens: check-then-open, not
  atomic. `write`, `write_bytes`, `append` and `read` still follow.
- `follow_symlinks` of the two write functions also takes `"never"` and
  `"trusted"` (Linux only, `Err` elsewhere), for a path below a directory of
  another user (`src/hostapi/fswalk.rs`). `"never"` refuses a symlink in any
  part. `"trusted"` follows one of root or of the running account, and one of
  another user only when the directory that gets the file belongs to that
  user, the rule of `lib/links.ws` in config-weave-pkgs.
  - Each part is opened with `openat` and `O_NOFOLLOW`, relative to the
    directory before it. A link is opened itself (`O_PATH`), and its owner
    and text are read from that descriptor. `openat2` could do `"never"`
    but not `"trusted"`, so one walk serves both, on every kernel.
  - `"trusted"` refuses another user's link in a sticky, world-writable
    directory, as `fs.protected_symlinks` does: the walk reads links
    itself, so the kernel's check does not run.
  - The write is always a new file (`O_EXCL`, a random name) and
    `renameat` in the open directory. There is no direct write: what a
    rename cannot replace is an `Err`, and a hard link is detached.
  - `owner` and `group` (values as for `chown`) exist only with these
    values. They and `mode` also apply to a file that exists, unlike `mode`
    elsewhere, because a `chmod` or `chown` after the call would go by path
    again. They are set before the contents are written.
  - With `mode`, `owner` or `group` the old file's ACL is not copied, because
    it would let its users in beside the requested mode. Other extended
    attributes are. Without a `mode` the group bits then come from the ACL's
    entry for the owning group, not from its mask. A new file with a `mode`
    drops what the directory's default ACL gave it. Without one it keeps
    that, as any created file.
- `fs::read_with` / `read_bytes_with` take the boolean `{follow_symlinks}`
  option and bind it the same way (`O_NOFOLLOW` read-only open on Unix,
  check-then-open on Windows). `read_with` errors on invalid UTF-8, as
  `read` does.
- Host modules win over `lib/` files of the same name (the resolver checks
  the registry first, so `use fs` is always the host API). Adding a host
  module can therefore shadow a package helper that worked on the previous
  release, as `acl` did to the `lib/acl.ws` helpers in config-weave-pkgs
  in v0.9.0-alpha. Validation now fails on any package or playbook
  `lib/<name>.jrh` (or an old ending) whose name is a host module, naming the file and the
  module, rather than leaving only the missing-item errors from its
  callers. Treat a new host module name as a possible breaking change for
  package libs.
- `print`/`println` route into `log::info` via a per-thread print hook
  added upstream in wscript-vm (`set_print_hook`).
- Property/params block fields **shadow** outer variables in WCL scope:
  `url = url` is a self-reference (cycle error). Use distinct variable
  names (`tool_url`) for values fed to same-named parameters.

## Authoring & docs (PRD §12/§13)

- `com` binding details: wscript has fixed arity, so `obj.call(name, args)`
  takes a `List[Value]`; VT_DISPATCH results surface through
  `get_object`/`call_object`/`items()` because the dynamic `Value` cannot
  hold an object handle. `wmi_query` flattens each SWbemObject row into a
  property map host-side — scripts never touch enumerators.
- The step DAG renders as a wdoc `diagram { layout = :layered }` of
  flowchart `process` shapes with `:flow` connections.
- Generated page IDs use a leading `0` and hex bytes for names containing
  punctuation or starting with `0`. Underscores stay readable except in
  the package part of a member page, where they would hide the boundary
  between the package and member names.
- Generated examples fold multiline parameter descriptions into a
  single line so each description stays inside its `//` comment.
- `config-weave docs` does **not** embed WCL's renderer. It emits the wdoc
  source (`<out>/_weave_docs.wcl`) and shells out to the `wcl` CLI
  (`wcl wdoc build <src> --out <dir>`) — so the binary defers to the
  installed `wcl` rather than linking `wcl_wdoc`. `wcl` must be on PATH at
  runtime (override the binary with `CONFIG_WEAVE_WCL`). `docs --serve`
  (used by the `serve-pkgs-docs` recipe) hands the emitted source to
  `wcl wdoc serve` after rendering — same binary resolution, blocks until
  the dev server exits; `--addr` passes through.
- `jarrah check`/LSP against the emitted `weave.jrhi` required a jarrah-cli
  fix (committed upstream): when a `jarrah.toml` manifest exists, the CLI
  now type-checks against exactly the declared interfaces instead of
  overlaying them on its own stdlib, whose same-named `fs` shadowed the
  config-weave surface.

## The repo's own docs site (docs/ — manual + landing)

- The manual is a wdoc book at docs/manual/ (`main.wcl` + one page per
  chapter under `pages/<part>/`), written to the `technical-book` skill's
  five-part standard (front matter, Getting started, The guide, Reference,
  Commands, Appendices); `.agent/config.yaml` carries the repo's overrides
  (advisory tutorial assurance, `since` off). It replaced the wskill
  (docs/wskills/config-weave/, removed 2026-09-02). The Claude Code skill at
  .claude/skills/config-weave/ is hand-authored from the manual and
  self-contained: SKILL.md plus one reference file per task branch. When the
  manual changes a surface, change the matching reference file too.
- docs/main.wcl imports docs/manual/main.wcl, so the site is a two-site
  document: the landing claims the root and the manual renders under
  `/manual/`. Every manual page carries `sites = [:manual]` for that
  reason. Listings are inline (`source`), not `source_file`: that path
  resolves against the root document, which differs between the standalone
  and the combined build.
- The landing page (docs/pages/config-weave/) is built from the `lp_*`
  components ported from the WCL repo's landing parts, on the stdlib
  `:website` template — theme-variable painted, no bespoke CSS. The one
  config-weave addition is `lp_term`/`lp_terms` (terminal-transcript
  panels). When the WCL repo's landing parts move again, re-diff against
  `WCL/docs/pages/wcl/landing-parts.wcl`.

## Testlab (`config-weave test` — post-v1 extension)

Packages declare `test` blocks in `package.wcl`; `config-weave test`
runs each in a disposable **vmlab** instance. vmlab is the only backend
(the docker/podman one was removed 2026-07-26 — see "Why vmlab only"
below). Bindings fixed here:

- **Shape.** `test "name" { description, image | template, memory?,
  group?, jobs?, ready?, ready_timeout?, setup?, verify?, step…,
  gather… }`. Exactly one of `image` (an
  OCI ref → a vmlab **container**) or `template` (a vmlab template ref →
  a full **VM**) is required; neither and both are validation errors that
  name the fix. `memory` is a WCL byte size emitted **unquoted** into the
  lab file (`memory = 4GiB`; quoting fails vmlab's `std.ByteSize` field)
  and overrides the instance's RAM — a container defaults to 256MiB,
  which SQL Server refuses to start under, and guest memory is allocated
  on demand so raising it for one heavy image costs the light ones
  nothing. Grouped tests must agree on it. Steps mirror
  playbook steps plus `expect = converge (default) | already_configured
  | error | skip | reboot_required`; gathers carry static `params` and an
  `expect` block of top-level key equality assertions. All test values
  must be **static** — tests run against a synthesized variable-free
  playbook, so a variable reference in test properties is a validation
  error. Unqualified `resource`/`from` refs resolve to the declaring
  package.
- **Grouping.** A non-empty `group` field puts a test in a shared
  instance: every test in the same package with the same group name runs
  sequentially inside **one** provisioned instance, amortizing container
  start / VM boot. Grouped tests must agree on their target — same kind,
  same ref (validated at load — a group provisions one instance), so a
  container member and a VM member cannot share a group,
  and they share the instance's OS state with **no reset between them**
  (vmlab has no snapshot verb), so only group tests that target distinct
  state — the three-run protocol still needs each test's own resources to
  start clean. An empty/absent `group` means the test gets its own
  instance (unchanged from before). Groups are built in `cmd_test`
  (`src/main.rs`) keyed by `(package, group)`; each test carries its
  selection index so output stays in declaration order despite parallel
  runs.
- **Three-run protocol.** Inside the instance the runner executes
  `check`, `apply`, `apply` (all `--json --continue-on-error`). `--jobs`
  is `config-weave test --jobs` when given on the command line, else the
  test's own `jobs` (an int >= 1), else omitted so the guest engine
  defaults; the CLI flag is an `Option`, so "given" and "defaulted" are
  told apart by `None` with no sentinel. Run 2's internal re-check proves convergence within one
  process; run 3 proves *cross-process idempotence* and that re-apply is
  a true no-op (a check that only passes on in-process state re-applies
  and surfaces as `configured`, failing the test). Expectation table
  (— = unasserted):

  | expect | check | apply | apply again |
  |---|---|---|---|
  | converge | not_configured | configured | already_configured |
  | already_configured | already_configured | already_configured | already_configured |
  | error | — | error | — |
  | skip | skipped | skipped | skipped |
  | reboot_required | — | reboot_required | — |

- **Execution model.** The host copies a config-weave binary matched to
  the instance's guest OS, resolved lazily once an instance reports it
  (`VmlabInstance::os()`): linux = `--binary` /
  `$CONFIG_WEAVE_TEST_BINARY` → the running exe if it has no
  `PT_INTERP` header → newest static workspace cross-build artifact;
  windows = `--binary-windows` / `$CONFIG_WEAVE_TEST_BINARY_WINDOWS` →
  newest workspace `x86_64-pc-windows-gnu` artifact (`MZ`-magic
  checked). Both then fall back to the `just install` layout: the
  platform file (`config-weave-linux-x86_64` /
  `config-weave-windows-x86_64.exe`) beside the canonicalized running
  exe, then `$XDG_DATA_HOME` (else `$HOME/.local/share`)
  `/config-weave/bin/`, under the same static-ELF / `MZ` checks. The
  install symlinks only the linux binary onto PATH, so resolving the
  symlink is what lands beside the windows one. The not-found error
  lists every path searched. It also copies a synthesized playbook (one play `test`,
  properties/conditions spliced verbatim, referenced packages copied
  in). A `version` smoke test turns arch mismatches into one clear
  diagnostic. The binary is copied to a shared path
  (`/weave/config-weave`, `C:/weave/config-weave.exe`) and smoke-tested
  **once per group** (`prepare_instance`); each test then gets its own
  working dir `/weave/t/<idx>-<pkg>__<test>/` (forward slashes
  throughout; `C:/weave/t/…` on windows) holding its synthesized playbook
  and facts, so grouped tests never clobber each other. `setup` runs via
  `sh -c` on linux, cd'd into that per-test dir
  (created first — exec has no working directory guarantee), and
  `chmod +x` is linux-only. Before `setup`, an optional `ready` command
  runs the same way (`ready.cmd` on windows, staged once and re-run),
  every 3s until it exits 0; past `ready_timeout` (default 300s) the test
  reports an **error** because no assertion was reached. The message
  gives the last completed attempt's exit code and output tail even if
  a later attempt times out, or says that no attempt completed. For an
  `Error:` followed by `Caused by:`, the summary keeps the headline and
  the indented causes. It skips indented blank lines and stops at the
  first unindented line.
  Each command and retry pause is limited to the time
  remaining, including when the vmlab CLI hangs. A transport failure
  counts as one more failed attempt.
  It is per test (grouped tests each run their own) and comes after the
  steady-agent wait, so it judges the *workload* (a service started, a
  first-boot task finished), not the agent. Verified on
  `x86_64/windows-server-2025` and a `debian:12` container: a passing
  `ready` (a quoted `powershell -Command`) then `setup` ran in order, and
  one that never passed errored after its 8s `ready_timeout` with
  "`ready` still failing after 8s (last exit 1: still waiting)". On windows `Workdir::script` writes it to
  `<dir>/setup.cmd` (`@echo off`, `cd /d <dir> || exit /b 1`, the
  script, CRLF line endings), copies that in, runs `cmd.exe /C <path>`
  and deletes it best effort. Until 2026-10 it ran as `cmd.exe /C "cd /d
  … && <script>"` with the script as one argv element, and the guest
  agent's argv-to-command-line quoting delivered every `"` in it as
  `\"`: `powershell -Command "Set-Content …"` received a string literal,
  printed nothing and exited 0, so the setup "succeeded" having done
  nothing. Verified on `x86_64/windows-server-2025` (2026-10-19): the
  old path ran `powershell -NoProfile -Command "Set-Content -Path
  C:\cw-setup.txt -Value 'ok'"`, exited 0 and wrote no file (verify
  failed); the batch file writes it, and `exit /b 3` as a batch file's
  last line comes back as exit 3. Batch-file semantics differ from a `/C` line in `%` handling
  — an undefined `%VAR%` expands to empty instead of staying literal, a
  literal `%` is `%%`, a `for` variable is `%%i` — which the author docs
  say. Command echo is off because it would land on stdout; only stderr
  is logged, so nothing depended on it.
- **In-instance protocol.** Two hidden subcommands on the copied
  binary: `__gather <dir> <pkg.gatherer> [--params-json …]` prints
  `{"ok":…,"value"|"error":…}`; `__verify <script> [--facts <json>]`
  compiles the script against the host API and runs
  `verify(facts) -> bool` (or `Result[bool, string]`), exit 0/1/2 =
  pass/fail/broken. Verify scripts compile during stage-5 validation
  but only ever execute inside instances.
- **Instance selection.** The declared `image`/`template` is the whole
  choice — modelled as `model::TestTarget::{Container,Vm}`, which carries
  the ref and prints as `container debian:12` / `vm x86_64/ubuntu-24.04`
  in reports and events. `--image REF` / `--template REF` override the
  ref for tests of the matching kind only; neither can convert a test
  between kinds, because the two refs name entirely different things.
  `cmd_test` probes vmlab once, up front, so a broken environment is
  exit 2 before any test runs. There is no *backend* trait any more:
  `VmlabBackend`/`VmlabInstance`/`VmlabLab` are used concretely, and
  provisioning has no seam. What an instance can *do* once it exists is a
  separate, narrower seam — see **Talking to a guest** below.
- **Talking to a guest** (`src/testlab/guest.rs`). One module owns every
  fact about driving config-weave inside a machine; the runner and the
  scenario host module (`src/hostapi/testlab.rs`) are both callers and
  neither restates any of it.
  - **`Transport`** (`testlab::backend`) is the seam: `os`, `exec`,
    `copy_in`. A `VmlabInstance` is the production adapter; a scripted
    fake in `guest`'s unit tests is the other. Everything above it — the
    path scheme, shell selection, argv framing, output parsing — is
    exercised by `cargo test` with no hypervisor, which is the only way
    the **Windows** branches run at all outside a manual
    `just test-lab-vm`. Deliberately *not* the backend trait removed in
    2f60bf5: that one sat at provisioning and leaked (two methods
    documented as unsupported on one adapter), these three are uniform.
    See `docs/adr/0001-testlab-transport-seam.md`.
  - **`Guest`** binds a transport to its `GuestOs`. `prepare` is the one
    implementation of copy-binary → chmod (linux) → smoke-test; *when* to
    call it stays caller policy, because the two differ for good reason —
    the runner eagerly once per group so a bad binary errors the whole
    group, a scenario lazily per machine so one that only ever `exec`s
    never pays to copy a binary it will not use.
  - **`Workdir`** is a guest directory that *exists*: obtained from
    `test_work(slug)` (`<root>/t/<slug>`) or `scenario_work(machine, n)`
    (`<root>/s/<machine>-<n>`), both of which mkdir as part of handing one
    back. So nothing can stage into a directory that was never made, and
    nothing outside this module concatenates a guest path — which is what
    makes the container rule (`copy_in` only accepts paths under the
    mounted root) unreachable rather than merely checked. `vmlab`'s
    `CONTAINER_MOUNT` reads the root from here rather than restating it.
  - **Outcomes are data where the callers legitimately disagree.**
    `gather` returns `GatherOutcome::Refused` for a gatherer that answered
    "no" — the runner records that as a test failure and carries on, a
    scenario raises it to the script — and reserves `Err` for a broken
    transport or unparseable protocol output, so neither caller can
    confuse the two. `verify` likewise separates `Failed` (the assertions
    did not hold, exit 1) from `Err` (the script never got that far).
    `run` hands back the parsed report *and* the run's stderr, because the
    runner republishes it as a log event: the module emits no events, so
    event policy stays with the caller.
- **Concurrency.** `runner::run_groups` runs independent groups in
  parallel via scoped `std::thread` workers pulling from per-kind
  cursors — **separate caps per kind** because VMs cost far more than
  containers: `--container-jobs` (default `min(cpu, 8)`) and `--vm-jobs`
  (default 2). Total live instances ≤ container_cap + vm_cap. Within a
  group tests stay sequential (shared state). `--jobs` is unchanged — the
  in-instance engine pool, forwarded as `--jobs` to each check/apply
  run and overriding a test's own `jobs`. Provision/smoke failure errors every test in the
  group; a single test's transport trouble errors only that test and the
  rest of the group proceeds.
- **Why vmlab only.** Docker bought fast linux containers at the cost of
  a second host dependency and a permanently weaker guest: an
  unprivileged container has no `NET_ADMIN`, no live init and no kernel
  of its own, which is why whole resource families (nftables/ufw/
  firewalld, OpenRC, runit, snap, sysvinit `service_state`) were marked
  "untested by design" in the stdlib. vmlab's `container {}` block runs
  the *same* OCI images in a micro-VM — measured ~2-4s to ready with the
  image cached, full capability set, own kernel — so dropping docker cost
  no speed and lifted every one of those exclusions. Verified on the
  guest: `CapEff` is the full set, `id -u` is 0, virtiofs preserves the
  binary's executable bit, and the rootfs is writable.
- **The backend.** CLI discovery `$CONFIG_WEAVE_VMLAB_CMD` → `vmlab`
  (probed with `--version`). Each provision writes a one-machine lab into
  a tempdir whose unique name is the lab name (`cw-test-…`) and runs
  `vmlab up` there, under a deadline — 30 min for a VM, 5 for a container
  (`VM_UP_DEADLINE`/`CONTAINER_UP_DEADLINE`; a scenario's `up <machine>`
  takes the VM one). A Windows VM stuck at boot used to hold the run for
  as long as it stayed stuck. On expiry `backend::run_cmd_deadline` kills
  the vmlab child process (not its process group, so whatever lab daemon
  it started is left for `destroy` to talk to), and the error names the
  machine, its target and the limit; the usual teardown path then runs,
  so `--keep` still keeps it. Teardown = `vmlab destroy` + tempdir
  removal; `--keep` leaves the lab up and reports its directory so `vmlab exec` /
  `vmlab container exec` / `vmlab console` work post-mortem. A group
  provisions **one** instance and runs all its tests inside it
  sequentially (the big win — boot is paid once per group, not per test).
- **VM instances (`template`).** `vm "box" { template, agent_update =
  false, nic { nat = true } }`, template defaults for sizing.
  `agent_update = false` keeps the clone on the template's sealed guest
  agent: by default `vmlab up` refreshes a stale agent, which buys a
  throwaway clone nothing and on windows-server-2025 fails and leaves the
  first exec hanging until the exec timeout. vmlab declares the field on
  `vm` and `lab` only — `container` rejects it (`field 'agent_update' is
  not declared by schema 'Container'`), and a container's agent ships
  with the host anyway. Scenario labs are author-written, so it is theirs
  to set. Readiness **polls** `vmlab osinfo box`
  until the guest agent answers (up to 300s, 3s between tries); the poll
  is required because `vmlab up` only blocks on agent readiness for VMs
  something *depends on*, and this lab's single VM has no dependents, so
  a slow (Windows) boot would otherwise hit osinfo's own 30s agent wait.
  Answering `osinfo` is not the same as answering execs: right after a
  boot or an agent refresh the agent can take one exec and drop the next
  ("agent channel closed during exec", exit 137). So once the OS is known
  `Guest::await_steady_agent` probes a trivial exec (`true`; `cmd.exe /C
  exit 0` on windows) until it succeeds **3 times in a row**, any failure
  restarting the count, 1s apart, under its own 300s deadline
  (`READY_DEADLINE`); expiry errors naming the machine and the last
  failure. Each probe carries a 30s vmlab exec timeout rather than the
  3600s run one (the `Probing` transport adapter), so a hung probe cannot
  outlive the deadline. It runs for generated test instances after `up`,
  for scenario machines in `lab.machine(name)`, and after
  `machine.reboot()`.
  `osinfo`'s `id` picks the protocol: **`windows`** (what the vmlab agent
  reports) or `mswindows` (what the QEMU guest agent reported before
  vmlab replaced it, still accepted) → windows, anything else → linux.
  Getting this wrong is silent and nasty — it copies the linux binary
  into a windows guest, which fails as "not a valid Win32 application" —
  so `guest_os` is unit-tested. exec = `vmlab exec --timeout 3600 box --
  …` (the CLI propagates the guest exit code); copy = `vmlab cp src
  box:dest`, with `src` canonicalized to an absolute path first since
  vmlab verbs run with the lab tempdir as cwd. Windows guests need the
  guest agent in the template and `setup` written as a batch file.
- **Container instances (`image`).** `container "box" { image, mode = :idle,
  user = "0:0", nic { nat = true }, volume { host = "./payload" target =
  "/weave" } }`. `mode = :idle` is what `--entrypoint sleep` used to be —
  the instance exists to be exec'd into, not to run the image's own
  process — and `user = "0:0"` forces root for images that default
  otherwise (mssql). exec = `vmlab container exec box --timeout 3600 --
  …`. **copy_in is a host-side file write**, not a guest transfer:
  everything the runner copies lives under `/weave` (see `GuestPaths`),
  so the bind-mounted `payload/` directory *is* the guest's `/weave`,
  modes included. That also sidesteps vmlab's `cp`/`osinfo` being
  VM-only verbs (`lab.vm()` rejects a container by name), so the testlab
  needs no change in vmlab. Readiness probes a trivial `exec` rather than
  `osinfo`, and the guest is linux by construction.
- **Choosing one.** `image` for anything that is really just a userland
  (file/package/config resources) — seconds to run. `template` when the
  test needs a real init system, its own kernel, a reboot, or a windows
  guest. Three measured gotchas. `dnf5` loads its repositories fine in a
  Fedora *container* but then wedges for many minutes on the transaction
  itself (the same command in a Fedora VM takes seconds). The
  `x86_64/debian-13` template in the local store has no working vmlab
  agent — use `x86_64/ubuntu-24.04` for apt-family VM tests. And the
  guest agent runs execs with **`HOME=/`**, not the target user's home
  (docker exec used to set `HOME=/root`), so a resource that defaults a
  path to `$HOME` writes somewhere unexpected — tests should pass `home`
  (or the equivalent) explicitly instead of leaning on the ambient
  environment. That one cost a green `linux_ssh` run.
- **Reporting.** Exit 0 = all passed, 1 = any failed/error, 2 =
  validation/environment. `--json` emits a schema-stable object with
  `mode: "test"`; the runner parses in-instance reports with the same
  `JsonRunReport` types that produce them.
- **Scenarios (scripted, multi-stage, over a declared vmlab lab).** The
  three-run protocol can't reboot or network multiple machines, which a
  Windows DC promotion (apply → reboot → apply) and a member join both
  need. A package declares a `scenario { lab, script }`: `lab` is a dir
  holding a `vmlab.wcl` (the full vmlab feature set — segments, static
  IPs, DC-as-DNS, depends_on), and `script` is a driver
  (`fn run(lab: Lab) -> bool`/`Result[bool,string]`) that runs
  **host-side** against the live lab via the `testlab` wscript host module
  (`src/hostapi/testlab.rs`): `Lab`/`Machine` opaque handles over
  `VmlabLab`/`VmlabInstance`. The handles hold `Rc<RefCell<LabState>>`
  — wscript opaque values are `Rc`-backed and single-threaded, so scenarios
  run on one thread (no `Arc` needed, unlike vmlab's own scripting which
  bridges to tokio). **Why a declared lab, not script-provisioned:** the
  vmlab lab daemon loads its config once at first `up` and never reloads
  (`labd::lab::Lab { config }`), so a VM appended to a running lab is
  invisible (`no vm "b" in lab`) — proven by smoke. Declaring every VM up
  front sidesteps this: `open_lab` copies the lab dir, rewrites the `lab
  "…"` name to a unique one (registry isolation), and `lab.machine(name)`
  does `vmlab up <name>` — the VM is already in the daemon's config, so it
  starts on demand (resource-friendly, one at a time) with no reload.
  `machine.apply_resource(key, props)` synthesizes a one-step playbook
  (`synth::synthesize_resource`, rendering `props` as a WCL `properties`
  block), copies the binary in once per machine, runs `config-weave
  {check,apply} --json`, and returns the step's status. A wscript
  string cannot say whether it means `"absent"` or `:absent`, so the
  rendering is schema-driven: a top-level string prop for a param the
  resource (or composite) declares `type = "symbol"` renders as `:name`,
  and one that is not a WCL identifier is refused host-side rather than
  emitted as WCL that fails to parse in the guest. Maps and lists render
  recursively, preserving null values. WCL record literals require at
  least one field, and each key must be a WCL identifier that is not a
  reserved word. The host rejects empty maps and invalid keys anywhere
  inside a property value. An empty map or null passed as `props` itself
  produces an empty properties block.
  `machine.apply(dir)`/`check(dir)` stage an authored playbook dir whole
  and run **its only play** — `config-weave apply|check` require `<PLAY>`,
  and until 2026-10 the run omitted it, so neither method could
  ever succeed. The plays are read host-side (`model::load`) before the
  binary is copied in; several or none is an error naming them. Choosing
  one of several is `apply_with`/`check_with(dir, {play})`, per the
  `_with` convention in "Host API decisions". `machine.reboot()`
  = `vmlab vm restart` + osinfo re-poll (900s, DC promotion finalizes on
  boot). `VmlabInstance::reboot`/`wait_ready` and
  `VmlabBackend::open_lab`/`VmlabLab` carry this; the single-machine `box`
  path is unchanged (its instance owns lab teardown, lab machines don't).
  Scenario machines are always VMs — the author's own `vmlab.wcl` declares
  them, and reboots and multi-machine topologies are the point. Scenarios
  compile in stage-5 against `hostapi::scenario_context()` (host API +
  `testlab`), so `validate` catches a broken driver; at run time they
  execute sequentially after the parallel test groups, each owning its lab.
  `windows_domain:ad_matrix` is the first: forest root (DNS) → member join
  → additional DC → second forest (own segment), all over real reboots.
  The two-VM + reboot integration is smoke-verified on vmlab with Alpine.
- **`Machine.powershell` keeps the script off the guest's command line**,
  for the reason `shell::powershell` does on a host (see "Host API
  decisions"), and with the same pieces: `write_ps_script` (script +
  `PS_EXIT_TRAILER`) and `powershell_argv` (bootstrap, quoting, the
  `$input` rule) are `pub(crate)` in `hostapi::shell` and reused, not
  restated. `Workdir::powershell` copies the file to `script.ps1` in a
  fresh `scenario_work(machine, n)` dir (the apply counter, so it costs one
  mkdir exec), execs the bootstrap with the guest path in backslash form,
  then deletes the file (`del /f /q` / `rm -f`) whether the copy or exec
  failed or not. The bootstrap takes the path as a string so a Windows
  guest path never round-trips through a Linux host `Path`. A failed
  delete never replaces the script's result: `PsRun` carries both, and the
  host module prints a warning naming the file unless output is JSON
  (`quiet`). The empty working dir is left behind like every other
  scenario dir. Unit-tested through the fake transport only; not yet run
  against a real Windows guest.

## wscript binding (PRD §6/§7)

- **File names: `.jrh`, and the old names with a warning (2026-12-27).**
  wscript has the new name Jarrah, so a script ends in `.jrh`, the
  interface file is `weave.jrhi`, the manifest `jarrah.toml` and the command
  `config-weave jrhi`. The old endings `.ws` (ours, which Jarrah does not
  know) and `.wscript` (the one in the PRD) work as before. Only a bare
  `use name` and the scan of `lib/` look at the ending. A path that is
  written out (`script =`, `verify =`, `use "./x.ws"`) loads exactly that
  file, whatever its ending.
  - `src/engine/old_names.rs` collects the old names in `compile_all`, one
    entry for each file. `validate` gives one warning for each, with the
    new name. Every other command that compiles the playbook (`check`,
    `apply`, `test`, `docs`) gives one line for the whole run, with the
    count and one example. The warnings go to stderr, or into the stream of
    `--events-ndjson` as `warning` events. They change neither stdout nor
    the exit code.
  - The text and the code are those of Jarrah's `W0003`. Jarrah's own
    diagnostics stay filtered out, because it warns again in each
    compilation that loads the file and does not know `.ws`.
  - With `x.jrh` and `x.ws` in one directory, `use x` takes the new one, and
    the warning says that the old one is ignored. A file in `lib/` is
    compiled with each ending, also when it is ignored.
  - A run inside a test machine does not repeat the warning: `__gather` and
    `__verify` never give it, and the testlab removes the line from the
    stderr of the engine runs. That is a filter on the host and not a flag,
    because the binary in the machine can be an older one.
  - `config-weave jrhi` writes no `jarrah.toml` beside a `wscript.toml`. It
    leaves the old file as it is and says what to rename. `config-weave
    wscripti` is a hidden command that does the same with a warning.
- Script entry points accept two signatures each: plain
  (`fn check(params: Value) -> CheckResult`) or fallible
  (`-> Result[CheckResult, string]`), because `?` requires a `Result`
  return. An `Err` maps to the step's Error status, per the PRD.
- **Script-to-script imports (2026-07-28).** wscript shipped them, so
  `lib/` folders became real resolution roots instead of the standalone
  compile-only lint they were — the degradation the PRD's risk table
  anticipated is retired. `ctx.compile_entry(path, src, &resolver)`
  replaces `ctx.compile(src)` everywhere; the whole import graph becomes
  one `CompiledUnit` of which only the entry file exports functions, so
  the entry-point contracts are unchanged.
  - **`WeaveResolver`, not Jarrah's `FsResolver`.** The upstream one does
    not know our old ending `.ws`, so resolution is re-implemented here. In
    each directory a bare `use name` tries `{name}.jrh`, `{name}.ws` and
    `{name}.wscript`, before it goes to the next directory.
    Everything else matches upstream: a registered host module wins over a
    file (so `use fs` still means the host API even with a `lib/fs.jrh`
    present), then the importing file's own directory, then each root.
    Roots are the declaring package's `lib/` then the playbook's, per
    PRD §6.
  - **Diagnostics go through the source map.** Spans from a multi-file
    compilation are offsets into a virtual space covering every file, so
    `Diag::from_wscript` routes each through `CompileFailure::source_map`
    to pick the owning file and rebases the span local to it. Without that
    an error inside a helper renders against the *importing* file's text.
    Secondary labels landing in another file are dropped — a miette report
    carries one source.
  - **Three compile sites had to move together**, or a script would
    validate on the host and then fail to resolve its import at run time:
    stage-5 validation, scenario drivers (host-side), and `__verify`
    (inside an instance, with no playbook model — so
    `WeaveResolver::for_script` rediscovers roots by walking ancestors for
    `lib/` dirs). For the same reason the testlab now copies the
    playbook's `lib/` into every synthesized playbook; package dirs were
    already copied whole, so their helpers already rode along.
- `print`/`println` in wscript-vm write directly to stdout; routing them
  into `log::info` needs a small upstream hook in wscript-vm (planned with
  M3's stdout-redirection work).

## The weave-docjson crate (docjson/)

Structural DocJson extraction and AST-preserving round-tripping for
playbook.wcl / package.wcl live in the shared workspace crate `docjson/`
(`weave-docjson`: docjson + inspect_ast + emit, wcl_lang-only deps). The
CLI keeps its `model::docjson` paths via re-exports in `src/model/mod.rs`,
and `just ci::test` runs the crate's suite explicitly since `default-members`
would skip it. Extraction (`extract_package`/`extract_playbook`) works on
a `parse_for_edit` AST — every leaf is `{lit}` or `{expr: "source"}` —
and **fails closed** on constructs forms can't represent; `emit` syncs a
doc back onto the current file's AST (blocks matched by `_orig`-or-name,
comments and unknown items survive) and re-parses the output before it
can reach disk. The hidden `__wcl-inspect` / `__wcl-render` /
`__templates` subcommands expose this over stdin/stdout JSON for external
tooling.

## Removed post-v1 components

The web GUI (`weave-server` + SolidJS `web-ui/`), the `config-weave-pipeline`
CI/CD daemon, and their shared `weave-remote` ssh/winrm transport crate
were removed in July 2026 to refocus the project on the CLI tools. Their
implementation notes went with them — the code and the old sections of
this file are in git history (last present at commit 775b46e).
