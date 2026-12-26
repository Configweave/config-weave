//! Registering the `secret()` builtin on a WCL evaluation environment.
//!
//! Two modes, because most commands never hold a password:
//!
//! - **locked** — `model::load`, and a run whose playbook has no
//!   `secret()` calls. Evaluating `secret(x)` is an **error**, never a
//!   stand-in value: a value read here could reach a resource, and a call
//!   that the syntactic scan missed must stop the run. The loader treats
//!   the error like a reference to a variable and leaves the value to run
//!   time, so `validate` and `docs` stay password-free. Whether the value
//!   is actually encrypted is decided by the scan, not here.
//! - **unlocked** — `check`/`apply`, where `secret(x)` decrypts and
//!   registers the plaintext with the redactor on the way out.

use std::sync::{Arc, Mutex};

use wcl_lang::{Environment, EvalError, Value, from_fn};

use super::crypto::{self, KeyCache};
use super::password::Password;
use super::redact;
use super::scan::FN_NAME;

/// The decryption context for one run: the password plus the per-salt key
/// cache, so a playbook whose secrets share a salt derives its Argon2 key
/// once no matter how many values reference it.
pub struct SecretCtx {
    password: Password,
    cache: Mutex<KeyCache>,
}

impl std::fmt::Debug for SecretCtx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretCtx { .. }")
    }
}

impl SecretCtx {
    pub fn new(password: Password) -> Arc<SecretCtx> {
        Arc::new(SecretCtx {
            password,
            cache: Mutex::new(KeyCache::new()),
        })
    }

    /// Decrypt one blob and register the plaintext for redaction.
    pub fn decrypt(&self, blob: &str) -> Result<String, String> {
        let salt = crypto::blob_salt(blob)?;
        let key = {
            let mut cache = self
                .cache
                .lock()
                .map_err(|_| "secret key cache poisoned".to_string())?;
            cache.key(&self.password, &salt)?
        };
        let plaintext = crypto::open(&key, blob)?;
        redact::register(&plaintext);
        Ok(plaintext)
    }

    /// Encrypt under this context's password, reusing `salt`.
    pub fn encrypt(&self, salt: &crypto::Salt, plaintext: &str) -> Result<String, String> {
        let key = {
            let mut cache = self
                .cache
                .lock()
                .map_err(|_| "secret key cache poisoned".to_string())?;
            cache.key(&self.password, salt)?
        };
        crypto::seal(&key, salt, plaintext)
    }
}

/// What evaluating a locked `secret()` reports. [`is_locked`] recognises
/// the error by this text, because WCL turns a builtin's failure into its
/// own error type.
const LOCKED: &str = "this secret() is read before the secrets are unlocked; use secret() in a \
                      `vars` entry, a step's `properties`, a gather's `params` or a `condition`";

/// Add `secret()` to an existing environment. `None` installs the locked
/// form, which fails when it is evaluated.
pub fn register(env: &mut Environment, ctx: Option<Arc<SecretCtx>>) {
    env.add_builtin(
        FN_NAME,
        from_fn(move |blob: String| -> Result<Value, String> {
            match &ctx {
                Some(ctx) => ctx.decrypt(&blob).map(Value::Utf8),
                None => Err(LOCKED.to_string()),
            }
        }),
    );
}

/// An environment holding only the locked `secret()`.
pub fn locked() -> Environment {
    let mut env = Environment::new();
    register(&mut env, None);
    env
}

/// Whether evaluation failed because it reached a locked `secret()`.
pub fn is_locked(err: &EvalError) -> bool {
    err.to_string().contains(LOCKED)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wcl_lang::Document;

    fn eval(env: &Environment, expr: &str) -> Result<Value, EvalError> {
        let doc = Document::open_with("", "t.wcl", env).unwrap();
        doc.eval_expr(&wcl_lang::parse_expr(expr, "t.wcl").unwrap())
    }

    #[test]
    fn a_locked_secret_is_an_error_wherever_it_is_evaluated() {
        // A run whose playbook has no secrets binds no password.
        let run = crate::engine::vars::VarStore::new().environment();
        for env in [locked(), run] {
            for expr in [
                r#"secret("CWENC1.a.b.c")"#,
                r#"secret("plain")"#,
                r#""x" + secret("plain")"#,
                r#"$"x ${secret("plain")}""#,
                r#"[secret("plain")]"#,
            ] {
                let err = eval(&env, expr).unwrap_err();
                assert!(is_locked(&err), "{expr}: {err}");
            }
        }
        assert!(!is_locked(&eval(&locked(), "nope").unwrap_err()));
    }
}
