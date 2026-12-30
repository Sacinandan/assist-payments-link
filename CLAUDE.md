# Isracard Payment Bot

Telegram bot (Rust/teloxide) that generates Isracard payment links on demand. Deployable as AWS Lambda with Telegram webhook or locally with long polling.

## Stack

- **Language**: Rust (edition 2021, MSRV 1.96)
- **Bot framework**: teloxide 0.17 with `macros` feature
- **Async runtime**: tokio (rt-multi-thread, macros)
- **HTTP client**: reqwest 0.12 with json + rustls-tls (pinned by teloxide-core 0.13 — do NOT upgrade to 0.13 until teloxide supports it)
- **Serialization**: serde + serde_json
- **Config**: dotenvy 0.15 (loads `.env` at startup, local mode only)
- **Logging**: log + pretty_env_logger
- **Lambda**: lambda_http 1.x + lambda_runtime 1.x

## Architecture

```
src/
├── lib.rs             # Library root — load_config(), load_isracard_client()
├── bot.rs             # Telegram bot handlers, dialogue state machine, keyboards
├── isracard.rs        # Isracard API client (login, token refresh, create payment link)
├── gmail.rs           # Reads login codes from the 2FA mailbox (Gmail API)
├── session.rs         # SessionStore (SSM / local file), login lock, JWT expiry
├── models.rs          # Shared types: Currency enum, API request/response structs
├── lambda.rs          # AWS Lambda entry point (webhook handler)
├── polling.rs         # Local dev entry point (long polling)
├── check_login.rs     # Utility: test Gmail access and a real login
└── setup_webhook.rs   # One-shot utility to register webhook URL with Telegram
```

### Isracard API (from Postman collection)

All endpoints are POST, base URL hardcoded as `const BASE_URL` in `isracard.rs`:

1. **Auth** — `POST /api/v2/auth`
   - Body: `{ "captcha": null, "email": "...", "passwordOpen": "..." }`
   - Returns `payload.loginStep.token` when an emailed code is required, `payload.token` otherwise
   - Then `/api/v2/auth/login-code/{contacts,send,verify}`; `verify` returns `payload.token`
   - Token order: memory → `SessionStore` → `POST /api/v2/auth/refresh-token` → full login

2. **Create payment link** — `POST /api/v2/sales`
   - Bearer token required
   - Body: `{ "currency": "ILS", "installments": 1, "payment_method": "multi", "paymentType": "template", "price": 100, "product_name": "..." }`
   - Returns: `{ "payload": { "sale_url": "https://..." } }`
   - On 419 (expired): refresh, retry once. On 401 (session gone): full login, retry once

### Bot UX flow (sequential dialogue with confirmation)

```
/start → Welcome message + [💳 Создать ссылку на оплату] button
  → tap button
  → "Выберите название продукта или введите своё (только английские буквы):"
     + template keyboard (15 presets) + [✏️ Свой вариант]
  → EITHER tap a template  → name set instantly
     OR    type free text  → validated (ASCII-only, is_ascii_text(), max 100 chars)
     (typing works even while the keyboard is showing)
  → inline keyboard: [🇮🇱 ILS] [🇺🇸 USD] [🇪🇺 EUR]
  → user taps currency
  → "Введите сумму (целое число):"
  → user types price (> 0, ≤ 1,000,000)
  → summary with [✅ Подтвердить] [❌ Отмена]
  → Confirm → "⏳ Генерация ссылки..." → same message edited into "✅ Ссылка на оплату готова" + link (or the error)
  → Cancel  → "Отменено." → start keyboard shown again

/start or /cancel at any point → dialogue reset + start keyboard
```

### Dialogue states

```
Start → ReceiveName → ReceiveCurrency { name } → ReceivePrice { name, currency } → Confirm { name, currency, price } → (done → reset to Start)
```

After completion (confirm or cancel), `dialogue.reset()` is called and the start keyboard is shown again for the next payment.

`ReceiveName` is served by **two branches at once** — a callback branch (template tapped / custom requested) and a message branch (free text typed). No separate "custom input" state is needed.

### Product name templates

`PRODUCT_TEMPLATES` and `TEMPLATE_ROW_SIZES` live in `models.rs`. Callback data is `tpl:<index>` into the array — never the raw name, since Telegram caps `callback_data` at 64 bytes.

`PRODUCT_TEMPLATES` is stored **in keyboard order**, and `TEMPLATE_ROW_SIZES` slices it into rows (`&[4, 3, 2, 1, ...]` = 4 buttons, then 3, then 2, then one per row). Short names share a row; long ones get their own so Telegram doesn't truncate them. To add a template, append it at the right position and bump the matching row size — a `const` assertion fails the build if the sizes don't sum to the template count.

Template strings must stay ASCII — they are sent to the Isracard API verbatim as `product_name`.

### Channel notifications

On successful payment link creation, a text-only notification is sent to `CHANNEL_CHAT_ID` with:
- Clickable author name via `tg://user?id=...` HTML link
- Product name, currency, price, and payment link
- No avatar/photo — text only

## Environment variables

```
TELOXIDE_TOKEN=<telegram bot token>
ISRACARD_EMAIL=<login email>
ISRACARD_PASSWORD=<login password>
GMAIL_CLIENT_ID=<google oauth client id>
GMAIL_CLIENT_SECRET=<google oauth client secret>
GMAIL_REFRESH_TOKEN=<refresh token, gmail.readonly>
ALLOWED_USERS=<comma-separated telegram user IDs — required, fails closed>
CHANNEL_CHAT_ID=<channel chat ID for notifications>
```

## Build prerequisites (Windows → Lambda cross-compilation)

1. Install cargo-lambda: `cargo install cargo-lambda`
2. Install Zig via pip: `pip3 install ziglang`
3. Add Zig to PATH permanently (PowerShell, one-time):
   ```powershell
   $zigPath = "C:\Users\PHANTEKS\AppData\Local\Programs\Python\Python313\Lib\site-packages\ziglang"
   $currentPath = [Environment]::GetEnvironmentVariable("Path", "User")
   [Environment]::SetEnvironmentVariable("Path", "$currentPath;$zigPath", "User")
   ```
4. Restart terminal, verify: `zig version`

## Commands

```bash
# Local development (long polling)
cargo run --bin polling

# Check Gmail access only / do a real login (sends one code)
cargo run --bin check_login -- mail
cargo run --bin check_login

# Build for AWS Lambda (requires cargo-lambda + zig in PATH)
cargo lambda build --release --bin lambda --arm64   # drop --arm64 for x86_64; must match the function

# Deploy to AWS Lambda
cargo lambda deploy lambda --env-var TELOXIDE_TOKEN=... ...

# Register webhook with Telegram
cargo run --bin setup_webhook -- <LAMBDA_FUNCTION_URL>

# Windows release build
cargo build --release --target x86_64-pc-windows-msvc

# Run without .env file (PowerShell)
$env:TELOXIDE_TOKEN="..."; $env:ISRACARD_EMAIL="..."; $env:ISRACARD_PASSWORD="..."; $env:ALLOWED_USERS="..."; $env:CHANNEL_CHAT_ID="..."; cargo run --bin polling
```

## Conventions

- All API calls go through `isracard.rs` — bot handlers never make HTTP requests directly
- Token refresh: proactively when the JWT has < 5 min left, and reactively on 419/401. Expiry alone is not enough — the server can revoke a token early
- Only emails that arrive after the code request are accepted (`seen` snapshot of message IDs); older codes sit in the mailbox for a day
- Code length comes from the API (`codeLength`), never hardcoded. Known EN/HE wording wins; otherwise the number must be the only one of that length
- The Gmail query must keep `deliveredto:` — other accounts' codes land in the same mailbox. `to:` does not work on forwarded mail
- `language` is `"ENG"` (the website's own code), not `"en"`
- Logins hold a lock (SSM parameter created with `overwrite=false`) so two containers never request codes at once
- Never log tokens or codes; `shape()` logs field names and types only
- Lambda timeout must be 60s: `TOTAL_BUDGET` is 55s
- Currency is an enum (`ILS`, `USD`, `EUR`) — never a raw string in bot logic
- Always display the price the user entered, never one from an Isracard response: the request takes whole units (`100`), the response returns value × 100 (`10000`). Prices are `u32` end to end, no decimals
- Errors are reported back to the user in chat; never panic on API failures
- Keep bot handlers thin: validate input, delegate to isracard client, format response
- UI language: Russian. Product name input: English only (ASCII validated)
- Channel notifications include clickable author profile link (`tg://user?id=...`)
- All messages use HTML parse mode (not MarkdownV2) for consistency
- User input is HTML-escaped via `escape_html()` before embedding in messages
- Whitelist filter runs before dialogue entry — unauthorized users are silently ignored
- Whitelist **fails closed**: `ALLOWED_USERS` is required, and an empty or malformed value aborts startup rather than authorizing everyone
- `/start` and `/cancel` are handled ahead of the state branches so they work from any state
- Unknown/stale `callback_data` is ignored, never propagated as an error — old inline keyboards stay tappable in Telegram history forever
- `create_payment_link` is wrapped in a total time budget so the auth+retry chain can't outlive the Lambda timeout and trigger a duplicate-creating webhook retry
- `LinkPreviewOptions` must be constructed with all 5 fields (no Default impl in teloxide 0.17)
- `answer_callback_query` takes owned `q.id.clone()`, not `&q.id`
- `reqwest` must stay at 0.12.x — teloxide-core 0.13 pins it; upgrading causes duplicate deps
- TLS: uses `rustls` (not `native-tls`/OpenSSL) — enables cross-compilation to Linux without OpenSSL headers
- Lambda cross-compile from Windows requires Zig in PATH (installed via `pip3 install ziglang`, add to PATH permanently via `[Environment]::SetEnvironmentVariable`)

## Dependency version constraints

| Crate | Version | Constraint |
|---|---|---|
| teloxide | 0.17 | Latest stable |
| reqwest | 0.12 | Pinned by teloxide-core 0.13; uses rustls-tls, NOT native-tls |
| lambda_http | 1.x | `Body` enum is non-exhaustive — match arms need wildcard `_` |
| lambda_runtime | 1.x | Latest stable |
| tokio | 1.x | Latest stable |
| aws-config, aws-sdk-ssm, aws-smithy-http-client | 1.x | `default-features = false` + `rustls-ring`; the default aws-lc needs a C toolchain to cross-compile |
| base64 | 0.23 | Gmail bodies and JWT payloads (URL-safe, unpadded) |
| regex | 1.x | Login code extraction |
| serde | 1.x | Latest stable |
| dotenvy | 0.15 | Latest stable |
| pretty_env_logger | 0.6 | Latest stable |
