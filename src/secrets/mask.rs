//! Hiding `secret("…")` arguments in source text that a diagnostic quotes.
//!
//! A diagnostic shows the source line it points at and the lines around it.
//! For a value that nobody encrypted yet, that line holds the plaintext, and
//! no decryption has told [`super::redact`] about it. So [`crate::diag`]
//! masks the text here before it renders any of it.
//!
//! This works on the text and not on the AST, unlike [`super::scan`]: a file
//! that does not parse is quoted too. Doubt is settled towards masking. Text
//! that only looks like a call (in a comment, say) loses its string literals.

use super::crypto;
use super::redact::MASK;
use super::scan::FN_NAME;

/// Source text with every plaintext in a `secret()` call replaced by
/// [`MASK`]. A mask never spans a line break, so line numbers stay right.
pub struct MaskedSource {
    pub text: String,
    /// The replaced byte ranges of the original, in order, disjoint.
    hidden: Vec<(usize, usize)>,
}

impl MaskedSource {
    pub fn new(source: &str) -> MaskedSource {
        let hidden = plaintexts(source);
        let mut text = String::with_capacity(source.len());
        let mut copied = 0;
        for &(start, end) in &hidden {
            text.push_str(&source[copied..start]);
            text.push_str(MASK);
            copied = end;
        }
        text.push_str(&source[copied..]);
        MaskedSource { text, hidden }
    }

    /// Move a byte range of the original to the masked text. An end inside
    /// a hidden range grows to cover its whole mask.
    pub fn span(&self, (start, end): (usize, usize)) -> (usize, usize) {
        (self.offset(start, false), self.offset(end, true))
    }

    fn offset(&self, at: usize, is_end: bool) -> usize {
        // Lengths before `at`: of the hidden ranges, and of their masks.
        let (mut hidden, mut masks) = (0, 0);
        for &(start, end) in &self.hidden {
            if at <= start {
                break;
            }
            if at < end {
                return start - hidden + masks + if is_end { MASK.len() } else { 0 };
            }
            hidden += end - start;
            masks += MASK.len();
        }
        at - hidden + masks
    }
}

/// The byte ranges to hide.
fn plaintexts(source: &str) -> Vec<(usize, usize)> {
    let mut s = Scanner {
        source,
        bytes: source.as_bytes(),
        at: 0,
        hidden: Vec::new(),
    };
    while let Some(found) = source[s.at..].find(FN_NAME) {
        let start = s.at + found;
        s.at = start + FN_NAME.len();
        if start > 0 && is_ident(s.bytes[start - 1]) {
            continue;
        }
        s.skip_trivia();
        if s.peek() == Some(b'(') {
            s.at += 1;
            s.arguments();
        }
    }
    s.hidden
}

fn is_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Every method stops on an ASCII byte or at the end of the text, so `at`
/// and the hidden ranges are always on character boundaries.
struct Scanner<'a> {
    source: &'a str,
    bytes: &'a [u8],
    at: usize,
    hidden: Vec<(usize, usize)>,
}

impl Scanner<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.at).copied()
    }

    fn starts_with(&self, prefix: &str) -> bool {
        self.bytes[self.at..].starts_with(prefix.as_bytes())
    }

    fn at_comment(&self) -> bool {
        self.starts_with("#") || self.starts_with("//")
    }

    fn skip_line(&mut self) {
        while self.peek().is_some_and(|b| b != b'\n') {
            self.at += 1;
        }
    }

    fn skip_trivia(&mut self) {
        while let Some(b) = self.peek() {
            if b.is_ascii_whitespace() {
                self.at += 1;
            } else if self.at_comment() {
                self.skip_line();
            } else {
                break;
            }
        }
    }

    /// Hide from `start` up to here, line by line.
    fn hide_from(&mut self, start: usize) {
        let mut line_start = start;
        for line in self.source[start..self.at].split('\n') {
            if !line.is_empty() {
                self.hidden.push((line_start, line_start + line.len()));
            }
            line_start += line.len() + 1;
        }
    }

    /// From after the opening parenthesis to after the closing one.
    fn arguments(&mut self) {
        let mut depth = 1;
        while let Some(b) = self.peek() {
            let start = self.at;
            if self.at_comment() {
                self.skip_line();
                self.hide_from(start);
                continue;
            }
            if self.starts_with("<<") {
                self.at += 2;
                self.heredoc();
                continue;
            }
            self.at += 1;
            match b {
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        return;
                    }
                }
                b'"' => {
                    self.string_body(start > 0 && self.bytes[start - 1] == b'$');
                    if !crypto::is_blob(&self.source[start + 1..self.at]) {
                        self.hide_from(start + 1);
                    }
                    // The closing quote. A line break ends a string that
                    // has none.
                    if self.peek() == Some(b'"') {
                        self.at += 1;
                    }
                }
                _ => {}
            }
        }
    }

    /// Up to the closing quote of a string, or the end of its line.
    fn string_body(&mut self, interpolated: bool) {
        while let Some(b) = self.peek() {
            match b {
                b'"' | b'\n' => return,
                b'\\' => {
                    self.at += 1;
                    if matches!(self.peek(), Some(b'"' | b'\\')) {
                        self.at += 1;
                    }
                }
                b'$' if interpolated && self.starts_with("${") => {
                    self.at += 2;
                    self.slot();
                }
                _ => self.at += 1,
            }
        }
    }

    /// Past the closing brace of a `${…}`, which can hold strings.
    fn slot(&mut self) {
        let mut depth = 1;
        while let Some(b) = self.peek() {
            self.at += 1;
            match b {
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        return;
                    }
                }
                b'"' => {
                    self.string_body(self.at > 1 && self.bytes[self.at - 2] == b'$');
                    if self.peek() == Some(b'"') {
                        self.at += 1;
                    }
                }
                _ => {}
            }
        }
    }

    /// A heredoc, from after its `<<` to the end of its closing line. WCL
    /// does not accept one here, but the error for that quotes it.
    fn heredoc(&mut self) {
        let raw = self.peek() == Some(b'\'');
        self.at += usize::from(raw);
        let tag_start = self.at;
        while self.peek().is_some_and(is_ident) {
            self.at += 1;
        }
        let tag = &self.source[tag_start..self.at];
        if tag.is_empty() {
            return;
        }
        if raw && self.peek() == Some(b'\'') {
            self.at += 1;
        }
        let start = self.at;
        self.skip_line();
        while self.peek().is_some() {
            let line_end = self.at;
            self.at += 1;
            let line_start = self.at;
            self.skip_line();
            if self.source[line_start..self.at].trim() == tag {
                let closed = std::mem::replace(&mut self.at, line_end);
                self.hide_from(start);
                self.at = closed;
                return;
            }
        }
        self.hide_from(start);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn masked(source: &str) -> String {
        MaskedSource::new(source).text
    }

    #[test]
    fn hides_the_literal_and_nothing_else() {
        assert_eq!(
            masked(r#"a = "x" b = secret("hunter2") c = "y""#),
            r#"a = "x" b = secret("***") c = "y""#
        );
        for same in [
            r#"a = notsecret("x")"#,
            r#"a = secret(other)"#,
            r#"a = secret("CWENC1.a.b.c")"#,
            r#"secrets = "x""#,
            "secret",
            "secret(",
        ] {
            assert_eq!(masked(same), same);
        }
    }

    #[test]
    fn hides_every_way_to_write_the_argument() {
        for (source, want) in [
            (r#"secret("a\"b\\") + "c""#, r#"secret("***") + "c""#),
            (
                r#"secret("a", ("b"), "c")"#,
                r#"secret("***", ("***"), "***")"#,
            ),
            (r#"secret($"a${f("b}")}c")"#, r#"secret($"***")"#),
            (
                "secret // why\n (\n\"é\" # was \"b)\"\n)",
                "secret // why\n (\n\"***\" ***\n)",
            ),
            (
                "secret(<<'PEM'\none\n\ntwo\n  PEM\n) \"x\"",
                "secret(<<'PEM'\n***\n\n***\n  PEM\n) \"x\"",
            ),
        ] {
            assert_eq!(masked(source), want, "{source}");
        }
    }

    #[test]
    fn hides_the_argument_of_a_call_that_does_not_parse() {
        for (source, want) in [
            ("secret(\"hunter2\nb = 1", "secret(\"***\nb = 1"),
            ("secret(\"hunter2\\", "secret(\"***"),
            (
                "secret(\"hunter2\"\nb = \"x\"",
                "secret(\"***\"\nb = \"***\"",
            ),
            ("secret(<<PEM\nhunter2", "secret(<<PEM\n***"),
        ] {
            assert_eq!(masked(source), want, "{source}");
        }
    }

    #[test]
    fn spans_follow_the_text_they_pointed_at() {
        let source = r#"a = secret("a-long-password") b = secret("x") c"#;
        let m = MaskedSource::new(source);
        for (before, after) in [
            ("a =", "a ="),
            (r#"secret("a-long-password")"#, r#"secret("***")"#),
            ("a-long-password", "***"),
            ("password", "***"),
            (r#"secret("x")"#, r#"secret("***")"#),
            (" c", " c"),
        ] {
            let at = source.find(before).unwrap();
            let (start, end) = m.span((at, at + before.len()));
            assert_eq!(&m.text[start..end], after, "{before}");
        }
        assert_eq!(m.span((source.len(), source.len())).1, m.text.len());
    }
}
