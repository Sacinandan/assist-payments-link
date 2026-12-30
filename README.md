# Isracard Payment Bot

Telegram bot that generates Isracard payment links on demand. Built with Rust, teloxide, and deployable to AWS Lambda with Telegram webhooks.

![version](https://img.shields.io/badge/version-1.0.0-green.svg)

<img src="https://avatars.githubusercontent.com/u/5430905?s=64&v=4" alt="rust" width="64" height="64">

## Features

- Step-by-step payment link creation (name → currency → price → confirm)
- Inline keyboards for currency selection and confirmation
- User whitelist (Telegram user IDs)
- Payment notifications to a Telegram channel with clickable author profile
- English-only product name validation
- Russian language UI
- Isracard login with emailed codes (read through the Gmail API), saved session and automatic token refresh

## Architecture

```
src/
├── lib.rs             # Library root (shared code)
├── bot.rs             # Telegram bot handlers, dialogue state machine, keyboards
├── isracard.rs        # Isracard API client (login, token refresh, create payment link)
├── gmail.rs           # Reads login codes from the 2FA mailbox
├── session.rs         # Saved session token: SSM on Lambda, local file for polling
├── models.rs          # Shared types: Currency enum, API request/response structs
├── lambda.rs          # AWS Lambda entry point (webhook handler)
├── polling.rs         # Local development entry point (long polling)
├── check_login.rs     # Utility to test Gmail access and the Isracard login
└── setup_webhook.rs   # One-shot utility to register webhook URL with Telegram
```

## Environment Variables

| Variable            | Required | Description                                              |
|---------------------|----------|----------------------------------------------------------|
| `TELOXIDE_TOKEN`    | Yes      | Telegram bot token from [@BotFather](https://t.me/BotFather) |
| `ISRACARD_EMAIL`    | Yes      | Isracard 360 login email                                 |
| `ISRACARD_PASSWORD` | Yes      | Isracard 360 login password                              |
| `GMAIL_CLIENT_ID`, `GMAIL_CLIENT_SECRET`, `GMAIL_REFRESH_TOKEN` | Yes | Google OAuth access (`gmail.readonly`) to the mailbox that receives login codes |
| `ALLOWED_USERS`     | Yes      | Comma-separated Telegram user IDs. Fails closed — startup aborts if unset, empty, or malformed |
| `CHANNEL_CHAT_ID`   | Yes      | Telegram channel/group chat ID for payment notifications |

## Local Development

### Prerequisites

- [Rust 1.96+](https://rustup.rs/)
- A `.env` file in the project root (see [.env.example)](.env.example))

### Run with long polling

```bash
cargo run --bin polling
```

### Check the Isracard login

```bash
# Reads recent code emails only, does not log in
cargo run --bin check_login -- mail

# Real login: Isracard sends one code. Prints response shapes and token lifetime, no secrets
cargo run --bin check_login
```

Locally the session token is saved in `.isracard-session` (git-ignored). Treat it like a password.

## AWS Lambda Deployment

### Prerequisites

1. [AWS CLI](https://aws.amazon.com/cli/) configured with credentials
2. [Cargo Lambda](https://www.cargo-lambda.info/guide/installation.html):
   ```bash
   # macOS / Linux
   brew tap cargo-lambda/cargo-lambda
   brew install cargo-lambda

   # or via pip
   pip3 install cargo-lambda

   # or via cargo
   cargo install cargo-lambda
   ```
3. **Zig** (cross-compilation linker, required by cargo-lambda):
   ```bash
   pip3 install ziglang
   ```
   On Windows, Zig installs to Python's `site-packages` and is NOT added to PATH automatically. Add it permanently (PowerShell, one-time):
   ```powershell
   $zigPath = "C:\Users\PHANTEKS\AppData\Local\Programs\Python\Python313\Lib\site-packages\ziglang"
   $currentPath = [Environment]::GetEnvironmentVariable("Path", "User")
   [Environment]::SetEnvironmentVariable("Path", "$currentPath;$zigPath", "User")
   ```
   Restart your terminal, then verify: `zig version`

### Step 1: Build for Lambda

arm64 (AWS Graviton) is recommended: compute costs 20% less than x86_64, and the bot needs no code changes.

```bash
# arm64 (recommended)
cargo lambda build --release --bin lambda --arm64

# x86_64
cargo lambda build --release --bin lambda
```

This cross-compiles for Linux using rustls (no OpenSSL needed) and produces a `bootstrap` binary in `target/lambda/lambda/` (~13MB for arm64, ~14.5MB for x86_64).

Both architectures use the same output path, so each build replaces the previous one. The function's architecture must match the build, or the bot won't start.

Add `--output-format zip` to get `bootstrap.zip` for a manual upload. Don't zip the file with Windows tools, which can lose its executable permission.

### Step 2: Deploy to AWS Lambda

```bash
cargo lambda deploy lambda \
  --env-var TELOXIDE_TOKEN=<your-bot-token> \
  --env-var ISRACARD_EMAIL=<email> \
  --env-var ISRACARD_PASSWORD=<password> \
  --env-var GMAIL_CLIENT_ID=<client-id> \
  --env-var GMAIL_CLIENT_SECRET=<client-secret> \
  --env-var GMAIL_REFRESH_TOKEN=<refresh-token> \
  --env-var ALLOWED_USERS=<user-id-1,user-id-2> \
  --env-var CHANNEL_CHAT_ID=<channel-id> \
  --timeout 60 \
  --memory 128
```

The architecture should match the build from Step 1. Check it under **Code → Runtime settings**.

This creates the Lambda function and returns a **Function URL** (or you can configure one).

#### Allow the Lambda to save its session

The bot keeps the Isracard token in SSM Parameter Store as an encrypted `SecureString`, so new containers don't log in again. It creates the parameters itself. Add this inline policy to the Lambda's execution role (**Lambda → Configuration → Permissions → Role name**):

```json
{
  "Version": "2012-10-17",
  "Statement": [{
    "Effect": "Allow",
    "Action": ["ssm:GetParameter", "ssm:PutParameter", "ssm:DeleteParameter"],
    "Resource": "arn:aws:ssm:<region>:<account-id>:parameter/isracard-payment/*"
  }]
}
```

Without this permission the bot cannot log in once a code is required.

### Step 3: Enable Function URL

If `cargo lambda deploy` didn't create a public URL, enable it in the AWS Console:

1. Go to **Lambda → Functions → lambda**
2. Click **Configuration → Function URL**
3. Click **Create function URL**
4. Auth type: **NONE** (Telegram sends webhooks without auth headers)
5. Copy the URL (e.g., `https://abc123.lambda-url.eu-west-1.on.aws/`)

Or via AWS CLI:
```bash
aws lambda create-function-url-config \
  --function-name lambda \
  --auth-type NONE

aws lambda add-permission \
  --function-name lambda \
  --statement-id FunctionURLAllowPublicAccess \
  --action lambda:InvokeFunctionUrl \
  --principal "*" \
  --function-url-auth-type NONE
```

### Step 4: Register Webhook with Telegram

```bash
# Using the included utility
cargo run --bin setup_webhook -- https://abc123.lambda-url.eu-west-1.on.aws/

# Or using curl
curl -X POST "https://api.telegram.org/bot<TELOXIDE_TOKEN>/setWebhook" \
  -H "Content-Type: application/json" \
  -d '{"url": "https://abc123.lambda-url.eu-west-1.on.aws/"}'
```

### Step 5: Verify

```bash
curl "https://api.telegram.org/bot<TELOXIDE_TOKEN>/getWebhookInfo"
```

You should see `"url": "https://..."` and `"pending_update_count": 0`.

Open [Telegram Bot](https://t.me/assist_payments_link_bot), send `/start` to your bot, and create a payment link.

## Updating

After code changes, build for the architecture the function already uses:

```bash
# Drop --arm64 if the function runs on x86_64
cargo lambda build --release --bin lambda --arm64
cargo lambda deploy lambda
```

Environment variables persist across deployments unless you pass `--env-var` again.

### Switching an Existing Function to arm64

Before the first deployment of a version with emailed login codes, make sure the function has the `GMAIL_*` variables, a 60-second timeout and the [SSM policy](#allow-the-lambda-to-save-its-session).

1. Build the zip:
   ```bash
   cargo lambda build --release --bin lambda --arm64 --output-format zip
   ```
2. Upload it and change the architecture in one step (add `--region <region>` if needed):
   ```bash
   aws lambda update-function-code --function-name lambda --architectures arm64 --zip-file fileb://target/lambda/lambda/bootstrap.zip
   ```
3. Check that **Code → Runtime settings** shows **arm64**, then create a payment link in the bot. This creates a real link.

The Function URL stays the same, so the webhook doesn't need to be registered again.

To go back, build without `--arm64` and upload with `--architectures x86_64`.

### Troubleshooting

Check **Monitor → View CloudWatch logs**. Set `RUST_LOG=info` on the function for more detail.

| Log message | Fix |
|---|---|
| `exec format error` | The build and the function's architecture don't match. Rebuild and upload again |
| `GMAIL_... not set` | Add the missing environment variable |
| `SSM: failed to ... AccessDeniedException` | Check the region and account ID in the SSM policy |
| `Google refused the refresh token` | The Gmail refresh token expired or was revoked. Create a new one |
| `Task timed out` | Set the timeout to 60 seconds |

## Switching Back to Polling

To stop using webhooks and switch back to long polling (e.g., for local dev):

```bash
# Remove the webhook
curl -X POST "https://api.telegram.org/bot<TELOXIDE_TOKEN>/deleteWebhook"

# Run locally
cargo run --bin polling
```

## Important Notes

- **Cold starts**: Rust on Lambda has ~16ms cold starts with 128MB memory — effectively instant.
- **Dialogue state**: Uses in-memory storage. In Lambda, each invocation may run in a different container, so multi-step dialogues rely on Lambda container reuse. For high traffic, consider DynamoDB-backed storage.
- **Timeout**: Set the Lambda timeout to 60 seconds. Most links need one request, but a full login waits for an emailed code (the bot stops at 55 seconds).
- **Region**: Deploy to a region close to Telegram's servers (EU West is a good default).
- **Secrets**: For production, use AWS Secrets Manager or SSM Parameter Store instead of Lambda env vars for sensitive values.
- **TLS**: Uses `rustls` instead of `native-tls`/OpenSSL — enables cross-compilation from Windows to Linux without installing OpenSSL headers.
- **reqwest**: Pinned to 0.12.x by teloxide-core 0.13 — do not upgrade to 0.13 until teloxide supports it.

## Cost Estimate

With Rust's minimal memory footprint (128MB) and fast execution (~100ms per invocation):

- **1,000 requests/month**: ~$0.01 (effectively free tier)
- **100,000 requests/month**: ~$0.20
- Lambda Function URLs have no additional cost beyond invocation pricing.

## License

[MIT](LICENSE)
