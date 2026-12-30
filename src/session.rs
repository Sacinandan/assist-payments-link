//! Where the Isracard session token lives between processes.
//!
//! Every login costs an emailed code, so the token has to outlive a Lambda container.

use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aws_sdk_ssm::error::ProvideErrorMetadata;
use aws_sdk_ssm::types::ParameterType;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;

const TOKEN_PARAMETER: &str = "/isracard-payment/session-token";
const LOCK_PARAMETER: &str = "/isracard-payment/login-lock";
/// Longer than any login may take, so a live login is never mistaken for a dead one.
const LOCK_STALE_AFTER: Duration = Duration::from_secs(90);
const LOCAL_FILE: &str = ".isracard-session";

pub enum SessionStore {
    /// Local development: a git-ignored file.
    File(PathBuf),
    /// AWS Lambda: an encrypted SSM parameter shared by all containers.
    Ssm(aws_sdk_ssm::Client),
}

impl SessionStore {
    pub fn local() -> Self {
        Self::File(PathBuf::from(LOCAL_FILE))
    }

    pub async fn ssm() -> Self {
        use aws_smithy_http_client::tls::{rustls_provider::CryptoMode, Provider};

        // `ring` rather than the SDK's default aws-lc, which needs a C toolchain to
        // cross-compile from Windows.
        let http = aws_smithy_http_client::Builder::new()
            .tls_provider(Provider::Rustls(CryptoMode::Ring))
            .build_https();
        let config = aws_config::defaults(aws_config::BehaviorVersion::latest())
            .http_client(http)
            .load()
            .await;
        Self::Ssm(aws_sdk_ssm::Client::new(&config))
    }

    pub async fn load(&self) -> Result<Option<String>, String> {
        let value = match self {
            Self::File(path) => match std::fs::read_to_string(path) {
                Ok(v) => Some(v),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(format!("Failed to read session file: {e}")),
            },
            Self::Ssm(ssm) => {
                let result = ssm
                    .get_parameter()
                    .name(TOKEN_PARAMETER)
                    .with_decryption(true)
                    .send()
                    .await;
                match result {
                    Ok(out) => out.parameter.and_then(|p| p.value),
                    Err(e) if e.code() == Some("ParameterNotFound") => None,
                    Err(e) => return Err(ssm_error("read session", &e)),
                }
            }
        };
        Ok(value.map(|v| v.trim().to_string()).filter(|v| !v.is_empty()))
    }

    pub async fn save(&self, token: &str) -> Result<(), String> {
        match self {
            Self::File(path) => {
                std::fs::write(path, token).map_err(|e| format!("Failed to write session file: {e}"))
            }
            Self::Ssm(ssm) => ssm
                .put_parameter()
                .name(TOKEN_PARAMETER)
                .value(token)
                .r#type(ParameterType::SecureString)
                .overwrite(true)
                .send()
                .await
                .map(|_| ())
                .map_err(|e| ssm_error("save session", &e)),
        }
    }

    /// Takes the login lock, so two containers never request codes at the same time.
    /// Returns `false` when another container holds it.
    pub async fn try_lock(&self) -> Result<bool, String> {
        let Self::Ssm(ssm) = self else {
            return Ok(true);
        };
        // Creating without `overwrite` is atomic: only one caller can succeed.
        let created = ssm
            .put_parameter()
            .name(LOCK_PARAMETER)
            .value("locked")
            .r#type(ParameterType::String)
            .overwrite(false)
            .send()
            .await;
        match created {
            Ok(_) => return Ok(true),
            Err(e) if e.code() == Some("ParameterAlreadyExists") => {}
            Err(e) => return Err(ssm_error("take login lock", &e)),
        }

        // Left behind by a container that died mid-login: clear it for the next attempt.
        let held = ssm.get_parameter().name(LOCK_PARAMETER).send().await;
        let taken_at = held
            .ok()
            .and_then(|o| o.parameter)
            .and_then(|p| p.last_modified_date)
            .map(|d| d.secs());
        if taken_at.is_some_and(|t| unix_now() - t > LOCK_STALE_AFTER.as_secs() as i64) {
            log::warn!("Clearing a stale login lock");
            self.unlock().await;
        }
        Ok(false)
    }

    pub async fn unlock(&self) {
        if let Self::Ssm(ssm) = self {
            if let Err(e) = ssm.delete_parameter().name(LOCK_PARAMETER).send().await {
                log::warn!("{}", ssm_error("release login lock", &e));
            }
        }
    }
}

fn ssm_error(action: &str, e: &impl ProvideErrorMetadata) -> String {
    format!(
        "SSM: failed to {action}: {} {}",
        e.code().unwrap_or("connection error"),
        e.message().unwrap_or_default()
    )
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default()
}

/// Seconds until the JWT expires (negative once it has), or `None` if it isn't a JWT
/// with an `exp` claim. The signature is not checked: this only decides when to refresh.
pub fn seconds_left(token: &str) -> Option<i64> {
    let mut parts = token.split('.');
    let (_, payload, _) = (parts.next()?, parts.next()?, parts.next()?);
    let bytes = URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?;
    let claims: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let exp = claims.get("exp")?;
    let exp = exp.as_i64().or_else(|| exp.as_f64().map(|f| f as i64))?;
    Some(exp - unix_now())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn jwt(expires_in: i64) -> String {
        let claims = format!(r#"{{"exp":{}}}"#, unix_now() + expires_in);
        format!("h.{}.s", URL_SAFE_NO_PAD.encode(claims))
    }

    #[test]
    fn reads_jwt_expiry() {
        assert!((3598..=3600).contains(&seconds_left(&jwt(3600)).unwrap()));
        assert!(seconds_left(&jwt(-10)).unwrap() < 0);
        assert_eq!(seconds_left("opaque-token"), None);
        assert_eq!(seconds_left("a.b.c"), None);
    }
}
