/// Checks the Isracard login from this computer. Never prints passwords, tokens or codes.
///
///   cargo run --bin check_login -- mail    reads recent code emails, no login
///   cargo run --bin check_login            real login: Isracard sends one code
///
use isracard_payment::load_isracard_client;
use isracard_payment::session::SessionStore;

fn lifetime(seconds: Option<i64>) -> String {
    match seconds {
        Some(s) => format!("{s}s (~{:.1}h)", s as f64 / 3600.0),
        None => "unknown (token has no readable expiry)".to_string(),
    }
}

#[tokio::main]
async fn main() -> Result<(), String> {
    dotenvy::dotenv().ok();
    if std::env::var_os("RUST_LOG").is_none() {
        std::env::set_var("RUST_LOG", "isracard_payment=debug");
    }
    pretty_env_logger::init();
    let client = load_isracard_client(SessionStore::local());

    if std::env::args().nth(1).as_deref() == Some("mail") {
        let ids = client.gmail().message_ids().await?;
        println!("Gmail OK, {} Isracard email(s) in the last day", ids.len());
        for (i, id) in ids.iter().enumerate() {
            let found = client.gmail().read_code(id, 6).await?.is_some();
            println!("  #{}: 6-digit code {}", i + 1, if found { "found" } else { "NOT found" });
        }
        return Ok(());
    }

    let report = client.check_login().await?;
    println!("Login OK, token lifetime: {}", lifetime(report.login_lifetime));
    match report.refresh_lifetime {
        Ok(s) => println!("Refresh OK, new token lifetime: {}", lifetime(s)),
        Err(e) => println!("Refresh FAILED: {e}"),
    }
    Ok(())
}
