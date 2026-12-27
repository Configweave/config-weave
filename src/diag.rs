//! Diagnostics: everything `validate` (and the implicit validation phase of
//! every run) can report. Diagnostics render through miette so WCL parse
//! errors, schema violations, engine-side structural errors and Jarrah
//! compile errors all look the same on the terminal.

use std::path::Path;
use std::sync::Arc;

use miette::{Diagnostic, LabeledSpan, NamedSource, SourceSpan};

use crate::secrets::mask::{self, MaskedSource};
use crate::secrets::redact::scrub;

/// One rendered diagnostic. The message is kept separately so `--json`
/// output and tests can consume it without ANSI noise.
#[derive(Debug, Clone)]
pub struct Diag {
    /// Bare message without ANSI/source rendering (machine consumers).
    #[allow(dead_code)]
    pub message: String,
    pub rendered: String,
}

/// Every `Diag` is built here, so scrubbing decrypted secrets out of both
/// strings in one place covers the lot. `rendered` matters most: it
/// attaches the surrounding source, and a WCL evaluation error can quote
/// the value that caused it.
fn finish(message: String, rendered: String) -> Diag {
    Diag {
        message: scrub(&message),
        rendered: scrub(&rendered),
    }
}

/// Render `md` against the WCL text it points into, with the argument of
/// every `secret()` in that text masked: a value nobody encrypted yet is
/// not known to the redactor. The texts of `md` lose what they quote from a
/// wrongly written `secret()`. They are scrubbed before rendering too,
/// because miette wraps a long one, and a secret with a line break in it no
/// longer matches.
fn finish_source(mut md: miette::MietteDiagnostic, name: &str, source: &str) -> Diag {
    let masked = MaskedSource::new(source);
    let scrub = |text: &str| scrub(&masked.scrub_quoted(text));
    md.message = scrub(&md.message);
    md.help = md.help.map(|h| scrub(&h));
    for label in md.labels.iter_mut().flatten() {
        let span = mask_span(&masked, label.inner());
        let text = label.label().map(scrub);
        *label = if label.primary() {
            LabeledSpan::new_primary_with_span(text, span)
        } else {
            LabeledSpan::new_with_span(text, span)
        };
    }
    let message = md.message.clone();
    let report = miette::Report::from(md).with_source_code(NamedSource::new(name, masked.text));
    finish(message, format!("{report:?}"))
}

fn mask_span(masked: &MaskedSource, span: &SourceSpan) -> SourceSpan {
    let (start, end) = masked.span((span.offset(), span.offset() + span.len()));
    (start..end).into()
}

impl Diag {
    /// A diagnostic with no source context.
    pub fn bare(message: impl Into<String>) -> Diag {
        let message = mask::scrub_withheld(&message.into());
        let rendered = format!("error: {message}");
        finish(message, rendered)
    }

    /// A diagnostic pointing at a span in a named source.
    pub fn spanned(
        message: impl Into<String>,
        label: impl Into<String>,
        file: &Path,
        source: &str,
        span: (usize, usize),
    ) -> Diag {
        let md = miette::MietteDiagnostic::new(message)
            .with_labels(vec![LabeledSpan::at(span.0..span.1, label.into())]);
        finish_source(md, &file.display().to_string(), source)
    }

    /// Wrap a WCL parse error (it already carries its source).
    pub fn from_parse(mut err: wcl_lang::ParseError) -> Diag {
        if let wcl_lang::ParseError::Syntax(first) = &mut err {
            mask_syntax_error(first);
            first.others.iter_mut().for_each(mask_syntax_error);
        }
        let message = err.to_string();
        let rendered = render_report(err);
        finish(message, rendered)
    }

    /// Wrap a WCL evaluation/schema error, attaching the source it points
    /// into.
    pub fn from_eval(err: wcl_lang::EvalError, file: &Path, source: &str) -> Diag {
        let mut md = miette::MietteDiagnostic::new(err.to_string());
        md.code = err.code().map(|c| c.to_string());
        md.severity = err.severity();
        md.help = err.help().map(|h| h.to_string());
        md.url = err.url().map(|u| u.to_string());
        md.labels = err.labels().map(Iterator::collect);
        // The error knows its own file when that is not `file`: an import.
        match err.origin() {
            Some(origin) => finish_source(md, origin.name(), origin.inner()),
            None => finish_source(md, &file.display().to_string(), source),
        }
    }

    /// Wrap Jarrah compile diagnostics.
    ///
    /// Spans are global offsets into a virtual address space covering
    /// every file of the import graph, so each is routed through the
    /// `SourceMap` to find the file it belongs to and rebased local to it.
    /// Without this, an error inside an imported helper renders against
    /// the importing file's text — wrong path, wrong line, wrong snippet.
    pub fn from_jarrah(
        diags: &[jarrah::Diagnostic],
        sources: &[(String, String)],
        map: &jarrah::SourceMap,
    ) -> Vec<Diag> {
        diags
            .iter()
            .filter(|d| d.severity == jarrah::Severity::Error)
            .map(|d| {
                // Whichever file the primary span lands in is the source
                // the report renders against.
                let (path, source, base) = match map.local(d.span.lo) {
                    Some((info, _)) => {
                        let text = sources
                            .iter()
                            .find(|(p, _)| *p == info.path)
                            .map(|(_, s)| s.as_str())
                            .unwrap_or("");
                        (info.path.clone(), text, info.base)
                    }
                    None => match sources.first() {
                        Some((p, s)) => (p.clone(), s.as_str(), 0),
                        None => (String::from("<script>"), "", 0),
                    },
                };
                let rebase = |s: &jarrah::Span| {
                    (s.lo.saturating_sub(base) as usize)..(s.hi.saturating_sub(base) as usize)
                };

                let mut labels = vec![LabeledSpan::at(rebase(&d.span), d.message.clone())];
                for (span, text) in &d.labels {
                    // A secondary label in another file has no home in a
                    // single-source report; drop it rather than point at a
                    // meaningless offset in this one.
                    if map.local(span.lo).is_some_and(|(i, _)| i.path == path) {
                        labels.push(LabeledSpan::at(rebase(span), text.clone()));
                    }
                }
                let mut md = miette::MietteDiagnostic::new(d.message.clone())
                    .with_code(d.code)
                    .with_labels(labels);
                if let Some(help) = &d.help {
                    md = md.with_help(help.clone());
                }
                let report = miette::Report::from(md)
                    .with_source_code(NamedSource::new(path, source.to_string()));
                finish(format!("[{}] {}", d.code, d.message), format!("{report:?}"))
            })
            .collect()
    }

    /// The messages of the errors in Jarrah compile diagnostics, on one
    /// line. Warnings are in the same list and are left out.
    pub fn jarrah_errors(diags: &[jarrah::Diagnostic]) -> String {
        diags
            .iter()
            .filter(|d| d.severity == jarrah::Severity::Error)
            .map(|d| d.message.as_str())
            .collect::<Vec<_>>()
            .join("; ")
    }
}

/// [`finish_source`] for an error that renders itself.
fn mask_syntax_error(err: &mut wcl_lang::SyntaxError) {
    let masked = MaskedSource::new(err.src.inner());
    err.span = mask_span(&masked, &err.span);
    err.related_span = err.related_span.map(|s| mask_span(&masked, &s));
    for text in [&mut err.message, &mut err.label, &mut err.related_label] {
        *text = masked.scrub_quoted(text);
    }
    let name = err.src.name().to_string();
    err.src = NamedSource::new(name, Arc::from(masked.text));
}

fn render_report(err: impl miette::Diagnostic + Send + Sync + 'static) -> String {
    let report = miette::Report::new(err);
    format!("{report:?}")
}

/// Convert a `wcl_lang` AST span to a `(start, end)` byte range.
pub fn wcl_span(span: wcl_lang::ast::Span) -> (usize, usize) {
    (span.start, span.end)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file with an old name gives the warning W0003, which sorts before
    /// the error here. Only the error may reach the user.
    #[test]
    fn a_jarrah_warning_before_the_error_is_left_out() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("old.wscript"), "fn one() -> int { 1 }\n").unwrap();
        let entry = dir.path().join("main.ws");
        let source = "use \"./old.wscript\"\nfn f() -> int { \"text\" }\n";

        let failure = crate::hostapi::context()
            .compile_entry(
                &entry.display().to_string(),
                source,
                &crate::engine::scripts::WeaveResolver::new(Vec::new()),
            )
            .err()
            .expect("the script has a type error");
        let codes: Vec<&str> = failure.diags.iter().map(|d| d.code).collect();
        assert_eq!(codes.first(), Some(&"W0003"), "{codes:?}");
        assert_eq!(codes.len(), 2, "{codes:?}");

        let shown = Diag::from_jarrah(&failure.diags, &failure.sources, &failure.source_map);
        assert_eq!(shown.len(), 1);
        assert!(!shown[0].message.contains("W0003"), "{}", shown[0].message);
        assert_eq!(
            Diag::jarrah_errors(&failure.diags),
            failure.diags[1].message
        );
    }
}
