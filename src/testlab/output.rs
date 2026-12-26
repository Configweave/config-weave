//! Shared helpers for distilling command output into a one-line tail for
//! diagnostics. Used by the vmlab backend and the runner.

use std::process::Output;

/// A short, process-unique lowercase-alphanumeric suffix for naming
/// throwaway labs/networks. Combines the pid with a monotonic counter so
/// concurrent provisions never collide within or across runs.
pub fn rand_suffix() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    // base-36 keeps it short and DNS/identifier-safe.
    fn b36(mut v: u64) -> String {
        const D: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
        if v == 0 {
            return "0".into();
        }
        let mut out = Vec::new();
        while v > 0 {
            out.push(D[(v % 36) as usize]);
            v /= 36;
        }
        out.reverse();
        String::from_utf8(out).unwrap()
    }
    format!("{}{}", b36(pid as u64), b36(n))
}

/// The last `max` non-empty-trimmed lines of `s`, in source order.
pub fn tail_lines(s: &str, max: usize) -> Vec<&str> {
    let rev: Vec<&str> = s.trim().lines().rev().take(max).collect();
    rev.into_iter().rev().collect()
}

/// The interesting last lines of a CLI's stderr, for diagnostics. Falls
/// back to the exit code when stderr is empty.
pub fn stderr_tail(out: &Output) -> String {
    let s = String::from_utf8_lossy(&out.stderr);
    summarize_stderr(&s, out.status.code())
}

/// The message of a failed CLI run. A miette report (vmlab's error format)
/// keeps its headline (the line that starts with "×") and its first "help:"
/// line, because the last lines of a report are only the snippet and frame.
/// Delegate other reports to the same summary used for guest commands.
fn summarize_stderr(s: &str, code: Option<i32>) -> String {
    miette_summary(s)
        .unwrap_or_else(|| output_tail(s, &format!("(no stderr, exit {})", code.unwrap_or(-1))))
}

/// The headline and the first help line of a miette report, or `None` when
/// the text has no headline.
fn miette_summary(s: &str) -> Option<String> {
    let lines: Vec<&str> = s.lines().map(str::trim).collect();
    let headline = lines.iter().position(|l| l.starts_with('×'))?;
    let mut parts = vec![lines[headline]];
    if let Some(help) = lines[headline + 1..]
        .iter()
        .find(|l| l.starts_with("help:"))
    {
        parts.push(help);
    }
    Some(parts.join(" / "))
}

/// Keep a complete error chain or the last three lines of ordinary output.
pub fn output_tail(s: &str, fallback: &str) -> String {
    if s.contains("Caused by:") {
        let lines: Vec<_> = s.lines().collect();
        for (i, line) in lines.iter().enumerate().rev() {
            if line.trim() != "Caused by:" {
                continue;
            }
            let Some(headline) = lines[..i].iter().rev().find(|l| !l.trim().is_empty()) else {
                continue;
            };
            let headline = headline.trim();
            if !headline.starts_with("Error:") {
                continue;
            }
            // The CLI indents even blank continuation lines within a cause.
            let mut parts = vec![headline, "Caused by:"];
            for cause in &lines[i + 1..] {
                if !cause.starts_with(char::is_whitespace) {
                    break;
                }
                let cause = cause.trim();
                if !cause.is_empty() {
                    parts.push(cause);
                }
            }
            if parts.len() > 2 {
                return parts.join(" / ");
            }
        }
    }
    let tail = tail_lines(s, 3);
    if tail.is_empty() {
        fallback.into()
    } else {
        tail.join(" / ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_lines_of_empty_input_is_empty() {
        assert!(tail_lines("", 3).is_empty());
        assert!(tail_lines("  \n\n  ", 3).is_empty());
    }

    #[test]
    fn tail_lines_keeps_source_order() {
        assert_eq!(tail_lines("a\nb\nc\nd", 3), vec!["b", "c", "d"]);
    }

    #[test]
    fn tail_lines_shorter_than_max_returns_all() {
        assert_eq!(tail_lines("a\nb", 5), vec!["a", "b"]);
        assert_eq!(tail_lines("a\nb\nc", 3), vec!["a", "b", "c"]);
    }

    #[test]
    fn tail_lines_ignores_surrounding_blank_lines() {
        assert_eq!(tail_lines("\n\na\nb\n\n", 3), vec!["a", "b"]);
    }

    #[test]
    fn stderr_tail_keeps_miette_headline_and_help() {
        let stderr = "Error: \n\
              \x20 × template x86_64/ubuntu-24.04 not in the template store\n\
              \x20  ╭─[lab.wcl:6:1]\n\
              \x20 5 │ [vm.linux]\n\
              \x20 6 │ agent_update = false\n\
              \x20   · ─────────────┬─────\n\
              \x20   ·              ╰── here\n\
              \x20   ╰────\n\
              \x20 help: run `vmlab template pull` to fetch it\n";
        let msg = summarize_stderr(stderr, Some(1));
        assert!(
            msg.contains("not in the template store"),
            "headline lost: {msg:?}"
        );
        assert!(msg.contains("help: run `vmlab template pull`"), "{msg:?}");
        assert!(!msg.contains("agent_update"), "snippet kept: {msg:?}");
    }

    #[test]
    fn stderr_tail_keeps_error_and_cause() {
        let stderr = "Error: copy failed\n\nCaused by:\n    deadline has elapsed\n";
        let expected = "Error: copy failed / Caused by: / deadline has elapsed";
        assert_eq!(summarize_stderr(stderr, Some(1)), expected);
        assert_eq!(output_tail(stderr, "(none)"), expected);
    }

    #[test]
    fn output_tail_keeps_error_and_numbered_causes() {
        let stderr =
            "starting\nError: gather failed\n\nCaused by:\n    0: read failed\n    1: timeout\n";
        let expected = "Error: gather failed / Caused by: / 0: read failed / 1: timeout";
        assert_eq!(output_tail(stderr, "(none)"), expected);
        assert_eq!(summarize_stderr(stderr, Some(1)), expected);
    }

    #[test]
    fn output_tail_keeps_causes_after_an_indented_blank_line() {
        let stderr = concat!(
            "Error: copy failed\n\nCaused by:\n",
            "    0: ssh failed: refused\n       \n    1: deadline has elapsed\n",
        );
        let expected =
            "Error: copy failed / Caused by: / 0: ssh failed: refused / 1: deadline has elapsed";
        assert_eq!(output_tail(stderr, "(none)"), expected);
        assert_eq!(summarize_stderr(stderr, Some(1)), expected);
    }

    #[test]
    fn output_tail_stops_after_the_causes() {
        let stderr = "Error: failed\n\nCaused by:\n    0: read\n    1: timeout\nlog\n    more\n";
        let expected = "Error: failed / Caused by: / 0: read / 1: timeout";
        assert_eq!(output_tail(stderr, "(none)"), expected);
        assert_eq!(summarize_stderr(stderr, Some(1)), expected);
    }

    #[test]
    fn stderr_tail_of_plain_output_is_unchanged() {
        let stderr = "step one\nstep two\nstep three\nstep four\n";
        assert_eq!(
            summarize_stderr(stderr, Some(2)),
            "step two / step three / step four"
        );
        assert_eq!(summarize_stderr("", Some(3)), "(no stderr, exit 3)");
        assert_eq!(summarize_stderr("", None), "(no stderr, exit -1)");
    }

    #[test]
    fn output_tail_joins_lines_and_falls_back() {
        assert_eq!(output_tail("x\ny", "(none)"), "x / y");
        assert_eq!(output_tail("\n \n", "(none)"), "(none)");
    }

    #[test]
    fn rand_suffix_is_identifier_safe_and_unique() {
        let a = rand_suffix();
        let b = rand_suffix();
        assert_ne!(a, b);
        for s in [&a, &b] {
            assert!(!s.is_empty());
            assert!(
                s.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()),
                "unexpected char in {s:?}"
            );
        }
    }
}
