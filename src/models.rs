use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// Predefined product names offered as one-tap templates, in keyboard order.
/// Sent to the Isracard API verbatim as `product_name`, so entries must stay ASCII.
pub const PRODUCT_TEMPLATES: &[&str] = &[
    "Hours",
    "Light",
    "Basic",
    "Visa",
    "Economy",
    "Family",
    "Services",
    "Notification BL",
    "Transaction sup",
    "Driver's license",
    "Passport renewal sup",
    "Infant registration sup",
    "Utility bill reg. sup",
    "Cert. of no criminal record",
    "Military service sup abroad",
];

/// Buttons per keyboard row, consumed in order from [`PRODUCT_TEMPLATES`].
/// Short names share a row; long ones get their own so Telegram doesn't truncate them.
pub const TEMPLATE_ROW_SIZES: &[usize] = &[4, 3, 2, 1, 1, 1, 1, 1, 1];

// Every template must land on exactly one row — a mismatch is a compile error.
const _: () = {
    let mut total = 0;
    let mut i = 0;
    while i < TEMPLATE_ROW_SIZES.len() {
        total += TEMPLATE_ROW_SIZES[i];
        i += 1;
    }
    assert!(
        total == PRODUCT_TEMPLATES.len(),
        "TEMPLATE_ROW_SIZES must sum to PRODUCT_TEMPLATES.len()"
    );
};

#[derive(Clone, Debug, PartialEq)]
pub enum Currency {
    ILS,
    USD,
    EUR,
}

impl fmt::Display for Currency {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Currency::ILS => write!(f, "ILS"),
            Currency::USD => write!(f, "USD"),
            Currency::EUR => write!(f, "EUR"),
        }
    }
}

impl Currency {
    pub fn symbol(&self) -> &'static str {
        match self {
            Currency::ILS => "₪",
            Currency::USD => "$",
            Currency::EUR => "€",
        }
    }

    pub fn flag(&self) -> &'static str {
        match self {
            Currency::ILS => "🇮🇱",
            Currency::USD => "🇺🇸",
            Currency::EUR => "🇪🇺",
        }
    }
}

impl FromStr for Currency {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "ILS" => Ok(Currency::ILS),
            "USD" => Ok(Currency::USD),
            "EUR" => Ok(Currency::EUR),
            other => Err(format!("Unknown currency: {other}")),
        }
    }
}

// --- Auth ---

#[derive(Serialize)]
pub struct AuthRequest {
    pub captcha: Option<String>,
    pub email: String,
    #[serde(rename = "passwordOpen")]
    pub password_open: String,
}

/// Every Isracard response wraps its data in `payload`. Any of them may also carry a
/// replacement session token next to it.
#[derive(Deserialize)]
pub struct Envelope<T> {
    pub payload: Option<T>,
    pub token: Option<String>,
}

impl<T> Envelope<T> {
    pub fn payload(self) -> Result<T, String> {
        self.payload
            .ok_or_else(|| "Isracard response has no payload".to_string())
    }
}

/// `/auth` returns `loginStep` when a code is required, `token` otherwise.
/// `/auth/login-code/verify` returns `token`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthPayload {
    pub token: Option<String>,
    pub login_step: Option<LoginStep>,
}

#[derive(Deserialize)]
pub struct LoginStep {
    pub token: String,
}

#[derive(Deserialize)]
pub struct ContactsPayload {
    pub contacts: Vec<Contact>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Contact {
    /// Echoed back as received; its type is not documented.
    pub contact_id: serde_json::Value,
    pub channel: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SendCodePayload {
    #[serde(default = "default_code_length")]
    pub code_length: usize,
}

fn default_code_length() -> usize {
    6
}

// --- Sales ---

#[derive(Serialize)]
pub struct CreateSaleRequest {
    pub currency: String,
    pub installments: u32,
    pub payment_method: String,
    #[serde(rename = "paymentType")]
    pub payment_type: String,
    pub price: u32,
    pub product_name: String,
}

#[derive(Deserialize)]
pub struct SalePayload {
    pub sale_url: String,
}
