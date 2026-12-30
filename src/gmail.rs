//! Reads Isracard login codes from the shared 2FA mailbox through the Gmail API.

use std::collections::HashSet;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use regex::Regex;
use reqwest::Client;
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::Mutex;

const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const MESSAGES_URL: &str = "https://gmail.googleapis.com/gmail/v1/users/me/messages";
/// `deliveredto` is essential: codes for other accounts land in the same mailbox.
/// The subject is left out on purpose, since it varies by language and may change.
const QUERY: &str =
    "from:info@payme.io deliveredto:2fa+assist@russia-israel.com newer_than:1d";
const POLL_INTERVAL: Duration = Duration::from_secs(3);

pub struct GmailClient {
    client: Client,
    client_id: String,
    client_secret: String,
    refresh_token: String,
    access: Mutex<Option<(String, Instant)>>,
}

#[derive(Deserialize)]
struct AccessToken {
    access_token: String,
    expires_in: u64,
}

#[derive(Deserialize)]
struct MessageList {
    #[serde(default)]
    messages: Vec<MessageRef>,
}

#[derive(Deserialize)]
struct MessageRef {
    id: String,
}

impl GmailClient {
    pub fn new(
        client: Client,
        client_id: String,
        client_secret: String,
        refresh_token: String,
    ) -> Self {
        Self {
            client,
            client_id,
            client_secret,
            refresh_token,
            access: Mutex::new(None),
        }
    }

    async fn access_token(&self) -> Result<String, String> {
        let mut cached = self.access.lock().await;
        if let Some((token, valid_until)) = cached.as_ref() {
            if Instant::now() < *valid_until {
                return Ok(token.clone());
            }
        }

        let resp = self
            .client
            .post(TOKEN_URL)
            .form(&[
                ("client_id", self.client_id.as_str()),
                ("client_secret", &self.client_secret),
                ("refresh_token", &self.refresh_token),
                ("grant_type", "refresh_token"),
            ])
            .send()
            .await
            .map_err(|e| format!("Google token request failed: {e}"))?;
        let status = resp.status();
        if !status.is_success() {
            // `invalid_grant` here means the refresh token expired or was revoked.
            let body: Value = resp.json().await.unwrap_or_default();
            let reason = body["error"].as_str().unwrap_or("unknown error");
            return Err(format!("Google refused the refresh token: {status} {reason}"));
        }
        let token: AccessToken = resp
            .json()
            .await
            .map_err(|e| format!("Failed to parse Google token: {e}"))?;

        let lifetime = Duration::from_secs(token.expires_in.saturating_sub(60));
        *cached = Some((token.access_token.clone(), Instant::now() + lifetime));
        Ok(token.access_token)
    }

    async fn get(&self, url: &str, query: &[(&str, &str)]) -> Result<Value, String> {
        let token = self.access_token().await?;
        let resp = self
            .client
            .get(url)
            .query(query)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| format!("Gmail request failed: {}", e.without_url()))?;
        if !resp.status().is_success() {
            return Err(format!("Gmail failed with status {}", resp.status()));
        }
        resp.json()
            .await
            .map_err(|e| format!("Failed to parse Gmail response: {}", e.without_url()))
    }

    /// IDs of recent login emails, newest first.
    pub async fn message_ids(&self) -> Result<Vec<String>, String> {
        let list = self
            .get(MESSAGES_URL, &[("q", QUERY), ("maxResults", "20")])
            .await?;
        let list: MessageList =
            serde_json::from_value(list).map_err(|e| format!("Unexpected Gmail list: {e}"))?;
        Ok(list.messages.into_iter().map(|m| m.id).collect())
    }

    pub async fn read_code(&self, id: &str, length: usize) -> Result<Option<String>, String> {
        let message = self
            .get(&format!("{MESSAGES_URL}/{id}"), &[("format", "full")])
            .await?;
        Ok(extract_code(&message_text(&message["payload"]), length))
    }

    /// Polls until a message that is not in `seen` yields a code. Runs until it finds
    /// one, so the caller must bound it with a timeout.
    pub async fn wait_for_code(
        &self,
        seen: &mut HashSet<String>,
        length: usize,
    ) -> Result<String, String> {
        loop {
            for id in self.message_ids().await? {
                if seen.contains(&id) {
                    continue;
                }
                let code = self.read_code(&id, length).await?;
                seen.insert(id);
                match code {
                    Some(code) => return Ok(code),
                    None => log::warn!("New Isracard email has no recognizable {length}-digit code"),
                }
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    }
}

/// Visible text of a Gmail payload, preferring HTML because its links are inside tags
/// and get stripped, while a plain-text part spells out URLs full of digits.
fn message_text(payload: &Value) -> String {
    let html = collect_parts(payload, "text/html");
    if html.trim().is_empty() {
        collect_parts(payload, "text/plain")
    } else {
        strip_html(&html)
    }
}

fn collect_parts(part: &Value, mime: &str) -> String {
    let mut out = String::new();
    if part["mimeType"].as_str() == Some(mime) {
        if let Some(data) = part["body"]["data"].as_str() {
            if let Ok(bytes) = URL_SAFE_NO_PAD.decode(data.trim_end_matches('=')) {
                out.push_str(&String::from_utf8_lossy(&bytes));
            }
        }
    }
    for child in part["parts"].as_array().into_iter().flatten() {
        out.push_str(&collect_parts(child, mime));
    }
    out
}

fn strip_html(html: &str) -> String {
    // Entities go too: `&#128274;` would otherwise look like a six-digit code.
    static MARKUP: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?is)<style\b.*?</style>|<script\b.*?</script>|<title\b.*?</title>|<!--.*?-->|<[^>]*>|&#?\w+;",
        )
        .unwrap()
    });
    MARKUP.replace_all(html, " ").into_owned()
}

/// Finds a standalone number of exactly `length` digits. A number right after the known
/// English or Hebrew wording wins. If the wording changes, the number is still accepted
/// as long as it is the only candidate; with several, guessing would burn login attempts.
fn extract_code(text: &str, length: usize) -> Option<String> {
    static KNOWN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:system\s+is|קוד\s+הכניסה\s+שלך\s+הוא)[^\w]*(\d+)\b").unwrap()
    });
    static NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b\d+\b").unwrap());

    if let Some(found) = KNOWN.captures(text) {
        if found[1].len() == length {
            return Some(found[1].to_string());
        }
    }
    let candidates: HashSet<&str> = NUMBER
        .find_iter(text)
        .map(|m| m.as_str())
        .filter(|n| n.len() == length)
        .collect();
    match candidates.len() {
        1 => candidates.into_iter().next().map(str::to_string),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_english_and_hebrew_codes() {
        let en = "Your login verification code for PayMe’s system is 212696";
        let he = "קוד הכניסה שלך הוא 813341";
        assert_eq!(extract_code(en, 6).as_deref(), Some("212696"));
        assert_eq!(extract_code(he, 6).as_deref(), Some("813341"));
        assert_eq!(
            extract_code("קוד הכניסה שלך הוא \u{200f}813341\u{200f}", 6).as_deref(),
            Some("813341")
        );
    }

    #[test]
    fn follows_the_length_isracard_announces() {
        assert_eq!(extract_code("system is 12345678", 8).as_deref(), Some("12345678"));
        assert_eq!(extract_code("system is 1234", 4).as_deref(), Some("1234"));
        assert_eq!(extract_code("system is 12345678", 6), None);
    }

    #[test]
    fn known_wording_beats_other_numbers() {
        let text = "Ticket 999999. Code for PayMe's system is 212696. Company 555555";
        assert_eq!(extract_code(text, 6).as_deref(), Some("212696"));
    }

    #[test]
    fn unknown_wording_needs_a_single_candidate() {
        assert_eq!(extract_code("Use 212696 to sign in, 2026", 6).as_deref(), Some("212696"));
        assert_eq!(extract_code("212696 again: 212696", 6).as_deref(), Some("212696"));
        assert_eq!(extract_code("Use 212696 or 555555", 6), None);
        assert_eq!(extract_code("No numbers", 6), None);
    }

    #[test]
    fn reads_nested_html_and_ignores_numbers_in_markup() {
        let html = "<html><head><title>111111</title><style>.a{width:600000px;color:#222222}</style></head>\
            <body><!-- 333333 --><a href=\"https://x.io/444444\">&#128274; Hi</a>\
            <p>Your login verification code for PayMe’s system is <b>212696</b></p></body></html>";
        let payload = json!({
            "mimeType": "multipart/alternative",
            "parts": [
                {"mimeType": "text/plain", "body": {"data": URL_SAFE_NO_PAD.encode("https://x.io/555555")}},
                {"mimeType": "text/html", "body": {"data": URL_SAFE_NO_PAD.encode(html)}}
            ]
        });
        let text = message_text(&payload);
        assert_eq!(extract_code(&text, 6).as_deref(), Some("212696"));
        for hidden in ["111111", "222222", "333333", "444444", "128274", "555555"] {
            assert!(!text.contains(hidden), "{hidden} leaked into {text}");
        }
    }
}
