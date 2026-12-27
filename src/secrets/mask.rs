//! Hiding the argument of `secret(…)` in the text that a diagnostic shows.
//!
//! A diagnostic shows the source line it points at and the lines around it.
//! For a value that nobody encrypted yet, that line holds the plaintext, and
//! no decryption has told [`super::redact`] about it. So [`crate::diag`]
//! masks the text here before it renders any of it.
//!
//! This works on the text and not on the AST, unlike [`super::scan`]: a file
//! that does not parse is quoted too. Doubt is settled towards masking:
//!
//! - A call that is written correctly loses its string literals and no more.
//! - `secret` with another argument (`secret(x)`, `secret('x')`) or without
//!   parentheses (`secret "x"`) is a call as well. Where its end is not
//!   clear, the rest of the line is hidden.
//! - Text that only looks like a call (in a string or a comment, say) is
//!   masked like one. Each call is masked from its own start, so text that
//!   comes before it cannot change what is hidden.

use std::sync::{OnceLock, RwLock};

use super::crypto;
use super::redact::MASK;
use super::scan::FN_NAME;

/// Source text with every plaintext in a `secret()` call replaced by
/// [`MASK`]. A mask never spans a line break, so line numbers stay right.
pub struct MaskedSource {
    pub text: String,
    /// The replaced byte ranges of the original, in order, disjoint.
    hidden: Vec<(usize, usize)>,
    /// What was hidden in the calls that are not written correctly.
    loose: Vec<String>,
}

impl MaskedSource {
    pub fn new(source: &str) -> MaskedSource {
        let (hidden, loose) = plaintexts(source);
        let mut text = String::with_capacity(source.len());
        let mut copied = 0;
        for &(start, end) in &hidden {
            text.push_str(&source[copied..start]);
            text.push_str(MASK);
            copied = end;
        }
        text.push_str(&source[copied..]);
        MaskedSource {
            text,
            hidden,
            loose,
        }
    }

    /// Mask what a message about this source quotes from a wrongly written
    /// call, here or in a file given to [`withhold`].
    pub fn scrub_quoted(&self, message: &str) -> String {
        scrub_quoted(&self.loose, &scrub_withheld(message))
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

fn withheld() -> &'static RwLock<Vec<String>> {
    static TEXTS: OnceLock<RwLock<Vec<String>>> = OnceLock::new();
    TEXTS.get_or_init(Default::default)
}

/// Keep what wrongly written calls in `source` hold out of every later
/// message. An error can name a word of one file and point into another.
pub fn withhold(source: &str) {
    let (_, loose) = plaintexts(source);
    if let Ok(mut texts) = withheld().write() {
        for text in loose {
            if !texts.contains(&text) {
                texts.push(text);
            }
        }
    }
}

/// Mask what `message` quotes from a source given to [`withhold`].
pub fn scrub_withheld(message: &str) -> String {
    match withheld().read() {
        Ok(texts) => scrub_quoted(&texts, message),
        Err(_) => message.to_string(),
    }
}

/// Replace each quoted part of `message` that is a part of one of `texts`.
/// Punctuation alone (`expected ','`) tells nothing and stays.
fn scrub_quoted(texts: &[String], message: &str) -> String {
    let mut out = String::with_capacity(message.len());
    let mut rest = message;
    while let Some(open) = rest.find(['\'', '"', '`']) {
        let quote = char::from(rest.as_bytes()[open]);
        let (before, after) = rest.split_at(open + 1);
        out.push_str(before);
        rest = after;
        if let Some(close) = rest.find(quote) {
            let part = &rest[..close];
            if part.contains(char::is_alphanumeric) && texts.iter().any(|t| t.contains(part)) {
                out.push_str(MASK);
                out.push(quote);
                rest = &rest[close + 1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// The byte ranges to hide, in order and disjoint, and the hidden texts of
/// the calls that are not written correctly.
fn plaintexts(source: &str) -> (Vec<(usize, usize)>, Vec<String>) {
    let mut s = Scanner {
        source,
        bytes: source.as_bytes(),
        at: 0,
        hidden: Vec::new(),
    };
    let mut loose = Vec::new();
    for (start, _) in source.match_indices(FN_NAME) {
        let after = s.bytes.get(start + FN_NAME.len());
        if (start > 0 && is_ident(s.bytes[start - 1])) || after.is_some_and(|&b| is_ident(b)) {
            continue;
        }
        let earlier = s.hidden.len();
        if !s.call(start) {
            let texts = s.hidden[earlier..].iter().map(|&(a, b)| &source[a..b]);
            loose.extend(texts.map(str::to_string));
        }
    }
    s.hidden.sort_unstable();
    let mut hidden: Vec<(usize, usize)> = Vec::new();
    for (start, end) in s.hidden {
        match hidden.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => hidden.push((start, end)),
        }
    }
    (hidden, loose)
}

fn is_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// True when `text` holds an odd number of double quotes, escaped ones not
/// counted: a string is open at its end.
fn leaves_string_open(text: &str) -> bool {
    let mut open = false;
    let mut bytes = text.bytes();
    while let Some(b) = bytes.next() {
        match b {
            b'\\' => {
                bytes.next();
            }
            b'"' => open = !open,
            _ => {}
        }
    }
    open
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

    fn hide_rest_of_line(&mut self, start: usize) {
        self.at = start;
        self.skip_line();
        self.hide_from(start);
    }

    /// Hide what the `secret` at `start` is given, if it is a call. False
    /// when it is a call that is not written correctly.
    fn call(&mut self, start: usize) -> bool {
        self.at = start + FN_NAME.len();
        self.skip_trivia();
        if self.peek() == Some(b'(') {
            self.at += 1;
            self.arguments(start)
        } else {
            self.without_parentheses(start)
        }
    }

    /// The text before `start` on its line.
    fn line_before(&self, start: usize) -> &str {
        let before = &self.source[..start];
        &before[before.rfind('\n').map_or(0, |i| i + 1)..]
    }

    /// The text from here to the end of the line.
    fn line_after(&self) -> &str {
        let after = &self.source[self.at..];
        &after[..after.find('\n').unwrap_or(after.len())]
    }

    /// Only closing brackets follow on the line.
    fn at_last_value(&self) -> bool {
        self.line_after()
            .bytes()
            .all(|b| b.is_ascii_whitespace() || b")]},;".contains(&b))
    }

    /// From after the opening parenthesis to after the closing one.
    /// Returns what [`Self::call`] does.
    fn arguments(&mut self, start: usize) -> bool {
        let mut depth = 1;
        // The first text that is not a literal, the end of the first
        // literal, and whether one has single quotes.
        let mut bare = None;
        let mut literal_end = None;
        let mut single = false;
        while let Some(b) = self.peek() {
            let at = self.at;
            if self.at_comment() {
                self.skip_line();
                self.hide_from(at);
                continue;
            }
            if self.literal() {
                literal_end.get_or_insert(self.at);
                single |= b == b'\'';
                continue;
            }
            self.at += 1;
            match b {
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                b',' => {}
                _ if b.is_ascii_whitespace() => {}
                _ => {
                    bare.get_or_insert(at);
                }
            }
        }

        if depth > 0 {
            // No end. After a literal, a later line is not the argument.
            let after_literal = |bare| {
                literal_end.is_some_and(|end| {
                    end < bare && self.source[end..bare].contains('\n')
                })
            };
            if let Some(bare) = bare
                && !after_literal(bare)
            {
                self.hide_rest_of_line(bare);
            }
            return false;
        }
        if let Some(bare) = bare {
            // Its own parentheses and quotes can be a part of the value, so
            // the end is a guess.
            self.skip_line();
            self.hide_from(bare);
            return false;
        }
        let clear = if single {
            self.at_last_value()
        } else {
            let next = self.peek();
            let quote = literal_end.is_some() && matches!(next, Some(b'"' | b'\''));
            !next.is_some_and(is_ident)
                && !quote
                && leaves_string_open(self.line_after())
                    == leaves_string_open(self.line_before(start))
        };
        if !clear {
            self.hide_rest_of_line(self.at);
        }
        clear && !single
    }

    /// `secret "x"`, `secret 'x'` or `secret x`, with [`Self::at`] on what
    /// follows the word. Returns what [`Self::call`] does.
    fn without_parentheses(&mut self, start: usize) -> bool {
        let name_end = start + FN_NAME.len();
        let before = self.line_before(start);
        let in_string = leaves_string_open(before);
        let before = before.trim_end();
        // Where an expression starts, `secret` is not a name or prose.
        let is_value = before.ends_with(['=', '(', '[', ',', ':', '+', '?', '>']);
        let same_line = !self.source[name_end..self.at].contains('\n');
        if before.ends_with('.') || !(same_line || is_value) {
            return true;
        }

        let value = self.at;
        let next = self.peek();
        if value == name_end && matches!(next, Some(b'"' | b'\'')) {
            // The end of a quoted text, such as "the secret".
            let quoted = in_string || (start > 0 && Some(self.bytes[start - 1]) == next);
            if quoted && !self.bytes.get(value + 1).is_some_and(|&b| is_ident(b)) {
                return true;
            }
        }
        if self.literal() {
            if !self.at_last_value() {
                self.hide_rest_of_line(self.at);
            }
            return false;
        }
        let operator = next.is_none_or(|b| b"=.,)]};:+-*/%^<>!&|?".contains(&b));
        if is_value && same_line && !in_string && !operator {
            self.hide_rest_of_line(value);
            return false;
        }
        true
    }

    /// Past a heredoc or a string in double or single quotes that starts
    /// here, with its content hidden. False when none does.
    fn literal(&mut self) -> bool {
        if self.starts_with("<<") {
            self.at += 2;
            self.heredoc();
            return true;
        }
        let interpolated = self.starts_with("$\"");
        let quote = match self.peek() {
            _ if interpolated => b'"',
            Some(b'"') => b'"',
            // Not an apostrophe.
            Some(b'\'') if self.at == 0 || !is_ident(self.bytes[self.at - 1]) => b'\'',
            _ => return false,
        };
        self.at += 1 + usize::from(interpolated);
        let start = self.at;
        self.string_body(quote, interpolated);
        let mut closed = self.peek() == Some(quote);
        let is_blob = quote == b'"' && crypto::is_blob(&self.source[start..self.at]);
        if !closed && let Some(end) = self.source[self.at..].find(char::from(quote)) {
            // WCL ends a string with its line. Its writer may not have.
            self.at += end;
            closed = true;
            self.hide_from(start);
        } else if !(closed && is_blob) {
            self.hide_from(start);
        }
        self.at += usize::from(closed);
        true
    }

    /// Up to the closing quote of a string, or the end of its line.
    fn string_body(&mut self, quote: u8, interpolated: bool) {
        while let Some(b) = self.peek() {
            match b {
                b'\n' => return,
                _ if b == quote => return,
                b'\\' => {
                    self.at += 1;
                    if self.peek().is_some_and(|b| b == quote || b == b'\\') {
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
                    self.string_body(b'"', self.at > 1 && self.bytes[self.at - 2] == b'$');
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
            r#"a = secret("CWENC1.a.b.c")"#,
            r#"secrets = "x""#,
            "secret",
            "secret(",
            "secret()",
            // The word, but no call.
            r#"secret = "x""#,
            r#"a = args.secret "x""#,
            r#"a = [secret, "x"]"#,
            r#"a = b ? secret : "x""#,
            r#"a = "a secret" + "x""#,
            r#"a = "it: secret value" b = 'secret'"#,
            r#"param "secret" { type = "x" }"#,
            "# the secret value\nb = \"x\"",
            "a = secret\nb = \"x\"",
        ] {
            assert_eq!(masked(same), same);
        }
    }

    #[test]
    fn hides_an_argument_that_is_not_a_string_in_double_quotes() {
        for (source, want) in [
            ("a = secret('hunter2')", "a = secret('***')"),
            ("a = [secret('hunter2')]", "a = [secret('***')]"),
            ("a = secret('hun)ter2') b", "a = secret('***')***"),
            ("a = secret('hunter2) b", "a = secret('***"),
            ("a = secret(hunter2)\nb = 1", "a = secret(***\nb = 1"),
            ("a = secret( hun)ter2 ) b", "a = secret( ***"),
            ("a = secret(\"hun\"ter2\")", "a = secret(\"***\"***"),
            ("a = secret(\"hun\")ter2\")", "a = secret(\"***\")***"),
            ("a = secret(\"hun\")!ter2\")", "a = secret(\"***\")***"),
            ("a = secret(hunter2\nb = 1", "a = secret(***\nb = 1"),
            (
                "a = secret(hunter2\nb = \"x\"",
                "a = secret(***\nb = \"***\"",
            ),
            (
                "# secret(hunter2\nb = 1\nc = \"x\" d",
                "# secret(***\nb = 1\nc = \"***\" d",
            ),
            ("a = \"secret(hun\" b", "a = \"secret(***"),
            (
                "a = secret(\n  hun\n  ter2\n)\nb",
                "a = secret(\n  ***\n***\n***\nb",
            ),
            ("a = secret('hun\nter2')\nb", "a = secret('***\n***')\nb"),
            (
                "a = secret(\"hun\nter2\")\nb",
                "a = secret(\"***\n***\")\nb",
            ),
            ("a = secret(\u{e9}\u{e9}) \u{e9}", "a = secret(***"),
            ("a = secret('CWENC1.a.b.c')", "a = secret('***')"),
        ] {
            assert_eq!(masked(source), want, "{source}");
        }
    }

    #[test]
    fn hides_an_argument_without_parentheses() {
        for (source, want) in [
            (r#"a = secret "hunter2""#, r#"a = secret "***""#),
            (r#"a = secret"hunter2""#, r#"a = secret"***""#),
            (r#"a = [secret "hunter2"]"#, r#"a = [secret "***"]"#),
            (r#"a = secret "hun"ter2""#, r#"a = secret "***"***"#),
            (r#"a = secret "hunter2"#, r#"a = secret "***"#),
            (r#"a = secret $"hunter2""#, r#"a = secret $"***""#),
            ("a = secret 'hunter2'", "a = secret '***'"),
            ("a = secret\n  \"hunter2\"", "a = secret\n  \"***\""),
            ("a = secret hunter2 b", "a = secret ***"),
            ("a = secret{hunter2}", "a = secret***"),
            ("a = secret <<X\nhunter2\nX\nb", "a = secret <<X\n***\nX\nb"),
        ] {
            assert_eq!(masked(source), want, "{source}");
        }
    }

    #[test]
    fn text_before_a_call_does_not_change_what_it_hides() {
        for before in [
            r#""secret(""#,
            r#""secret('""#,
            r#""secret(" + ")""#,
            r#""secret "#,
            r#"secret(")"#,
            r#""\"" + "secret(""#,
        ] {
            for call in [
                r#"secret("hun)ter2")"#,
                "secret('hun)ter2')",
                "secret(hun)ter2)",
                r#"secret "hun)ter2""#,
            ] {
                let text = masked(&format!("a = {before} b = {call}\nc = 1"));
                assert!(!text.contains("hun"), "{before} {call}: {text}");
                assert!(!text.contains("ter2"), "{before} {call}: {text}");
            }
        }
    }

    /// Every playbook goes through here when it loads, so no text may panic.
    #[test]
    fn any_order_of_tokens_is_masked_line_by_line() {
        let tokens = [
            "secret", "(", ")", "\"", "'", "$\"", "${", "}", "<<X", "X", "\n", " ", "#", "\\",
            "\u{e9}", ",", ".",
        ];
        for prefix in ["secret", "secret(", "\"secret("] {
            for i in 0..tokens.len().pow(4) {
                let mut source = prefix.to_string();
                let mut left = i;
                for _ in 0..4 {
                    source.push_str(tokens[left % tokens.len()]);
                    left /= tokens.len();
                }
                let m = MaskedSource::new(&source);
                assert_eq!(
                    m.text.matches('\n').count(),
                    source.matches('\n').count(),
                    "{source:?}"
                );
                assert_eq!(m.span((0, source.len())), (0, m.text.len()), "{source:?}");
            }
        }
    }

    #[test]
    fn a_message_does_not_quote_a_wrongly_written_call() {
        let source = MaskedSource::new("a = secret(hunter2, 'x') b = 1\nc = 2");
        for (message, want) in [
            ("found identifier 'hunter2'", "found identifier '***'"),
            ("it doesn't know \"hunter2\"", "it doesn't know \"***\""),
            ("expected ',' or ')' in 'c'", "expected ',' or ')' in 'c'"),
        ] {
            assert_eq!(source.scrub_quoted(message), want);
        }
        let correct = MaskedSource::new(r#"a = secret("hunter2")"#);
        assert_eq!(correct.scrub_quoted("in 'hunter2'"), "in 'hunter2'");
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
