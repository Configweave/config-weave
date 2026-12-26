//! The `shell` module (PRD §7): run commands with captured output, a
//! streaming variant that pipes through `log` live, and the `bash` /
//! `powershell` conveniences.
//!
//! `run` parses the command string with shell-words and executes the
//! program directly (no shell interpretation); use `bash`/`powershell`
//! when shell features are wanted.

use std::io::{ErrorKind, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use tempfile::TempDir;
use wscript::{Module, Script};
use wscript_std::DynValue;

use super::log;
use super::procgroup::ProcGroup;

/// Result of a shell invocation. A data struct, so scripts read fields
/// directly: `out.stdout`, `out.code`, `out.success`.
#[derive(Script, Debug, Clone)]
pub struct CmdOutput {
    pub stdout: String,
    pub stderr: String,
    pub code: i64,
    pub success: bool,
}

#[derive(Default)]
struct Opts {
    cwd: Option<String>,
    env: Vec<(String, String)>,
    timeout: Option<Duration>,
    stdin: Option<String>,
}

fn parse_opts(opts: &DynValue) -> Result<Opts, String> {
    let mut out = Opts::default();
    match opts {
        DynValue::Null => return Ok(out),
        DynValue::Map(m) => {
            for (k, v) in m {
                match (k.as_str(), v) {
                    ("cwd", DynValue::String(s)) => out.cwd = Some(s.clone()),
                    ("stdin", DynValue::String(s)) => out.stdin = Some(s.clone()),
                    ("timeout", v) => {
                        out.timeout = Some(super::timeout_secs(v).ok_or_else(|| {
                            format!(
                                "shell option 'timeout' must be a non-negative number of \
                                 seconds, got {v:?}"
                            )
                        })?);
                    }
                    ("env", DynValue::Map(vars)) => {
                        for (name, value) in vars {
                            match value {
                                DynValue::String(s) => out.env.push((name.clone(), s.clone())),
                                other => {
                                    return Err(format!(
                                        "env var '{name}' must be a string, got {other:?}"
                                    ));
                                }
                            }
                        }
                    }
                    (other, _) => {
                        return Err(format!(
                            "unknown shell option '{other}' (expected cwd, env, timeout, stdin)"
                        ));
                    }
                }
            }
        }
        other => {
            return Err(format!(
                "shell options must be a map or null, got {other:?}"
            ));
        }
    }
    Ok(out)
}

fn build_command(program: &str, args: &[String], opts: &Opts) -> Command {
    let mut cmd = Command::new(program);
    cmd.args(args);
    if let Some(cwd) = &opts.cwd {
        cmd.current_dir(cwd);
    }
    for (k, v) in &opts.env {
        cmd.env(k, v);
    }
    cmd.stdin(if opts.stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());
    cmd
}

/// The instant `timeout` from now. `None` when there is no timeout, or when
/// the timeout is too large to add to the clock: such a deadline is never
/// reached, so it is the same as none, and `Instant + Duration` would panic.
fn deadline_after(timeout: Option<Duration>) -> Option<Instant> {
    timeout.and_then(|t| Instant::now().checked_add(t))
}

/// How often a running child is checked for its exit and its deadline.
const POLL: Duration = Duration::from_millis(10);

/// How long to wait for the output pipes to close once the child has exited.
/// They close with it, unless something it left in the background (a daemon)
/// inherited them and holds them open for as long as it runs.
const PIPE_GRACE: Duration = Duration::from_secs(2);

#[derive(Clone, Copy)]
enum Stream {
    Out,
    Err,
}

/// Read `pipe` to its end on a thread and send what arrives. Once `stop` is
/// set the output is thrown away, but still read: a daemon that the child
/// left behind would get SIGPIPE from a closed pipe, or block on a full one.
fn pump(
    mut pipe: impl Read + Send + 'static,
    stream: Stream,
    tx: Sender<(Stream, Vec<u8>)>,
    stop: Arc<AtomicBool>,
) {
    std::thread::spawn(move || {
        let mut buf = vec![0; 64 * 1024];
        loop {
            match pipe.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if !stop.load(Ordering::SeqCst) {
                        let _ = tx.send((stream, buf[..n].to_vec()));
                    }
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
    });
}

/// Run a command to its end and return its exit code. Its output goes to
/// `each` as it arrives, on the calling thread: the log sinks of the
/// streaming variant are thread-local.
///
/// The call is over when the child has exited and its output has ended, or
/// [`PIPE_GRACE`] after the exit when a background process holds the pipes.
/// That process keeps running. At the deadline the child and everything it
/// started is killed. Only a command with a timeout gets a process group of
/// its own for that, because one outside the terminal's foreground group
/// cannot read from the terminal.
fn supervise(
    program: &str,
    args: &[String],
    opts: &Opts,
    mut each: impl FnMut(Stream, &[u8]),
) -> Result<i64, String> {
    let deadline = deadline_after(opts.timeout);
    let mut cmd = build_command(program, args, opts);
    if deadline.is_some() {
        ProcGroup::prepare(&mut cmd);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("cannot start '{program}': {e}"))?;
    let group = deadline.map(|_| ProcGroup::of(&child));
    feed_stdin(&mut child, opts);

    let stdout_pipe = child
        .stdout
        .take()
        .ok_or_else(|| format!("cannot capture stdout of '{program}'"))?;
    let stderr_pipe = child
        .stderr
        .take()
        .ok_or_else(|| format!("cannot capture stderr of '{program}'"))?;
    let stop = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel();
    pump(stdout_pipe, Stream::Out, tx.clone(), stop.clone());
    pump(stderr_pipe, Stream::Err, tx, stop.clone());

    let mut pipes_open = true;
    let mut exited: Option<(i64, Instant)> = None;
    let result = loop {
        if exited.is_none() {
            match child.try_wait() {
                Ok(Some(status)) => {
                    let code = status.code().unwrap_or(-1) as i64;
                    exited = Some((code, Instant::now() + PIPE_GRACE));
                }
                Ok(None) if deadline.is_some_and(|d| Instant::now() >= d) => {
                    if let Some(group) = &group {
                        group.kill();
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err("command timed out".to_string());
                }
                Ok(None) => {}
                Err(e) => break Err(e.to_string()),
            }
        }
        if let Some((code, until)) = exited
            && (!pipes_open || Instant::now() >= until)
        {
            break Ok(code);
        }
        if !pipes_open {
            std::thread::sleep(POLL);
            continue;
        }
        match rx.recv_timeout(POLL) {
            Ok((stream, bytes)) => each(stream, &bytes),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => pipes_open = false,
        }
    };
    // What was read before now still counts. The readers send nothing new,
    // so this ends even when a daemon never stops writing.
    stop.store(true, Ordering::SeqCst);
    for (stream, bytes) in rx.try_iter() {
        each(stream, &bytes);
    }
    result
}

/// Write the caller's stdin from a thread of its own. The pipe holds 64 KiB
/// on Linux: a child that writes output before it has read everything, or
/// that never reads, would block a write made on the calling thread, before
/// the output is drained and out of reach of the timeout.
///
/// The thread is not joined. It ends when the input is written or when the
/// last reader of the pipe is gone.
fn feed_stdin(child: &mut Child, opts: &Opts) {
    if let (Some(input), Some(mut stdin)) = (opts.stdin.clone(), child.stdin.take()) {
        std::thread::spawn(move || {
            let _ = stdin.write_all(input.as_bytes());
            // dropped here, closing the pipe
        });
    }
}

/// Output is decoded lossily: a child that writes a stray non-UTF-8 byte
/// (PowerShell 5.1 re-encodes native output to the OEM code page) loses
/// that character to U+FFFD, not the whole stream.
fn decode(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Splits a byte stream into lines, each decoded lossily, with the line
/// ending (`\n` or `\r\n`) stripped as `BufRead::lines` would.
#[derive(Default)]
struct LineSplitter {
    partial: Vec<u8>,
}

impl LineSplitter {
    fn push(&mut self, bytes: &[u8], mut each: impl FnMut(String)) {
        for piece in bytes.split_inclusive(|b| *b == b'\n') {
            self.partial.extend_from_slice(piece);
            if self.partial.last() == Some(&b'\n') {
                self.partial.pop();
                if self.partial.last() == Some(&b'\r') {
                    self.partial.pop();
                }
                each(decode(&self.partial));
                self.partial.clear();
            }
        }
    }

    /// A last line that has no line ending.
    fn finish(self, each: impl FnOnce(String)) {
        if !self.partial.is_empty() {
            each(decode(&self.partial));
        }
    }
}

fn run_captured(program: &str, args: &[String], opts: &Opts) -> Result<CmdOutput, String> {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let code = supervise(program, args, opts, |stream, bytes| match stream {
        Stream::Out => stdout.extend_from_slice(bytes),
        Stream::Err => stderr.extend_from_slice(bytes),
    })?;
    Ok(CmdOutput {
        stdout: decode(&stdout),
        stderr: decode(&stderr),
        code,
        success: code == 0,
    })
}

/// Streaming variant: lines go through `log` live (stdout → info,
/// stderr → warn) and are captured as well.
fn run_streaming_impl(program: &str, args: &[String], opts: &Opts) -> Result<CmdOutput, String> {
    let mut stdout = String::new();
    let mut stderr = String::new();
    let mut take = |stream: Stream, line: String| {
        let (level, buf) = match stream {
            Stream::Out => (log::Level::Info, &mut stdout),
            Stream::Err => (log::Level::Warn, &mut stderr),
        };
        log::emit(level, &line);
        buf.push_str(&line);
        buf.push('\n');
    };
    let mut out_lines = LineSplitter::default();
    let mut err_lines = LineSplitter::default();
    let code = supervise(program, args, opts, |stream, bytes| {
        let lines = match stream {
            Stream::Out => &mut out_lines,
            Stream::Err => &mut err_lines,
        };
        lines.push(bytes, |line| take(stream, line));
    })?;
    out_lines.finish(|line| take(Stream::Out, line));
    err_lines.finish(|line| take(Stream::Err, line));
    Ok(CmdOutput {
        stdout,
        stderr,
        code,
        success: code == 0,
    })
}

fn split_command(cmd: &str) -> Result<(String, Vec<String>), String> {
    let words = shell_words::split(cmd).map_err(|e| format!("cannot parse command: {e}"))?;
    let Some((program, args)) = words.split_first() else {
        return Err("empty command".to_string());
    };
    Ok((program.clone(), args.to_vec()))
}

/// The arguments that make `shell` (`bash`, or `sh` on minimal systems) run
/// the script in the file at `path` as `-c <script>` would. The script
/// itself never goes on the command line: every local user can read that in
/// `/proc/<pid>/cmdline`, and Linux limits one argument to 128 KiB.
///
/// bash evaluates the text of the file, which keeps `$0`, line numbers, the
/// `bash: line N:` prefix of error messages, and a top-level `return` being
/// an error. `$(<file)` needs no `cat`, so a script may run with any `PATH`.
/// `sh` has no such form and sources the file: only the messages differ.
/// Both read the whole file before they run any of it, and leave stdin to
/// the script. A file that cannot be read is a failure, not an empty script.
fn shell_args(shell: &str, path: &str) -> Vec<String> {
    let run = |path: &str| {
        let file = shell_words::quote(path);
        if shell == "bash" {
            format!("eval \"$(<{file})\"")
        } else {
            format!(". {file}")
        }
    };
    let quoted = shell_words::quote(path);
    let fail = format!("echo \"cannot read the script file \"{quoted} >&2; exit 126");
    let bootstrap = match wsl_path(path) {
        None => format!("[ -r {quoted} ] || {{ {fail}; }}; {}", run(path)),
        // The bash of Windows is Git's, which takes `C:/x`, or the WSL
        // launcher, which sees the same file below `/mnt/c`.
        Some(wsl) => {
            let native = path.replace('\\', "/");
            format!(
                "if [ -r {} ]; then {}; elif [ -r {} ]; then {}; else {fail}; fi",
                shell_words::quote(&native),
                run(&native),
                shell_words::quote(&wsl),
                run(&wsl),
            )
        }
    };
    vec!["-c".into(), bootstrap]
}

/// Where WSL mounts a Windows path with a drive letter. `None` for any other
/// path, so for every Unix one.
fn wsl_path(path: &str) -> Option<String> {
    let (drive, rest) = path.split_once(":\\")?;
    let letter = drive.chars().next().filter(char::is_ascii_alphabetic)?;
    (drive.len() == 1).then(|| {
        format!(
            "/mnt/{}/{}",
            letter.to_ascii_lowercase(),
            rest.replace('\\', "/")
        )
    })
}

fn run_shell(shell: &str, script: &str, opts: &Opts) -> Result<CmdOutput, String> {
    // Not possible in an argument either, and the shells would drop it.
    if script.contains('\0') {
        return Err(format!("cannot start '{shell}': the script has a NUL byte"));
    }
    let (_dir, path) = write_script("config-weave-sh-", "script", &[script])
        .map_err(|e| format!("cannot write shell script: {e}"))?;
    run_captured(shell, &shell_args(shell, &path.to_string_lossy()), opts)
}

fn powershell_exe() -> Result<&'static str, String> {
    if which("powershell") {
        Ok("powershell")
    } else if which("pwsh") {
        Ok("pwsh")
    } else {
        Err("no powershell or pwsh on PATH".to_string())
    }
}

/// Appended to every script so the exit code is what `-Command <script>`
/// gives: `exit N` still wins, otherwise 0 when the last statement
/// succeeded and 1 when it failed. Without it a dot-sourced script block
/// exits 0 after a failing last statement.
pub(crate) const PS_EXIT_TRAILER: &str = "\nif ($?) { exit 0 } else { exit 1 }\n";

/// The script never goes on the command line, where the process list,
/// command-line auditing (event 4688) and EDR telemetry would see any
/// secret a package interpolated into it. It is written to a private temp
/// file, and `-Command` gets a bootstrap holding only that file's path,
/// which it reads into a script block and dot-sources. That keeps
/// `-Command`'s exit-code, output and stdin behaviour, and unlike `-File` it
/// is not subject to execution policy. `-Command -` (script on stdin) was
/// rejected: PowerShell parses stdin line by line as if typed, which breaks
/// an `else` on its own line, and it would take `opts.stdin` away.
///
/// A script block has its own `$input`, so one that reads `$input` gets the
/// process's stdin piped in. Only then: the pipe drains stdin before the
/// script starts, which would starve `[Console]::In`.
///
/// `script_path` is a string, not a `Path`, because the testlab passes a
/// path inside a Windows guest from a Linux host.
pub(crate) fn powershell_argv(exe: &str, script_path: &str, script: &str) -> (String, Vec<String>) {
    let load = format!(
        ". ([scriptblock]::Create([IO.File]::ReadAllText({})))",
        ps_quote(script_path)
    );
    let bootstrap = if reads_input(script) {
        format!("$input | {load}")
    } else {
        load
    };
    (
        exe.to_string(),
        vec![
            "-NoProfile".into(),
            "-NonInteractive".into(),
            "-Command".into(),
            bootstrap,
        ],
    )
}

/// Whether `script` names the `$input` automatic variable (any case), as
/// opposed to a longer name such as `$InputObject`.
fn reads_input(script: &str) -> bool {
    let lower = script.to_ascii_lowercase();
    lower.match_indices("$input").any(|(at, m)| {
        lower[at + m.len()..]
            .chars()
            .next()
            .is_none_or(|c| !(c.is_alphanumeric() || c == '_'))
    })
}

/// A PowerShell single-quoted string literal. PowerShell also treats the
/// typographic quotes as `'`, so those are doubled too.
fn ps_quote(s: &str) -> String {
    let mut out = String::from("'");
    for c in s.chars() {
        if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
            out.push(c);
        }
        out.push(c);
    }
    out.push('\'');
    out
}

/// Write `script` (plus the exit trailer) to a private `script.ps1`.
pub(crate) fn write_ps_script(script: &str) -> Result<(TempDir, PathBuf), String> {
    write_script(
        "config-weave-ps-",
        "script.ps1",
        &[script, PS_EXIT_TRAILER],
    )
    .map_err(|e| format!("cannot write powershell script: {e}"))
}

/// Write `parts` to the file `name` in a fresh temp directory. On Unix the
/// directory is 0700 and the file 0600; on Windows the user temp directory
/// is already ACL'd to its owner (and SYSTEM and Administrators). Dropping
/// the returned dir deletes both, so every exit path of the caller, error or
/// timeout included, cleans up.
fn write_script(prefix: &str, name: &str, parts: &[&str]) -> std::io::Result<(TempDir, PathBuf)> {
    let dir = tempfile::Builder::new().prefix(prefix).tempdir()?;
    // tempfile leaves the directory at the umask default; tighten it before
    // anything is written into it.
    #[cfg(unix)]
    std::fs::set_permissions(
        dir.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )?;
    let path = dir.path().join(name);
    let mut file = std::fs::OpenOptions::new();
    file.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut file, 0o600);
    let mut file = file.open(&path)?;
    for part in parts {
        file.write_all(part.as_bytes())?;
    }
    Ok((dir, path))
}

fn run_powershell(exe: &str, script: &str, opts: &Opts) -> Result<CmdOutput, String> {
    let (_dir, path) = write_ps_script(script)?;
    let (program, args) = powershell_argv(exe, &path.to_string_lossy(), script);
    run_captured(&program, &args, opts)
}

fn which(program: &str) -> bool {
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    for dir in std::env::split_paths(&paths) {
        let candidate = dir.join(program);
        if candidate.is_file() {
            return true;
        }
        #[cfg(windows)]
        {
            if dir.join(format!("{program}.exe")).is_file() {
                return true;
            }
        }
    }
    false
}

pub fn module() -> Module {
    let mut m = Module::new("shell");
    m.doc("Run external commands (capability: process execution)");

    m.doc_next(
        "Run a command (shell-words split, no shell interpretation). \
         opts: cwd, env (map), timeout (secs), stdin",
    );
    m.fn_(
        "run",
        |cmd: &str, opts: DynValue| -> Result<CmdOutput, String> {
            let (program, args) = split_command(cmd)?;
            run_captured(&program, &args, &parse_opts(&opts)?)
        },
    );
    m.doc_next("Like run, but stream output lines through log live (long installs)");
    m.fn_(
        "run_streaming",
        |cmd: &str, opts: DynValue| -> Result<CmdOutput, String> {
            let (program, args) = split_command(cmd)?;
            run_streaming_impl(&program, &args, &parse_opts(&opts)?)
        },
    );
    m.doc_next(
        "Run a script with bash (falls back to sh), read from a private temp \
         file so it never appears on the command line",
    );
    m.fn_(
        "bash",
        |script: &str, opts: DynValue| -> Result<CmdOutput, String> {
            let shell = if which("bash") { "bash" } else { "sh" };
            run_shell(shell, script, &parse_opts(&opts)?)
        },
    );
    m.doc_next(
        "Run a script with PowerShell (-NoProfile -NonInteractive), read from a \
         private temp file so it never appears on the command line",
    );
    m.fn_(
        "powershell",
        |script: &str, opts: DynValue| -> Result<CmdOutput, String> {
            run_powershell(powershell_exe()?, script, &parse_opts(&opts)?)
        },
    );
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    // `\xff` is never valid UTF-8; the text either side of it must survive.
    #[cfg(unix)]
    const INVALID: &str = r"printf 'before \377 after\n'; printf 'err \377 tail\n' >&2";

    #[cfg(unix)]
    #[test]
    fn captured_output_survives_invalid_utf8() {
        let out = run_captured("sh", &["-c".into(), INVALID.into()], &Opts::default()).unwrap();
        assert_eq!(out.stdout, "before \u{FFFD} after\n");
        assert_eq!(out.stderr, "err \u{FFFD} tail\n");
        assert!(out.success);
    }

    #[cfg(unix)]
    #[test]
    fn streamed_output_survives_invalid_utf8() {
        let script = format!("{INVALID}; printf 'next line\\r\\n'");
        let out = run_streaming_impl("sh", &["-c".into(), script], &Opts::default()).unwrap();
        assert_eq!(out.stdout, "before \u{FFFD} after\nnext line\n");
        assert_eq!(out.stderr, "err \u{FFFD} tail\n");
    }

    fn timeout_opts(v: DynValue) -> Opts {
        parse_opts(&DynValue::Map(
            [("timeout".to_string(), v)].into_iter().collect(),
        ))
        .unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn run_times_out_and_kills_the_child() {
        let started = Instant::now();
        let err =
            run_captured("sleep", &["30".into()], &timeout_opts(DynValue::Int(1))).unwrap_err();
        assert_eq!(err, "command timed out");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
    }

    /// The child writes, then sleeps past the timeout. The lines it wrote
    /// reach the log before the timeout fires, and the call returns soon
    /// after it, although a grandchild (`sleep`) still holds the pipes.
    #[cfg(unix)]
    #[test]
    fn run_streaming_times_out_and_logs_earlier_lines_live() {
        use std::cell::RefCell;
        use std::rc::Rc;
        let started = Instant::now();
        let seen: Rc<RefCell<Vec<(log::Level, String, Duration)>>> = Rc::default();
        let sink = seen.clone();
        log::set_sink(Box::new(move |level, msg| {
            sink.borrow_mut()
                .push((level, msg.to_string(), started.elapsed()));
        }));
        let script = "echo first; echo oops >&2; sleep 30; echo never";
        let result = run_streaming_impl(
            "sh",
            &["-c".into(), script.into()],
            &timeout_opts(DynValue::Int(1)),
        );
        log::clear_sink();
        let took = started.elapsed();
        assert_eq!(result.unwrap_err(), "command timed out");
        assert!(took < Duration::from_secs(5), "{took:?}");
        let seen = seen.borrow();
        let line = |want: &str| seen.iter().find(|(_, m, _)| m == want).cloned();
        let (level, _, at) = line("first").expect("stdout line logged");
        assert_eq!(level, log::Level::Info);
        assert!(at < Duration::from_secs(1), "logged at {at:?}, not live");
        let (level, _, at) = line("oops").expect("stderr line logged");
        assert_eq!(level, log::Level::Warn);
        assert!(at < Duration::from_secs(1), "logged at {at:?}, not live");
        assert!(line("never").is_none());
    }

    /// Both ways to run a command, for tests that hold for each.
    #[cfg(unix)]
    type Runner = fn(&str, &[String], &Opts) -> Result<CmdOutput, String>;
    #[cfg(unix)]
    const RUNNERS: [Runner; 2] = [run_captured, run_streaming_impl];

    #[cfg(unix)]
    fn stdin_opts(bytes: usize, timeout: u64) -> Opts {
        Opts {
            stdin: Some("x".repeat(bytes)),
            timeout: Some(Duration::from_secs(timeout)),
            ..Opts::default()
        }
    }

    /// More than the stdin and stdout pipes hold together, echoed back.
    #[cfg(unix)]
    #[test]
    fn a_large_stdin_is_written_while_the_output_is_read() {
        let opts = stdin_opts(400_000, 30);
        let out = run_captured("cat", &[], &opts).unwrap();
        assert_eq!(Some(&out.stdout), opts.stdin.as_ref());
        let out = run_streaming_impl("cat", &[], &opts).unwrap();
        assert_eq!(out.stdout.trim_end(), opts.stdin.unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn a_child_that_never_reads_a_large_stdin_times_out() {
        for run in RUNNERS {
            let started = Instant::now();
            let err = run("sleep", &["30".into()], &stdin_opts(400_000, 1)).unwrap_err();
            assert_eq!(err, "command timed out");
            let took = started.elapsed();
            assert!(took < Duration::from_secs(10), "{took:?}");
        }
    }

    #[cfg(unix)]
    fn with_timeout(secs: Option<u64>) -> Opts {
        Opts {
            timeout: secs.map(Duration::from_secs),
            ..Opts::default()
        }
    }

    /// A background process that inherited the pipes does not hold the call
    /// open, with a timeout or without one, and what the child wrote is all
    /// there, a last line with no newline included.
    #[cfg(unix)]
    #[test]
    fn a_background_child_does_not_delay_the_result() {
        let script = "echo up; echo oops >&2; printf tail; sleep 30 & exit 3";
        for run in RUNNERS {
            for timeout in [None, Some(20)] {
                let started = Instant::now();
                let out = run("sh", &["-c".into(), script.into()], &with_timeout(timeout));
                let took = started.elapsed();
                assert!(took < Duration::from_secs(10), "{timeout:?}: {took:?}");
                let out = out.unwrap();
                assert_eq!(out.stdout.trim_end(), "up\ntail");
                assert_eq!(out.stderr, "oops\n");
                assert_eq!(out.code, 3);
            }
        }
    }

    /// The background process never stops writing. The call still ends.
    #[cfg(unix)]
    #[test]
    fn a_chatty_background_child_does_not_delay_the_result() {
        let script = "(for i in 1 2 3 4 5 6 7 8 9 10 11 12; do echo tick; sleep 1; done) & exit 0";
        for run in RUNNERS {
            let started = Instant::now();
            let out = run("sh", &["-c".into(), script.into()], &with_timeout(None)).unwrap();
            let took = started.elapsed();
            assert!(took < Duration::from_secs(8), "{took:?}");
            assert!(out.stdout.starts_with("tick\n"), "{}", out.stdout);
        }
    }

    /// A service that a script starts on purpose outlives the call, and can
    /// still write to the output it inherited: `echo late` would end the
    /// subshell with SIGPIPE if the pipe were closed.
    #[cfg(unix)]
    #[test]
    fn a_background_child_survives_a_normal_end() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("alive");
        let script = format!(
            "(sleep 4; echo late; echo late; : > '{}') & echo started",
            marker.display()
        );
        for timeout in [None, Some(20)] {
            let out =
                run_captured("sh", &["-c".into(), script.clone()], &with_timeout(timeout)).unwrap();
            assert_eq!(out.stdout, "started\n");
            assert!(!marker.exists(), "returned before the service was done");
            let started = Instant::now();
            while !marker.exists() {
                assert!(started.elapsed() < Duration::from_secs(20), "service died");
                std::thread::sleep(Duration::from_millis(50));
            }
            std::fs::remove_file(&marker).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_timeout_kills_what_the_child_started() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("alive");
        let script = format!("(sleep 3; : > '{}') & sleep 30; :", marker.display());
        for run in RUNNERS {
            let args = ["-c".into(), script.clone()];
            let err = run("sh", &args, &with_timeout(Some(1))).unwrap_err();
            assert_eq!(err, "command timed out");
        }
        std::thread::sleep(Duration::from_secs(4));
        assert!(!marker.exists(), "a grandchild outlived the timeout");
    }

    /// A timeout too large to add to the clock means no deadline, not a
    /// panic.
    #[cfg(unix)]
    #[test]
    fn a_huge_timeout_runs_with_no_deadline() {
        for v in [DynValue::Int(i64::MAX), DynValue::Float(1e19)] {
            let opts = timeout_opts(v);
            let out = run_captured("true", &[], &opts).unwrap();
            assert!(out.success);
            let out = run_streaming_impl("true", &[], &opts).unwrap();
            assert!(out.success);
        }
    }

    /// `sh` stands for the fallback, whatever it is on this machine.
    #[cfg(unix)]
    const SHELLS: [&str; 2] = ["bash", "sh"];

    /// The shell's own command line, read from /proc while it runs.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_shell_script_is_not_on_the_command_line() {
        let script = "pw='MARKER-hunter2'; tr '\\0' ' ' < /proc/$$/cmdline; echo \"$pw\" >&2";
        for shell in SHELLS {
            let out = run_shell(shell, script, &Opts::default()).unwrap();
            assert_eq!(out.stderr, "MARKER-hunter2\n", "the script ran");
            assert!(out.stdout.starts_with(shell), "{}", out.stdout);
            assert!(!out.stdout.contains("MARKER"), "{}", out.stdout);
        }
    }

    /// Linux refuses a single argument above 128 KiB.
    #[cfg(unix)]
    #[test]
    fn a_shell_script_can_be_larger_than_an_argument() {
        let script = format!("x='{}'\necho ${{#x}}\nexit 3\n", "y".repeat(300_000));
        for shell in SHELLS {
            let out = run_shell(shell, &script, &Opts::default()).unwrap();
            assert_eq!((out.stdout.as_str(), out.code), ("300000\n", 3), "{shell}");
        }
    }

    /// Exit code, output and stdin are those of `-c <script>`.
    #[cfg(unix)]
    #[test]
    fn a_shell_script_file_behaves_like_dash_c() {
        let opts = || Opts {
            stdin: Some("one\ntwo\n".into()),
            ..Opts::default()
        };
        for script in [
            "",
            "# only a comment",
            "echo hi; exit 42",
            "false\n\n",
            "set -e; false; echo no",
            "read a; echo \"first $a\"; cat",
            "echo \"$0 $# $LINENO\"\necho \"$LINENO\"",
            "trap 'echo bye' EXIT; exit 5",
            "cat <<E\nit's \"é\" \\ $((1+1))\nE",
            "kill -TERM $$",
            "PATH=/nonexistent; echo still; nosuch; echo $?",
        ] {
            for shell in SHELLS {
                let old = run_captured(shell, &["-c".into(), script.into()], &opts()).unwrap();
                let new = run_shell(shell, script, &opts()).unwrap();
                assert_eq!((&old.stdout, old.code), (&new.stdout, new.code), "{script}");
                if shell == "bash" {
                    assert_eq!(old.stderr, new.stderr, "{script}");
                }
            }
        }
        // A syntax error: same code, after the lines before it have run.
        for shell in SHELLS {
            let out = run_shell(shell, "echo a\nif then\n", &opts()).unwrap();
            assert_eq!((out.stdout.as_str(), out.code), ("a\n", 2), "{shell}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_shell_script_file_is_private_and_removed() {
        let (dir, path) = write_script("config-weave-sh-", "script", &["echo hi"]).unwrap();
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode();
        assert_eq!(mode(dir.path()) & 0o777, 0o700);
        assert_eq!(mode(&path) & 0o777, 0o600);
        let path = path.to_string_lossy().into_owned();
        drop(dir);
        assert!(!std::path::Path::new(&path).exists());
        // A script file that is gone is a failure, not an empty script.
        for shell in SHELLS {
            let out = run_captured(shell, &shell_args(shell, &path), &Opts::default()).unwrap();
            assert_eq!(out.code, 126, "{shell}: {}", out.stderr);
            assert!(out.stderr.contains("cannot read"), "{}", out.stderr);
        }
    }

    #[test]
    fn shell_args_find_a_windows_path_from_git_bash_and_from_wsl() {
        let args = shell_args("bash", r"C:\Users\O'Brien x\script");
        assert!(args[1].contains("Users/O"), "{}", args[1]);
        assert_eq!(
            wsl_path(r"C:\Temp\a b\script").as_deref(),
            Some("/mnt/c/Temp/a b/script")
        );
        assert_eq!(wsl_path("/tmp/x/script"), None);
        assert_eq!(wsl_path(r"\\server\share\script"), None);
    }

    fn ps(script: &str) -> Vec<String> {
        powershell_argv("pwsh", "/t/script.ps1", script).1
    }

    #[test]
    fn powershell_script_is_not_on_the_command_line() {
        let args = ps("$pw = 'MARKER-hunter2'\nWrite-Output $pw");
        assert_eq!(&args[..3], ["-NoProfile", "-NonInteractive", "-Command"]);
        assert_eq!(
            args[3],
            ". ([scriptblock]::Create([IO.File]::ReadAllText('/t/script.ps1')))"
        );
        assert!(args.iter().all(|a| !a.contains("MARKER")));
    }

    #[test]
    fn powershell_pipes_stdin_only_to_scripts_that_read_input() {
        assert!(ps("$Input | ForEach-Object { $_ }")[3].starts_with("$input | . "));
        assert!(ps("$input")[3].starts_with("$input | . "));
        assert!(ps("$InputObject = 1; [Console]::In.ReadToEnd()")[3].starts_with(". "));
    }

    #[test]
    fn ps_quote_doubles_every_single_quote_form() {
        assert_eq!(ps_quote("C:\\O'Brien\\x"), "'C:\\O''Brien\\x'");
        assert_eq!(ps_quote("a\u{2019}b"), "'a\u{2019}\u{2019}b'");
    }

    #[test]
    fn powershell_script_file_is_private_and_removed_on_drop() {
        let (dir, path) = write_ps_script("Write-Output 'é'").unwrap();
        let body = std::fs::read_to_string(&path).unwrap();
        assert_eq!(body, format!("Write-Output 'é'{PS_EXIT_TRAILER}"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode();
            assert_eq!(mode(dir.path()) & 0o777, 0o700);
            assert_eq!(mode(&path) & 0o777, 0o600);
        }
        let root = dir.path().to_path_buf();
        drop(dir);
        assert!(!root.exists());
    }

    /// A stand-in interpreter that prints its argv, so the test sees the
    /// real command line `run_powershell` spawns.
    #[cfg(unix)]
    #[test]
    fn powershell_run_keeps_the_script_off_argv_and_cleans_up() {
        use std::os::unix::fs::PermissionsExt;
        let bin = tempfile::tempdir().unwrap();
        let fake = bin.path().join("pwsh");
        std::fs::write(&fake, "#!/bin/sh\nprintf '%s\\n' \"$@\"\n").unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();

        // A fork in another test thread can inherit the fake's write fd until
        // that child execs, and our exec then fails with ETXTBSY. Each call
        // writes its own script, so a retry only repeats the spawn.
        let mut attempts = 0;
        let out = loop {
            match run_powershell(
                fake.to_str().unwrap(),
                "$pw = 'MARKER-hunter2'",
                &Opts::default(),
            ) {
                Err(e) if e.contains("Text file busy") && attempts < 50 => {
                    attempts += 1;
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                other => break other.unwrap(),
            }
        };
        assert!(!out.stdout.contains("MARKER"), "{}", out.stdout);
        let bootstrap = out.stdout.lines().nth(3).unwrap();
        let path = bootstrap.split('\'').nth(1).unwrap();
        assert!(path.ends_with("script.ps1"), "{bootstrap}");
        assert!(!std::path::Path::new(path).exists());
    }

    // The rest run real PowerShell, and skip where none is installed.

    fn pwsh(script: &str, opts: Opts) -> Option<CmdOutput> {
        let Ok(exe) = powershell_exe() else {
            eprintln!("skipped: no powershell or pwsh on PATH");
            return None;
        };
        Some(run_powershell(exe, script, &opts).unwrap())
    }

    #[test]
    fn powershell_runs_multi_line_constructs() {
        let script = "if ($false) {\n  'a'\n}\nelse {\n  'b'\n}\n$h = @\"\nhere é\n\"@\n$h\n& {\n  'block'\n}";
        let Some(out) = pwsh(script, Opts::default()) else {
            return;
        };
        assert_eq!(out.stdout.replace("\r\n", "\n"), "b\nhere é\nblock\n");
        assert_eq!(out.code, 0, "{}", out.stderr);
    }

    #[test]
    fn powershell_keeps_command_exit_codes() {
        let code = |script: &str| pwsh(script, Opts::default()).map(|o| o.code);
        let Some(explicit) = code("'x'\nexit 42") else {
            return;
        };
        assert_eq!(explicit, 42);
        // Like `-Command`: a failing last statement exits 1, a failure
        // followed by a success exits 0, a throw exits 1.
        assert_eq!(code("Get-Item /no/such/path/at/all"), Some(1));
        assert_eq!(code("Get-Item /no/such/path/at/all\n'ok'"), Some(0));
        assert_eq!(code("throw 'boom'"), Some(1));
        assert_eq!(code("function f { exit 7 }\nf\n'after'"), Some(7));
    }

    #[test]
    fn powershell_reads_stdin_both_ways() {
        let opts = || Opts {
            stdin: Some("a\nb\n".into()),
            ..Opts::default()
        };
        let Some(out) = pwsh("$input | ForEach-Object { \"got $_\" }", opts()) else {
            return;
        };
        assert_eq!(out.stdout.replace("\r\n", "\n"), "got a\ngot b\n");
        let out = pwsh("[Console]::In.ReadToEnd()", opts()).unwrap();
        assert_eq!(out.stdout.replace("\r\n", "\n"), "a\nb\n\n");
    }

    /// The child's own command line, read from /proc, never holds the script.
    #[cfg(target_os = "linux")]
    #[test]
    fn powershell_child_argv_has_no_script_text() {
        let script = "$m = 'MARKER-' + 'x9'\n$c = [IO.File]::ReadAllText(\"/proc/$PID/cmdline\")\n\
                      if ($c.Contains('MARKER-x9')) { 'leaked' } else { 'clean' }";
        let Some(out) = pwsh(script, Opts::default()) else {
            return;
        };
        assert_eq!(out.stdout.trim(), "clean", "{}", out.stderr);
    }
}
