use std::path::Path;
use std::process::Command;

use crate::error::{AppError, AppResult};

/// High-risk attachment extensions that require an explicit user warning before opening.
const HIGH_RISK_EXTENSIONS: &[&str] = &[
    "exe", "bat", "cmd", "com", "msi", "msp", "ps1", "vbs", "vbe", "sh", "bash", "zsh", "app",
    "dmg", "pkg", "lnk", "scr", "pif", "hta", "jar", "jnlp", "html", "htm", "mht", "mhtml", "svg",
    "js", "mjs", "cjs", "docm", "xlsm", "pptm", "dotm", "xltm", "xlam", "reg", "wsf", "wsh",
];

/// Windows reserved device filenames (case-insensitive, with or without extension).
const WINDOWS_RESERVED_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Creates a directory (and parents) and restricts permissions to `0700` on Unix.
pub fn create_private_dir(path: &Path) -> AppResult<()> {
    std::fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Restricts an existing file's permissions to `0600` (owner read/write only) on Unix.
pub fn restrict_file_permissions(path: &Path) -> AppResult<()> {
    #[cfg(unix)]
    {
        if path.exists() {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

/// Restricts all regular files inside `dir` to `0600` on Unix (e.g. Tantivy segment/meta files).
pub fn restrict_dir_files_permissions(dir: &Path) -> AppResult<()> {
    #[cfg(unix)]
    {
        if dir.is_dir() {
            for entry in std::fs::read_dir(dir)? {
                let entry = entry?;
                let path = entry.path();
                if path.is_file() {
                    restrict_file_permissions(&path)?;
                }
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
    }
    Ok(())
}

/// Strips path traversal sequences, path separators, null bytes, control chars, text direction
/// overrides (which can disguise the extension), and Windows reserved device names from an untrusted attachment filename.
pub fn sanitize_attachment_filename(raw: &str) -> String {
    // Take only the final path segment across both Unix and Windows separators
    let last_segment = raw
        .replace('\0', "")
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .to_string();

    // Strip control characters and Windows-forbidden filename characters
    let mut cleaned: String = last_segment
        .chars()
        .filter(|c| !c.is_control() && !is_direction_control(*c) && !matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'))
        .collect();

    // Trim leading/trailing dots & whitespace, then collapse any embedded traversal markers.
    // Windows drops trailing ones itself, so "a.exe." would be saved as "a.exe".
    let dot_or_space = |c: char| c == '.' || c.is_whitespace();
    cleaned = cleaned.trim_matches(dot_or_space).to_string();
    while cleaned.contains("..") {
        cleaned = cleaned.replace("..", "_");
    }

    if cleaned.is_empty() {
        return "attachment.bin".to_string();
    }

    // Enforce a reasonable max length
    let shorten = |name: String| {
        let short: String = name.chars().take(200).collect();
        short.trim_end_matches(dot_or_space).to_string()
    };
    cleaned = shorten(cleaned);

    // Prefix Windows reserved device names (e.g. CON, NUL.txt), which shortening can produce
    let stem = cleaned.split('.').next().unwrap_or("").trim_end();
    if WINDOWS_RESERVED_NAMES.contains(&stem.to_ascii_uppercase().as_str()) {
        cleaned = shorten(format!("_{cleaned}"));
    }

    cleaned
}

fn is_direction_control(c: char) -> bool {
    matches!(c, '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

/// Tags a saved attachment as coming from the internet, so Windows warns before running it.
/// Best effort: some filesystems don't support the tag.
pub fn mark_as_downloaded(path: &Path) {
    #[cfg(windows)]
    {
        let mut stream = path.as_os_str().to_owned();
        stream.push(":Zone.Identifier");
        let _ = std::fs::write(stream, "[ZoneTransfer]\r\nZoneId=3\r\n");
    }
    #[cfg(not(windows))]
    {
        let _ = path;
    }
}

/// Returns true if the filename has a high-risk executable, script, HTML/SVG, or macro extension.
pub fn is_high_risk_attachment(filename: &str) -> bool {
    let sanitized = sanitize_attachment_filename(filename);
    match Path::new(&sanitized)
        .extension()
        .and_then(|e| e.to_str())
    {
        Some(ext) => HIGH_RISK_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()),
        None => false,
    }
}

/// Validates an external URL before opening in the user's system browser.
/// Strictly permits ONLY `http://`, `https://`, and `mailto:` schemes.
pub fn validate_external_url(raw: &str) -> AppResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::InvalidInput("URL cannot be empty".to_string()));
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err(AppError::InvalidInput(
            "URL contains forbidden control characters".to_string(),
        ));
    }

    let lower = trimmed.to_ascii_lowercase();
    let allowed = lower.starts_with("https://")
        || lower.starts_with("http://")
        || lower.starts_with("mailto:");

    if !allowed {
        return Err(AppError::InvalidInput(
            "Blocked disallowed URL scheme: only http://, https://, and mailto: are permitted"
                .to_string(),
        ));
    }

    // For http/https ensure a non-empty host exists
    if lower.starts_with("https://") || lower.starts_with("http://") {
        let after_scheme = trimmed
            .split_once("://")
            .map(|(_, rest)| rest)
            .unwrap_or("");
        let host_part = after_scheme
            .split(['/', '?', '#'])
            .next()
            .unwrap_or("")
            .trim();
        if host_part.is_empty() {
            return Err(AppError::InvalidInput("URL is missing a host".to_string()));
        }
    }

    Ok(trimmed.to_string())
}

/// Opens a validated external URL in the user's default system browser without shell interpolation.
pub fn open_in_system_browser(raw_url: &str) -> AppResult<()> {
    let url = validate_external_url(raw_url)?;

    #[cfg(target_os = "linux")]
    let status = Command::new("xdg-open").arg(&url).status();

    #[cfg(target_os = "macos")]
    let status = Command::new("open").arg(&url).status();

    #[cfg(target_os = "windows")]
    let status = Command::new("rundll32")
        .args(["url.dll,FileProtocolHandler", &url])
        .status();

    match status {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(AppError::InvalidInput(format!(
            "System browser launcher exited with status: {s}"
        ))),
        Err(e) => Err(AppError::Io(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_traversal_and_reserved_attachment_names() {
        assert_eq!(sanitize_attachment_filename("../../etc/passwd"), "passwd");
        assert_eq!(
            sanitize_attachment_filename(r"..\..\Windows\System32\evil.exe"),
            "evil.exe"
        );
        assert_eq!(sanitize_attachment_filename("CON.txt"), "_CON.txt");
        assert_eq!(sanitize_attachment_filename("nul"), "_nul");
        assert_eq!(sanitize_attachment_filename("foo\0bar.pdf"), "foobar.pdf");
        assert_eq!(sanitize_attachment_filename("..."), "attachment.bin");
        let hidden = format!("CON{}x", " ".repeat(197));
        assert_eq!(sanitize_attachment_filename(&hidden), "_CON");
        for raw in [
            "a.exe. . .".to_string(),
            ". .a.exe".to_string(),
            format!("{}.exe x", "a".repeat(195)),
        ] {
            let name = sanitize_attachment_filename(&raw);
            assert!(name.ends_with("a.exe"), "{name}");
            assert!(is_high_risk_attachment(&raw));
        }

        // Sanitizing again changes nothing, so every check sees the same name.
        let (long, spaces) = ("a".repeat(194), " ".repeat(194));
        let pieces = [".", " ", "_", "/", ":", "CON", "exe", &long, &spaces];
        for n in 0..pieces.len().pow(5) {
            let raw: String = (0..5).map(|i| pieces[n / pieces.len().pow(i) % pieces.len()]).collect();
            let name = sanitize_attachment_filename(&raw);
            assert_eq!(sanitize_attachment_filename(&name), name, "from {raw:?}");
        }
        assert_eq!(sanitize_attachment_filename("Q4-Report.pdf"), "Q4-Report.pdf");
    }

    #[test]
    fn flags_high_risk_attachment_extensions() {
        assert!(is_high_risk_attachment("invoice.exe"));
        assert!(is_high_risk_attachment("payload.SVG"));
        assert!(is_high_risk_attachment("macro.xlsm"));
        assert!(is_high_risk_attachment("login.html"));
        assert!(is_high_risk_attachment("script.sh"));
        assert!(!is_high_risk_attachment("statement.pdf"));
        assert!(!is_high_risk_attachment("diagram.png"));
    }

    #[test]
    fn validates_external_url_schemes_strictly() {
        assert!(validate_external_url("https://acutis.dev/docs").is_ok());
        assert!(validate_external_url("http://example.com").is_ok());
        assert!(validate_external_url("mailto:alex@acutis.dev").is_ok());

        assert!(validate_external_url("javascript:alert(1)").is_err());
        assert!(validate_external_url("file:///etc/passwd").is_err());
        assert!(validate_external_url("data:text/html,<script>alert(1)</script>").is_err());
        assert!(validate_external_url("https://").is_err());
        assert!(validate_external_url("https://example.com/\nfoo").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn enforces_0700_dir_and_0600_file_permissions() {
        use std::os::unix::fs::PermissionsExt;
        use tempfile::TempDir;

        let tmp = TempDir::new().unwrap();
        let private_dir = tmp.path().join("private_data");
        create_private_dir(&private_dir).unwrap();
        let dir_mode = std::fs::metadata(&private_dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);

        let file_path = private_dir.join("secret.db");
        std::fs::write(&file_path, b"sqlite").unwrap();
        restrict_file_permissions(&file_path).unwrap();
        let file_mode = std::fs::metadata(&file_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(file_mode, 0o600);
    }
}
