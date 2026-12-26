//! Unknown names in the expressions that only a run evaluates.
//!
//! The loader leaves a value that refers to a variable to run time, because
//! no gatherer has run yet. `validate` still has to tell a name that will
//! have a value from one that nothing binds. So it opens the documents as a
//! run does, with every gathered name in scope but without a value, and lets
//! WCL resolve the names.
//!
//! Evaluation stops at the first name without a value, which can hide an
//! unknown one behind it (`$"${os.family} ${typo}"`). For those expressions
//! the syntax tree is walked too. The walk only reports a name that no
//! enclosing block, no local binding and no root scope can bind: a name it
//! cannot judge is left to the planner.
//!
//! This is a stage of `validate` alone. A run evaluates only the play it was
//! asked for, with the real values in place, and stops before its first step
//! when it finds an unknown name there.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;

use wcl_lang::ast::{Expr, Item, Pattern, TemplatePart, VariantArgs, VariantPatArgs};
use wcl_lang::{Block, Document, EvalError, Field};

use crate::diag::{Diag, wcl_span};
use crate::model::{CompositeDecl, Playbook, label_string};

use super::run::{composite_document, find_composite};
use super::vars::{ARGS_BINDING, VarStore, is_pending};

/// The fields of a step or container that are evaluated at run time.
const DEFERRED_FIELDS: [&str; 4] = ["condition", "interval", "timeout", "fail_on_error"];

/// Report every unknown name in the playbook's variables, gather params and
/// plays, and in the body of every composite. `store` holds the overrides of
/// the command line, whose names count as known.
pub fn check(pb: &Playbook, store: &VarStore) -> Vec<Diag> {
    let store = store.without_facts(pb);
    let mut diags = Vec::new();
    match store.open_playbook(pb) {
        Ok(doc) => {
            let mut c = Checker {
                doc: &doc,
                file: pb.root.join("playbook.wcl"),
                source: &pb.source,
                args: None,
                hint: "declare it in `vars`, or supply it with --var",
                reported: HashSet::new(),
                indirect: Vec::new(),
                diags: &mut diags,
            };
            c.vars(pb, &store);
            if let Some(root) = doc.block("playbook") {
                c.gathers(&root);
                for play in root.blocks().filter(|b| b.kind() == "play") {
                    c.steps(&play, std::slice::from_ref(&root));
                }
            }
            c.finish();
        }
        Err(d) => diags.push(d),
    }
    composites(pb, &store, "", &pb.composites, &mut diags);
    for (name, pkg) in &pb.packages {
        composites(pb, &store, name, &pkg.composites, &mut diags);
    }
    diags
}

/// Check the bodies of one document's composites. Each is opened with every
/// argument in scope and none valued, whether or not a play invokes it.
fn composites(
    pb: &Playbook,
    store: &VarStore,
    package: &str,
    decls: &BTreeMap<String, CompositeDecl>,
    diags: &mut Vec<Diag>,
) {
    let Some((source, root)) = pb.composite_source(package) else {
        return;
    };
    let (filename, import) = composite_document(package);
    for decl in decls.values() {
        let args: BTreeSet<String> = decl.params.iter().map(|p| p.name.clone()).collect();
        let doc =
            match store.open_composite(source, &filename, root, import, &HashMap::new(), &args) {
                Ok(doc) => doc,
                Err(d) => {
                    diags.push(d);
                    continue;
                }
            };
        let Some(body) = find_composite(&doc, package, &decl.name) else {
            continue;
        };
        let file = if package.is_empty() {
            "playbook.wcl"
        } else {
            "package.wcl"
        };
        let mut c = Checker {
            doc: &doc,
            file: root.join(file),
            source,
            args: Some(&args),
            hint: "a composite body sees only its own arguments",
            reported: HashSet::new(),
            indirect: Vec::new(),
            diags,
        };
        let root = doc.block(if package.is_empty() {
            "playbook"
        } else {
            "package"
        });
        c.steps(&body, root.as_slice());
        c.finish();
    }
}

/// An unknown name that an expression reaches through a variable or a `let`.
struct Indirect {
    path: String,
    diag: Diag,
}

struct Checker<'a> {
    doc: &'a Document,
    file: PathBuf,
    source: &'a str,
    /// The declared arguments, in a composite body.
    args: Option<&'a BTreeSet<String>>,
    /// What the author can do about an unknown name in this scope.
    hint: &'static str,
    /// Names reported where they are written.
    reported: HashSet<String>,
    /// Reported at the end, and only for a name not reported where it is
    /// written: one unknown name in `vars` is one error, not one per use.
    indirect: Vec<Indirect>,
    diags: &'a mut Vec<Diag>,
}

impl Checker<'_> {
    /// A declared variable binds in the document's root scope, so that is
    /// where its expression is judged. One that is overridden is not read.
    fn vars(&mut self, pb: &Playbook, store: &VarStore) {
        let block = self
            .doc
            .block("playbook")
            .and_then(|r| r.blocks().find(|b| b.kind() == "vars"));
        for var in pb.vars.iter().filter(|v| store.uses_declaration(&v.name)) {
            let Ok(name) = wcl_lang::parse_expr(&var.name, "<vars>") else {
                continue;
            };
            let Err(e) = self.doc.eval_expr(&name) else {
                continue;
            };
            let expr = wcl_lang::parse_expr(&var.expr_src, "<vars>").ok();
            let field = block
                .as_ref()
                .and_then(|b| b.fields().find(|f| f.name() == var.name));
            let what = format!("variable '{}'", var.name);
            self.judge(&e, expr.as_ref(), &[], &what, field.as_ref());
        }
    }

    fn gathers(&mut self, root: &Block<'_>) {
        for gather in root.blocks().filter(|b| b.kind() == "gather") {
            let name = label_string(&gather).unwrap_or_default();
            if let Some(params) = gather.blocks().find(|b| b.kind() == "params") {
                let scope = [root.clone(), gather.clone(), params.clone()];
                for f in params.fields() {
                    let what = format!("param '{}' of gather '{name}'", f.name());
                    self.field(&f, &scope, &what);
                }
            }
        }
    }

    /// Every step under a play, a container or a composite. `outer` holds
    /// the blocks around `parent`, outermost first.
    fn steps<'b>(&mut self, parent: &Block<'b>, outer: &[Block<'b>]) {
        let mut scope = outer.to_vec();
        scope.push(parent.clone());
        for block in parent.blocks() {
            if !matches!(block.kind(), "step" | "container") {
                continue;
            }
            let name = label_string(&block).unwrap_or_default();
            let what = format!("{} '{name}'", block.kind());
            let mut inner = scope.clone();
            inner.push(block.clone());
            for f in block.fields() {
                if DEFERRED_FIELDS.contains(&f.name()) {
                    self.field(&f, &inner, &format!("'{}' of {what}", f.name()));
                }
            }
            if block.kind() == "container" {
                self.steps(&block, &scope);
                continue;
            }
            if let Some(props) = block.blocks().find(|b| b.kind() == "properties") {
                inner.push(props.clone());
                for f in props.fields() {
                    self.field(&f, &inner, &format!("property '{}' of {what}", f.name()));
                }
            }
        }
    }

    fn field(&mut self, f: &Field<'_>, scope: &[Block<'_>], what: &str) {
        let Err(e) = f.value() else { return };
        // `to_source` prints the one field, so it parses back to one item.
        let parsed = wcl_lang::parse_for_edit(&f.to_source(), "<field>").ok();
        let expr = parsed.as_ref().and_then(|src| match src.items.as_slice() {
            [Item::Field(f)] => Some(&f.expr),
            _ => None,
        });
        self.judge(e, expr, scope, what, Some(f));
    }

    /// Turn the failure `e` of one expression into diagnostics, if unknown
    /// names are behind it. Other failures belong to the loader or, when
    /// they depend on a value, to the planner.
    fn judge(
        &mut self,
        e: &EvalError,
        expr: Option<&Expr>,
        scope: &[Block<'_>],
        what: &str,
        field: Option<&Field<'_>>,
    ) {
        let unresolved = match e {
            EvalError::UnresolvedReference { path, .. } => Some(path),
            _ if is_pending(e) || crate::secrets::env::is_locked(e) => None,
            _ => return,
        };
        let mut walk = Walk {
            doc: self.doc,
            frames: scope.iter().map(Frame::of).collect(),
            args: self.args,
            bound: Vec::new(),
            unknown: Vec::new(),
        };
        if let Some(expr) = expr {
            walk.expr(expr);
        }
        for name in &walk.unknown {
            let message = format!("unknown name '{name}' in {what}; {}", self.hint);
            let diag = self.diag(message, field);
            self.diags.push(diag);
            self.reported.insert(name.clone());
        }
        if walk.unknown.is_empty()
            && let Some(path) = unresolved
        {
            let diag = self.diag(format!("unknown name '{path}' behind {what}"), field);
            self.indirect.push(Indirect {
                path: path.clone(),
                diag,
            });
        }
    }

    fn finish(&mut self) {
        for i in std::mem::take(&mut self.indirect) {
            if self.reported.insert(i.path) {
                self.diags.push(i.diag);
            }
        }
    }

    /// Point at `field` in the file that declares it, which can be one that
    /// the document imports.
    fn diag(&self, message: String, field: Option<&Field<'_>>) -> Diag {
        let Some(f) = field else {
            return Diag::bare(message);
        };
        let span = wcl_span(f.span());
        match f.source_path() {
            None => Diag::spanned(message, "here", &self.file, self.source, span),
            Some(path) => match std::fs::read_to_string(path) {
                Ok(source) => Diag::spanned(message, "here", path, &source, span),
                Err(_) => Diag::bare(format!("{}: {message}", path.display())),
            },
        }
    }
}

/// The names one enclosing block puts in scope.
struct Frame {
    names: HashSet<String>,
    /// The block imports a file, which can bind names this does not list.
    imports: bool,
}

impl Frame {
    /// WCL lets a block's `let`s, fields, child kinds and schema fields all
    /// be read by name inside it.
    fn of(block: &Block<'_>) -> Frame {
        let mut names: HashSet<String> = block.fields().map(|f| f.name().to_string()).collect();
        names.extend(block.blocks().map(|b| b.kind().to_string()));
        names.extend(block.tables().map(|t| t.field_name().to_string()));
        if let Some(schema) = block.schema() {
            names.extend(
                schema
                    .effective_fields()
                    .iter()
                    .map(|f| f.name().to_string()),
            );
        }
        // `Block` has no view of its `let`s or imports, so they come from
        // the source. A block that does not parse back is not judged.
        let mut imports = true;
        if let Ok(src) = wcl_lang::parse_for_edit(&block.to_source(), "<block>")
            && let [Item::Block(b)] = src.items.as_slice()
        {
            imports = b.items.iter().any(|i| matches!(i, Item::Import(_)));
            names.extend(b.items.iter().filter_map(|i| match i {
                Item::Let(l) => Some(l.name.clone()),
                _ => None,
            }));
        }
        Frame { names, imports }
    }
}

/// Collects the unknown names an expression reads.
struct Walk<'a> {
    doc: &'a Document,
    frames: Vec<Frame>,
    args: Option<&'a BTreeSet<String>>,
    /// Names bound inside the expression, innermost last.
    bound: Vec<String>,
    unknown: Vec<String>,
}

impl Walk<'_> {
    fn is_bound(&self, name: &str) -> bool {
        self.bound.iter().any(|b| b == name)
            || self
                .frames
                .iter()
                .any(|f| f.imports || f.names.contains(name))
            || self
                .doc
                .environment()
                .builtins()
                .any(|(builtin, _)| builtin == name)
    }

    /// Whether the root scope does not know `path`, read by `expr`. An
    /// unresolved name further on, behind a `let`, carries another path.
    fn unresolved_at_root(&self, expr: &Expr, path: &str) -> bool {
        matches!(
            self.doc.eval_expr(expr),
            Err(EvalError::UnresolvedReference { path: p, .. }) if p == path
        )
    }

    fn report(&mut self, name: String) {
        if !self.unknown.contains(&name) {
            self.unknown.push(name);
        }
    }

    /// A dotted path. Its first segment is the name to judge, unless the
    /// path as a whole names a declaration in a namespace.
    fn path(&mut self, expr: &Expr, path: &[&str]) {
        let base = path[0];
        if self.bound.iter().any(|b| b == base) {
            return;
        }
        if base == ARGS_BINDING
            && let Some(args) = self.args
        {
            if let Some(arg) = path.get(1)
                && !args.contains(*arg)
            {
                self.report(format!("{base}.{arg}"));
            }
            return;
        }
        if !self.is_bound(base) && self.unresolved_at_root(expr, base) {
            self.report(base.to_string());
        }
    }

    /// Walk `f`, then drop the names it bound.
    fn scoped(&mut self, f: impl FnOnce(&mut Self)) {
        let depth = self.bound.len();
        f(self);
        self.bound.truncate(depth);
    }

    fn expr(&mut self, expr: &Expr) {
        if let Some(path) = path_of(expr) {
            self.path(expr, &path);
            return;
        }
        match expr {
            Expr::Member { recv, .. } => self.expr(recv),
            Expr::Call { callee, args, .. } => {
                // A function's name is not a variable, and WCL reports an
                // unknown one itself.
                if path_of(callee).is_none() {
                    self.expr(callee);
                }
                args.iter().for_each(|a| self.expr(a));
            }
            Expr::InterpolatedString { parts, .. } => {
                for part in parts {
                    if let TemplatePart::Expr(e) = part {
                        self.expr(e);
                    }
                }
            }
            Expr::Binary { lhs, rhs, .. } => {
                self.expr(lhs);
                self.expr(rhs);
            }
            Expr::Unary { operand, .. } => self.expr(operand),
            Expr::Paren { inner, .. } => self.expr(inner),
            Expr::ListLit { elements, .. } => elements.iter().for_each(|e| self.expr(e)),
            Expr::Record { fields, .. } => fields.iter().for_each(|f| self.expr(&f.value)),
            Expr::Variant { args, .. } => match args {
                VariantArgs::Unit => {}
                VariantArgs::Positional(e) => self.expr(e),
                VariantArgs::Record { fields, .. } => {
                    fields.iter().for_each(|f| self.expr(&f.value));
                }
            },
            Expr::Block { lets, tail, .. } => self.scoped(|w| {
                for l in lets {
                    w.expr(&l.value);
                    w.bound.push(l.name.clone());
                }
                w.expr(tail);
            }),
            Expr::If {
                cond,
                then_block,
                else_block,
                ..
            } => {
                self.expr(cond);
                self.expr(then_block);
                if let Some(e) = else_block {
                    self.expr(e);
                }
            }
            Expr::IfLet {
                pattern,
                scrut,
                then_block,
                else_block,
                ..
            } => {
                self.expr(scrut);
                self.scoped(|w| {
                    bind_pattern(pattern, &mut w.bound);
                    w.expr(then_block);
                });
                self.expr(else_block);
            }
            Expr::Match { scrut, arms, .. } => {
                self.expr(scrut);
                for arm in arms {
                    self.scoped(|w| {
                        for p in &arm.patterns {
                            bind_pattern(p, &mut w.bound);
                        }
                        if let Some(g) = &arm.guard {
                            w.expr(g);
                        }
                        w.expr(&arm.body);
                    });
                }
            }
            // `try` exists to survive a failing body, an unknown name
            // included.
            Expr::Try {
                binder, handler, ..
            } => self.scoped(|w| {
                w.bound.push(binder.clone());
                w.expr(handler);
            }),
            Expr::Function(f) => self.scoped(|w| {
                w.bound.extend(f.params.iter().map(|p| p.name.clone()));
                w.expr(&f.body);
            }),
            // Literals, and markup, which no property takes.
            _ => {}
        }
    }
}

/// The segments of `a` or `a.b.c`, when the expression is only that.
fn path_of(expr: &Expr) -> Option<Vec<&str>> {
    match expr {
        Expr::Identifier(name, _) => Some(vec![name]),
        Expr::Member { recv, name, .. } => {
            let mut path = path_of(recv)?;
            path.push(name);
            Some(path)
        }
        _ => None,
    }
}

fn bind_pattern(pattern: &Pattern, bound: &mut Vec<String>) {
    match pattern {
        Pattern::Binding { name, .. } => bound.push(name.clone()),
        Pattern::At { name, inner, .. } => {
            bound.push(name.clone());
            bind_pattern(inner, bound);
        }
        Pattern::Variant { args, .. } => match args {
            VariantPatArgs::Unit => {}
            VariantPatArgs::Positional(p) => bind_pattern(p, bound),
            VariantPatArgs::Record { fields, .. } => {
                fields.iter().for_each(|(_, p)| bind_pattern(p, bound));
            }
        },
        _ => {}
    }
}
