//! Stage 5 of the validation pipeline (PRD §8): compile **every** Jarrah
//! script in the playbook against the full host context before anything
//! runs, and enforce the entry-point contracts:
//!
//! ```text
//! resources:  fn check(params: Value) -> CheckResult   (or Result[CheckResult, string])
//!             fn apply(params: Value) -> ApplyResult   (or Result[ApplyResult, string])
//! gatherers:  fn gather(params: Value) -> Value        (or Result[Value, string])
//! probes:     fn ready(params: Value) -> bool          (or Result[bool, string])
//! verifies:   fn verify(facts: Value) -> bool          (or Result[bool, string])
//! ```
//!
//! Scripts may `use` shared helpers from `lib/` (see [`WeaveResolver`]);
//! the whole import graph compiles to one unit, of which only the entry
//! file's functions are exported — so the contracts above are unaffected.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use jarrah::{CompiledUnit, Context, ImportSpec, ResolvedSource, SourceResolver, UnitExt};
use jarrah_std::DynValue;

use crate::diag::Diag;
use crate::engine::old_names::{self, OldNames, SCRIPT_EXTS};
use crate::hostapi::{ApplyResult, CheckResult};
use crate::model::{Playbook, ScriptSource};

/// Resolves `use` imports for a script: the importing file's own
/// directory first, then each root — the declaring package's `lib/`, then
/// the playbook's `lib/` (PRD §6: package `lib/` is visible to that
/// package, playbook `lib/` to all of them). A registered host module
/// always wins over a file, so `use fs` still means the host API.
///
/// In each directory a bare `use name` tries the endings of
/// [`SCRIPT_EXTS`] in order: `.jrh`, then the old ones. Jarrah ships an
/// `FsResolver` that does the same, but it does not know our old ending
/// `.ws`, so resolution is re-implemented here. Path imports
/// (`use "./helpers.jrh"`) carry their own extension and load exactly that
/// file, relative to the importing one.
pub struct WeaveResolver {
    roots: Vec<PathBuf>,
    /// Sources compiled into the binary, consulted before the filesystem.
    /// Only the built-in package sets this, so its shared helper resolves
    /// for its own scripts and for nothing else.
    embedded: &'static [(&'static str, &'static str)],
    /// Files with an old name that a bare `use` passed over, each after the
    /// file it took. [`compile_source`] collects them.
    passed_over: Mutex<Vec<(PathBuf, PathBuf)>>,
}

impl WeaveResolver {
    pub fn new(roots: Vec<PathBuf>) -> WeaveResolver {
        WeaveResolver {
            roots,
            embedded: &[],
            passed_over: Mutex::default(),
        }
    }

    /// A resolver serving the built-in package's embedded scripts.
    pub fn embedded() -> WeaveResolver {
        WeaveResolver {
            roots: Vec::new(),
            embedded: crate::builtin::SCRIPTS,
            passed_over: Mutex::default(),
        }
    }

    /// Rediscover a script's roots from its path, for the two places that
    /// compile a script without the playbook model in hand: the `__verify`
    /// subcommand (which runs inside a disposable instance, given only a
    /// script path). Every ancestor directory holding a `lib/` becomes a
    /// root, nearest first — which in the standard layout is the package's
    /// `lib/` then the playbook's, the same order [`compile_all`] uses.
    pub fn for_script(script: &Path) -> WeaveResolver {
        let mut roots = Vec::new();
        let mut dir = script.parent();
        while let Some(d) = dir {
            let lib = d.join("lib");
            if lib.is_dir() && !roots.contains(&lib) {
                roots.push(lib);
            }
            dir = d.parent();
        }
        WeaveResolver {
            roots,
            embedded: &[],
            passed_over: Mutex::default(),
        }
    }
}

impl SourceResolver for WeaveResolver {
    fn resolve(&self, from: &str, spec: ImportSpec) -> Result<ResolvedSource, String> {
        let from_dir = Path::new(from)
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        if let ImportSpec::Name(n) = &spec {
            let file = format!("{n}.{}", SCRIPT_EXTS[0]);
            if let Some((name, src)) = self.embedded.iter().find(|(k, _)| *k == file) {
                return Ok(ResolvedSource {
                    key: format!("<weave>/{name}"),
                    path: format!("<weave>/{name}"),
                    src: src.to_string(),
                });
            }
        }
        let candidates: Vec<PathBuf> = match &spec {
            ImportSpec::Path(p) => vec![from_dir.join(p)],
            ImportSpec::Name(n) => std::iter::once(&from_dir)
                .chain(&self.roots)
                .flat_map(|d| SCRIPT_EXTS.map(|ext| d.join(format!("{n}.{ext}"))))
                .collect(),
        };
        for cand in &candidates {
            if !cand.is_file() {
                continue;
            }
            let src =
                std::fs::read_to_string(cand).map_err(|e| format!("{}: {e}", cand.display()))?;
            if let ImportSpec::Name(_) = &spec {
                let old = old_names::passed_over(cand).into_iter();
                self.passed_over
                    .lock()
                    .unwrap()
                    .extend(old.map(|old| (cand.clone(), old)));
            }
            // Canonical path is the dedup key for the import graph; the
            // display path is what diagnostics name.
            let key = cand
                .canonicalize()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|_| cand.to_string_lossy().into_owned());
            return Ok(ResolvedSource {
                key,
                path: cand.to_string_lossy().into_owned(),
                src,
            });
        }
        Err(format!(
            "no such script (looked for {})",
            candidates
                .iter()
                .map(|c| c.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ))
    }
}

/// Whether a script entry point returns the result enum directly or
/// wrapped in `Result[…, string]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    Plain,
    Fallible,
}

/// A compiled resource script with its verified entry points.
pub struct CompiledResource {
    pub unit: CompiledUnit,
    pub check: EntryKind,
    pub apply: EntryKind,
}

/// A compiled gatherer script.
pub struct CompiledGatherer {
    pub unit: CompiledUnit,
    pub gather: EntryKind,
}

/// A compiled probe script.
pub struct CompiledProbe {
    pub unit: CompiledUnit,
    pub ready: EntryKind,
}

/// Every compiled script in the playbook, keyed by `package.name` (a
/// playbook-local probe by its bare name, as a step names it).
/// Test verify scripts compile (stage 5 catches broken ones) but are
/// not retained — they only ever run inside instances via `__verify`.
pub struct ScriptSet {
    pub resources: HashMap<String, CompiledResource>,
    pub gatherers: HashMap<String, CompiledGatherer>,
    pub probes: HashMap<String, CompiledProbe>,
}

/// Only explicit validation requests compiler diagnostics. The other
/// commands still need the summary of old script names.
#[derive(Default)]
pub struct ScriptWarnings {
    pub old_names: OldNames,
    compiler: Option<BTreeMap<(PathBuf, u32, String), String>>,
}

impl ScriptWarnings {
    pub fn for_validate() -> Self {
        Self {
            compiler: Some(BTreeMap::new()),
            ..Self::default()
        }
    }

    pub fn messages(&self) -> impl Iterator<Item = String> {
        self.old_names
            .warnings()
            .chain(self.compiler.iter().flat_map(|m| m.values().cloned()))
    }

    fn record(
        &mut self,
        diags: &[jarrah::Diagnostic],
        sources: &[(String, String)],
        map: &jarrah::SourceMap,
    ) {
        let Some(messages) = &mut self.compiler else {
            return;
        };
        for d in diags {
            // OldNames handles W0003, including files the resolver passed over.
            if d.severity != jarrah::Severity::Warning || d.code == "W0003" {
                continue;
            }
            // A helper's global offset changes with each importing script.
            let Some((info, offset)) = map.local(d.span.lo) else {
                continue;
            };
            let Some((_, source)) = sources.iter().find(|(p, _)| *p == info.path) else {
                continue;
            };
            let path = Path::new(&info.path);
            let file = path.canonicalize().unwrap_or_else(|_| path.to_owned());
            let message = format!("[{}] {}", d.code, d.message);
            let key = (file, offset, message.clone());
            messages.entry(key).or_insert_with(|| {
                let prefix = &source.as_bytes()[..offset as usize];
                let line = prefix.iter().filter(|&&b| b == b'\n').count() + 1;
                crate::secrets::redact::scrub(&format!("{}:{line}: {message}", path.display()))
            });
        }
    }
}

/// Compile all scripts; either every script compiles and satisfies its
/// contract, or the full diagnostic list comes back. Either way `warnings`
/// collects non-fatal diagnostics.
pub fn compile_all(
    pb: &Playbook,
    ctx: &Context,
    warnings: &mut ScriptWarnings,
) -> Result<ScriptSet, Vec<Diag>> {
    let mut diags = Vec::new();
    let mut resources = HashMap::new();
    let mut gatherers = HashMap::new();
    let mut probes = HashMap::new();
    // Scenario scripts compile against an augmented context (the `testlab`
    // module on top of the host API); built lazily, only when present.
    let mut scenario_ctx: Option<Context> = None;

    for pkg in pb.packages.values() {
        // Every script of this package resolves imports against its own
        // `lib/` first, then the playbook's. The built-in package has no
        // directory: its helpers come from the binary.
        let resolver = if pkg.is_builtin() {
            WeaveResolver::embedded()
        } else {
            WeaveResolver::new(vec![pkg.dir.join("lib"), pb.root.join("lib")])
        };

        for res in pkg.resources.values() {
            let path = res.script.display_path();
            if let Some((unit, source)) =
                compile_script(ctx, &resolver, &res.script, &mut diags, warnings)
            {
                let check = entry_kind::<CheckResult>(&unit, "check", &path, &source, &mut diags);
                let apply = entry_kind::<ApplyResult>(&unit, "apply", &path, &source, &mut diags);
                if let (Some(check), Some(apply)) = (check, apply) {
                    resources.insert(
                        format!("{}.{}", pkg.name, res.name),
                        CompiledResource { unit, check, apply },
                    );
                }
            }
        }
        for g in pkg.gatherers.values() {
            let path = g.script.display_path();
            if let Some((unit, source)) =
                compile_script(ctx, &resolver, &g.script, &mut diags, warnings)
            {
                let gather = entry_kind::<DynValue>(&unit, "gather", &path, &source, &mut diags);
                if let Some(gather) = gather {
                    gatherers.insert(
                        format!("{}.{}", pkg.name, g.name),
                        CompiledGatherer { unit, gather },
                    );
                }
            }
        }
        for p in pkg.probes.values() {
            if let Some(probe) = compile_probe(ctx, &resolver, &p.script, &mut diags, warnings) {
                probes.insert(format!("{}.{}", pkg.name, p.name), probe);
            }
        }
        for t in &pkg.tests {
            let Some(script) = &t.verify else {
                continue;
            };
            if let Some((unit, source)) = compile_one(ctx, &resolver, script, &mut diags, warnings)
            {
                entry_kind::<bool>(&unit, "verify", script, &source, &mut diags);
            }
        }
        for s in &pkg.scenarios {
            let sctx = scenario_ctx.get_or_insert_with(crate::hostapi::scenario_context);
            if let Some((unit, source)) =
                compile_one(sctx, &resolver, &s.script, &mut diags, warnings)
            {
                check_run_contract(&unit, &s.script, &source, &mut diags);
            }
        }
        if !pkg.is_builtin() {
            compile_lib(ctx, &resolver, &pkg.dir.join("lib"), &mut diags, warnings);
        }
    }
    // Playbook-level helpers see only each other; playbook probes see them.
    let root_resolver = WeaveResolver::new(vec![pb.root.join("lib")]);
    for p in pb.probes.values() {
        if let Some(probe) = compile_probe(ctx, &root_resolver, &p.script, &mut diags, warnings) {
            probes.insert(p.name.clone(), probe);
        }
    }
    compile_lib(
        ctx,
        &root_resolver,
        &pb.root.join("lib"),
        &mut diags,
        warnings,
    );

    if diags.is_empty() {
        Ok(ScriptSet {
            resources,
            gatherers,
            probes,
        })
    } else {
        Err(diags)
    }
}

fn compile_probe(
    ctx: &Context,
    resolver: &WeaveResolver,
    script: &ScriptSource,
    diags: &mut Vec<Diag>,
    warnings: &mut ScriptWarnings,
) -> Option<CompiledProbe> {
    let path = script.display_path();
    let (unit, source) = compile_script(ctx, resolver, script, diags, warnings)?;
    let ready = entry_kind::<bool>(&unit, "ready", &path, &source, diags)?;
    Some(CompiledProbe { unit, ready })
}

/// Compile one script and everything it imports. The whole graph becomes
/// a single `CompiledUnit` of which only the entry file exports functions,
/// so the entry-point contracts are checked against this script alone.
/// The returned source is the entry file's, for the contract diagnostics
/// that point at it.
fn compile_one(
    ctx: &Context,
    resolver: &WeaveResolver,
    path: &Path,
    diags: &mut Vec<Diag>,
    warnings: &mut ScriptWarnings,
) -> Option<(CompiledUnit, String)> {
    compile_script(
        ctx,
        resolver,
        &ScriptSource::File(path.to_path_buf()),
        diags,
        warnings,
    )
}

/// `compile_one` over either kind of source. Embedded scripts compile from
/// memory under a `<weave>/…` name, which is what diagnostics and the
/// Jarrah source map then show.
fn compile_script(
    ctx: &Context,
    resolver: &WeaveResolver,
    script: &ScriptSource,
    diags: &mut Vec<Diag>,
    warnings: &mut ScriptWarnings,
) -> Option<(CompiledUnit, String)> {
    warnings.old_names.loaded(&script.display_path());
    compile_source(ctx, resolver, script, diags, warnings)
}

/// `compile_script` without a look at the name of the script itself, only at
/// the names of what it imports.
fn compile_source(
    ctx: &Context,
    resolver: &WeaveResolver,
    script: &ScriptSource,
    diags: &mut Vec<Diag>,
    warnings: &mut ScriptWarnings,
) -> Option<(CompiledUnit, String)> {
    let path = script.display_path();
    let source = match script.read() {
        Ok(s) => s,
        Err(e) => {
            diags.push(Diag::bare(e));
            return None;
        }
    };
    let result = ctx.compile_entry(&path.display().to_string(), &source, resolver);
    let sources = match &result {
        Ok(compiled) => &compiled.sources,
        Err(failure) => &failure.sources,
    };
    // The first source is the script itself.
    for (import, _) in sources.iter().skip(1) {
        warnings.old_names.loaded(Path::new(import));
    }
    for (used, old) in resolver.passed_over.lock().unwrap().drain(..) {
        warnings.old_names.ignored(&old, &used);
    }
    match result {
        Ok(compiled) => {
            warnings.record(
                &compiled.warnings,
                &compiled.sources,
                &compiled.unit.source_map,
            );
            Some((compiled.unit, source))
        }
        Err(failure) => {
            warnings.record(&failure.diags, &failure.sources, &failure.source_map);
            // Spans address the whole import graph, so the source map
            // decides which file each diagnostic is rendered against.
            diags.extend(Diag::from_jarrah(
                &failure.diags,
                &failure.sources,
                &failure.source_map,
            ));
            None
        }
    }
}

/// Shared Jarrah code under `lib/` (each of [`SCRIPT_EXTS`]) must compile
/// too, and may import its siblings — `compile_source` passes the same
/// resolver, so a helper that `use`s another helper validates here rather
/// than failing later inside the resource that imports it.
///
/// With `x.jrh` and `x.ws` side by side, `use x` never takes the old one, so
/// its warning says that and not how to rename it.
fn compile_lib(
    ctx: &Context,
    resolver: &WeaveResolver,
    dir: &Path,
    diags: &mut Vec<Diag>,
    warnings: &mut ScriptWarnings,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| old_names::is_script(p))
        .collect();
    paths.sort();
    for path in &paths {
        for old in old_names::passed_over(path) {
            warnings.old_names.ignored(&old, path);
        }
    }
    for path in paths {
        warnings.old_names.in_lib(&path);
        if let Some(diag) = shadowed_by_host_module(ctx, &path) {
            diags.push(diag);
            continue;
        }
        let script = ScriptSource::File(path);
        compile_source(ctx, resolver, &script, diags, warnings);
    }
}

/// A `lib/<name>.jrh` (or an old ending) named after a host module can never
/// be imported: the resolver gives host modules precedence, so `use <name>` binds the host
/// API and every call into the file fails as a missing item. A new host
/// module can collide with a helper that worked on the previous release,
/// so this names the cause instead of leaving a missing-item error.
fn shadowed_by_host_module(ctx: &Context, path: &Path) -> Option<Diag> {
    let stem = path.file_stem()?.to_str()?;
    ctx.registry().module(stem)?;
    Some(Diag::bare(format!(
        "{}: lib module '{stem}' is shadowed by the host module '{stem}', so `use {stem}` \
         never reaches this file; rename the file (and its `use` lines)",
        path.display()
    )))
}

/// Verify a scenario script exports `run(lab: Lab) -> bool` (or the
/// `Result[bool, string]` variant).
fn check_run_contract(unit: &CompiledUnit, path: &Path, source: &str, diags: &mut Vec<Diag>) {
    use crate::hostapi::testlab::Lab;
    if unit.fn_handle::<(Lab,), bool>("run").is_ok() {
        return;
    }
    if let Err(e) = unit.fn_handle::<(Lab,), Result<bool, String>>("run") {
        diags.push(Diag::spanned(
            format!("scenario script does not satisfy the 'run(lab: Lab) -> bool' contract: {e}"),
            "this script",
            path,
            source,
            (0, 0),
        ));
    }
}

/// Verify `name` is exported with one of the two accepted signatures.
fn entry_kind<R>(
    unit: &CompiledUnit,
    name: &str,
    path: &Path,
    source: &str,
    diags: &mut Vec<Diag>,
) -> Option<EntryKind>
where
    R: jarrah::FromValue + jarrah::ScriptType + 'static,
{
    if unit.fn_handle::<(DynValue,), R>(name).is_ok() {
        return Some(EntryKind::Plain);
    }
    match unit.fn_handle::<(DynValue,), Result<R, String>>(name) {
        Ok(_) => Some(EntryKind::Fallible),
        Err(e) => {
            diags.push(Diag::spanned(
                format!("script does not satisfy the '{name}' contract: {e}"),
                "this script",
                path,
                source,
                (0, 0),
            ));
            None
        }
    }
}
