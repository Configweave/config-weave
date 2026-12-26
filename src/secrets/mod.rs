//! Password-encrypted values in a playbook.
//!
//! An author writes `secret("hunter2")` anywhere an expression is legal —
//! a `vars` entry, a step's `properties`, a gather's `params`, a
//! `condition`. `config-weave secrets encrypt` rewrites each call **in
//! place** to `secret("CWENC1.…")`; `check`/`apply`/`test` decrypt lazily
//! at evaluation with a password from the environment, stdin or a file.
//! A call still holding a plaintext is a validation error, so an
//! un-encrypted secret cannot be run — or committed — by accident.
//! All of this holds for `playbook.wcl` and every file it imports.
//!
//! Layout: [`crypto`] is the blob format, [`sources`] finds the files,
//! [`scan`] finds the call sites in one, [`rewrite`] edits them in place
//! with the rights of the file kept ([`rights`]),
//! [`password`] resolves the password, [`env`] registers the WCL builtin,
//! [`varfile`] loads `--secret-var-file`, [`redact`] keeps decrypted and
//! caller-marked values out of output, and [`mask`] keeps a value that is
//! not encrypted yet out of the source a diagnostic quotes.

pub mod crypto;
pub mod env;
pub mod mask;
pub mod password;
pub mod redact;
pub mod rewrite;
mod rights;
pub mod scan;
pub mod sources;
pub mod varfile;

use std::path::Path;

use wcl_lang::ast::Span;

use crate::diag::{Diag, wcl_span};

pub use env::SecretCtx;
pub use password::PasswordArgs;
pub use scan::{SecretCall, State};
pub use sources::SourceFile;
pub use varfile::load_secret_var_file;

/// Diagnostics for `secret()` calls that a run cannot proceed with: a
/// value still in the clear, or a call this feature cannot rewrite.
///
/// Called from `engine::validate`, which is the gate `check`, `apply`,
/// `validate`, `test` and `docs` all share.
pub fn validate_calls(file: &SourceFile) -> Vec<Diag> {
    file.calls
        .iter()
        .filter_map(|c| match &c.state {
            State::Encrypted(_) => None,
            State::Plaintext(_) => Some(file.diag(
                c,
                "this secret has not been encrypted yet",
                "run `config-weave secrets encrypt` to encrypt it in place",
            )),
            State::Invalid(why) => Some(file.diag(c, why.clone(), "unsupported secret() call")),
        })
        .collect()
}

/// Reject `secret()` in a package or a file it imports. Packages are
/// distributed via git and shared across playbooks, so a package-local
/// secret would be encrypted under a password its consumers do not have.
pub fn reject_calls(file: &SourceFile, why: &str) -> Vec<Diag> {
    file.calls
        .iter()
        .map(|c| {
            file.diag(
                c,
                format!("secret() is not allowed here — {why}"),
                "move this value to the playbook's `vars` block",
            )
        })
        .collect()
}

/// True when any file has at least one `secret()` call, i.e. a run needs
/// a password. A playbook without secrets never asks for one.
pub fn needs_password(files: &[SourceFile]) -> bool {
    files.iter().any(|f| !f.calls.is_empty())
}

/// Decrypt every encrypted value, returning the plaintexts in the order
/// of [`encrypted`].
///
/// A run does this **up front** rather than leaving it to the evaluator.
/// WCL is lazy, so a secret that no step happens to reference is never
/// evaluated — a wrong password would then produce a clean, successful run
/// and only bite later, when some other step started using the value. It
/// also warms the key cache (one Argon2 pass) and registers every
/// plaintext with the redactor, so scrubbing covers values a script
/// obtained by some route other than a property.
pub fn unlock_all(
    files: &[SourceFile],
    ctx: &SecretCtx,
    on_mismatch: &str,
) -> Result<Vec<String>, Vec<Diag>> {
    encrypted(files)
        .map(|(at, call, blob)| {
            ctx.decrypt(blob).map_err(|e| {
                vec![files[at].diag(call, format!("cannot decrypt this value: {e}"), on_mismatch)]
            })
        })
        .collect()
}

/// Every encrypted call: the index of its file, the call, and its blob.
fn encrypted(files: &[SourceFile]) -> impl Iterator<Item = (usize, &SecretCall, &str)> {
    all_calls(files).filter_map(|(at, c)| match &c.state {
        State::Encrypted(blob) => Some((at, c, blob.as_str())),
        _ => None,
    })
}

/// Every call still in the clear: the index of its file, the call, and
/// its value.
fn plaintext(files: &[SourceFile]) -> impl Iterator<Item = (usize, &SecretCall, &str)> {
    all_calls(files).filter_map(|(at, c)| match &c.state {
        State::Plaintext(value) => Some((at, c, value.as_str())),
        _ => None,
    })
}

fn all_calls(files: &[SourceFile]) -> impl Iterator<Item = (usize, &SecretCall)> {
    files
        .iter()
        .enumerate()
        .flat_map(|(at, f)| f.calls.iter().map(move |c| (at, c)))
}

impl SourceFile {
    fn diag(&self, call: &SecretCall, message: impl Into<String>, label: &str) -> Diag {
        Diag::spanned(
            message,
            label,
            &self.path,
            &self.source,
            wcl_span(call.span),
        )
    }
}

// ---------------------------------------------------------------------
// `config-weave secrets …`
// ---------------------------------------------------------------------

/// The playbook's files, as the three subcommands share them.
struct Session {
    /// `playbook.wcl` first, then the files it imports.
    files: Vec<SourceFile>,
}

/// One call to rewrite: the index of its file, the span, the new text.
type Edit = (usize, Span, String);

impl Session {
    /// Read `<dir>/playbook.wcl` and its imports. A file that cannot be
    /// read, or a call that cannot be rewritten, ends the command here,
    /// before anything is written.
    fn open(dir: &Path) -> Result<Session, Vec<Diag>> {
        let path = dir.join("playbook.wcl");
        let source = std::fs::read_to_string(&path)
            .map_err(|e| vec![Diag::bare(format!("cannot read {}: {e}", path.display()))])?;
        let files = sources::collect(&path, &source).complete()?;
        let invalid: Vec<Diag> = files
            .iter()
            .flat_map(|f| f.calls.iter().map(move |c| (f, c)))
            .filter_map(|(f, c)| match &c.state {
                State::Invalid(why) => Some(f.diag(c, why.clone(), "unsupported secret() call")),
                _ => None,
            })
            .collect();
        if invalid.is_empty() {
            Ok(Session { files })
        } else {
            Err(invalid)
        }
    }

    /// The playbook as a message names it.
    fn name(&self) -> String {
        let root = self.files[0].path.display();
        match self.files.len() - 1 {
            0 => root.to_string(),
            1 => format!("{root} and the file it imports"),
            n => format!("{root} and the {n} files it imports"),
        }
    }

    /// Decrypt every already-encrypted value. This *is* the "same
    /// password" rule: a new secret can only be added to a playbook by
    /// someone who can already read the ones in it.
    fn unlock_all(&self, ctx: &SecretCtx, on_mismatch: &str) -> Result<Vec<String>, Vec<Diag>> {
        unlock_all(&self.files, ctx, on_mismatch)
    }

    /// The salt to keep using, so one playbook needs one Argon2 pass.
    fn existing_salt(&self) -> Option<crypto::Salt> {
        encrypted(&self.files).find_map(|(_, _, b)| crypto::blob_salt(b).ok())
    }

    /// Write every edited file, and report one line for each: its path
    /// and `describe` of its number of edits.
    fn commit(
        &self,
        edits: Vec<Edit>,
        describe: impl Fn(usize) -> String,
    ) -> Result<String, Vec<Diag>> {
        let mut rewrites = Vec::new();
        let mut report = Vec::new();
        for (at, file) in self.files.iter().enumerate() {
            let own: Vec<(Span, String)> = edits
                .iter()
                .filter(|(i, _, _)| *i == at)
                .map(|(_, span, text)| (*span, text.clone()))
                .collect();
            if own.is_empty() {
                continue;
            }
            let name = file.path.display().to_string();
            rewrites.push(rewrite::Rewrite {
                path: &file.path,
                old: &file.source,
                new: rewrite::splice(&file.source, &own, &name).map_err(|d| vec![d])?,
            });
            report.push(format!("{name}: {}", describe(own.len())));
        }
        rewrite::write_all(&rewrites).map_err(|d| vec![d])?;
        Ok(report.join("\n"))
    }
}

/// The edit that puts `value`, encrypted, into the call at `span`.
fn seal_edit(
    ctx: &SecretCtx,
    salt: &crypto::Salt,
    (at, span, value): (usize, Span, &str),
) -> Result<Edit, Vec<Diag>> {
    let blob = ctx
        .encrypt(salt, value)
        .map_err(|e| vec![Diag::bare(format!("cannot encrypt: {e}"))])?;
    Ok((at, span, rewrite::render_call(&blob)))
}

/// `config-weave secrets encrypt` — encrypt every plaintext `secret()` in
/// place, after proving the password against the values already there.
pub fn encrypt(dir: &Path, args: &PasswordArgs) -> Result<String, Vec<Diag>> {
    let s = Session::open(dir)?;
    if !needs_password(&s.files) {
        return Ok(format!("no secret() values in {}", s.name()));
    }

    let password = args.resolve().map_err(|d| vec![d])?;
    let ctx = SecretCtx::new(password);
    let verified = s.unlock_all(
        &ctx,
        "the password does not match the values already encrypted here — \
         use `config-weave secrets rekey` to change the password",
    )?;

    if plaintext(&s.files).next().is_none() {
        return Ok(format!(
            "{}: all {} secret(s) already encrypted; password verified",
            s.name(),
            verified.len()
        ));
    }

    let salt = match s.existing_salt() {
        Some(salt) => salt,
        None => crypto::random_salt().map_err(|e| vec![Diag::bare(e)])?,
    };
    let edits = plaintext(&s.files)
        .map(|(at, call, value)| seal_edit(&ctx, &salt, (at, call.span, value)))
        .collect::<Result<Vec<_>, _>>()?;
    s.commit(edits, |n| format!("encrypted {n} secret(s)"))
}

/// `config-weave secrets decrypt` — put the plaintext back so a value can
/// be edited. Leaves already-plaintext calls alone.
pub fn decrypt(dir: &Path, args: &PasswordArgs) -> Result<String, Vec<Diag>> {
    let s = Session::open(dir)?;
    if encrypted(&s.files).next().is_none() {
        return Ok(format!("no encrypted secret() values in {}", s.name()));
    }

    let password = args.resolve().map_err(|d| vec![d])?;
    let ctx = SecretCtx::new(password);
    let plaintexts = s.unlock_all(&ctx, "wrong password")?;

    let edits = encrypted(&s.files)
        .zip(&plaintexts)
        .map(|((at, call, _), value)| (at, call.span, rewrite::render_call(value)))
        .collect();
    s.commit(edits, |n| {
        format!("decrypted {n} secret(s) — they are now in the clear on disk")
    })
}

/// `config-weave secrets rekey` — change the password. Re-encrypts every
/// value under a fresh salt, and sweeps up any still-plaintext ones in the
/// same pass.
pub fn rekey(
    dir: &Path,
    args: &PasswordArgs,
    new_file: Option<&Path>,
) -> Result<String, Vec<Diag>> {
    let s = Session::open(dir)?;
    if !needs_password(&s.files) {
        return Ok(format!("no secret() values in {}", s.name()));
    }

    let new_password = password::resolve_new(new_file).map_err(|d| vec![d])?;

    // Only ask for the old password when there is something to unlock.
    let old_values = if encrypted(&s.files).next().is_none() {
        Vec::new()
    } else {
        let old = args.resolve().map_err(|d| vec![d])?;
        s.unlock_all(&SecretCtx::new(old), "wrong old password")?
    };

    let salt = crypto::random_salt().map_err(|e| vec![Diag::bare(e)])?;
    let new_ctx = SecretCtx::new(new_password);
    let edits = encrypted(&s.files)
        .zip(&old_values)
        .map(|((at, call, _), value)| (at, call.span, value.as_str()))
        .chain(plaintext(&s.files).map(|(at, call, value)| (at, call.span, value)))
        .map(|value| seal_edit(&new_ctx, &salt, value))
        .collect::<Result<Vec<_>, _>>()?;
    s.commit(edits, |n| {
        format!("re-encrypted {n} secret(s) under the new password")
    })
}
