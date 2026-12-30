pub mod bot;
pub mod gmail;
pub mod isracard;
pub mod models;
pub mod session;

use std::sync::Arc;
use std::time::Duration;

use teloxide::types::ChatId;

use bot::BotConfig;
use gmail::GmailClient;
use isracard::IsracardClient;
use session::SessionStore;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

pub fn load_config() -> BotConfig {
    // Fail closed: this is the only access control in the system, so a missing or
    // malformed value must abort startup rather than silently authorize everyone.
    let raw = std::env::var("ALLOWED_USERS").expect("ALLOWED_USERS not set");
    let allowed_users: Vec<u64> = raw
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            s.parse()
                .unwrap_or_else(|_| panic!("ALLOWED_USERS contains an invalid user ID: {s:?}"))
        })
        .collect();
    assert!(
        !allowed_users.is_empty(),
        "ALLOWED_USERS must list at least one Telegram user ID"
    );

    let channel_chat_id = ChatId(
        std::env::var("CHANNEL_CHAT_ID")
            .expect("CHANNEL_CHAT_ID not set")
            .trim()
            .parse::<i64>()
            .expect("CHANNEL_CHAT_ID must be a valid integer"),
    );

    BotConfig {
        allowed_users,
        channel_chat_id,
    }
}

fn required(name: &str) -> String {
    match std::env::var(name) {
        Ok(v) if !v.trim().is_empty() => v,
        _ => panic!("{name} not set"),
    }
}

pub fn load_isracard_client(store: SessionStore) -> Arc<IsracardClient> {
    let http = reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .build()
        .expect("Failed to create HTTP client");
    let gmail = GmailClient::new(
        http.clone(),
        required("GMAIL_CLIENT_ID"),
        required("GMAIL_CLIENT_SECRET"),
        required("GMAIL_REFRESH_TOKEN"),
    );
    Arc::new(IsracardClient::new(
        http,
        required("ISRACARD_EMAIL"),
        required("ISRACARD_PASSWORD"),
        gmail,
        store,
    ))
}
