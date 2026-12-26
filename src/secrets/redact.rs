//! A process-global registry of decrypted plaintexts, and a scrubber that
//! strips them out of anything user-visible.
//!
//! Registration happens in the `secret()` builtin, as values are handed to
//! the evaluator, and for every value a caller supplies through
//! `--secret-var-file` (see [`super::varfile`]) — so the registry only ever
//! holds values this run decrypted or was told are secret. Scrubbing is
//! applied at the output choke points (diagnostics, the script log/print bridge, run reports and the event
//! stream), because a resource script is free to echo a parameter it was
//! given and nothing downstream can tell that string from any other.
//!
//! A script need not echo the value as one piece, so [`forms`] registers
//! more than the value itself. An encoding of it (base64, hex, a URL) is
//! *not* recognised.

use std::sync::{OnceLock, RwLock};

/// What a redacted value is replaced with.
pub const MASK: &str = "***";

/// Values shorter than this are not registered: masking a one- or
/// two-character string would corrupt unrelated output far more than it
/// would protect (and such a "secret" is not one).
const MIN_LEN: usize = 4;

/// The same limit for one line of a multi-line value. It is higher because
/// such a value is often a file, whose short lines (`{`, `data:`, `true`)
/// are ordinary text. What it lets through is at most seven bytes of a key,
/// and only when a script prints that line apart from the rest.
const MIN_LINE_LEN: usize = 8;

fn registry() -> &'static RwLock<Vec<String>> {
    static REG: OnceLock<RwLock<Vec<String>>> = OnceLock::new();
    REG.get_or_init(|| RwLock::new(Vec::new()))
}

/// Record a secret value so later output can be scrubbed of it.
pub fn register(plaintext: &str) {
    let forms = forms(plaintext);
    if forms.is_empty() {
        return;
    }
    let Ok(mut reg) = registry().write() else {
        return;
    };
    for form in forms {
        if !reg.contains(&form) {
            reg.push(form);
        }
    }
    // Longest first, so a secret that contains another is masked whole
    // rather than left with a `***` hole in the middle.
    reg.sort_by_key(|s| std::cmp::Reverse(s.len()));
}

/// Every text that gives `secret` away: the value and each of its lines,
/// without the whitespace around them, and each of those as a script or an
/// error message quotes it (JSON, `{:?}`, a single-quoted shell word).
fn forms(secret: &str) -> Vec<String> {
    let whole = secret.trim();
    let mut plain = vec![secret, whole];
    plain.retain(|s| s.len() >= MIN_LEN);
    if whole.contains('\n') {
        plain.extend(
            whole
                .lines()
                .map(str::trim)
                .filter(|line| line.len() >= MIN_LINE_LEN),
        );
    }
    let mut out = Vec::new();
    for s in plain {
        // Both writers put the text between two double quotes.
        let unquote = |quoted: String| quoted[1..quoted.len() - 1].to_string();
        out.push(s.to_string());
        out.push(unquote(serde_json::Value::from(s).to_string()));
        out.push(unquote(format!("{s:?}")));
        out.push(s.replace('\'', r"'\''"));
    }
    out
}

/// Replace every registered plaintext in `text` with [`MASK`].
pub fn scrub(text: &str) -> String {
    let Ok(reg) = registry().read() else {
        return text.to_string();
    };
    if reg.is_empty() {
        return text.to_string();
    }
    let mut out = text.to_string();
    for secret in reg.iter() {
        if out.contains(secret.as_str()) {
            out = out.replace(secret.as_str(), MASK);
        }
    }
    out
}

/// True when at least one secret has been registered this run. Lets hot
/// paths skip the allocation `scrub` would make.
pub fn active() -> bool {
    registry().read().map(|r| !r.is_empty()).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    // The registry is process-global, so these tests share it. They use
    // distinctive values and never assert that the registry is *empty*.

    #[test]
    fn scrubs_a_registered_value() {
        register("correct-horse-battery");
        assert_eq!(
            scrub("password is correct-horse-battery!"),
            format!("password is {MASK}!")
        );
    }

    #[test]
    fn leaves_unrelated_text_alone() {
        register("zzz-registry-probe-value");
        assert_eq!(scrub("nothing to see"), "nothing to see");
    }

    #[test]
    fn ignores_values_too_short_to_mask_safely() {
        register("ab");
        assert_eq!(scrub("a b ab"), "a b ab");
    }

    #[test]
    fn masks_the_longer_of_two_overlapping_values() {
        register("outer-secret-inner-part");
        register("inner-part");
        assert_eq!(scrub("outer-secret-inner-part"), MASK);
    }

    #[test]
    fn masks_each_line_of_a_multi_line_value() {
        register("-----BEGIN REDACT PROBE-----\r\n  redact-probe-body\r\nshort==\r\n");
        assert_eq!(scrub("-----BEGIN REDACT PROBE-----"), MASK);
        assert_eq!(scrub("key: redact-probe-body;"), format!("key: {MASK};"));
        // Seven bytes: under the minimum for a line, so ordinary text with
        // the same characters stays readable.
        assert_eq!(scrub("a short== b"), "a short== b");
    }

    #[test]
    fn a_line_is_masked_from_eight_bytes_on() {
        register("lineof8b\nlineof7\nredact-probe-min-line");
        assert_eq!(scrub("lineof8b lineof7"), format!("{MASK} lineof7"));
    }

    #[test]
    fn masks_a_value_printed_without_its_surrounding_whitespace() {
        register("  trim-probe\n");
        assert_eq!(scrub("[trim-probe]"), format!("[{MASK}]"));
    }

    #[test]
    fn masks_the_quoted_forms_of_a_value() {
        let secret = "quote-\"probe\\it's\u{1b}\nab";
        register(secret);
        for quoted in [
            format!("{secret:?}"),
            serde_json::Value::from(secret).to_string(),
        ] {
            assert_eq!(scrub(&quoted), format!("\"{MASK}\""));
        }
        assert_eq!(scrub(&shell_words::quote(secret)), format!("'{MASK}'"));
    }

    #[test]
    fn registering_twice_keeps_one_entry() {
        // The registry is process-wide and other tests add entries at the
        // same time, so count only this probe value, not the total length.
        let count = || {
            registry()
                .read()
                .unwrap()
                .iter()
                .filter(|s| s.as_str() == "duplicate-probe-value")
                .count()
        };
        register("duplicate-probe-value");
        register("duplicate-probe-value");
        assert_eq!(count(), 1);
    }
}
