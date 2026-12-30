use std::collections::HashSet;
use std::fmt;
use std::time::Duration;

use reqwest::Client;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};
use tokio::sync::Mutex;
use tokio::time::{sleep, timeout, timeout_at, Instant};

use crate::gmail::GmailClient;
use crate::models::*;
use crate::session::{seconds_left, SessionStore};

const BASE_URL: &str = "https://www.isracard360.co.il";
/// Language of the emailed code, as the website names it (`ENG`, `HEB`, `RUS`, `ARA`).
/// The parser reads Hebrew too, in case this is ignored.
const CODE_LANGUAGE: &str = "ENG";
/// Refresh this long before the token expires, so it can't lapse mid-request.
const REFRESH_MARGIN_SECS: i64 = 300;
/// A full login waits for an email to arrive.
const LOGIN_BUDGET: Duration = Duration::from_secs(40);
/// Caps everything behind one payment link. Must stay below the Lambda timeout (60s):
/// a killed invocation makes Telegram resend the update, which could create a second link.
const TOTAL_BUDGET: Duration = Duration::from_secs(55);
const LOCK_RETRY_INTERVAL: Duration = Duration::from_secs(2);

/// Isracard's status for an expired token that may still be refreshed.
const STATUS_TOKEN_EXPIRED: u16 = 419;
const STATUS_UNAUTHORIZED: u16 = 401;

pub struct IsracardClient {
    client: Client,
    email: String,
    password: String,
    gmail: GmailClient,
    store: SessionStore,
    /// Held while a token is obtained, so concurrent requests share one login.
    token: Mutex<Option<String>>,
}

#[derive(Debug)]
enum ApiError {
    Transport(String),
    Refused {
        path: &'static str,
        status: u16,
        reason: Option<String>,
    },
}

impl ApiError {
    fn status(&self) -> Option<u16> {
        match self {
            Self::Refused { status, .. } => Some(*status),
            Self::Transport(_) => None,
        }
    }

    fn reason(&self) -> Option<&str> {
        match self {
            Self::Refused { reason, .. } => reason.as_deref(),
            Self::Transport(_) => None,
        }
    }
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transport(e) => write!(f, "{e}"),
            Self::Refused {
                path,
                status,
                reason,
            } => write!(
                f,
                "{path} failed with status {status} ({})",
                reason.as_deref().unwrap_or("no reason given")
            ),
        }
    }
}

impl From<ApiError> for String {
    fn from(e: ApiError) -> Self {
        e.to_string()
    }
}

impl IsracardClient {
    pub fn new(
        client: Client,
        email: String,
        password: String,
        gmail: GmailClient,
        store: SessionStore,
    ) -> Self {
        Self {
            client,
            email,
            password,
            gmail,
            store,
            token: Mutex::new(None),
        }
    }

    async fn post<T: DeserializeOwned>(
        &self,
        path: &'static str,
        token: Option<&str>,
        body: &impl Serialize,
    ) -> Result<Envelope<T>, ApiError> {
        let mut request = self.client.post(format!("{BASE_URL}{path}")).json(body);
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        let resp = request
            .send()
            .await
            .map_err(|e| ApiError::Transport(format!("{path} request failed: {e}")))?;
        let status = resp.status();
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| ApiError::Transport(format!("{path} response failed: {e}")))?;
        let value: Value = serde_json::from_slice(&bytes).unwrap_or_default();
        log::debug!("POST {path} -> {status} {}", shape(&value));

        if !status.is_success() {
            return Err(ApiError::Refused {
                path,
                status: status.as_u16(),
                reason: value["reason"].as_str().map(str::to_string),
            });
        }
        serde_json::from_value(value)
            .map_err(|e| ApiError::Transport(format!("Unexpected {path} response: {e}")))
    }

    async fn save(&self, cached: &mut Option<String>, token: &str) {
        *cached = Some(token.to_string());
        // The token still works for this container, so a storage failure must not fail
        // the payment.
        if let Err(e) = self.store.save(token).await {
            log::error!("{e}");
        }
    }

    /// Returns a working token by the cheapest route: memory, store, refresh, login.
    /// `rejected` is a token the API has just refused, with the status it gave.
    async fn token(&self, rejected: Option<(&str, u16)>) -> Result<String, String> {
        let mut cached = self.token.lock().await;
        let refused = |t: &str| rejected.is_some_and(|(r, _)| r == t);
        let usable = |t: &str| !refused(t) && !is_expiring(t);

        if let Some(token) = cached.as_ref().filter(|t| usable(t)) {
            return Ok(token.clone());
        }
        let stored = self.store.load().await.unwrap_or_else(|e| {
            log::error!("{e}");
            None
        });
        if let Some(token) = stored.as_ref().filter(|t| usable(t)) {
            *cached = Some(token.clone());
            return Ok(token.clone());
        }

        if let Some(old) = stored.or_else(|| cached.clone()) {
            // 401 means the session is gone, so refreshing it is pointless.
            let revoked = rejected == Some((old.as_str(), STATUS_UNAUTHORIZED));
            if !revoked {
                match self.refresh(&old).await {
                    Ok(token) => {
                        self.save(&mut cached, &token).await;
                        return Ok(token);
                    }
                    Err(e) => log::warn!("Token refresh failed: {e}"),
                }
                if !refused(&old) && seconds_left(&old).is_some_and(|s| s > 30) {
                    return Ok(old);
                }
            }
        }

        let token = self.login_once(&usable).await?;
        self.save(&mut cached, &token).await;
        Ok(token)
    }

    async fn refresh(&self, token: &str) -> Result<String, String> {
        let resp: Envelope<Value> = self
            .post(
                "/api/v2/auth/refresh-token",
                Some(token),
                &json!({ "token": token }),
            )
            .await?;
        let new = resp
            .token
            .or_else(|| resp.payload.as_ref()?.as_str().map(str::to_string))
            .or_else(|| resp.payload.as_ref()?["token"].as_str().map(str::to_string))
            .ok_or("Refresh response has no token")?;
        if is_expiring(&new) {
            return Err("Refresh returned an expiring token".to_string());
        }
        Ok(new)
    }

    /// Logs in while holding the cross-container lock. If another container is already
    /// logging in, waits for the token it saves instead of requesting a second code.
    async fn login_once(&self, usable: &impl Fn(&str) -> bool) -> Result<String, String> {
        let deadline = Instant::now() + LOGIN_BUDGET;
        while !self.store.try_lock().await? {
            if Instant::now() >= deadline {
                return Err("Timed out waiting for another login to finish".to_string());
            }
            sleep(LOCK_RETRY_INTERVAL).await;
            if let Some(token) = self.store.load().await?.filter(|t| usable(t)) {
                return Ok(token);
            }
        }
        // Another container may have finished between our last read and taking the lock.
        let result = match self.store.load().await {
            Ok(Some(token)) if usable(&token) => Ok(token),
            // Bounded here, not around the whole function, so the lock is always released.
            _ => timeout_at(deadline, self.login())
                .await
                .unwrap_or_else(|_| Err("Timed out waiting for the emailed code".to_string())),
        };
        if let Ok(token) = &result {
            // Saved before unlocking, so whoever gets the lock next sees it.
            if let Err(e) = self.store.save(token).await {
                log::error!("{e}");
            }
        }
        self.store.unlock().await;
        result
    }

    async fn login(&self) -> Result<String, String> {
        log::info!("Logging in to Isracard");
        let auth: AuthPayload = self
            .post(
                "/api/v2/auth",
                None,
                &AuthRequest {
                    captcha: None,
                    email: self.email.clone(),
                    password_open: self.password.clone(),
                },
            )
            .await?
            .payload()?;
        if let Some(token) = auth.token {
            return Ok(token);
        }
        let step = auth
            .login_step
            .ok_or("Auth returned neither a token nor a login step")?
            .token;

        // Everything already in the mailbox is an old code. Also proves Gmail works
        // before a code is requested.
        let mut seen: HashSet<String> = self.gmail.message_ids().await?.into_iter().collect();

        let contacts: ContactsPayload = self
            .post(
                "/api/v2/auth/login-code/contacts",
                None,
                &json!({ "loginStep": step }),
            )
            .await?
            .payload()?;
        let contact = pick_email_contact(&contacts.contacts)?;

        let sent: SendCodePayload = self
            .post(
                "/api/v2/auth/login-code/send",
                None,
                &json!({
                    "loginStep": step,
                    "contactId": contact.contact_id,
                    "language": CODE_LANGUAGE,
                }),
            )
            .await?
            .payload()?;

        loop {
            let code = self.gmail.wait_for_code(&mut seen, sent.code_length).await?;
            let verified: Result<Envelope<AuthPayload>, ApiError> = self
                .post(
                    "/api/v2/auth/login-code/verify",
                    None,
                    &json!({ "loginStep": step, "code": code, "language": CODE_LANGUAGE }),
                )
                .await;
            match verified {
                Ok(resp) => {
                    return resp
                        .payload()?
                        .token
                        .ok_or_else(|| "Verify response has no token".to_string())
                }
                // A late email from an earlier attempt; ours is still on its way.
                Err(e) if e.reason() == Some("code_wrong") => {
                    log::warn!("Code was refused, waiting for a newer email")
                }
                Err(e) => return Err(e.into()),
            }
        }
    }

    pub async fn create_payment_link(
        &self,
        name: String,
        currency: Currency,
        price: u32,
    ) -> Result<String, String> {
        timeout(
            TOTAL_BUDGET,
            self.create_payment_link_inner(name, currency, price),
        )
        .await
        .map_err(|_| "Isracard API exceeded the total time budget".to_string())?
    }

    async fn create_payment_link_inner(
        &self,
        name: String,
        currency: Currency,
        price: u32,
    ) -> Result<String, String> {
        const PATH: &str = "/api/v2/sales";
        let body = CreateSaleRequest {
            currency: currency.to_string(),
            installments: 1,
            payment_method: "multi".to_string(),
            payment_type: "template".to_string(),
            price,
            product_name: name,
        };

        let token = self.token(None).await?;
        let mut result = self.post::<SalePayload>(PATH, Some(&token), &body).await;

        // The clock said the token was fine but the server disagreed: replace it, retry once.
        if let Some(status @ (STATUS_UNAUTHORIZED | STATUS_TOKEN_EXPIRED)) =
            result.as_ref().err().and_then(ApiError::status)
        {
            log::warn!("Token refused with status {status}");
            let token = self.token(Some((&token, status))).await?;
            result = self.post(PATH, Some(&token), &body).await;
        }

        let sale = result?;
        // Any response may carry a replacement token; the website adopts it as well.
        if let Some(token) = &sale.token {
            let mut cached = self.token.lock().await;
            self.save(&mut cached, token).await;
        }
        Ok(sale.payload()?.sale_url)
    }

    /// Forces a real login and a refresh, for the `check_login` utility.
    /// Returns the token lifetime in seconds after each.
    pub async fn check_login(&self) -> Result<CheckReport, String> {
        let token = timeout(LOGIN_BUDGET, self.login())
            .await
            .map_err(|_| "Timed out waiting for the emailed code".to_string())??;
        self.store.save(&token).await?;
        let login_lifetime = seconds_left(&token);

        let refresh = self.refresh(&token).await;
        if let Ok(token) = &refresh {
            self.store.save(token).await?;
        }
        Ok(CheckReport {
            login_lifetime,
            refresh_lifetime: refresh.map(|t| seconds_left(&t)),
        })
    }

    pub fn gmail(&self) -> &GmailClient {
        &self.gmail
    }
}

pub struct CheckReport {
    pub login_lifetime: Option<i64>,
    pub refresh_lifetime: Result<Option<i64>, String>,
}

/// A token without a readable expiry is used until the API refuses it.
fn is_expiring(token: &str) -> bool {
    seconds_left(token).is_some_and(|s| s < REFRESH_MARGIN_SECS)
}

fn pick_email_contact(contacts: &[Contact]) -> Result<&Contact, String> {
    let emails: Vec<_> = contacts.iter().filter(|c| c.channel != "sms").collect();
    match emails.as_slice() {
        [only] => Ok(only),
        [] => Err("Isracard offers no email contact for the login code".to_string()),
        // Sending a code to the wrong address would only look like a lost email.
        many => Err(format!(
            "Isracard offers {} email contacts, expected one",
            many.len()
        )),
    }
}

/// Describes a response by field names and types, so debug logs never hold tokens,
/// codes or personal data.
fn shape(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let fields: Vec<_> = map
                .iter()
                .map(|(k, v)| match (k.as_str(), v) {
                    ("channel" | "reason", Value::String(s)) => format!("{k}: {s:?}"),
                    ("expiresIn" | "codeLength" | "retryAfter" | "triesLeft", v) => {
                        format!("{k}: {v}")
                    }
                    _ => format!("{k}: {}", shape(v)),
                })
                .collect();
            format!("{{ {} }}", fields.join(", "))
        }
        Value::Array(items) => match items.first() {
            Some(first) => format!("[{} x {}]", items.len(), shape(first)),
            None => "[]".to_string(),
        },
        Value::String(_) => "string".to_string(),
        Value::Number(_) => "number".to_string(),
        Value::Bool(_) => "bool".to_string(),
        Value::Null => "null".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::tests::jwt;

    fn contact(id: Value, channel: &str) -> Contact {
        serde_json::from_value(json!({ "contactId": id, "channel": channel })).unwrap()
    }

    #[test]
    fn refreshes_before_expiry_but_trusts_opaque_tokens() {
        assert!(!is_expiring(&jwt(3600)));
        assert!(is_expiring(&jwt(60)));
        assert!(is_expiring(&jwt(-60)));
        assert!(!is_expiring("opaque"));
    }

    #[test]
    fn picks_the_only_email_contact() {
        let contacts = [contact(json!("a"), "sms"), contact(json!(7), "email")];
        assert_eq!(pick_email_contact(&contacts).unwrap().contact_id, json!(7));
        assert!(pick_email_contact(&contacts[..1]).is_err());
        let two = [contact(json!(1), "email"), contact(json!(2), "email")];
        assert!(pick_email_contact(&two).is_err());
    }

    #[test]
    fn parses_both_auth_outcomes() {
        let challenge: Envelope<AuthPayload> = serde_json::from_value(
            json!({ "payload": { "loginStep": { "token": "t", "expiresIn": 600 } } }),
        )
        .unwrap();
        let payload = challenge.payload().unwrap();
        assert!(payload.token.is_none());
        assert_eq!(payload.login_step.unwrap().token, "t");

        let direct: Envelope<AuthPayload> =
            serde_json::from_value(json!({ "payload": { "token": "t" } })).unwrap();
        assert_eq!(direct.payload().unwrap().token.as_deref(), Some("t"));
    }

    #[test]
    fn code_length_defaults_to_six() {
        let sent: SendCodePayload = serde_json::from_value(json!({ "sentTo": "x" })).unwrap();
        assert_eq!(sent.code_length, 6);
        let sent: SendCodePayload = serde_json::from_value(json!({ "codeLength": 8 })).unwrap();
        assert_eq!(sent.code_length, 8);
    }

    #[test]
    fn debug_shape_hides_values() {
        let logged = shape(&json!({
            "payload": { "token": "SECRET", "user": { "email": "a@b.c", "id": 42 }, "codeLength": 6 }
        }));
        assert!(!logged.contains("SECRET") && !logged.contains("a@b.c") && !logged.contains("42"));
        assert!(logged.contains("codeLength: 6"));
    }
}
