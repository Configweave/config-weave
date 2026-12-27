//! Self-documentation (PRD §12): walk the playbook model, emit wdoc
//! source, and render it by shelling out to the `wcl` CLI's `wdoc build`.
//! config-weave does not embed WCL's renderer — it defers to the installed
//! `wcl` binary. A playbook that does not validate does not document — the
//! caller runs the validation pipeline first.

use std::fmt::Write as _;
use std::path::Path;
use std::process::Command;

use crate::diag::Diag;
use crate::model::{CoarseType, ParamDecl, Play, PlayItem, Playbook, Step, StepKind};

/// The `wcl` binary to drive the wdoc build. Defaults to a PATH lookup;
/// `CONFIG_WEAVE_WCL` pins a specific binary (used by tests/CI).
fn wcl_bin() -> String {
    std::env::var("CONFIG_WEAVE_WCL").unwrap_or_else(|_| "wcl".into())
}

/// Generate the wdoc site for a playbook. Returns the page count.
/// `pkg_only` documents just the packages — the playbook's plays,
/// variables and gathered facts (a package repo's validation harness,
/// not part of its public surface) are skipped.
pub fn generate(pb: &Playbook, outdir: &Path, pkg_only: bool) -> Result<usize, Diag> {
    let source = emit(pb, pkg_only);
    std::fs::create_dir_all(outdir)
        .map_err(|e| Diag::bare(format!("cannot create {}: {e}", outdir.display())))?;
    // Keep the generated source next to the site for inspection — and as
    // the input the `wcl` CLI renders.
    let src_path = outdir.join("_weave_docs.wcl");
    std::fs::write(&src_path, &source)
        .map_err(|e| Diag::bare(format!("cannot write {}: {e}", src_path.display())))?;

    let bin = wcl_bin();
    let output = Command::new(&bin)
        .args(["wdoc", "build"])
        .arg(&src_path)
        .arg("--out")
        .arg(outdir)
        .output()
        .map_err(|e| {
            Diag::bare(format!(
                "cannot run `{bin} wdoc build` (is `wcl` on PATH? set CONFIG_WEAVE_WCL to override): {e}"
            ))
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(Diag::bare(format!(
            "wdoc build failed:\n{}",
            stderr.trim_end()
        )));
    }

    // The CLI rendered one HTML page per `page` block we emitted; recover
    // the count from the model rather than parsing stdout.
    Ok(page_count(pb, pkg_only))
}

/// Serve a generated site with `wcl wdoc serve` on the emitted source. The
/// dev server watches for `.wcl` changes but rebuilds only when asked
/// (Enter in its console). Blocks until the server exits.
pub fn serve(outdir: &Path, addr: Option<&str>) -> Result<(), Diag> {
    let src_path = outdir.join("_weave_docs.wcl");
    let bin = wcl_bin();
    let mut cmd = Command::new(&bin);
    cmd.args(["wdoc", "serve"]).arg(&src_path);
    if let Some(addr) = addr {
        cmd.args(["--addr", addr]);
    }
    let status = cmd.status().map_err(|e| {
        Diag::bare(format!(
            "cannot run `{bin} wdoc serve` (is `wcl` on PATH? set CONFIG_WEAVE_WCL to override): {e}"
        ))
    })?;
    if !status.success() {
        return Err(Diag::bare(format!("wdoc serve exited with {status}")));
    }
    Ok(())
}

/// Number of pages `emit` produces: one index, one per play (unless
/// `pkg_only`), one per package, and one per resource, composite, probe
/// and gatherer — including the playbook's own composites and probes.
fn page_count(pb: &Playbook, pkg_only: bool) -> usize {
    let per_pkg: usize = pb
        .packages
        .values()
        .map(|p| 1 + p.resources.len() + p.composites.len() + p.probes.len() + p.gatherers.len())
        .sum();
    let plays = if pkg_only { 0 } else { pb.plays.len() };
    let local = if pkg_only {
        0
    } else {
        pb.composites.len() + pb.probes.len()
    };
    1 + plays + per_pkg + local
}

/// Escape a string for a WCL double-quoted literal.
fn esc(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Collapse `secret("CWENC1.…")` to `secret(…)` in rendered expression
/// source. The blob is ciphertext, so publishing it leaks nothing — but a
/// 150-character base64 run in a variables table is unreadable, and the
/// only thing a reader needs is that the value is a secret.
fn elide_secrets(expr_src: &str) -> String {
    let mut out = String::with_capacity(expr_src.len());
    let mut rest = expr_src;
    while let Some(at) = rest.find("secret(\"") {
        let after = &rest[at + "secret(\"".len()..];
        let Some(close) = after.find("\")") else {
            break;
        };
        out.push_str(&rest[..at]);
        out.push_str("secret(…)");
        rest = &after[close + 2..];
    }
    out.push_str(rest);
    out
}

/// Keep ordinary names readable. Reserve a leading 0 for hex-encoded
/// components, and keep the package free of the '_' separator.
fn page_part(s: &str, package: bool) -> String {
    if !s.starts_with('0')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || (!package && b == b'_'))
    {
        return s.to_string();
    }
    let mut out = String::from("0");
    for b in s.bytes() {
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn package_page(pkg: &str) -> String {
    format!("pkg_{}", page_part(pkg, false))
}

fn play_page(play: &str) -> String {
    format!("play_{}", page_part(play, false))
}

fn member_page(kind: &str, pkg: &str, name: &str) -> String {
    format!("{kind}_{}_{}", page_part(pkg, true), page_part(name, false))
}

fn composite_page(pkg: &str, name: &str) -> String {
    member_page("comp", pkg, name)
}

fn resource_page(pkg: &str, res: &str) -> String {
    member_page("res", pkg, res)
}

fn probe_page(pkg: &str, name: &str) -> String {
    member_page("probe", pkg, name)
}

fn gatherer_page(pkg: &str, g: &str) -> String {
    member_page("gath", pkg, g)
}

fn md_text(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('[', "\\[")
        .replace(']', "\\]")
}

fn page_link(label: &str, page: &str) -> String {
    format!("[{}]({})", md_text(label), page)
}

/// An identifier rendered as inline code. Code spans are verbatim in the
/// wdoc inline engine, so snake_case names survive — bare in a table cell,
/// `_mode_` inside `safe_mode_password` would italicize.
fn code(s: &str) -> String {
    format!("`{s}`")
}

/// A play step's target cell: a resource step links its resource page, a
/// wait step reads as a wait and links its probe page.
fn step_target_link(s: &Step) -> String {
    match s.kind {
        StepKind::Resource => page_link(&s.target(), &resource_page(&s.package, &s.resource)),
        StepKind::Wait => format!(
            "waits on {}",
            page_link(&s.target(), &probe_page(&s.package, &s.resource))
        ),
    }
}

fn emit(pb: &Playbook, pkg_only: bool) -> String {
    let mut w = String::new();
    let _ = writeln!(w, "import <wdoc.wcl>");
    let _ = writeln!(w);
    emit_site(&mut w, pb, pkg_only);
    let _ = writeln!(w);
    // A `stylesheet` block used to hide the renderer's auto-numbered
    // "§ N" heading markers, which read like PRD section references.
    // wdoc now renders headings bare and dropped the block kind, so
    // there is nothing left to suppress.

    emit_index(&mut w, pb, pkg_only);
    if !pkg_only {
        for play in &pb.plays {
            emit_play(&mut w, pb, play);
        }
    }
    if !pkg_only {
        for c in pb.composites.values() {
            emit_composite(&mut w, "", c);
        }
        for p in pb.probes.values() {
            emit_probe(&mut w, "", p);
        }
    }
    for pkg in pb.packages.values() {
        emit_package(&mut w, pkg);
        for res in pkg.resources.values() {
            emit_resource(&mut w, &pkg.name, res);
        }
        for c in pkg.composites.values() {
            emit_composite(&mut w, &pkg.name, c);
        }
        for p in pkg.probes.values() {
            emit_probe(&mut w, &pkg.name, p);
        }
        for g in pkg.gatherers.values() {
            emit_gatherer(&mut w, &pkg.name, g);
        }
    }
    w
}

/// The site block: an mdBook-style `:book` site whose sidebar `toc` mirrors
/// the page tree — overview, plays, the playbook's own composites and probes,
/// then each package with its resources, composites, probes and gatherers
/// grouped under their own section headings.
fn emit_site(w: &mut String, pb: &Playbook, pkg_only: bool) {
    let _ = writeln!(w, "site main {{");
    let _ = writeln!(w, "  default_template = :book");
    let _ = writeln!(w, "  title = \"{}\"", esc(&pb.name));
    let _ = writeln!(w, "  theme_toggle = true");
    let _ = writeln!(w, "  search = true");
    let _ = writeln!(w, "  toc {{");
    let _ = writeln!(w, "    chapter \"Overview\" {{ page = index }}");
    if !pkg_only && !pb.plays.is_empty() {
        let _ = writeln!(w, "    chapter \"Plays\" {{");
        for play in &pb.plays {
            let _ = writeln!(
                w,
                "      chapter \"{}\" {{ page = {} }}",
                esc(&play.name),
                play_page(&play.name)
            );
        }
        let _ = writeln!(w, "    }}");
    }
    if !pkg_only && !pb.composites.is_empty() {
        let _ = writeln!(w, "    chapter \"Composites\" {{");
        for c in pb.composites.values() {
            let _ = writeln!(
                w,
                "      chapter \"{}\" {{ page = {} }}",
                esc(&c.name),
                composite_page("", &c.name)
            );
        }
        let _ = writeln!(w, "    }}");
    }
    if !pkg_only && !pb.probes.is_empty() {
        let _ = writeln!(w, "    chapter \"Probes\" {{");
        for p in pb.probes.values() {
            let _ = writeln!(
                w,
                "      chapter \"{}\" {{ page = {} }}",
                esc(&p.name),
                probe_page("", &p.name)
            );
        }
        let _ = writeln!(w, "    }}");
    }
    if !pb.packages.is_empty() {
        let _ = writeln!(w, "    chapter \"Packages\" {{");
        for pkg in pb.packages.values() {
            let _ = writeln!(w, "      chapter \"{}\" {{", esc(&pkg.name));
            let _ = writeln!(w, "        page = {}", package_page(&pkg.name));
            if !pkg.resources.is_empty() {
                let _ = writeln!(w, "        chapter \"Resources\" {{");
                for res in pkg.resources.values() {
                    let _ = writeln!(
                        w,
                        "          chapter \"{}\" {{ page = {} }}",
                        esc(&res.name),
                        resource_page(&pkg.name, &res.name)
                    );
                }
                let _ = writeln!(w, "        }}");
            }
            if !pkg.composites.is_empty() {
                let _ = writeln!(w, "        chapter \"Composites\" {{");
                for c in pkg.composites.values() {
                    let _ = writeln!(
                        w,
                        "          chapter \"{}\" {{ page = {} }}",
                        esc(&c.name),
                        composite_page(&pkg.name, &c.name)
                    );
                }
                let _ = writeln!(w, "        }}");
            }
            if !pkg.probes.is_empty() {
                let _ = writeln!(w, "        chapter \"Probes\" {{");
                for p in pkg.probes.values() {
                    let _ = writeln!(
                        w,
                        "          chapter \"{}\" {{ page = {} }}",
                        esc(&p.name),
                        probe_page(&pkg.name, &p.name)
                    );
                }
                let _ = writeln!(w, "        }}");
            }
            if !pkg.gatherers.is_empty() {
                let _ = writeln!(w, "        chapter \"Gatherers\" {{");
                for g in pkg.gatherers.values() {
                    let _ = writeln!(
                        w,
                        "          chapter \"{}\" {{ page = {} }}",
                        esc(&g.name),
                        gatherer_page(&pkg.name, &g.name)
                    );
                }
                let _ = writeln!(w, "        }}");
            }
            let _ = writeln!(w, "      }}");
        }
        let _ = writeln!(w, "    }}");
    }
    let _ = writeln!(w, "  }}");
    let _ = writeln!(w, "}}");
}

fn emit_index(w: &mut String, pb: &Playbook, pkg_only: bool) {
    let _ = writeln!(
        w,
        "page index {{ sites = [:main]  title = \"{}\"",
        esc(&pb.name)
    );
    let _ = writeln!(w, "  h1 \"{}\"", esc(&pb.name));
    let _ = writeln!(w, "  p \"{}\"", esc(&pb.description));
    let _ = writeln!(w, "  p \"Version {}\"", esc(&pb.version));

    if !pkg_only && !pb.gathers.is_empty() {
        let _ = writeln!(w, "  h2 \"Gathered facts\"");
        let _ = writeln!(w, "  table {{\n    rows:");
        let _ = writeln!(w, "      | \"Variable\" | \"Gatherer\" |");
        for g in &pb.gathers {
            let _ = writeln!(
                w,
                "      | \"{}\" | \"{}\" |",
                esc(&code(&g.name)),
                esc(&code(&format!("{}.{}", g.package, g.gatherer)))
            );
        }
        let _ = writeln!(w, "  }}");
    }

    if !pkg_only && !pb.vars.is_empty() {
        let _ = writeln!(w, "  h2 \"Variables\"");
        let _ = writeln!(w, "  table {{\n    rows:");
        let _ = writeln!(w, "      | \"Name\" | \"Value\" |");
        for v in &pb.vars {
            let _ = writeln!(
                w,
                "      | \"{}\" | \"{}\" |",
                esc(&code(&v.name)),
                esc(&code(&elide_secrets(&v.expr_src)))
            );
        }
        let _ = writeln!(w, "  }}");
    }

    if !pkg_only {
        let _ = writeln!(w, "  h2 \"Plays\"");
        let _ = writeln!(w, "  table {{\n    rows:");
        let _ = writeln!(w, "      | \"Play\" | \"Steps\" | \"Description\" |");
        for play in &pb.plays {
            let _ = writeln!(
                w,
                "      | \"{}\" | \"{}\" | \"{}\" |",
                esc(&page_link(&play.name, &play_page(&play.name))),
                play.steps().len(),
                esc(&play.description)
            );
        }
        let _ = writeln!(w, "  }}");
    }

    if !pb.packages.is_empty() {
        let _ = writeln!(w, "  h2 \"Packages\"");
        let _ = writeln!(w, "  table {{\n    rows:");
        let _ = writeln!(
            w,
            "      | \"Package\" | \"Resources\" | \"Gatherers\" | \"Description\" |"
        );
        for pkg in pb.packages.values() {
            let _ = writeln!(
                w,
                "      | \"{}\" | \"{}\" | \"{}\" | \"{}\" |",
                esc(&page_link(&pkg.name, &package_page(&pkg.name))),
                pkg.resources.len(),
                pkg.gatherers.len(),
                esc(&pkg.description)
            );
        }
        let _ = writeln!(w, "  }}");
    }
    let _ = writeln!(w, "}}");
    let _ = writeln!(w);
}

fn emit_play(w: &mut String, pb: &Playbook, play: &Play) {
    let _ = writeln!(
        w,
        "page {} {{ sites = [:main]  title = \"Play: {}\"",
        play_page(&play.name),
        esc(&play.name)
    );
    let _ = writeln!(w, "  h1 \"Play: {}\"", esc(&play.name));
    let _ = writeln!(w, "  p \"{}\"", esc(&play.description));
    if !play.parallel {
        let _ = writeln!(w, "  p \"This play runs sequentially (parallel = false).\"");
    }

    // Containers with conditions get called out.
    fn containers<'a>(items: &'a [PlayItem], out: &mut Vec<&'a crate::model::Container>) {
        for item in items {
            if let PlayItem::Container(c) = item {
                out.push(c);
                containers(&c.items, out);
            }
        }
    }
    let mut cs = Vec::new();
    containers(&play.items, &mut cs);
    if !cs.is_empty() {
        let _ = writeln!(w, "  h2 \"Containers\"");
        let _ = writeln!(w, "  table {{\n    rows:");
        let _ = writeln!(
            w,
            "      | \"Container\" | \"Condition\" | \"Description\" |"
        );
        for c in cs {
            let _ = writeln!(
                w,
                "      | \"{}\" | \"{}\" | \"{}\" |",
                esc(&code(&c.name)),
                esc(&c
                    .condition_src
                    .as_deref()
                    .map(code)
                    .unwrap_or_else(|| "—".into())),
                esc(&c.description)
            );
        }
        let _ = writeln!(w, "  }}");
    }

    let steps = play.steps();
    let _ = writeln!(w, "  h2 \"Steps\"");
    let _ = writeln!(w, "  table {{\n    rows:");
    let _ = writeln!(
        w,
        "      | \"Step\" | \"Resource\" | \"Condition\" | \"Requires\" | \"Description\" |"
    );
    for s in &steps {
        let path = if s.container_path.is_empty() {
            s.name.clone()
        } else {
            format!("{}/{}", s.container_path.join("/"), s.name)
        };
        let _ = writeln!(
            w,
            "      | \"{}\" | \"{}\" | \"{}\" | \"{}\" |  \"{}\" |",
            esc(&code(&path)),
            esc(&step_target_link(s)),
            esc(&s
                .condition_src
                .as_deref()
                .map(code)
                .unwrap_or_else(|| "—".into())),
            esc(&if s.requires.is_empty() {
                "—".to_string()
            } else {
                s.requires
                    .iter()
                    .map(|r| code(r))
                    .collect::<Vec<_>>()
                    .join(", ")
            }),
            esc(&s.description)
        );
    }
    let _ = writeln!(w, "  }}");

    // The step DAG as a layered flowchart.
    let _ = writeln!(w, "  h2 \"Step DAG\"");
    let height = 90 * steps.len().max(1) + 40;
    let _ = writeln!(
        w,
        "  diagram {{ width = 720  height = {height}  layout = :layered  layer_gap = 30.0"
    );
    for (i, s) in steps.iter().enumerate() {
        let _ = writeln!(
            w,
            "    process \"{}\" {{ id = s{i}  width = 200.0  height = 40.0 }}",
            esc(&s.name)
        );
    }
    let index_of = |name: &str| steps.iter().position(|s| s.name == name);
    for (i, s) in steps.iter().enumerate() {
        for req in &s.requires {
            if let Some(j) = index_of(req) {
                let _ = writeln!(w, "    s{j} -> s{i} :flow");
            }
        }
    }
    let _ = writeln!(w, "  }}");
    let _ = writeln!(w, "}}");
    let _ = writeln!(w);

    let _ = pb;
}

fn emit_package(w: &mut String, pkg: &crate::model::Package) {
    let _ = writeln!(
        w,
        "page {} {{ sites = [:main]  title = \"Package: {}\"",
        package_page(&pkg.name),
        esc(&pkg.name)
    );
    let _ = writeln!(w, "  h1 \"Package: {}\"", esc(&pkg.name));
    let _ = writeln!(w, "  p \"{}\"", esc(&pkg.description));

    if !pkg.gatherers.is_empty() {
        let _ = writeln!(w, "  h2 \"Gatherers\"");
        let _ = writeln!(w, "  table {{\n    rows:");
        let _ = writeln!(w, "      | \"Gatherer\" | \"Description\" |");
        for g in pkg.gatherers.values() {
            let _ = writeln!(
                w,
                "      | \"{}\" | \"{}\" |",
                esc(&page_link(&g.name, &gatherer_page(&pkg.name, &g.name))),
                esc(&g.description)
            );
        }
        let _ = writeln!(w, "  }}");
    }
    if !pkg.resources.is_empty() {
        let _ = writeln!(w, "  h2 \"Resources\"");
        let _ = writeln!(w, "  table {{\n    rows:");
        let _ = writeln!(
            w,
            "      | \"Resource\" | \"Concurrency\" | \"Description\" |"
        );
        for r in pkg.resources.values() {
            let _ = writeln!(
                w,
                "      | \"{}\" | \"{}\" | \"{}\" |",
                esc(&page_link(&r.name, &resource_page(&pkg.name, &r.name))),
                r.concurrency.as_str(),
                esc(&r.description)
            );
        }
        let _ = writeln!(w, "  }}");
    }
    if !pkg.composites.is_empty() {
        let _ = writeln!(w, "  h2 \"Composites\"");
        let _ = writeln!(w, "  table {{\n    rows:");
        let _ = writeln!(w, "      | \"Composite\" | \"Steps\" | \"Description\" |");
        for c in pkg.composites.values() {
            let _ = writeln!(
                w,
                "      | \"{}\" | \"{}\" | \"{}\" |",
                esc(&page_link(&c.name, &composite_page(&pkg.name, &c.name))),
                c.steps.len(),
                esc(&c.description)
            );
        }
        let _ = writeln!(w, "  }}");
    }
    if !pkg.probes.is_empty() {
        let _ = writeln!(w, "  h2 \"Probes\"");
        let _ = writeln!(w, "  table {{\n    rows:");
        let _ = writeln!(w, "      | \"Probe\" | \"Description\" |");
        for p in pkg.probes.values() {
            let _ = writeln!(
                w,
                "      | \"{}\" | \"{}\" |",
                esc(&page_link(&p.name, &probe_page(&pkg.name, &p.name))),
                esc(&p.description)
            );
        }
        let _ = writeln!(w, "  }}");
    }
    let _ = writeln!(w, "}}");
    let _ = writeln!(w);
}

// Resource, composite, probe and gatherer pages carry only their own name in the
// title and heading — the package is evident from the book tree on the left.

fn emit_resource(w: &mut String, pkg: &str, res: &crate::model::ResourceDecl) {
    let _ = writeln!(
        w,
        "page {} {{ sites = [:main]  title = \"Resource: {}\"",
        resource_page(pkg, &res.name),
        esc(&res.name)
    );
    let _ = writeln!(w, "  h1 \"Resource: {}\"", esc(&res.name));
    let _ = writeln!(w, "  p \"{}\"", esc(&res.description));
    let _ = writeln!(w, "  p \"Concurrency class: {}\"", res.concurrency.as_str());
    if let Some(lock) = &res.lock {
        let _ = writeln!(w, "  p \"Lock group: {}\"", esc(lock));
    }
    emit_param_table(w, &res.params);
    emit_symbol_values(w, &res.params, &[]);

    // A generated `step` example: required params with type placeholders,
    // optional params commented out with their defaults.
    let mut ex = String::new();
    let _ = writeln!(ex, "step \"{}\" {{", esc(&res.name));
    let _ = writeln!(ex, "  description = \"{}\"", esc(&res.description));
    let _ = writeln!(ex, "  resource = \"{}.{}\"", esc(pkg), esc(&res.name));
    if !res.params.is_empty() {
        let _ = writeln!(ex, "  properties {{");
        for line in example_param_lines(&res.params, "    ") {
            let _ = writeln!(ex, "{line}");
        }
        let _ = writeln!(ex, "  }}");
    }
    let _ = writeln!(ex, "}}");
    emit_example(w, &ex);

    let _ = writeln!(w, "}}");
    let _ = writeln!(w);
}

/// A composite's page: what it takes, what it expands into, and how to
/// invoke it. `pkg` is empty for a playbook-local composite, which is
/// referenced by bare name.
fn emit_composite(w: &mut String, pkg: &str, c: &crate::model::CompositeDecl) {
    let reference = if pkg.is_empty() {
        c.name.clone()
    } else {
        format!("{}.{}", pkg, c.name)
    };
    let _ = writeln!(
        w,
        "page {} {{ sites = [:main]  title = \"Composite: {}\"",
        composite_page(pkg, &c.name),
        esc(&c.name)
    );
    let _ = writeln!(w, "  h1 \"Composite: {}\"", esc(&c.name));
    let _ = writeln!(w, "  p \"{}\"", esc(&c.description));
    if pkg.is_empty() {
        let _ = writeln!(
            w,
            "  p \"Declared in this playbook, so a step references it by \
             bare name: {}\"",
            esc(&format!("resource = \"{reference}\""))
        );
    }
    emit_decl_table(w, &c.params, "Arguments", "arguments");
    emit_symbol_values(w, &c.params, &[]);

    let _ = writeln!(w, "  h2 \"Steps\"");
    let _ = writeln!(
        w,
        "  p \"Invoking this composite runs each of these, reported under \
         the invoking step's name.\""
    );
    let _ = writeln!(w, "  table {{\n    rows:");
    let _ = writeln!(
        w,
        "      | \"Step\" | \"Resource\" | \"Requires\" | \"Description\" |"
    );
    for s in &c.steps {
        // A resource step's target may name another composite, so only a
        // wait step — whose target is always a probe — gets a link.
        let target = match s.kind {
            StepKind::Resource => s.target(),
            StepKind::Wait => step_target_link(s),
        };
        let _ = writeln!(
            w,
            "      | \"{}\" | \"{}\" | \"{}\" | \"{}\" |",
            esc(&s.name),
            esc(&target),
            esc(&s.requires.join(", ")),
            esc(&s.description)
        );
    }
    let _ = writeln!(w, "  }}");

    // The same generated invocation a resource page carries — a composite
    // is invoked exactly like one.
    let mut ex = String::new();
    let _ = writeln!(ex, "step \"{}\" {{", esc(&c.name));
    let _ = writeln!(ex, "  description = \"{}\"", esc(&c.description));
    let _ = writeln!(ex, "  resource = \"{}\"", esc(&reference));
    if !c.params.is_empty() {
        let _ = writeln!(ex, "  properties {{");
        for line in example_param_lines(&c.params, "    ") {
            let _ = writeln!(ex, "{line}");
        }
        let _ = writeln!(ex, "  }}");
    }
    let _ = writeln!(ex, "}}");
    emit_example(w, &ex);

    let _ = writeln!(w, "}}");
    let _ = writeln!(w);
}

/// A probe's page: what it takes and how a wait step polls it. `pkg` is
/// empty for a playbook-local probe, which is referenced by bare name.
fn emit_probe(w: &mut String, pkg: &str, p: &crate::model::ProbeDecl) {
    let reference = if pkg.is_empty() {
        p.name.clone()
    } else {
        format!("{}.{}", pkg, p.name)
    };
    let _ = writeln!(
        w,
        "page {} {{ sites = [:main]  title = \"Probe: {}\"",
        probe_page(pkg, &p.name),
        esc(&p.name)
    );
    let _ = writeln!(w, "  h1 \"Probe: {}\"", esc(&p.name));
    let _ = writeln!(w, "  p \"{}\"", esc(&p.description));
    if pkg.is_empty() {
        let _ = writeln!(
            w,
            "  p \"Declared in this playbook, so a wait step references it by \
             bare name: {}\"",
            esc(&format!("wait_for = \"{reference}\""))
        );
    }
    let _ = writeln!(
        w,
        "  p \"{}\"",
        esc(&format!(
            "A wait step polls this probe every {} until its script's {} returns \
             true or the step's {} passes. An error counts as not ready unless the \
             step sets {}.",
            code("interval"),
            code("ready(params) -> bool"),
            code("timeout"),
            code("fail_on_error = true")
        ))
    );
    emit_param_table(w, &p.params);
    emit_symbol_values(w, &p.params, &[]);

    // A generated wait step: the resource page's example, naming the probe
    // with `wait_for` and carrying the two durations that bound the wait.
    let mut ex = String::new();
    let _ = writeln!(ex, "step \"{}\" {{", esc(&p.name));
    let _ = writeln!(ex, "  description = \"{}\"", esc(&p.description));
    let _ = writeln!(ex, "  wait_for = \"{}\"", esc(&reference));
    let _ = writeln!(ex, "  interval = 30s");
    let _ = writeln!(ex, "  timeout = 30min");
    if !p.params.is_empty() {
        let _ = writeln!(ex, "  properties {{");
        for line in example_param_lines(&p.params, "    ") {
            let _ = writeln!(ex, "{line}");
        }
        let _ = writeln!(ex, "  }}");
    }
    let _ = writeln!(ex, "}}");
    emit_example(w, &ex);

    let _ = writeln!(w, "}}");
    let _ = writeln!(w);
}

fn emit_gatherer(w: &mut String, pkg: &str, g: &crate::model::GathererDecl) {
    let _ = writeln!(
        w,
        "page {} {{ sites = [:main]  title = \"Gatherer: {}\"",
        gatherer_page(pkg, &g.name),
        esc(&g.name)
    );
    let _ = writeln!(w, "  h1 \"Gatherer: {}\"", esc(&g.name));
    let _ = writeln!(w, "  p \"{}\"", esc(&g.description));
    emit_param_table(w, &g.params);
    emit_returns_table(w, &g.returns);
    emit_symbol_values(w, &g.params, &g.returns);

    // A generated `gather` example — the label is the variable the
    // gathered value lands in.
    let mut ex = String::new();
    let _ = writeln!(ex, "gather \"{}\" {{", esc(&g.name));
    let _ = writeln!(ex, "  description = \"{}\"", esc(&g.description));
    let _ = writeln!(ex, "  from = \"{}.{}\"", esc(pkg), esc(&g.name));
    if !g.params.is_empty() {
        let _ = writeln!(ex, "  params {{");
        for line in example_param_lines(&g.params, "    ") {
            let _ = writeln!(ex, "{line}");
        }
        let _ = writeln!(ex, "  }}");
    }
    let _ = writeln!(ex, "}}");
    emit_example(w, &ex);

    let _ = writeln!(w, "}}");
    let _ = writeln!(w);
}

/// An "Example" section holding generated WCL in a raw-heredoc code block —
/// verbatim, so the body needs no wdoc-level escaping.
fn emit_example(w: &mut String, body: &str) {
    let _ = writeln!(w, "  h2 \"Example\"");
    let _ = writeln!(w, "  code wcl {{");
    let _ = writeln!(w, "    source = <<'WEAVE_EX'");
    let _ = write!(w, "{body}");
    let _ = writeln!(w, "WEAVE_EX");
    let _ = writeln!(w, "  }}");
}

/// A parameter's default rendered as a WCL literal — symbol-typed params
/// show the `:symbol` spelling their docs advertise, and duration-typed
/// ones the unit literal rather than their nanosecond expansion.
fn default_literal(p: &ParamDecl) -> Option<String> {
    let d = p.default.as_ref()?;
    match (p.ty, d) {
        (CoarseType::Symbol, jarrah_std::DynValue::String(s)) => Some(format!(":{s}")),
        (CoarseType::Duration, jarrah_std::DynValue::Int(ns)) => Some(duration_literal(*ns)),
        _ => Some(crate::convert::canonicalise(d)),
    }
}

/// The property lines of a generated example: required params get a
/// type-based placeholder, optional ones are commented out with their
/// default; each line carries the param's description, aligned.
fn example_param_lines(params: &[ParamDecl], indent: &str) -> Vec<String> {
    let assigns: Vec<String> = params
        .iter()
        .map(|p| {
            if p.required {
                format!("{indent}{} = {}", p.name, example_value(p))
            } else {
                let default = default_literal(p).unwrap_or_else(|| example_value(p));
                format!("{indent}// {} = {}", p.name, default)
            }
        })
        .collect();
    let width = assigns.iter().map(|a| a.chars().count()).max().unwrap_or(0);
    assigns
        .iter()
        .zip(params)
        .map(|(a, p)| {
            if p.description.is_empty() {
                a.clone()
            } else {
                let pad = width - a.chars().count();
                let description = p
                    .description
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                format!("{a}{:pad$}  // {description}", "")
            }
        })
        .collect()
}

/// The documented shape of a gatherer's returned value (PRD §12 spirit:
/// declared metadata pays off as docs).
fn emit_returns_table(w: &mut String, returns: &[crate::model::ReturnDecl]) {
    let _ = writeln!(w, "  h2 \"Returns\"");
    if returns.is_empty() {
        let _ = writeln!(
            w,
            "  p \"The returned value is undocumented — see the gatherer script.\""
        );
        return;
    }
    let _ = writeln!(w, "  table {{\n    rows:");
    let _ = writeln!(w, "      | \"Key\" | \"Type\" | \"Description\" |");
    for r in returns {
        let _ = writeln!(
            w,
            "      | \"{}\" | \"{}\" | \"{}\" |",
            esc(&code(&r.name)),
            r.ty.as_str(),
            esc(&r.description)
        );
    }
    let _ = writeln!(w, "  }}");
}

/// The stand-in value a parameter gets in a generated example: the first
/// declared symbol when the param enumerates a set (a real, valid value
/// beats `:...`), otherwise the type placeholder.
fn example_value(p: &ParamDecl) -> String {
    match p.symbols.first() {
        Some(s) => format!(":{}", s.name),
        None => placeholder(p.ty).to_string(),
    }
}

/// Placeholder literal for a required example parameter, by declared type.
fn placeholder(ty: CoarseType) -> &'static str {
    match ty {
        CoarseType::String => "\"...\"",
        CoarseType::Int => "0",
        CoarseType::Float => "0.0",
        CoarseType::Bool => "true",
        CoarseType::List => "[]",
        CoarseType::Map => "{}",
        CoarseType::Symbol => ":...",
        CoarseType::Duration => "30min",
    }
}

/// Base nanoseconds rendered back as a WCL unit literal: the largest suffix
/// that divides exactly, so `86_400_000_000_000` reads `1d` rather than a
/// wall of digits. The source spelling isn't retained (the value is
/// nanoseconds by the time it reaches the model), so a declared `24h`
/// normalises to the equivalent `1d` here.
fn duration_literal(ns: i64) -> String {
    const UNITS: [(i64, &str); 7] = [
        (86_400_000_000_000, "d"),
        (3_600_000_000_000, "h"),
        (60_000_000_000, "min"),
        (1_000_000_000, "s"),
        (1_000_000, "ms"),
        (1_000, "us"),
        (1, "ns"),
    ];
    if ns == 0 {
        return "0s".into();
    }
    for (factor, suffix) in UNITS {
        if ns % factor == 0 {
            return format!("{}{suffix}", ns / factor);
        }
    }
    format!("{ns}ns")
}

/// The legal values of every parameter and returns key that enumerates a
/// symbol set, as a nested bullet list under the tables. Declarations with
/// no symbols (and pages with none at all) emit nothing — the section only
/// appears where there is something closed to say.
fn emit_symbol_values(w: &mut String, params: &[ParamDecl], returns: &[crate::model::ReturnDecl]) {
    let enumerated: Vec<(&str, &[crate::model::SymbolDecl])> = params
        .iter()
        .map(|p| (p.name.as_str(), p.symbols.as_slice()))
        .chain(
            returns
                .iter()
                .map(|r| (r.name.as_str(), r.symbols.as_slice())),
        )
        .filter(|(_, symbols)| !symbols.is_empty())
        .collect();
    if enumerated.is_empty() {
        return;
    }
    let _ = writeln!(w, "  h2 \"Symbol values\"");
    let _ = writeln!(w, "  list {{");
    for (name, symbols) in enumerated {
        let _ = writeln!(w, "    li \"{}\" {{", esc(&code(name)));
        for s in symbols {
            let label = code(&format!(":{}", s.name));
            let text = if s.description.is_empty() {
                label
            } else {
                format!("{label} — {}", s.description)
            };
            let _ = writeln!(w, "      li \"{}\"", esc(&text));
        }
        let _ = writeln!(w, "    }}");
    }
    let _ = writeln!(w, "  }}");
}

/// The payoff for mandatory descriptions and declared schemas (PRD §12).
fn emit_param_table(w: &mut String, params: &[ParamDecl]) {
    emit_decl_table(w, params, "Parameters", "parameters")
}

/// The declaration table under its own noun: resources and gatherers
/// declare `param` blocks, composites declare `arg` blocks, and the docs
/// should say which.
fn emit_decl_table(w: &mut String, params: &[ParamDecl], heading: &str, noun: &str) {
    let _ = writeln!(w, "  h2 \"{heading}\"");
    if params.is_empty() {
        let _ = writeln!(w, "  p \"Takes no {noun}.\"");
        return;
    }
    let _ = writeln!(w, "  table {{\n    rows:");
    let _ = writeln!(
        w,
        "      | \"Name\" | \"Type\" | \"Required\" | \"Default\" | \"Description\" |"
    );
    for p in params {
        let default = default_literal(p)
            .map(|d| code(&d))
            .unwrap_or_else(|| "—".to_string());
        let _ = writeln!(
            w,
            "      | \"{}\" | \"{}\" | \"{}\" | \"{}\" | \"{}\" |",
            esc(&code(&p.name)),
            p.ty.as_str(),
            if p.required { "yes" } else { "no" },
            esc(&default),
            esc(&p.description)
        );
    }
    let _ = writeln!(w, "  }}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_ids_distinguish_package_boundaries() {
        for page in [resource_page, composite_page, probe_page, gatherer_page] {
            assert_ne!(page("a_b", "c"), page("a", "b_c"));
            assert_ne!(page("a_b", "c"), page("0615f62", "c"));
            assert_ne!(page("a", "b-c"), page("a", "b_c"));
        }
    }

    #[test]
    fn multiline_descriptions_stay_inside_example_comments() {
        let (_dir, pb) = wait_playbook();
        let mut params = pb.packages["net"].probes["http_ok"].params.clone();
        params[0].description = "First\r\nsecond\nthird".into();
        let lines = example_param_lines(&params, "    ");
        assert!(lines[0].ends_with("// First second third"), "{lines:?}");
    }

    /// A playbook with a package probe, a playbook-local probe, and a play
    /// that waits on both.
    fn wait_playbook() -> (tempfile::TempDir, Playbook) {
        let dir = tempfile::tempdir().unwrap();
        let pkg_dir = dir.path().join("pkgs/net");
        std::fs::create_dir_all(pkg_dir.join("probes")).unwrap();
        std::fs::write(
            pkg_dir.join("package.wcl"),
            r#"package "net" {
  description = "Network readiness"

  probe "http_ok" {
    description = "Ready once a URL answers 2xx"
    script = "probes/http_ok.jrh"
    param "url" {
      description = "URL to request"
      type = "string"
      required = true
    }
  }
}
"#,
        )
        .unwrap();
        let ready = "use value\n\nfn ready(params: Value) -> bool {\n    true\n}\n";
        std::fs::write(pkg_dir.join("probes/http_ok.jrh"), ready).unwrap();
        std::fs::create_dir_all(dir.path().join("probes")).unwrap();
        std::fs::write(dir.path().join("probes/flag.jrh"), ready).unwrap();
        std::fs::write(
            dir.path().join("playbook.wcl"),
            r#"playbook "Waits" {
  description = "Wait steps"
  version = "0.1.0"

  probe "flag" {
    description = "Ready once the flag is set"
    script = "probes/flag.jrh"
  }

  play "up" {
    description = "Wait for things"
    step "api" {
      description = "Wait for the API"
      wait_for = "net.http_ok"
      timeout = 1h
      properties { url = "https://api.internal/health" }
    }
    step "flag" {
      description = "Wait for the flag"
      wait_for = "flag"
      timeout = 5min
      requires = ["api"]
    }
  }
}
"#,
        )
        .unwrap();
        let loaded = crate::model::load(dir.path());
        assert!(
            loaded.diags.is_empty(),
            "fixture must validate: {:?}",
            loaded.diags.iter().map(|d| &d.message).collect::<Vec<_>>()
        );
        let pb = loaded.playbook.unwrap();
        (dir, pb)
    }

    #[test]
    fn a_probe_gets_a_page_with_a_wait_step_example() {
        let (_dir, pb) = wait_playbook();
        let src = emit(&pb, false);
        assert!(src.contains("page probe_net_http_ok {"), "{src}");
        assert!(src.contains("title = \"Probe: http_ok\""), "{src}");
        assert!(src.contains("wait_for = \"net.http_ok\""), "{src}");
        assert!(src.contains("interval = 30s"), "{src}");
        assert!(src.contains("    url = \"...\""), "{src}");
        // Listed on its package page and in the site's book tree.
        assert!(src.contains("[http_ok](probe_net_http_ok)"), "{src}");
        assert!(src.contains("chapter \"http_ok\" { page = probe_net_http_ok }"));
        // The playbook-local probe is documented by bare name.
        assert!(src.contains("page probe__flag {"), "{src}");
        assert!(src.contains("wait_for = \\\"flag\\\""), "{src}");
        // The built-in `weave.command` probe renders like any package probe.
        assert!(src.contains("page probe_weave_command {"), "{src}");
        let probes = 1 + 1 + pb.packages["weave"].probes.len();
        let without = page_count(&pb, false) - probes;
        assert_eq!(src.matches("\npage ").count(), without + probes);
    }

    #[test]
    fn a_play_links_a_wait_step_to_its_probe_page() {
        let (_dir, pb) = wait_playbook();
        let src = emit(&pb, false);
        assert!(
            src.contains("waits on [net.http_ok](probe_net_http_ok)"),
            "{src}"
        );
        assert!(src.contains("waits on [flag](probe__flag)"), "{src}");
        assert!(!src.contains("res_net_http_ok"), "{src}");
        assert!(!src.contains("res__flag"), "{src}");
    }
}
