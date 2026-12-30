use std::sync::Arc;

use teloxide::dispatching::dialogue::InMemStorage;
use teloxide::dispatching::UpdateHandler;
use teloxide::prelude::*;
use teloxide::types::{InlineKeyboardButton, InlineKeyboardMarkup, ChatId, UserId};

use crate::isracard::IsracardClient;
use crate::models::{Currency, PRODUCT_TEMPLATES, TEMPLATE_ROW_SIZES};

type MyDialogue = Dialogue<State, InMemStorage<State>>;
type HandlerResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;

#[derive(Clone)]
pub struct BotConfig {
    pub allowed_users: Vec<u64>,
    pub channel_chat_id: ChatId,
}

#[derive(Clone, Default)]
pub enum State {
    #[default]
    Start,
    ReceiveName,
    ReceiveCurrency {
        name: String,
    },
    ReceivePrice {
        name: String,
        currency: Currency,
    },
    Confirm {
        name: String,
        currency: Currency,
        price: u32,
    },
}

/// Fail closed — an empty whitelist denies everyone. `load_config` already refuses
/// to start with an empty list; this is the second layer.
fn is_allowed(user_id: UserId, config: &BotConfig) -> bool {
    config.allowed_users.contains(&user_id.0)
}

/// `/start` and `/cancel` must work from any dialogue state, otherwise a user whose
/// keyboard message was deleted has no way out. Handles the `/cmd@botname` form too.
fn is_reset_command(msg: &Message) -> bool {
    let Some(text) = msg.text() else {
        return false;
    };
    let first = text.split_whitespace().next().unwrap_or("");
    let cmd = first.split('@').next().unwrap_or("");
    matches!(cmd, "/start" | "/cancel")
}

const MAX_NAME_LENGTH: usize = 100;
const MAX_PRICE: u32 = 1_000_000;

fn is_ascii_text(s: &str) -> bool {
    s.chars().all(|c| c.is_ascii_alphanumeric() || c.is_ascii_punctuation() || c == ' ')
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Answers a tap on a button that is no longer valid — a leftover keyboard from an
/// earlier flow, or one whose dialogue state is gone. A toast keeps the chat clean;
/// the alternative was answering the query and then doing nothing visible at all.
async fn answer_stale(bot: &Bot, q: &CallbackQuery) -> HandlerResult {
    bot.answer_callback_query(q.id.clone())
        .text("Кнопка устарела. Отправьте /start, чтобы начать заново.")
        .await?;
    Ok(())
}

fn no_preview() -> teloxide::types::LinkPreviewOptions {
    teloxide::types::LinkPreviewOptions {
        is_disabled: true,
        url: None,
        prefer_small_media: false,
        prefer_large_media: false,
        show_above_text: false,
    }
}

fn start_keyboard() -> InlineKeyboardMarkup {
    InlineKeyboardMarkup::new(vec![vec![InlineKeyboardButton::callback(
        "💳 Создать ссылку на оплату",
        "create_link",
    )]])
}

fn name_keyboard() -> InlineKeyboardMarkup {
    let mut rows: Vec<Vec<InlineKeyboardButton>> = Vec::with_capacity(TEMPLATE_ROW_SIZES.len() + 1);
    let mut start = 0;
    for &size in TEMPLATE_ROW_SIZES {
        rows.push(
            PRODUCT_TEMPLATES[start..start + size]
                .iter()
                .enumerate()
                .map(|(offset, name)| {
                    InlineKeyboardButton::callback(*name, format!("tpl:{}", start + offset))
                })
                .collect(),
        );
        start += size;
    }
    rows.push(vec![InlineKeyboardButton::callback(
        "✏️ Свой вариант",
        "custom_name",
    )]);
    InlineKeyboardMarkup::new(rows)
}

fn currency_keyboard() -> InlineKeyboardMarkup {
    InlineKeyboardMarkup::new(vec![vec![
        InlineKeyboardButton::callback("🇮🇱 ILS", "ILS"),
        InlineKeyboardButton::callback("🇺🇸 USD", "USD"),
        InlineKeyboardButton::callback("🇪🇺 EUR", "EUR"),
    ]])
}

fn confirm_keyboard() -> InlineKeyboardMarkup {
    InlineKeyboardMarkup::new(vec![vec![
        InlineKeyboardButton::callback("✅ Подтвердить", "confirm"),
        InlineKeyboardButton::callback("❌ Отмена", "cancel"),
    ]])
}

pub fn schema() -> UpdateHandler<Box<dyn std::error::Error + Send + Sync + 'static>> {
    let message_handler = Update::filter_message()
        .filter_map(|msg: Message, config: BotConfig| {
            let user = msg.from.as_ref()?;
            if is_allowed(user.id, &config) {
                Some(())
            } else {
                log::warn!("Rejected message from unauthorized user {}", user.id.0);
                None
            }
        })
        .enter_dialogue::<Message, InMemStorage<State>, State>()
        // Must come first so it wins from every state, including the ones with no
        // message branch of their own (ReceiveCurrency, Confirm).
        .branch(dptree::filter(|msg: Message| is_reset_command(&msg)).endpoint(handle_reset))
        .branch(dptree::case![State::Start].endpoint(handle_start))
        .branch(dptree::case![State::ReceiveName].endpoint(receive_name))
        .branch(
            dptree::case![State::ReceivePrice { name, currency }].endpoint(receive_price),
        )
        // Terminal fallback: ReceiveCurrency and Confirm are button-driven and have no
        // message branch, so without this any text sent there is silently dropped.
        .branch(dptree::endpoint(handle_unexpected_message));

    let callback_handler = Update::filter_callback_query()
        .filter_map(|q: CallbackQuery, config: BotConfig| {
            if is_allowed(q.from.id, &config) {
                Some(())
            } else {
                log::warn!("Rejected callback from unauthorized user {}", q.from.id.0);
                None
            }
        })
        .enter_dialogue::<CallbackQuery, InMemStorage<State>, State>()
        .branch(dptree::case![State::Start].endpoint(handle_start_callback))
        .branch(dptree::case![State::ReceiveName].endpoint(receive_name_callback))
        .branch(
            dptree::case![State::ReceiveCurrency { name }].endpoint(receive_currency_callback),
        )
        .branch(
            dptree::case![State::Confirm {
                name,
                currency,
                price
            }]
            .endpoint(handle_confirm_callback),
        );

    dptree::entry()
        .branch(message_handler)
        .branch(callback_handler)
}

/// Deliberately offers no keyboard: the live keyboard is already above in the chat,
/// and `/start` works from every state, so this can't leave the user with a dead button.
async fn handle_unexpected_message(bot: Bot, msg: Message) -> HandlerResult {
    bot.send_message(
        msg.chat.id,
        "Пожалуйста, используйте кнопки выше.\nЕсли сессия истекла — отправьте /start, чтобы начать заново.",
    )
    .await?;
    Ok(())
}

async fn handle_reset(bot: Bot, dialogue: MyDialogue, msg: Message) -> HandlerResult {
    dialogue.reset().await?;
    bot.send_message(
        msg.chat.id,
        "Добро пожаловать! Нажмите кнопку, чтобы создать ссылку на оплату.",
    )
    .reply_markup(start_keyboard())
    .await?;
    Ok(())
}

/// A bare integer arriving in `Start` state is almost certainly an abandoned price entry
/// whose dialogue was lost — a restarted process locally, a recycled container on Lambda.
/// Genuine newcomers don't open with `1000`, so greeting them as new is misleading.
fn looks_like_abandoned_price(text: &str) -> bool {
    text.trim().parse::<u32>().is_ok()
}

async fn handle_start(bot: Bot, _dialogue: MyDialogue, msg: Message) -> HandlerResult {
    let text = if msg.text().is_some_and(looks_like_abandoned_price) {
        "Сессия истекла — начните оформление заново."
    } else {
        "Добро пожаловать! Нажмите кнопку, чтобы создать ссылку на оплату."
    };
    bot.send_message(msg.chat.id, text)
        .reply_markup(start_keyboard())
        .await?;
    Ok(())
}

async fn handle_start_callback(
    bot: Bot,
    dialogue: MyDialogue,
    q: CallbackQuery,
) -> HandlerResult {
    bot.answer_callback_query(q.id.clone()).await?;
    if q.data.as_deref() != Some("create_link") {
        // Either a stale button from a finished flow, or the dialogue was lost (Lambda
        // recycled the container, so state defaulted back to Start). Indistinguishable
        // from here, and starting over fixes both.
        if let Some(msg) = &q.message {
            bot.send_message(
                msg.chat().id,
                "Сессия истекла. Нажмите кнопку, чтобы создать новую ссылку на оплату.",
            )
            .reply_markup(start_keyboard())
            .await?;
        }
        return Ok(());
    }
    // Only advance once the prompt actually went out, so a missing message can't
    // strand the dialogue in a state the user was never told about.
    let Some(msg) = &q.message else {
        return Ok(());
    };
    bot.send_message(
        msg.chat().id,
        "Выберите название продукта или введите своё (только английские буквы):",
    )
    .reply_markup(name_keyboard())
    .await?;
    dialogue.update(State::ReceiveName).await?;
    Ok(())
}

async fn receive_name_callback(bot: Bot, dialogue: MyDialogue, q: CallbackQuery) -> HandlerResult {
    if !matches!(q.data.as_deref(), Some(d) if d == "custom_name" || d.starts_with("tpl:")) {
        return answer_stale(&bot, &q).await;
    }
    bot.answer_callback_query(q.id.clone()).await?;
    let Some(msg) = &q.message else { return Ok(()) };
    let chat_id = msg.chat().id;

    match q.data.as_deref() {
        Some("custom_name") => {
            // Editing without a reply_markup drops the template keyboard.
            bot.edit_message_text(
                chat_id,
                msg.id(),
                "Введите название продукта (только английские буквы):",
            )
            .await?;
        }
        Some(data) => {
            let Some(name) = data
                .strip_prefix("tpl:")
                .and_then(|i| i.parse::<usize>().ok())
                .and_then(|i| PRODUCT_TEMPLATES.get(i))
                .map(|s| s.to_string())
            else {
                return Ok(());
            };

            let safe_name = escape_html(&name);
            bot.edit_message_text(chat_id, msg.id(), format!("📦  <b>{safe_name}</b>"))
                .parse_mode(teloxide::types::ParseMode::Html)
                .await?;
            bot.send_message(chat_id, "Выберите валюту:")
                .reply_markup(currency_keyboard())
                .await?;
            dialogue.update(State::ReceiveCurrency { name }).await?;
        }
        None => {}
    }
    Ok(())
}

async fn receive_name(bot: Bot, dialogue: MyDialogue, msg: Message) -> HandlerResult {
    let name = msg.text().unwrap_or_default().trim().to_string();
    if name.is_empty() {
        bot.send_message(msg.chat.id, "Название не может быть пустым. Введите название продукта:")
            .await?;
        return Ok(());
    }
    if !is_ascii_text(&name) {
        bot.send_message(msg.chat.id, "⚠️ Название должно содержать только английские буквы.\nПожалуйста, введите название на английском:")
            .await?;
        return Ok(());
    }
    if name.len() > MAX_NAME_LENGTH {
        bot.send_message(msg.chat.id, format!("⚠️ Название слишком длинное (макс. {MAX_NAME_LENGTH} символов). Попробуйте короче:"))
            .await?;
        return Ok(());
    }
    bot.send_message(msg.chat.id, "Выберите валюту:")
        .reply_markup(currency_keyboard())
        .await?;
    dialogue
        .update(State::ReceiveCurrency { name })
        .await?;
    Ok(())
}

async fn receive_currency_callback(
    bot: Bot,
    dialogue: MyDialogue,
    q: CallbackQuery,
    name: String,
) -> HandlerResult {
    // Old keyboards stay tappable in Telegram history forever — tell the user the button
    // is dead rather than erroring out or ignoring the tap.
    let Some(currency) = q.data.as_deref().and_then(|d| d.parse::<Currency>().ok()) else {
        return answer_stale(&bot, &q).await;
    };
    bot.answer_callback_query(q.id.clone()).await?;

    if let Some(msg) = &q.message {
        bot.edit_message_text(
            msg.chat().id,
            msg.id(),
            format!("Валюта: {currency}"),
        )
        .await?;
        bot.send_message(msg.chat().id, "Введите сумму (целое число):")
            .await?;
    }
    dialogue
        .update(State::ReceivePrice { name, currency })
        .await?;
    Ok(())
}

async fn receive_price(
    bot: Bot,
    dialogue: MyDialogue,
    msg: Message,
    (name, currency): (String, Currency),
) -> HandlerResult {
    let text = msg.text().unwrap_or_default().trim();
    let price: u32 = match text.parse() {
        Ok(p) if p > 0 && p <= MAX_PRICE => p,
        Ok(p) if p > MAX_PRICE => {
            bot.send_message(msg.chat.id, format!("⚠️ Сумма слишком большая (макс. {MAX_PRICE}). Введите сумму:"))
                .await?;
            return Ok(());
        }
        _ => {
            bot.send_message(msg.chat.id, "Неверная сумма. Введите целое число больше 0:")
                .await?;
            return Ok(());
        }
    };

    let symbol = currency.symbol();
    let flag = currency.flag();
    let safe_name = escape_html(&name);
    let summary = format!(
        "<b>📋 Сводка платежа</b>\n\
         ━━━━━━━━━━━━━━━━━━━━\n\
         📦  <b>{safe_name}</b>\n\
         {flag}  {currency}\n\
         💵  <b>{symbol}{price}</b>\n\
         ━━━━━━━━━━━━━━━━━━━━\n\
         Подтвердите для создания ссылки"
    );
    bot.send_message(msg.chat.id, summary)
        .parse_mode(teloxide::types::ParseMode::Html)
        .reply_markup(confirm_keyboard())
        .await?;
    dialogue
        .update(State::Confirm {
            name,
            currency,
            price,
        })
        .await?;
    Ok(())
}

/// Turns the "generating" message into the final result (HTML). The user may have deleted
/// that message while waiting, so fall back to a new one rather than lose the link.
async fn replace_progress(
    bot: &Bot,
    chat_id: ChatId,
    progress_id: teloxide::types::MessageId,
    text: String,
) -> HandlerResult {
    let edited = bot
        .edit_message_text(chat_id, progress_id, text.clone())
        .parse_mode(teloxide::types::ParseMode::Html)
        .link_preview_options(no_preview())
        .await;
    if let Err(e) = edited {
        log::warn!("Failed to edit the progress message, sending a new one: {e}");
        bot.send_message(chat_id, text)
            .parse_mode(teloxide::types::ParseMode::Html)
            .link_preview_options(no_preview())
            .await?;
    }
    Ok(())
}

async fn handle_confirm_callback(
    bot: Bot,
    dialogue: MyDialogue,
    q: CallbackQuery,
    (name, currency, price): (String, Currency, u32),
    client: Arc<IsracardClient>,
    config: BotConfig,
) -> HandlerResult {
    // Validate before answering — a stale button gets the toast instead, and a query
    // can only be answered once.
    if !matches!(q.data.as_deref(), Some("confirm" | "cancel")) {
        return answer_stale(&bot, &q).await;
    }
    bot.answer_callback_query(q.id.clone()).await?;
    let Some(msg) = &q.message else { return Ok(()) };
    let chat_id = msg.chat().id;
    let msg_id = msg.id();

    match q.data.as_deref() {
        Some("confirm") => {
            bot.edit_message_text(chat_id, msg_id, "⏳ Генерация ссылки...")
                .await?;

            let symbol = currency.symbol();
            let flag = currency.flag();

            let safe_name = escape_html(&name);

            match client.create_payment_link(name.clone(), currency.clone(), price).await {
                Ok(url) => {
                    // Upstream-controlled, but it lands in an href attribute — escape it
                    // like every other interpolated value.
                    let url = escape_html(&url);
                    let dm_msg = format!(
                        "<b>✅ Ссылка на оплату готова</b>\n\
                         ━━━━━━━━━━━━━━━━━━━━\n\
                         📦  {safe_name}\n\
                         {flag}  {currency}\n\
                         💵  <b>{symbol}{price}</b>\n\
                         ━━━━━━━━━━━━━━━━━━━━\n\
                         🔗  <a href=\"{url}\">Открыть страницу оплаты</a>"
                    );
                    replace_progress(&bot, chat_id, msg_id, dm_msg).await?;

                    let user = &q.from;
                    let author_name = match &user.last_name {
                        Some(last) => format!("{} {last}", user.first_name),
                        None => user.first_name.clone(),
                    };
                    let safe_author = escape_html(&author_name);
                    let user_id = user.id.0;
                    let channel_msg = format!(
                        "💳  <b><a href=\"tg://user?id={user_id}\">{safe_author}</a></b>\n\
                         ━━━━━━━━━━━━━━━━━━━━\n\
                         📦  <b>{safe_name}</b>\n\
                         {flag}  {currency}\n\
                         💵  <b>{symbol}{price}</b>\n\
                         ━━━━━━━━━━━━━━━━━━━━\n\
                         🔗  <a href=\"{url}\">Ссылка на оплату</a>"
                    );
                    if let Err(e) = bot
                        .send_message(config.channel_chat_id, channel_msg)
                        .parse_mode(teloxide::types::ParseMode::Html)
                        .link_preview_options(no_preview())
                        .await
                    {
                        log::error!("Failed to send to channel: {e}");
                    }
                }
                Err(e) => {
                    log::error!("Failed to create payment link: {e}");
                    let text = "❌ Не удалось создать ссылку. Попробуйте позже.";
                    replace_progress(&bot, chat_id, msg_id, text.to_string()).await?;
                }
            }
        }
        Some("cancel") => {
            bot.edit_message_text(chat_id, msg_id, "Отменено.").await?;
        }
        // Stale button from an older message — leave the dialogue untouched.
        _ => return answer_stale(&bot, &q).await,
    }

    dialogue.reset().await?;

    // Show the start button again for the next payment
    bot.send_message(chat_id, "Нажмите кнопку, чтобы создать новую ссылку на оплату.")
        .reply_markup(start_keyboard())
        .await?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(ids: &[u64]) -> BotConfig {
        BotConfig {
            allowed_users: ids.to_vec(),
            channel_chat_id: ChatId(-1),
        }
    }

    #[test]
    fn empty_whitelist_denies_everyone() {
        assert!(!is_allowed(UserId(1011589976), &config(&[])));
    }

    #[test]
    fn whitelist_admits_only_listed_users() {
        let cfg = config(&[1011589976]);
        assert!(is_allowed(UserId(1011589976), &cfg));
        assert!(!is_allowed(UserId(999), &cfg));
    }

    #[test]
    fn ascii_check_accepts_templates_and_rejects_non_latin() {
        for name in PRODUCT_TEMPLATES {
            assert!(is_ascii_text(name), "template {name:?} must be ASCII");
        }
        assert!(is_ascii_text("Driver's license"));
        assert!(!is_ascii_text("Название"));
        assert!(!is_ascii_text("emoji 🎉"));
    }

    #[test]
    fn escape_html_neutralizes_markup() {
        assert_eq!(escape_html("<b>x</b>"), "&lt;b&gt;x&lt;/b&gt;");
        assert_eq!(escape_html("a & b"), "a &amp; b");
        // & must be escaped first, or the entities themselves get double-escaped.
        assert_eq!(escape_html("&lt;"), "&amp;lt;");
    }

    #[test]
    fn reset_commands_are_recognized_across_forms() {
        // `is_reset_command` takes a Message, so exercise the parsing rule it applies.
        let first_word = |t: &str| {
            t.split_whitespace()
                .next()
                .unwrap_or("")
                .split('@')
                .next()
                .unwrap_or("")
                .to_string()
        };
        assert_eq!(first_word("/start"), "/start");
        assert_eq!(first_word("/start@my_bot"), "/start");
        assert_eq!(first_word("  /cancel  "), "/cancel");
        assert_ne!(first_word("start"), "/start");
    }

    #[test]
    fn abandoned_price_heuristic_targets_bare_numbers_only() {
        assert!(looks_like_abandoned_price("1000"));
        assert!(looks_like_abandoned_price("  250  "));
        // A newcomer's opening message must still get the welcome.
        assert!(!looks_like_abandoned_price("hello"));
        assert!(!looks_like_abandoned_price("/start"));
        assert!(!looks_like_abandoned_price("100 USD"));
        assert!(!looks_like_abandoned_price(""));
    }

    #[test]
    fn template_callback_data_decodes_and_fits_telegram_limit() {
        for (i, expected) in PRODUCT_TEMPLATES.iter().enumerate() {
            let data = format!("tpl:{i}");
            assert!(data.len() <= 64, "callback_data must fit in 64 bytes");
            let decoded = data
                .strip_prefix("tpl:")
                .and_then(|n| n.parse::<usize>().ok())
                .and_then(|n| PRODUCT_TEMPLATES.get(n));
            assert_eq!(decoded, Some(expected));
        }
    }

    #[test]
    fn every_template_lands_on_exactly_one_keyboard_row() {
        let rows: usize = TEMPLATE_ROW_SIZES.iter().sum();
        assert_eq!(rows, PRODUCT_TEMPLATES.len());
    }
}
