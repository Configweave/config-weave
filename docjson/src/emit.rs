//! DocJson → AST sync for the graphical editors.
//!
//! The doc is synced onto the *current file's* `parse_for_edit` AST:
//! managed blocks are matched by (kind, `_orig`-or-name), updated in
//! place (their comments ride `leading_trivia` and survive), built
//! fresh when new, dropped when absent from the doc, and reordered to
//! doc order. Items the forms don't manage (comments, `let`s, unknown
//! block kinds, stray fields) keep their positions relative to the
//! managed region. The result renders through the canonical printer,
//! then re-parses as a belt-and-braces check.

use wcl_lang::ast::{Block, Expr, Item, Source, Span, Trivia};
use wcl_lang::format::to_source;
use wcl_lang::parse_for_edit;

use crate::docjson::*;
use crate::inspect_ast::find_top_block;
use crate::wcl_edit::{build_block, set_label, set_or_insert_field, string_literal_expr};

type Diags = Vec<String>;

/// Sync `doc` onto `base_source` (the current file text; empty for a
/// new file) and return the rendered WCL.
pub fn render_playbook(base_source: &str, doc: &PlaybookDoc) -> Result<String, Diags> {
    let mut src = parse_base(base_source)?;
    sync_playbook(&mut src, doc)?;
    finish(src)
}

pub fn render_package(base_source: &str, doc: &PackageDoc) -> Result<String, Diags> {
    let mut src = parse_base(base_source)?;
    sync_package(&mut src, doc)?;
    finish(src)
}

fn parse_base(source: &str) -> Result<Source, Diags> {
    parse_for_edit(source, "edit.wcl")
        .map_err(|e| vec![format!("current file does not parse: {e}")])
}

fn finish(src: Source) -> Result<String, Diags> {
    let rendered = to_source(&src);
    // The printer is well-tested, but a file we cannot re-parse must
    // never reach disk.
    parse_for_edit(&rendered, "rendered.wcl")
        .map_err(|e| vec![format!("internal: rendered WCL does not re-parse: {e}")])?;
    Ok(rendered)
}

// ------------------------------------------------------------ playbook

pub fn sync_playbook(src: &mut Source, doc: &PlaybookDoc) -> Result<(), Diags> {
    let block = ensure_top_block(src, "playbook", &doc.name);
    set_label(block, 0, string_literal_expr(&doc.name));
    set_or_insert_field(block, "description", string_literal_expr(&doc.description));
    set_opt_string(block, "version", doc.version.as_deref());

    let mut diags = Vec::new();
    let mut ordered: Vec<Block> = Vec::new();
    let mut pool = extract_managed(&mut block.items, &["gather", "vars", "probe", "play"]);

    // Canonical section order: gathers, vars, probes, plays.
    for g in &doc.gathers {
        let mut b = take_or_new(&mut pool, "gather", g.orig.as_ref().unwrap_or(&g.name));
        sync_gather(&mut b, g, &mut diags);
        ordered.push(b);
    }
    if !doc.vars.is_empty() {
        let mut b = take_singleton(&mut pool, "vars");
        sync_kvs(&mut b, &doc.vars, &mut diags);
        ordered.push(b);
    }
    for p in &doc.probes {
        let mut b = take_or_new(&mut pool, "probe", p.orig.as_ref().unwrap_or(&p.name));
        sync_probe(&mut b, p, &mut diags);
        ordered.push(b);
    }
    for p in &doc.plays {
        let mut b = take_or_new(&mut pool, "play", p.orig.as_ref().unwrap_or(&p.name));
        sync_play(&mut b, p, &mut diags);
        ordered.push(b);
    }

    splice(&mut block.items, pool.insert_at, ordered);
    if diags.is_empty() { Ok(()) } else { Err(diags) }
}

fn sync_gather(b: &mut Block, doc: &GatherDoc, diags: &mut Diags) {
    set_label(b, 0, string_literal_expr(&doc.name));
    set_opt_string(b, "description", doc.description.as_deref());
    set_or_insert_field(b, "from", string_literal_expr(&doc.from));
    sync_kv_child(b, "params", &doc.params, diags);
}

fn sync_play(b: &mut Block, doc: &PlayDoc, diags: &mut Diags) {
    set_label(b, 0, string_literal_expr(&doc.name));
    set_or_insert_field(b, "description", string_literal_expr(&doc.description));
    match doc.parallel {
        Some(v) => set_or_insert_field(b, "parallel", Expr::Bool(v)),
        None => remove_field(b, "parallel"),
    }
    sync_play_items(b, &doc.items, diags);
}

fn sync_play_items(parent: &mut Block, docs: &[PlayItemDoc], diags: &mut Diags) {
    let mut ordered: Vec<Block> = Vec::new();
    let mut pool = extract_managed(&mut parent.items, &["step", "container"]);
    for item in docs {
        match item {
            PlayItemDoc::Step(s) => {
                let mut b = take_or_new(&mut pool, "step", s.orig.as_ref().unwrap_or(&s.name));
                sync_step(&mut b, s, diags);
                ordered.push(b);
            }
            PlayItemDoc::Container(c) => {
                let mut b = take_or_new(&mut pool, "container", c.orig.as_ref().unwrap_or(&c.name));
                sync_container(&mut b, c, diags);
                ordered.push(b);
            }
        }
    }
    splice(&mut parent.items, pool.insert_at, ordered);
}

fn sync_step(b: &mut Block, doc: &StepDoc, diags: &mut Diags) {
    set_label(b, 0, string_literal_expr(&doc.name));
    set_or_insert_field(b, "description", string_literal_expr(&doc.description));
    set_opt_string(b, "resource", doc.resource.as_deref());
    sync_wait(b, &doc.wait, diags);
    set_opt_expr(b, "condition", doc.condition.as_deref(), diags);
    set_string_list(b, "requires", &doc.requires);
    set_opt_string(b, "concurrency", doc.concurrency.as_deref());
    sync_kv_child(b, "properties", &doc.properties, diags);
}

/// A step's wait fields; each absent one is removed, so a wait step
/// turned back into a resource step drops them all.
fn sync_wait(b: &mut Block, doc: &WaitDoc, diags: &mut Diags) {
    set_opt_string(b, "wait_for", doc.wait_for.as_deref());
    set_opt_expr(b, "interval", doc.interval.as_deref(), diags);
    set_opt_expr(b, "timeout", doc.timeout.as_deref(), diags);
    match &doc.fail_on_error {
        Some(v) => match val_to_expr(v) {
            Ok(e) => set_or_insert_field(b, "fail_on_error", e),
            Err(e) => diags.push(format!("field 'fail_on_error': {e}")),
        },
        None => remove_field(b, "fail_on_error"),
    }
}

fn sync_container(b: &mut Block, doc: &ContainerDoc, diags: &mut Diags) {
    set_label(b, 0, string_literal_expr(&doc.name));
    set_or_insert_field(b, "description", string_literal_expr(&doc.description));
    set_opt_expr(b, "condition", doc.condition.as_deref(), diags);
    sync_play_items(b, &doc.items, diags);
}

// ------------------------------------------------------------- package

pub fn sync_package(src: &mut Source, doc: &PackageDoc) -> Result<(), Diags> {
    let block = ensure_top_block(src, "package", &doc.name);
    set_label(block, 0, string_literal_expr(&doc.name));
    set_or_insert_field(block, "description", string_literal_expr(&doc.description));

    let mut diags = Vec::new();
    let mut ordered: Vec<Block> = Vec::new();
    let mut pool = extract_managed(
        &mut block.items,
        &[
            "gatherer",
            "resource",
            "probe",
            "composite",
            "test",
            "scenario",
        ],
    );

    for g in &doc.gatherers {
        let mut b = take_or_new(&mut pool, "gatherer", g.orig.as_ref().unwrap_or(&g.name));
        sync_gatherer(&mut b, g, &mut diags);
        ordered.push(b);
    }
    for r in &doc.resources {
        let mut b = take_or_new(&mut pool, "resource", r.orig.as_ref().unwrap_or(&r.name));
        sync_resource(&mut b, r, &mut diags);
        ordered.push(b);
    }
    for p in &doc.probes {
        let mut b = take_or_new(&mut pool, "probe", p.orig.as_ref().unwrap_or(&p.name));
        sync_probe(&mut b, p, &mut diags);
        ordered.push(b);
    }
    for c in &doc.composites {
        let mut b = take_or_new(&mut pool, "composite", c.orig.as_ref().unwrap_or(&c.name));
        sync_composite(&mut b, c, &mut diags);
        ordered.push(b);
    }
    for t in &doc.tests {
        let mut b = take_or_new(&mut pool, "test", t.orig.as_ref().unwrap_or(&t.name));
        sync_test(&mut b, t, &mut diags);
        ordered.push(b);
    }
    for s in &doc.scenarios {
        let mut b = take_or_new(&mut pool, "scenario", s.orig.as_ref().unwrap_or(&s.name));
        sync_scenario(&mut b, s);
        ordered.push(b);
    }

    splice(&mut block.items, pool.insert_at, ordered);
    if diags.is_empty() { Ok(()) } else { Err(diags) }
}

fn sync_gatherer(b: &mut Block, doc: &GathererDoc, diags: &mut Diags) {
    set_label(b, 0, string_literal_expr(&doc.name));
    set_or_insert_field(b, "description", string_literal_expr(&doc.description));
    set_or_insert_field(b, "script", string_literal_expr(&doc.script));
    sync_params(b, &doc.params, diags);
}

fn sync_resource(b: &mut Block, doc: &ResourceDoc, diags: &mut Diags) {
    set_label(b, 0, string_literal_expr(&doc.name));
    set_or_insert_field(b, "description", string_literal_expr(&doc.description));
    set_or_insert_field(b, "script", string_literal_expr(&doc.script));
    set_opt_string(b, "concurrency", doc.concurrency.as_deref());
    set_opt_string(b, "lock", doc.lock.as_deref());
    sync_params(b, &doc.params, diags);
}

fn sync_probe(b: &mut Block, doc: &ProbeDoc, diags: &mut Diags) {
    set_label(b, 0, string_literal_expr(&doc.name));
    set_or_insert_field(b, "description", string_literal_expr(&doc.description));
    set_or_insert_field(b, "script", string_literal_expr(&doc.script));
    sync_params(b, &doc.params, diags);
}

fn sync_composite(b: &mut Block, doc: &CompositeDoc, diags: &mut Diags) {
    set_label(b, 0, string_literal_expr(&doc.name));
    set_or_insert_field(b, "description", string_literal_expr(&doc.description));
    sync_params_of(b, "arg", &doc.args, diags);

    let mut ordered: Vec<Block> = Vec::new();
    let mut pool = extract_managed(&mut b.items, &["step"]);
    for s in &doc.steps {
        let mut c = take_or_new(&mut pool, "step", s.orig.as_ref().unwrap_or(&s.name));
        sync_composite_step(&mut c, s, diags);
        ordered.push(c);
    }
    splice(&mut b.items, pool.insert_at, ordered);
}

fn sync_composite_step(b: &mut Block, doc: &CompositeStepDoc, diags: &mut Diags) {
    set_label(b, 0, string_literal_expr(&doc.name));
    set_or_insert_field(b, "description", string_literal_expr(&doc.description));
    set_opt_string(b, "resource", doc.resource.as_deref());
    sync_wait(b, &doc.wait, diags);
    set_opt_expr(b, "condition", doc.condition.as_deref(), diags);
    set_string_list(b, "requires", &doc.requires);
    set_opt_string(b, "concurrency", doc.concurrency.as_deref());
    sync_kv_child(b, "properties", &doc.properties, diags);
}

fn sync_params(parent: &mut Block, docs: &[ParamDoc], diags: &mut Diags) {
    sync_params_of(parent, "param", docs, diags)
}

/// `sync_params` over an arbitrary declaration block kind: resources,
/// gatherers and probes declare `param`, composites declare `arg`.
fn sync_params_of(parent: &mut Block, kind: &str, docs: &[ParamDoc], diags: &mut Diags) {
    let mut ordered: Vec<Block> = Vec::new();
    let mut pool = extract_managed(&mut parent.items, &[kind]);
    for p in docs {
        let mut b = take_or_new(&mut pool, kind, p.orig.as_ref().unwrap_or(&p.name));
        set_label(&mut b, 0, string_literal_expr(&p.name));
        set_or_insert_field(&mut b, "description", string_literal_expr(&p.description));
        set_or_insert_field(&mut b, "type", string_literal_expr(&p.ty));
        match p.required {
            Some(v) => set_or_insert_field(&mut b, "required", Expr::Bool(v)),
            None => remove_field(&mut b, "required"),
        }
        match &p.default {
            Some(v) => match val_to_expr(v) {
                Ok(e) => set_or_insert_field(&mut b, "default", e),
                Err(e) => diags.push(format!("{kind} '{}' default: {e}", p.name)),
            },
            None => remove_field(&mut b, "default"),
        }
        ordered.push(b);
    }
    splice(&mut parent.items, pool.insert_at, ordered);
}

fn sync_test(b: &mut Block, doc: &TestDoc, diags: &mut Diags) {
    set_label(b, 0, string_literal_expr(&doc.name));
    set_or_insert_field(b, "description", string_literal_expr(&doc.description));
    set_opt_string(b, "image", doc.image.as_deref());
    set_opt_string(b, "template", doc.template.as_deref());
    set_opt_string(b, "memory", doc.memory.as_deref());
    set_opt_string(b, "group", doc.group.as_deref());
    set_opt_int(b, "jobs", doc.jobs);
    set_opt_string(b, "ready", doc.ready.as_deref());
    set_opt_int(b, "ready_timeout", doc.ready_timeout);
    set_opt_string(b, "setup", doc.setup.as_deref());
    set_opt_string(b, "verify", doc.verify.as_deref());

    let mut ordered: Vec<Block> = Vec::new();
    let mut pool = extract_managed(&mut b.items, &["step", "gather"]);
    for s in &doc.steps {
        let mut c = take_or_new(&mut pool, "step", s.orig.as_ref().unwrap_or(&s.name));
        sync_test_step(&mut c, s, diags);
        ordered.push(c);
    }
    for g in &doc.gathers {
        let mut c = take_or_new(&mut pool, "gather", g.orig.as_ref().unwrap_or(&g.name));
        sync_test_gather(&mut c, g, diags);
        ordered.push(c);
    }
    splice(&mut b.items, pool.insert_at, ordered);
}

fn sync_test_step(b: &mut Block, doc: &TestStepDoc, diags: &mut Diags) {
    set_label(b, 0, string_literal_expr(&doc.name));
    set_or_insert_field(b, "description", string_literal_expr(&doc.description));
    set_or_insert_field(b, "resource", string_literal_expr(&doc.resource));
    set_opt_string(b, "expect", doc.expect.as_deref());
    set_opt_expr(b, "condition", doc.condition.as_deref(), diags);
    set_string_list(b, "requires", &doc.requires);
    sync_kv_child(b, "properties", &doc.properties, diags);
}

fn sync_test_gather(b: &mut Block, doc: &TestGatherDoc, diags: &mut Diags) {
    set_label(b, 0, string_literal_expr(&doc.name));
    set_or_insert_field(b, "description", string_literal_expr(&doc.description));
    set_or_insert_field(b, "from", string_literal_expr(&doc.from));
    sync_kv_child(b, "params", &doc.params, diags);
    sync_kv_child(b, "expect", &doc.expect, diags);
}

fn sync_scenario(b: &mut Block, doc: &ScenarioDoc) {
    set_label(b, 0, string_literal_expr(&doc.name));
    set_or_insert_field(b, "description", string_literal_expr(&doc.description));
    set_or_insert_field(b, "lab", string_literal_expr(&doc.lab));
    set_or_insert_field(b, "script", string_literal_expr(&doc.script));
}

// -------------------------------------------------------------- shared

/// The top-level managed block, created (appended) when the base file
/// doesn't have one yet — the "new file" path.
fn ensure_top_block<'a>(src: &'a mut Source, kind: &str, name: &str) -> &'a mut Block {
    let exists = find_top_block(src, kind).is_some();
    if !exists {
        let block = build_block(kind, &[], vec![string_literal_expr(name)], vec![]);
        crate::wcl_edit::append_top_level_block(src, block);
    }
    src.items
        .iter_mut()
        .find_map(|i| match i {
            Item::Block(b) if b.kind == kind => Some(b),
            _ => None,
        })
        .expect("just ensured")
}

/// Managed child blocks pulled out of `items`, remembering where the
/// managed region started so unmanaged neighbours keep their place.
struct Pool {
    blocks: Vec<Block>,
    insert_at: usize,
}

fn extract_managed(items: &mut Vec<Item>, kinds: &[&str]) -> Pool {
    let mut blocks = Vec::new();
    let mut insert_at = None;
    let mut kept = Vec::with_capacity(items.len());
    for item in items.drain(..) {
        match item {
            Item::Block(b) if kinds.contains(&b.kind.as_str()) => {
                insert_at.get_or_insert(kept.len());
                blocks.push(b);
            }
            other => kept.push(other),
        }
    }
    *items = kept;
    Pool {
        blocks,
        insert_at: insert_at.unwrap_or(items.len()),
    }
}

/// Take the pool block matching (kind, name), or build a fresh one.
fn take_or_new(pool: &mut Pool, kind: &str, name: &str) -> Block {
    let found = pool.blocks.iter().position(|b| {
        b.kind == kind
            && matches!(b.labels.first(), Some(Expr::Utf8(s) | Expr::Ascii(s)) if s == name)
    });
    match found {
        Some(i) => pool.blocks.remove(i),
        None => build_block(kind, &[], vec![string_literal_expr(name)], vec![]),
    }
}

/// Take the single label-less block of `kind` (vars), or build one.
fn take_singleton(pool: &mut Pool, kind: &str) -> Block {
    match pool.blocks.iter().position(|b| b.kind == kind) {
        Some(i) => pool.blocks.remove(i),
        None => build_block(kind, &[], vec![], vec![]),
    }
}

/// Insert the doc-ordered managed blocks back where the region started,
/// separated by blank lines (the printer collapses runs to one).
fn splice(items: &mut Vec<Item>, at: usize, blocks: Vec<Block>) {
    let at = at.min(items.len());
    for (offset, mut b) in blocks.into_iter().enumerate() {
        let very_first = at == 0 && offset == 0 && items.is_empty();
        if !very_first
            && !b
                .leading_trivia
                .iter()
                .any(|t| matches!(t, Trivia::BlankLine))
        {
            b.leading_trivia.insert(0, Trivia::BlankLine);
        }
        items.insert(at + offset, Item::Block(b));
    }
}

fn remove_field(b: &mut Block, name: &str) {
    b.items
        .retain(|i| !matches!(i, Item::Field(f) if f.name == name));
}

fn set_opt_string(b: &mut Block, name: &str, value: Option<&str>) {
    match value {
        Some(v) => set_or_insert_field(b, name, string_literal_expr(v)),
        None => remove_field(b, name),
    }
}

fn set_opt_int(b: &mut Block, name: &str, value: Option<i64>) {
    match value {
        Some(v) => set_or_insert_field(b, name, Expr::I64(v)),
        None => remove_field(b, name),
    }
}

fn set_opt_expr(b: &mut Block, name: &str, source: Option<&str>, diags: &mut Diags) {
    match source {
        None => remove_field(b, name),
        Some(src) => match wcl_lang::parse_expr(src, name) {
            Ok(e) => set_or_insert_field(b, name, e),
            Err(e) => diags.push(format!("field '{name}': invalid expression: {e}")),
        },
    }
}

fn set_string_list(b: &mut Block, name: &str, values: &[String]) {
    if values.is_empty() {
        remove_field(b, name);
        return;
    }
    let elements: Vec<Expr> = values.iter().map(|v| string_literal_expr(v)).collect();
    let elem_trivia = elements.iter().map(|_| Default::default()).collect();
    set_or_insert_field(
        b,
        name,
        Expr::ListLit {
            elements,
            elem_trivia,
            trailing_trivia: Vec::new(),
            span: Span::new(0, 0),
        },
    );
}

fn val_to_expr(v: &Val) -> Result<Expr, String> {
    match v {
        Val::Expr(src) => {
            wcl_lang::parse_expr(src, "value").map_err(|e| format!("invalid expression: {e}"))
        }
        Val::Lit(json) => match json {
            serde_json::Value::String(s) => Ok(string_literal_expr(s)),
            serde_json::Value::Bool(b) => Ok(Expr::Bool(*b)),
            serde_json::Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    Ok(Expr::I64(i))
                } else if let Some(f) = n.as_f64() {
                    Ok(Expr::F64(f))
                } else {
                    Err("unsupported number literal".into())
                }
            }
            _ => Err("lists and maps must use expression mode".into()),
        },
    }
}

/// Sync a schemaless kv child block: rewrite its fields to the doc's
/// keys/order (each surviving field keeps its trivia), drop the block
/// when the doc has no entries.
fn sync_kv_child(parent: &mut Block, kind: &str, kvs: &[Kv], diags: &mut Diags) {
    let existing = parent
        .items
        .iter()
        .position(|i| matches!(i, Item::Block(b) if b.kind == kind));
    if kvs.is_empty() {
        if let Some(i) = existing {
            parent.items.remove(i);
        }
        return;
    }
    match existing {
        Some(i) => {
            let Item::Block(map) = &mut parent.items[i] else {
                unreachable!()
            };
            sync_kvs(map, kvs, diags);
        }
        None => {
            let mut map = build_block(kind, &[], vec![], vec![]);
            sync_kvs(&mut map, kvs, diags);
            parent.items.push(Item::Block(map));
        }
    }
}

fn sync_kvs(map: &mut Block, kvs: &[Kv], diags: &mut Diags) {
    // Extraction failed closed on non-field items, so rebuilding from
    // the field pool loses nothing.
    let mut pool: Vec<wcl_lang::ast::Field> = Vec::new();
    for item in map.items.drain(..) {
        if let Item::Field(f) = item {
            pool.push(f);
        }
    }
    for kv in kvs {
        let expr = match val_to_expr(&kv.value) {
            Ok(e) => e,
            Err(e) => {
                diags.push(format!("key '{}': {e}", kv.key));
                continue;
            }
        };
        match pool.iter().position(|f| f.name == kv.key) {
            Some(i) => {
                let mut f = pool.remove(i);
                f.expr = expr;
                map.items.push(Item::Field(f));
            }
            None => {
                let mut b = build_block("x", &[], vec![], vec![(kv.key.clone(), expr)]);
                map.items.push(b.items.remove(0));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inspect_ast::{extract_package, extract_playbook};

    // Fixtures live in the workspace root's testdata/, one level up.
    fn fixture(rel: &str) -> String {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join(rel);
        std::fs::read_to_string(path).unwrap()
    }

    #[test]
    fn playbook_roundtrip_is_a_fixed_point_after_one_canonicalization() {
        let source = fixture("testdata/sample/playbook.wcl");
        let ast = parse_for_edit(&source, "t").unwrap();
        let doc = extract_playbook(&ast).unwrap();

        let once = render_playbook(&source, &doc).unwrap();
        let ast2 = parse_for_edit(&once, "t").unwrap();
        let doc2 = extract_playbook(&ast2).unwrap();
        // Names lose their `_orig` distinction on re-extract; compare
        // with orig stripped by rendering both docs to JSON.
        assert_eq!(
            serde_json::to_value(&doc).unwrap(),
            serde_json::to_value(&doc2).unwrap()
        );

        let twice = render_playbook(&once, &doc2).unwrap();
        assert_eq!(once, twice, "second render must be byte-identical");
    }

    #[test]
    fn package_roundtrip_is_a_fixed_point_after_one_canonicalization() {
        let source = fixture("testdata/sample/pkgs/core/package.wcl");
        let ast = parse_for_edit(&source, "t").unwrap();
        let doc = extract_package(&ast).unwrap();

        let once = render_package(&source, &doc).unwrap();
        let doc2 = extract_package(&parse_for_edit(&once, "t").unwrap()).unwrap();
        assert_eq!(
            serde_json::to_value(&doc).unwrap(),
            serde_json::to_value(&doc2).unwrap()
        );
        let twice = render_package(&once, &doc2).unwrap();
        assert_eq!(once, twice);
    }

    #[test]
    fn resource_lock_roundtrips() {
        let source = "\
package \"demo\" {
  description = \"d\"

  resource \"thing\" {
    description = \"t\"
    script = \"resources/thing.jrh\"
    lock = \"db\"
  }
}
";
        let doc = extract_package(&parse_for_edit(source, "t").unwrap()).unwrap();
        assert_eq!(doc.resources[0].lock.as_deref(), Some("db"));
        let once = render_package(source, &doc).unwrap();
        assert!(once.contains("lock = \"db\""), "{once}");
    }

    #[test]
    fn test_runtime_fields_roundtrip() {
        let source = "\
package \"demo\" {
  description = \"d\"

  test \"t\" {
    description = \"t\"
    image = \"debian:12\"
    jobs = 2
    ready = \"true\"
    ready_timeout = 30
    step \"s\" {
      description = \"s\"
      resource = \"thing\"
    }
  }
}
";
        let doc = extract_package(&parse_for_edit(source, "t").unwrap()).unwrap();
        assert_eq!(doc.tests[0].jobs, Some(2));
        let once = render_package(source, &doc).unwrap();
        assert!(once.contains("jobs = 2"), "{once}");
        assert_eq!(doc.tests[0].ready.as_deref(), Some("true"));
        assert!(once.contains("ready_timeout = 30"), "{once}");
    }

    /// A composite carries `arg` declarations and a body of steps, neither
    /// of which a resource has, so it needs its own fixed-point check.
    #[test]
    fn composite_roundtrip_is_a_fixed_point() {
        let source = "\
package \"demo\" {
  description = \"d\"

  composite \"pair\" {
    description = \"Two steps behind one name\"

    arg \"dir\" {
      description = \"Where to write\"
      type = \"string\"
      required = true
    }
    arg \"mode\" {
      description = \"How\"
      type = \"symbol\"
      default = :fast
    }

    step \"first\" {
      description = \"one\"
      resource = \"other.thing\"
      properties {
        path = args.dir
      }
    }

    step \"second\" {
      description = \"two\"
      resource = \"thing\"
      requires = [\"first\"]
      concurrency = \"exclusive\"
      properties {
        path = args.dir
      }
    }
  }
}
";
        let doc = extract_package(&parse_for_edit(source, "t").unwrap()).unwrap();
        assert_eq!(doc.composites.len(), 1);
        assert_eq!(doc.composites[0].args.len(), 2);
        assert_eq!(doc.composites[0].steps.len(), 2);
        assert_eq!(doc.composites[0].steps[1].requires, vec!["first"]);
        assert_eq!(
            doc.composites[0].steps[1].concurrency.as_deref(),
            Some("exclusive")
        );

        let once = render_package(source, &doc).unwrap();
        let doc2 = extract_package(&parse_for_edit(&once, "t").unwrap()).unwrap();
        assert_eq!(
            serde_json::to_value(&doc).unwrap(),
            serde_json::to_value(&doc2).unwrap()
        );
        let twice = render_package(&once, &doc2).unwrap();
        assert_eq!(once, twice);
    }

    /// A package probe (with params) beside a composite whose body has a
    /// wait step: both extract, and the wait step carries no `resource`.
    #[test]
    fn package_probe_and_composite_wait_step_extract_and_roundtrip() {
        let source = "\
package \"net\" {
  description = \"d\"

  resource \"svc\" {
    description = \"A service\"
    script = \"resources/svc.jrh\"
  }

  // Polls a URL.
  probe \"http_ok\" {
    description = \"Ready once a URL answers 2xx\"
    script = \"probes/http_ok.jrh\"
    param \"url\" {
      description = \"URL to request\"
      type = \"string\"
      required = true
    }
  }

  composite \"api\" {
    description = \"Start and wait\"
    arg \"patience\" {
      description = \"How long to wait\"
      type = \"duration\"
      default = 10min
    }
    step \"start\" {
      description = \"start\"
      resource = \"svc\"
    }
    step \"up\" {
      description = \"wait\"
      wait_for = \"http_ok\"
      interval = 5s
      timeout = args.patience
      fail_on_error = true
      requires = [\"start\"]
      properties {
        url = \"http://localhost/health\"
      }
    }
  }
}
";
        let doc = extract_package(&parse_for_edit(source, "t").unwrap()).unwrap();
        assert_eq!(doc.probes.len(), 1);
        let probe = &doc.probes[0];
        assert_eq!(probe.name, "http_ok");
        assert_eq!(probe.script, "probes/http_ok.jrh");
        assert_eq!(probe.params.len(), 1);
        assert_eq!(probe.params[0].name, "url");
        assert_eq!(probe.params[0].required, Some(true));

        let steps = &doc.composites[0].steps;
        assert_eq!(steps[0].resource.as_deref(), Some("svc"));
        assert_eq!(steps[0].wait, WaitDoc::default());
        let up = &steps[1];
        assert_eq!(up.resource, None);
        assert_eq!(up.wait.wait_for.as_deref(), Some("http_ok"));
        assert_eq!(up.wait.interval.as_deref(), Some("5s"));
        assert_eq!(up.wait.timeout.as_deref(), Some("args.patience"));
        assert_eq!(up.wait.fail_on_error, Some(Val::Lit(true.into())));

        // The JSON is flat: the wait keys sit beside the step's other keys,
        // and a resource step's shape is unchanged.
        let json = serde_json::to_value(&doc).unwrap();
        let up_json = &json["composites"][0]["steps"][1];
        assert_eq!(up_json["wait_for"], "http_ok");
        assert_eq!(up_json["timeout"], "args.patience");
        assert!(up_json.get("resource").is_none(), "{up_json}");
        let start_json = &json["composites"][0]["steps"][0];
        assert_eq!(start_json["resource"], "svc");
        assert!(start_json.get("wait_for").is_none(), "{start_json}");
        let back: PackageDoc = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(back, doc);

        let once = render_package(source, &doc).unwrap();
        assert!(once.contains("// Polls a URL."), "{once}");
        assert!(once.contains("probe \"http_ok\""), "{once}");
        assert!(once.contains("wait_for = \"http_ok\""), "{once}");
        assert!(once.contains("interval = 5s"), "{once}");
        assert!(once.contains("timeout = args.patience"), "{once}");
        assert!(once.contains("fail_on_error = true"), "{once}");
        let doc2 = extract_package(&parse_for_edit(&once, "t").unwrap()).unwrap();
        assert_eq!(json, serde_json::to_value(&doc2).unwrap());
        let twice = render_package(&once, &doc2).unwrap();
        assert_eq!(once, twice);
    }

    /// A playbook-local probe and a play-level wait step round-trip, and
    /// turning the wait step into a resource step drops every wait field.
    #[test]
    fn playbook_local_probe_and_wait_step_roundtrip() {
        let source = "\
playbook \"demo\" {
  description = \"d\"

  vars {
    patience = 3h
  }

  // Checks the database.
  probe \"db_up\" {
    description = \"Postgres answers\"
    script = \"probes/db_up.jrh\"
    param \"host\" {
      description = \"Host\"
      type = \"string\"
    }
  }

  play \"main\" {
    description = \"p\"

    step \"wait_db\" {
      description = \"Wait for the database\"
      wait_for = \"db_up\"
      timeout = vars.patience
      properties {
        host = \"db.internal\"
      }
    }

    step \"migrate\" {
      description = \"m\"
      resource = \"core.file_present\"
      requires = [\"wait_db\"]
    }
  }
}
";
        let mut doc = extract_playbook(&parse_for_edit(source, "t").unwrap()).unwrap();
        assert_eq!(doc.probes.len(), 1);
        assert_eq!(doc.probes[0].name, "db_up");
        assert_eq!(doc.probes[0].params[0].name, "host");
        let PlayItemDoc::Step(wait) = &doc.plays[0].items[0] else {
            panic!()
        };
        assert_eq!(wait.resource, None);
        assert_eq!(wait.wait.wait_for.as_deref(), Some("db_up"));
        assert_eq!(wait.wait.interval, None);
        assert_eq!(wait.wait.timeout.as_deref(), Some("vars.patience"));
        assert_eq!(wait.wait.fail_on_error, None);

        let once = render_playbook(source, &doc).unwrap();
        assert!(once.contains("// Checks the database."), "{once}");
        assert!(once.contains("probe \"db_up\""), "{once}");
        assert!(once.contains("wait_for = \"db_up\""), "{once}");
        assert!(once.contains("timeout = vars.patience"), "{once}");
        assert!(!once.contains("interval"), "{once}");
        let doc2 = extract_playbook(&parse_for_edit(&once, "t").unwrap()).unwrap();
        assert_eq!(
            serde_json::to_value(&doc).unwrap(),
            serde_json::to_value(&doc2).unwrap()
        );
        assert_eq!(once, render_playbook(&once, &doc2).unwrap());

        // Editing: wait step -> resource step, and the probe removed.
        if let PlayItemDoc::Step(s) = &mut doc.plays[0].items[0] {
            s.resource = Some("core.file_present".into());
            s.wait = WaitDoc::default();
        }
        doc.probes.clear();
        let edited = render_playbook(source, &doc).unwrap();
        assert!(!edited.contains("probe \"db_up\""), "{edited}");
        assert!(!edited.contains("wait_for"), "{edited}");
        assert!(!edited.contains("timeout"), "{edited}");
    }

    /// DocJson from before probes existed (no `probes`, every step with a
    /// `resource`) still deserializes and renders.
    #[test]
    fn pre_probe_docjson_still_deserializes() {
        let json = serde_json::json!({
            "name": "demo",
            "description": "d",
            "plays": [{
                "name": "main",
                "description": "p",
                "items": [{ "step": {
                    "name": "one",
                    "description": "s",
                    "resource": "core.file_present"
                }}]
            }]
        });
        let doc: PlaybookDoc = serde_json::from_value(json).unwrap();
        assert!(doc.probes.is_empty());
        let out = render_playbook("", &doc).unwrap();
        assert!(out.contains("resource = \"core.file_present\""), "{out}");
        assert!(!out.contains("probe"), "{out}");
    }

    #[test]
    fn comments_survive_an_unchanged_sync() {
        let source = "\
// The header comment.
playbook \"demo\" {
  description = \"d\"

  // Explains the play.
  play \"main\" {
    description = \"p\"

    // Explains the step.
    step \"one\" {
      description = \"s\"
      resource = \"core.file_present\"
      properties {
        path = \"/tmp/x\"
      }
    }
  }
}
";
        let doc = extract_playbook(&parse_for_edit(source, "t").unwrap()).unwrap();
        let out = render_playbook(source, &doc).unwrap();
        assert!(out.contains("// The header comment."), "{out}");
        assert!(out.contains("// Explains the play."), "{out}");
        assert!(out.contains("// Explains the step."), "{out}");
    }

    #[test]
    fn comments_ride_along_when_steps_are_reordered_and_renamed() {
        let source = "\
playbook \"demo\" {
  description = \"d\"

  play \"main\" {
    description = \"p\"

    // First step's comment.
    step \"one\" {
      description = \"s1\"
      resource = \"r.a\"
    }

    // Second step's comment.
    step \"two\" {
      description = \"s2\"
      resource = \"r.b\"
    }
  }
}
";
        let mut doc = extract_playbook(&parse_for_edit(source, "t").unwrap()).unwrap();
        // Reverse the steps and rename "two" -> "renamed" (orig stays).
        let PlayItemDoc::Step(_) = doc.plays[0].items[0] else {
            panic!()
        };
        doc.plays[0].items.reverse();
        if let PlayItemDoc::Step(s) = &mut doc.plays[0].items[0] {
            s.name = "renamed".into();
        }
        let out = render_playbook(source, &doc).unwrap();

        let renamed_pos = out.find("step \"renamed\"").expect("renamed step present");
        let one_pos = out.find("step \"one\"").expect("step one present");
        assert!(renamed_pos < one_pos, "reorder applied:\n{out}");
        // The comment travels with its (renamed) block.
        let comment_pos = out.find("// Second step's comment.").unwrap();
        assert!(comment_pos < renamed_pos && out[comment_pos..renamed_pos].len() < 40);
    }

    #[test]
    fn deleting_and_adding_entries_syncs() {
        let source = fixture("testdata/sample/playbook.wcl");
        let mut doc = extract_playbook(&parse_for_edit(&source, "t").unwrap()).unwrap();
        doc.plays.remove(1); // drop "noop"
        doc.vars.push(Kv {
            key: "extra".into(),
            value: Val::Expr("os.family".into()),
        });
        doc.plays[0].items.push(PlayItemDoc::Step(StepDoc {
            name: "brand-new".into(),
            orig: None,
            description: "added by the form".into(),
            resource: Some("core.file_present".into()),
            wait: WaitDoc::default(),
            condition: None,
            requires: vec!["make-a".into()],
            concurrency: Some("exclusive".into()),
            properties: vec![Kv {
                key: "path".into(),
                value: Val::Lit("/tmp/new".into()),
            }],
        }));

        let out = render_playbook(&source, &doc).unwrap();
        assert!(!out.contains("play \"noop\""));
        assert!(out.contains("extra = os.family"));
        assert!(out.contains("step \"brand-new\""));
        assert!(out.contains("requires = [\"make-a\"]"));
        assert!(out.contains("concurrency = \"exclusive\""));

        // And it still parses + extracts.
        extract_playbook(&parse_for_edit(&out, "t").unwrap()).unwrap();
    }

    #[test]
    fn rendering_from_an_empty_base_creates_the_file() {
        let doc = PlaybookDoc {
            name: "fresh".into(),
            description: "made in the GUI".into(),
            version: Some("0.1.0".into()),
            gathers: vec![],
            vars: vec![],
            probes: vec![],
            plays: vec![],
        };
        let out = render_playbook("", &doc).unwrap();
        assert!(out.contains("playbook \"fresh\""));
        assert!(out.contains("version = \"0.1.0\""));
    }

    #[test]
    fn bad_expression_text_is_a_diag_not_a_panic() {
        let source = fixture("testdata/sample/playbook.wcl");
        let mut doc = extract_playbook(&parse_for_edit(&source, "t").unwrap()).unwrap();
        if let PlayItemDoc::Step(s) = &mut doc.plays[0].items[0] {
            s.condition = Some("os.family ==".into());
        }
        let err = render_playbook(&source, &doc).unwrap_err();
        assert!(err[0].contains("condition"), "{err:?}");
    }

    #[test]
    fn schemaless_map_with_nested_block_fails_closed_on_extract() {
        let source = "\
playbook \"demo\" {
  description = \"d\"
  vars {
    ok = 1
    nested {
      x = 2
    }
  }
}
";
        let err = extract_playbook(&parse_for_edit(source, "t").unwrap()).unwrap_err();
        assert!(err[0].contains("not editable visually"), "{err:?}");
    }
}
