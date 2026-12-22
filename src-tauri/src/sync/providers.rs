//! Known server settings for common mail providers.

use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerSettings {
    pub provider: String,
    pub imap_host: String,
    pub imap_port: u16,
    pub imap_security: String,
    pub smtp_host: String,
    pub smtp_port: u16,
    pub smtp_security: String,
    /// `true` when these come from the built-in list rather than a guess from the domain.
    pub is_known: bool,
    pub hint: Option<String>,
}

const APP_PASSWORD: &str =
    "This provider needs an app password. Create one in your account's security settings.";

/// Gmail's servers, which also handle custom domains hosted by Google.
pub fn gmail() -> ServerSettings {
    ServerSettings {
        provider: "gmail".to_string(),
        imap_host: "imap.gmail.com".to_string(),
        imap_port: 993,
        imap_security: "tls".to_string(),
        smtp_host: "smtp.gmail.com".to_string(),
        smtp_port: 465,
        smtp_security: "tls".to_string(),
        is_known: true,
        hint: Some(
            "Gmail needs an app password, which requires 2-Step Verification. Create one at myaccount.google.com/apppasswords."
                .to_string(),
        ),
    }
}

/// Suggests settings for an address. Works offline: the address is never sent anywhere.
pub fn suggest(email: &str) -> Option<ServerSettings> {
    let (local, domain) = email.trim().rsplit_once('@')?;
    let domain = domain.to_lowercase();
    if local.is_empty() || !domain.contains('.') || domain.contains(char::is_whitespace) {
        return None;
    }

    let known = |provider: &str, imap: &str, smtp: &str, port: u16, hint: Option<&str>| {
        Some(ServerSettings {
            provider: provider.to_string(),
            imap_host: imap.to_string(),
            imap_port: 993,
            imap_security: "tls".to_string(),
            smtp_host: smtp.to_string(),
            smtp_port: port,
            smtp_security: if port == 465 { "tls" } else { "starttls" }.to_string(),
            is_known: true,
            hint: hint.map(str::to_string),
        })
    };

    match domain.as_str() {
        "gmail.com" | "googlemail.com" => Some(gmail()),
        "fastmail.com" | "fastmail.fm" => known(
            "imap",
            "imap.fastmail.com",
            "smtp.fastmail.com",
            465,
            Some(APP_PASSWORD),
        ),
        "icloud.com" | "me.com" | "mac.com" => known(
            "imap",
            "imap.mail.me.com",
            "smtp.mail.me.com",
            587,
            Some(APP_PASSWORD),
        ),
        "yahoo.com" | "ymail.com" | "rocketmail.com" => known(
            "imap",
            "imap.mail.yahoo.com",
            "smtp.mail.yahoo.com",
            465,
            Some(APP_PASSWORD),
        ),
        "aol.com" => known(
            "imap",
            "imap.aol.com",
            "smtp.aol.com",
            465,
            Some(APP_PASSWORD),
        ),
        "outlook.com" | "hotmail.com" | "live.com" | "msn.com" => known(
            "imap",
            "outlook.office365.com",
            "smtp-mail.outlook.com",
            587,
            Some("Microsoft no longer accepts passwords from mail apps, so signing in will probably fail."),
        ),
        _ => Some(ServerSettings {
            provider: "imap".to_string(),
            imap_host: format!("imap.{domain}"),
            imap_port: 993,
            imap_security: "tls".to_string(),
            smtp_host: format!("smtp.{domain}"),
            smtp_port: 465,
            smtp_security: "tls".to_string(),
            is_known: false,
            hint: None,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggests_known_and_guessed_settings() {
        let gmail = suggest(" Someone@Gmail.com ").unwrap();
        assert_eq!(gmail.imap_host, "imap.gmail.com");
        assert!(gmail.is_known);

        let guess = suggest("me@example.org").unwrap();
        assert_eq!(guess.imap_host, "imap.example.org");
        assert!(!guess.is_known);

        for bad in ["", "me", "me@", "@example.org", "me@localhost", "me@exa mple.org"] {
            assert!(suggest(bad).is_none(), "{bad}");
        }
    }
}
