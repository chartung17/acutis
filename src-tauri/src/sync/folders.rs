//! Maps server mailboxes to Acutis folders: roles, display names, and namespace prefixes.

use base64::alphabet;
use base64::engine::{general_purpose::NO_PAD, GeneralPurpose};
use base64::Engine;

/// A mailbox as reported by `LIST`.
#[derive(Debug, Clone)]
pub struct RemoteMailbox {
    /// Exact server name (modified UTF-7), used in commands.
    pub path: String,
    pub delimiter: Option<String>,
    pub selectable: bool,
    /// Role from a special-use attribute such as `\Sent`.
    pub special_use: Option<&'static str>,
}

/// A folder to show in the sidebar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderPlan {
    pub path: String,
    pub name: String,
    pub role: String,
    pub exists_remote: bool,
    /// Gmail label whose messages this folder shows.
    pub label: Option<String>,
    /// `false` for folders that only show messages downloaded from another one.
    pub is_synced: bool,
}

/// Roles the app needs a folder for even if the server has none yet.
const REQUIRED: &[(&str, &str)] = &[
    ("drafts", "Drafts"),
    ("sent", "Sent"),
    ("archive", "Archive"),
    ("trash", "Trash"),
];

fn role_from_name(leaf: &str) -> Option<&'static str> {
    match leaf.to_lowercase().as_str() {
        "sent" | "sent items" | "sent messages" | "sent mail" => Some("sent"),
        "drafts" | "draft" => Some("drafts"),
        "trash" | "deleted items" | "deleted messages" | "bin" => Some("trash"),
        "spam" | "junk" | "junk e-mail" | "junk email" | "junk mail" | "bulk mail" => Some("spam"),
        "archive" | "archives" => Some("archive"),
        _ => None,
    }
}

/// Some servers keep every folder beneath the inbox ("INBOX.Sent"). New folders must follow suit.
fn personal_prefix(mailboxes: &[RemoteMailbox]) -> String {
    let mut others = mailboxes
        .iter()
        .filter(|m| !m.path.eq_ignore_ascii_case("INBOX"))
        .peekable();
    if others.peek().is_none() {
        return String::new();
    }
    let mut prefix = String::new();
    for m in others {
        let Some(delim) = m.delimiter.as_deref().filter(|d| !d.is_empty()) else {
            return String::new();
        };
        let candidate_len = "INBOX".len() + delim.len();
        match m.path.get(..candidate_len) {
            // `get`, as the name could have a longer character there.
            Some(p)
                if p.ends_with(delim)
                    && p.get(.."INBOX".len()).is_some_and(|i| i.eq_ignore_ascii_case("INBOX")) =>
            {
                prefix = p.to_string();
            }
            _ => return String::new(),
        }
    }
    prefix
}

pub fn plan_folders(mailboxes: &[RemoteMailbox]) -> Vec<FolderPlan> {
    let prefix = personal_prefix(mailboxes);
    let usable: Vec<&RemoteMailbox> = mailboxes
        .iter()
        // "All" and "Flagged" are virtual views that would duplicate every message.
        .filter(|m| m.selectable && !matches!(m.special_use, Some("all" | "flagged" | "important")))
        .collect();

    let mut taken: Vec<&'static str> = usable.iter().filter_map(|m| m.special_use).collect();
    let mut assigned: Vec<&'static str> = Vec::new();
    let mut plans = Vec::new();

    for m in &usable {
        let relative = m.path.strip_prefix(prefix.as_str()).unwrap_or(&m.path);
        let delim = m.delimiter.as_deref().filter(|d| !d.is_empty());
        let segments: Vec<String> = match delim {
            Some(d) => relative.split(d).map(decode_utf7).collect(),
            None => vec![decode_utf7(relative)],
        };
        let is_inbox = m.path.eq_ignore_ascii_case("INBOX");

        let role = if is_inbox {
            Some("inbox")
        } else if let Some(role) = m.special_use {
            Some(role)
        } else if segments.len() == 1 {
            role_from_name(&segments[0]).filter(|r| !taken.contains(r))
        } else {
            None
        };
        // Only one folder may hold each role.
        let role = role.filter(|r| !assigned.contains(r));
        if let Some(r) = role {
            assigned.push(r);
            taken.push(r);
        }

        plans.push(FolderPlan {
            path: m.path.clone(),
            name: if is_inbox {
                "Inbox".to_string()
            } else {
                segments.join("/")
            },
            role: role.unwrap_or("custom").to_string(),
            exists_remote: true,
            label: None,
            is_synced: true,
        });
    }

    for (role, name) in REQUIRED {
        if assigned.contains(role) {
            continue;
        }
        let base = *name;
        let mut name = base.to_string();
        for n in 2.. {
            let path = format!("{prefix}{name}");
            match plans.iter_mut().find(|p| p.path.eq_ignore_ascii_case(&path)) {
                Some(existing) if existing.role == "custom" => {
                    existing.role = role.to_string();
                    break;
                }
                // The server uses this name for something else.
                Some(_) => name = format!("{base} {n}"),
                None => {
                    plans.push(FolderPlan {
                        path,
                        name,
                        role: role.to_string(),
                        exists_remote: false,
                        label: None,
                        is_synced: true,
                    });
                    break;
                }
            }
        }
    }
    plans
}

/// Gmail lists every label as a folder, so a message shows up once per label plus once in "All
/// Mail". Downloading only All Mail, Spam and Trash gets each message exactly once; the other
/// folders become views of labels.
///
/// Returns `None` if All Mail or Trash is hidden from IMAP in the Gmail settings, since archiving
/// and deleting need them.
pub fn plan_gmail_folders(mailboxes: &[RemoteMailbox]) -> Option<Vec<FolderPlan>> {
    let shown = |special: &str| {
        mailboxes
            .iter()
            .any(|m| m.selectable && m.special_use == Some(special))
    };
    if !shown("all") || !shown("trash") {
        return None;
    }
    let mailboxes: Vec<RemoteMailbox> = mailboxes
        .iter()
        .cloned()
        .map(|mut m| {
            if m.special_use == Some("all") {
                m.special_use = Some("archive");
            }
            m
        })
        .collect();
    let mut plans = plan_folders(&mailboxes);
    for plan in &mut plans {
        // A user's label can be named like a hidden system folder, such as "Junk".
        let is_label = plan.role != "inbox"
            && mailboxes
                .iter()
                .any(|m| m.path == plan.path && m.special_use.is_none());
        if is_label {
            plan.role = "custom".to_string();
        }
        match plan.role.as_str() {
            "archive" => plan.name = "Archive".to_string(),
            "inbox" => plan.is_synced = false,
            "sent" => {
                plan.label = Some("\\Sent".to_string());
                plan.is_synced = false;
            }
            "custom" => {
                plan.role = "label".to_string();
                plan.label = Some(plan.path.clone());
                plan.is_synced = false;
            }
            _ => {}
        }
        // "[Gmail]/Trash", or "[Google Mail]/Trash" in some countries.
        if plan.role != "label" && plan.path.starts_with("[G") {
            if let Some((_, leaf)) = plan.name.split_once('/') {
                plan.name = leaf.to_string();
            }
        }
    }
    Some(plans)
}

/// Decodes RFC 3501 modified UTF-7. Invalid input is returned unchanged.
pub fn decode_utf7(raw: &str) -> String {
    let engine = GeneralPurpose::new(&alphabet::IMAP_MUTF7, NO_PAD);
    let mut out = String::new();
    let mut rest = raw;
    while let Some(start) = rest.find('&') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let Some(end) = after.find('-') else {
            return raw.to_string();
        };
        let encoded = &after[..end];
        if encoded.is_empty() {
            out.push('&');
        } else {
            let Ok(bytes) = engine.decode(encoded) else {
                return raw.to_string();
            };
            let units: Vec<u16> = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_be_bytes(*c))
                .collect();
            let Ok(text) = String::from_utf16(&units) else {
                return raw.to_string();
            };
            out.push_str(&text);
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mailbox(path: &str, delim: &str, special_use: Option<&'static str>) -> RemoteMailbox {
        RemoteMailbox {
            path: path.to_string(),
            delimiter: Some(delim.to_string()),
            selectable: true,
            special_use,
        }
    }

    fn role<'a>(plans: &'a [FolderPlan], role: &str) -> &'a FolderPlan {
        let mut found = plans.iter().filter(|p| p.role == role);
        let plan = found.next().unwrap();
        assert!(found.next().is_none(), "{role} must be unique");
        plan
    }

    #[test]
    fn special_use_wins_over_names_and_virtual_folders_are_skipped() {
        let plans = plan_folders(&[
            mailbox("INBOX", "/", None),
            mailbox("Sent", "/", None),
            mailbox("Sent Items", "/", Some("sent")),
            mailbox("Everything", "/", Some("all")),
            mailbox("Work/Sent", "/", None),
        ]);
        assert_eq!(role(&plans, "sent").path, "Sent Items");
        assert!(plans.iter().all(|p| p.path != "Everything"));
        assert_eq!(
            plans.iter().find(|p| p.path == "Work/Sent").unwrap().role,
            "custom"
        );
        assert!(!role(&plans, "trash").exists_remote);
    }

    #[test]
    fn names_with_accents_are_no_problem() {
        // The fifth byte is in the middle of a character.
        let plans = plan_folders(&[mailbox("INBOX", "/", None), mailbox("Caff\u{e9}/", "/", None)]);
        assert!(plans.iter().any(|p| p.path == "Caff\u{e9}/"));
    }

    #[test]
    fn placeholders_follow_the_inbox_namespace() {
        let plans = plan_folders(&[
            mailbox("INBOX", ".", None),
            mailbox("INBOX.Trash", ".", None),
            mailbox("INBOX.Projects.2026", ".", None),
        ]);
        assert_eq!(role(&plans, "trash").name, "Trash");
        assert_eq!(role(&plans, "archive").path, "INBOX.Archive");
        assert!(plans.iter().any(|p| p.name == "Projects/2026"));
    }

    #[test]
    fn gmail_labels_are_views_of_all_mail() {
        let list = [
            mailbox("INBOX", "/", None),
            mailbox("Archive", "/", None),
            mailbox("Junk", "/", None),
            mailbox("Work/R&-D", "/", None),
            mailbox("[Gmail]/All Mail", "/", Some("all")),
            mailbox("[Gmail]/Drafts", "/", Some("drafts")),
            mailbox("[Gmail]/Important", "/", Some("important")),
            mailbox("[Gmail]/Sent Mail", "/", Some("sent")),
            mailbox("[Gmail]/Starred", "/", Some("flagged")),
            mailbox("[Gmail]/Trash", "/", Some("trash")),
        ];
        let plans = plan_gmail_folders(&list).unwrap();
        let synced: Vec<&str> = plans
            .iter()
            .filter(|p| p.is_synced && p.role != "drafts")
            .map(|p| p.path.as_str())
            .collect();
        assert_eq!(synced, ["[Gmail]/All Mail", "[Gmail]/Trash"]);
        assert_eq!(role(&plans, "sent").name, "Sent Mail");
        assert_eq!(role(&plans, "sent").label.as_deref(), Some("\\Sent"));
        let label = plans.iter().find(|p| p.name == "Work/R&D").unwrap();
        assert_eq!(label.label.as_deref(), Some("Work/R&-D"));
        // A user's own "Archive" label doesn't replace the real thing.
        assert_eq!(role(&plans, "archive").path, "[Gmail]/All Mail");
        assert_eq!(plans.len(), 8);

        assert!(plan_gmail_folders(&list[..4]).is_none());
    }

    #[test]
    fn roles_given_by_the_server_are_never_replaced() {
        let plans = plan_folders(&[
            mailbox("INBOX", "/", None),
            mailbox("Sent", "/", Some("drafts")),
        ]);
        assert_eq!(role(&plans, "drafts").path, "Sent");
        assert_eq!(role(&plans, "sent").path, "Sent 2");
        assert!(!role(&plans, "sent").exists_remote);
    }

    #[test]
    fn decodes_modified_utf7() {
        assert_eq!(decode_utf7("Entw&APw-rfe"), "Entwürfe");
        assert_eq!(decode_utf7("R&-D"), "R&D");
        assert_eq!(decode_utf7("&U,BTFw-"), "台北");
        assert_eq!(decode_utf7("broken &abc"), "broken &abc");
    }
}
