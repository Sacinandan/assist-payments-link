# Skill: Isracard Payment API

## Base URL

Hardcoded as `const BASE_URL: &str = "https://www.isracard360.co.il"` in `src/isracard.rs`.

## Authentication

**POST** `{BASE_URL}/api/v2/auth`

```json
{
  "captcha": null,
  "email": "{{ISRACARD_EMAIL}}",
  "passwordOpen": "{{ISRACARD_PASSWORD}}"
}
```

Response when a code is required:
```json
{ "payload": { "loginStep": { "token": "...", "expiresIn": 600 } } }
```
Without a code, `payload.token` is returned directly.

### Login code (2FA)

Taken from the website's public script. All POST, no Bearer token:

| Path | Body | Returns in `payload` |
|---|---|---|
| `/api/v2/auth/login-code/contacts` | `{ loginStep }` | `contacts: [{ contactId, channel, masked }]` — `channel` is `"sms"` or email |
| `/api/v2/auth/login-code/send` | `{ loginStep, contactId, language: "ENG" }` | `sentTo, channel, codeLength, retryAfter` |
| `/api/v2/auth/login-code/verify` | `{ loginStep, code, language: "ENG" }` | `user, token` |

`loginStep` is the token string. Error bodies carry `reason`: `step_gone`, `code_wrong` (+ `triesLeft`), `code_expired`, `code_too_many`, `resend_too_soon` / `rate_limited` (+ `retryAfter`), `not_allowed`, `send_failed`, ...

The code is read from Gmail by `src/gmail.rs`.

### Token lifecycle

Use the token as `Authorization: Bearer <token>`. It is a JWT valid for 12 hours (`exp - iat` = 43200). Lookup order in `IsracardClient::token`:
1. Memory, then `SessionStore` (SSM on Lambda, `.isracard-session` locally), if it has over 5 minutes left
2. `POST /api/v2/auth/refresh-token` with `{ "token": "<current>" }`
3. Full login with an emailed code

HTTP **419** = expired, refresh it. HTTP **401** = session gone, log in again. Either way the sale is retried once. Any response may carry a top-level `token` that replaces the current one.

## Create Payment Link

**POST** `{BASE_URL}/api/v2/sales` (Bearer token required)

```json
{
  "currency": "ILS",
  "installments": 1,
  "payment_method": "multi",
  "paymentType": "template",
  "price": 100,
  "product_name": "My Product"
}
```

Response:
```json
{ "payload": { "sale_url": "https://live.payme.io/sale/template/..." } }
```

### Field mapping from bot input

| Bot field | API field        | Notes                              |
|-----------|------------------|------------------------------------|
| Name      | `product_name`   | English-only ASCII text from user  |
| Currency  | `currency`       | Enum: `ILS`, `USD`, `EUR`          |
| Price     | `price`          | u32, whole number, > 0, ≤ 1000000  |
| —         | `installments`   | Hardcoded to `1`                   |
| —         | `payment_method` | Hardcoded to `"multi"`             |
| —         | `paymentType`    | Hardcoded to `"template"`          |

### Result
Return `payload.sale_url` to the user — this is the payment link.

**Price units differ:** the request takes whole units (`100` = 100 ILS), the response returns value × 100 (`10000`). Show the price from the request; `SalePayload` deliberately has no price field.

## Rust implementation

- `src/isracard.rs` — `IsracardClient`: `token()`, `refresh()`, `login_once()` (lock), `login()`, `create_payment_link()`
- `src/gmail.rs` — `GmailClient`: cached Google access token, `wait_for_code()`, `extract_code()`
- `src/session.rs` — `SessionStore::{File, Ssm}`, `seconds_left()` for JWT expiry

## Rust types (`src/models.rs`)

```rust
#[derive(Clone, Debug, PartialEq)]
pub enum Currency { ILS, USD, EUR }

impl Currency {
    pub fn symbol(&self) -> &'static str;  // ₪, $, €
    pub fn flag(&self) -> &'static str;    // 🇮🇱, 🇺🇸, 🇪🇺
}
impl fmt::Display for Currency { ... }     // "ILS", "USD", "EUR"
impl FromStr for Currency { ... }          // parse from callback data

#[derive(Serialize)]
pub struct AuthRequest { captcha: Option<String>, email: String, #[serde(rename = "passwordOpen")] password_open: String }

#[derive(Serialize)]
pub struct CreateSaleRequest { currency: String, installments: u32, payment_method: String, #[serde(rename = "paymentType")] payment_type: String, price: u32, product_name: String }

// Responses: Envelope<T> { payload: Option<T>, token: Option<String> } with
// AuthPayload, ContactsPayload, SendCodePayload, SalePayload
```

### Serde rename gotchas
- `passwordOpen` — camelCase in API, `password_open` in Rust → `#[serde(rename = "passwordOpen")]`
- `paymentType` — camelCase in API, `payment_type` in Rust → `#[serde(rename = "paymentType")]`

## Error handling
- Network errors → log, tell user "API unavailable, try again later"
- 419/401 → refresh or log in, retry once, if still fails report to user
- 4xx/5xx → log status and `reason`, tell user "Failed to create link"
- Never expose raw API errors or tokens to the Telegram chat
