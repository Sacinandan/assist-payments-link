pub mod bot;
pub mod isracard;
pub mod models;

use std::sync::Arc;

use teloxide::types::ChatId;

use bot::BotConfig;
use isracard::IsracardClient;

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

pub fn load_isracard_client() -> Arc<IsracardClient> {
    Arc::new(IsracardClient::new(
        std::env::var("ISRACARD_EMAIL").expect("ISRACARD_EMAIL not set"),
        std::env::var("ISRACARD_PASSWORD").expect("ISRACARD_PASSWORD not set"),
    ))
}
