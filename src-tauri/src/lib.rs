pub mod commands;
pub mod credentials;
pub mod db;
pub mod error;
pub mod models;
pub mod notifier;
pub mod search;
pub mod security;
pub mod shell;
pub mod sync;
pub mod updates;

use std::path::{Path, PathBuf};
use std::sync::Arc;

#[cfg(target_os = "macos")]
use tauri::RunEvent;
use tauri::{Emitter, Manager, WindowEvent};
use tracing::{info, warn};

use crate::credentials::KeychainStore;
use crate::db::{settings, Database};
use crate::error::{AppError, AppResult};
use crate::notifier::Notifier;
use crate::search::indexer::spawn_indexer_worker;
use crate::search::SearchEngine;
use crate::shell::Shell;
use crate::sync::{EventSink, SyncEvent, SyncManager};
use crate::updates::Updates;

pub struct AppState {
    pub db: Database,
    pub search: SearchEngine,
    pub mutation_lock: std::sync::Arc<tokio::sync::Mutex<()>>,
    /// `Err` holds the reason live mail is unavailable; stored mail still works without it.
    pub sync: Result<SyncManager, String>,
}

impl AppState {
    pub fn sync(&self) -> AppResult<&SyncManager> {
        self.sync
            .as_ref()
            .map_err(|reason| AppError::Network(reason.clone()))
    }
}

fn open_storage(data_dir: &Path) -> AppResult<(Database, SearchEngine)> {
    security::create_private_dir(data_dir)?;
    let db = Database::open(&data_dir.join("acutis.db"))?;
    let search = SearchEngine::open(&data_dir.join("tantivy_index"))?;

    // Reconcile if Tantivy index directory was recreated/empty while SQLite holds indexed mail
    let conn = db.conn()?;
    let indexed_in_sqlite: i64 = conn.query_row(
        "SELECT COUNT(*) FROM messages WHERE is_deleted = 0 AND needs_index = 0",
        [],
        |r| r.get(0),
    )?;
    if indexed_in_sqlite > 0 && search.reader.searcher().num_docs() == 0 {
        info!(
            indexed_in_sqlite,
            "Tantivy index is empty while SQLite has acknowledged rows; scheduling full rebuild"
        );
        conn.execute(
            "UPDATE messages SET needs_index = 1 WHERE is_deleted = 0",
            [],
        )?;
    }
    drop(conn);
    Ok((db, search))
}

fn start_sync(
    app: tauri::AppHandle,
    db: &Database,
    search: &SearchEngine,
) -> AppResult<SyncManager> {
    let notifier = Notifier::new(app.clone());
    let events: EventSink = Arc::new(move |event| {
        let result = match event {
            SyncEvent::Status(status) => app.emit("sync-status", status),
            SyncEvent::MailChanged { account_id } => app.emit("mail-changed", account_id),
            SyncEvent::MailArrived { message_ids } => {
                notifier.mail_arrived(message_ids);
                Ok(())
            }
        };
        if let Err(e) = result {
            warn!(error = %e, "could not notify the window");
        }
    });
    let manager = SyncManager::new(
        db.clone(),
        search.clone(),
        Arc::new(KeychainStore),
        sync::net::TlsSettings::new(Vec::new())?,
        sync::oauth::GoogleClient::configured(),
        events,
    );
    manager.start_all()?;
    Ok(manager)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "acutis_mail=info".into()),
        )
        .init();
    // Libraries bring in several TLS providers, and the updater relies on a default.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

    let builder = tauri::Builder::default();
    #[cfg(target_os = "macos")]
    let builder = builder.menu(shell::menu_bar);
    builder
        // Must come first, so that a second instance ends before it touches the mail database.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            shell::show_window(app);
        }))
        // Only used from Rust: the capabilities grant the web view no access to these.
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec![shell::HIDDEN_FLAG]),
        ))
        .setup(|app| {
            let data_dir = app
                .path()
                .app_data_dir()
                .unwrap_or_else(|_| PathBuf::from(".acutis-data"));

            let (db, search) = open_storage(&data_dir)?;
            spawn_indexer_worker(db.clone(), search.clone());
            search.notify_indexer();

            let (settings, show_anyway) = {
                let conn = db.conn()?;
                let show = settings::flag(&conn, settings::SHOW_NEXT_START, false)?;
                if show {
                    settings::set_flag(&conn, settings::SHOW_NEXT_START, false)?;
                }
                (settings::load(&conn)?, show)
            };
            let has_tray = shell::build_tray(app.handle());
            app.manage(Shell::new(settings, has_tray));
            app.manage(Updates::default());
            notifier::open_on_click(app.handle());

            let sync = start_sync(app.handle().clone(), &db, &search).map_err(|e| {
                warn!(error = %e, "live mail is unavailable");
                e.to_string()
            });
            app.manage(AppState {
                db,
                search,
                mutation_lock: Arc::new(tokio::sync::Mutex::new(())),
                sync,
            });
            updates::start(app.handle());
            let start_hidden =
                has_tray && !show_anyway && std::env::args().any(|a| a == shell::HIDDEN_FLAG);
            if !start_hidden {
                shell::show_window(app.handle());
            }
            Ok(())
        })
        .on_menu_event(shell::on_menu_event)
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                shell::close_window(window.app_handle());
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::accounts::list_accounts,
            commands::accounts::list_folders,
            commands::messages::list_messages,
            commands::messages::get_message_detail,
            commands::messages::get_thread_messages,
            commands::messages::set_messages_read,
            commands::messages::set_thread_read,
            commands::messages::set_messages_starred,
            commands::messages::archive_messages,
            commands::messages::delete_messages,
            commands::messages::seed_mock_messages,
            commands::messages::get_index_status,
            commands::search::search_messages,
            commands::drafts::save_draft,
            commands::drafts::list_drafts,
            commands::drafts::delete_draft,
            commands::drafts::set_open_drafts,
            commands::drafts::send_draft,
            commands::drafts::add_draft_attachment,
            commands::drafts::remove_draft_attachment,
            commands::drafts::attach_from_message,
            commands::drafts::autocomplete_addresses,
            commands::security::open_external_url,
            commands::sync::suggest_server_settings,
            commands::sync::add_account,
            commands::sync::google_sign_in_available,
            commands::sync::sign_in_with_google,
            commands::sync::cancel_google_sign_in,
            commands::sync::update_account_password,
            commands::sync::remove_account,
            commands::sync::remove_demo_data,
            commands::sync::sync_now,
            commands::sync::get_sync_statuses,
            commands::sync::load_full_message,
            commands::sync::save_attachment,
            commands::settings::get_settings,
            commands::settings::change_setting,
            commands::settings::set_start_at_login,
            commands::settings::drafts_saved,
            commands::updates::get_update_status,
            commands::updates::check_for_update,
            commands::updates::download_update,
            commands::updates::install_update,
        ])
        .build(tauri::generate_context!())
        .expect("error while starting Acutis Mail")
        .run(|_app, _event| {
            // Clicking the Dock icon.
            #[cfg(target_os = "macos")]
            if let RunEvent::Reopen { .. } = _event {
                shell::show_window(_app);
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::draft_files::DraftFile;
    use crate::db::{draft_files, queries, seed};
    use crate::models::{MessageListQuery, SearchQueryRequest, SortColumn, SortDirection, SortKey};
    use crate::search::indexer::drain_all_pending;
    use crate::search::query::execute_search;
    use tempfile::TempDir;

    fn setup_test_env(seed_count: usize) -> (TempDir, Database, SearchEngine) {
        let dir = TempDir::new().unwrap();
        let db = Database::open(&dir.path().join("test.db")).unwrap();
        let search = SearchEngine::open(&dir.path().join("index")).unwrap();
        {
            let mut conn = db.conn().unwrap();
            seed::seed_messages(&mut conn, seed_count).unwrap();
        }
        let indexed = drain_all_pending(&db, &search).unwrap();
        assert_eq!(indexed, seed_count);
        (dir, db, search)
    }

    #[test]
    fn sqlite_wal_mode_and_crash_safe_indexing() {
        let (_dir, db, _search) = setup_test_env(150);
        let conn = db.conn().unwrap();

        let mode: String = conn
            .query_row("PRAGMA journal_mode;", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode.to_lowercase(), "wal");

        let status = queries::get_index_status(&conn).unwrap();
        assert_eq!(status.total_messages, 150);
        assert_eq!(status.pending_index, 0);
        assert_eq!(status.indexed_messages, 150);
    }

    #[test]
    fn sample_data_leaves_live_accounts_and_deleted_ids_alone() {
        let (_dir, db, search) = setup_test_env(20);
        let mut conn = db.conn().unwrap();
        let max = |conn: &rusqlite::Connection, column: &str| -> i64 {
            let sql = format!("SELECT {column}(id) FROM messages");
            conn.query_row(&sql, [], |r| r.get(0)).unwrap()
        };
        let last = max(&conn, "MAX");
        // The user removes the samples and adds a real account with a sample's address.
        conn.execute("DELETE FROM accounts", []).unwrap();
        conn.execute(
            "INSERT INTO accounts (email, display_name, provider, imap_host, imap_port,
                smtp_host, smtp_port, auth_type, is_enabled, is_demo, created_at, updated_at)
             VALUES ('alex@acutis.dev', 'Me', 'imap', 'h', 993, 'h', 465, 'password', 1, 0, 0, 0)",
            [],
        )
        .unwrap();
        seed::seed_messages(&mut conn, 20).unwrap();
        assert!(max(&conn, "MIN") > last, "ids were reused");
        let in_live_account: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM messages m JOIN accounts a ON a.id = m.account_id
                 WHERE a.is_demo = 0",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(in_live_account, 0);
        drop(conn);
        assert_eq!(drain_all_pending(&db, &search).unwrap(), 20);
    }

    #[test]
    fn concurrent_writers_get_distinct_message_ids() {
        let (_dir, db, _search) = setup_test_env(1);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    for _ in 0..10 {
                        seed::seed_messages(&mut db.conn().unwrap(), 5).unwrap();
                    }
                });
            }
        });
        let conn = db.conn().unwrap();
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 201);
    }

    #[test]
    fn fuzzy_search_and_two_step_mutable_filtering() {
        let (_dir, db, search) = setup_test_env(300);

        // 1. Typo-tolerant fuzzy search ("infrastructre" -> "Infrastructure")
        let res = execute_search(
            &db,
            &search,
            &SearchQueryRequest {
                query: "infrastructre".to_string(),
                account_id: None,
                folder_id: None,
                threaded: false,
                sort: vec![],
                limit: 50,
            },
        )
        .unwrap();
        assert!(
            !res.items.is_empty(),
            "Expected fuzzy search to match 'Infrastructure'"
        );
        assert!(
            res.items.iter().any(|m| m.highlighted_snippet.is_some()),
            "Expected highlighted snippets from Tantivy"
        );

        // 2. Mark the first hit as read in SQLite ONLY (Tantivy is never mutated),
        //    and verify `is:unread` immediately excludes it.
        let target_id = res.items[0].id;
        {
            let mut conn = db.conn().unwrap();
            queries::set_messages_read(&mut conn, &[target_id], true).unwrap();
        }

        let unread_res = execute_search(
            &db,
            &search,
            &SearchQueryRequest {
                query: "infrastructre is:unread".to_string(),
                account_id: None,
                folder_id: None,
                threaded: false,
                sort: vec![],
                limit: 50,
            },
        )
        .unwrap();
        assert!(
            unread_res.items.iter().all(|m| m.id != target_id && !m.is_read),
            "Live SQLite is:unread filter must immediately reflect read state without touching Tantivy"
        );
    }

    #[test]
    fn gmail_operators_and_exact_phrase() {
        let (_dir, db, search) = setup_test_env(300);

        let res = execute_search(
            &db,
            &search,
            &SearchQueryRequest {
                query: r#""SQLite WAL" has:attachment"#.to_string(),
                account_id: None,
                folder_id: None,
                threaded: false,
                sort: vec![],
                limit: 50,
            },
        )
        .unwrap();
        assert!(res.items.iter().all(|m| m.has_attachments));

        // Pure SQLite operator query (no Tantivy text terms)
        let unread_att = execute_search(
            &db,
            &search,
            &SearchQueryRequest {
                query: "is:unread has:attachment".to_string(),
                account_id: None,
                folder_id: None,
                threaded: false,
                sort: vec![],
                limit: 50,
            },
        )
        .unwrap();
        assert!(unread_att
            .items
            .iter()
            .all(|m| !m.is_read && m.has_attachments));
    }

    #[test]
    fn threaded_and_multi_column_sorting() {
        let (_dir, db, _search) = setup_test_env(200);
        let conn = db.conn().unwrap();

        let unthreaded = queries::list_messages(
            &conn,
            &MessageListQuery {
                account_id: None,
                folder_id: None,
                folder_role: Some("inbox".to_string()),
                threaded: false,
                sort: vec![],
                limit: 100,
                offset: 0,
            },
        )
        .unwrap();

        let threaded = queries::list_messages(
            &conn,
            &MessageListQuery {
                account_id: None,
                folder_id: None,
                folder_role: Some("inbox".to_string()),
                threaded: true,
                sort: vec![
                    SortKey {
                        column: SortColumn::From,
                        direction: SortDirection::Asc,
                    },
                    SortKey {
                        column: SortColumn::Date,
                        direction: SortDirection::Desc,
                    },
                ],
                limit: 100,
                offset: 0,
            },
        )
        .unwrap();

        assert!(threaded.total <= unthreaded.total);
        // Default sort is unread-first (is_read ASC)
        let mut seen_read = false;
        for item in &unthreaded.items {
            if item.is_read {
                seen_read = true;
            } else {
                assert!(
                    !seen_read,
                    "Default sort must place all unread messages before read messages"
                );
            }
        }
    }

    #[test]
    fn gmail_query_parser_handles_operators_quotes_and_dates() {
        use crate::search::query::parse_gmail_query;

        let parsed = parse_gmail_query(
            r#"from:elena@linear.app to:alex subject:"Q4 Review" "SQLite WAL" has:attachment is:unread before:2026-12-31 after:2026-01-01 urgent"#,
        );
        assert_eq!(parsed.from_terms, vec!["elena@linear.app"]);
        assert_eq!(parsed.to_terms, vec!["alex"]);
        assert_eq!(parsed.subject_terms, vec!["Q4 Review"]);
        assert_eq!(parsed.exact_phrases, vec!["SQLite WAL"]);
        assert_eq!(parsed.free_terms, vec!["urgent"]);
        assert_eq!(parsed.has_attachments, Some(true));
        assert_eq!(parsed.is_read, Some(false));
        assert!(parsed.before_ts.is_some());
        assert!(parsed.after_ts.is_some());
        assert!(parsed.before_ts.unwrap() > parsed.after_ts.unwrap());

        // Invalid date strings are ignored without panicking
        let invalid = parse_gmail_query("before:not-a-date is:starred");
        assert!(invalid.before_ts.is_none());
        assert_eq!(invalid.is_starred, Some(true));
    }

    #[test]
    fn crash_recovery_reindexing_does_not_duplicate_documents() {
        let (_dir, db, search) = setup_test_env(100);

        // Simulate a crash after Tantivy commit but before SQLite flipped needs_index = 0
        {
            let conn = db.conn().unwrap();
            conn.execute("UPDATE messages SET needs_index = 1 WHERE id = 1", [])
                .unwrap();
        }
        let reindexed = drain_all_pending(&db, &search).unwrap();
        assert_eq!(reindexed, 1);

        let res = execute_search(
            &db,
            &search,
            &SearchQueryRequest {
                query: r#""ACUTIS-1""#.to_string(),
                account_id: None,
                folder_id: None,
                threaded: false,
                sort: vec![],
                limit: 20,
            },
        )
        .unwrap();
        let matches_for_1 = res.items.iter().filter(|m| m.id == 1).count();
        assert_eq!(matches_for_1, 1, "Idempotent re-indexing must not duplicate Tantivy hits");
    }

    #[test]
    fn mutations_never_dirty_tantivy_and_delete_moves_to_trash_then_soft_deletes() {
        let (_dir, db, search) = setup_test_env(120);

        let inbox_msg_id: i64 = {
            let conn = db.conn().unwrap();
            conn.query_row(
                "SELECT m.id FROM messages m
                 JOIN folders f ON f.id = m.folder_id
                 WHERE f.role = 'inbox' LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap()
        };

        {
            let mut conn = db.conn().unwrap();
            queries::set_messages_starred(&mut conn, &[inbox_msg_id], true).unwrap();
            queries::archive_messages(&mut conn, &[inbox_msg_id]).unwrap();

            let role: String = conn
                .query_row(
                    "SELECT f.role FROM messages m JOIN folders f ON f.id = m.folder_id WHERE m.id = ?1",
                    [inbox_msg_id],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(role, "archive");

            // First delete (from_trash = false) moves message to Trash; repeating it does NOT skip Trash
            queries::delete_messages(&mut conn, &[inbox_msg_id], false).unwrap();
            queries::delete_messages(&mut conn, &[inbox_msg_id], false).unwrap();
            let (role_after_del, is_deleted): (String, i64) = conn
                .query_row(
                    "SELECT f.role, m.is_deleted FROM messages m JOIN folders f ON f.id = m.folder_id WHERE m.id = ?1",
                    [inbox_msg_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert_eq!(role_after_del, "trash");
            assert_eq!(is_deleted, 0);

            // Explicit delete from Trash (from_trash = true) soft-deletes it
            queries::delete_messages(&mut conn, &[inbox_msg_id], true).unwrap();
            let is_deleted_2: i64 = conn
                .query_row(
                    "SELECT is_deleted FROM messages WHERE id = ?1",
                    [inbox_msg_id],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(is_deleted_2, 1);

            // Mutable operations must NEVER flip needs_index back to 1
            let status = queries::get_index_status(&conn).unwrap();
            assert_eq!(status.pending_index, 0);
        }

        // Two-step search must exclude soft-deleted message even though Tantivy still holds it
        let res = execute_search(
            &db,
            &search,
            &SearchQueryRequest {
                query: format!(r#""ACUTIS-{inbox_msg_id}""#),
                account_id: None,
                folder_id: None,
                threaded: false,
                sort: vec![],
                limit: 20,
            },
        )
        .unwrap();
        assert!(res.items.iter().all(|m| m.id != inbox_msg_id));
    }

    #[test]
    fn account_scoped_search_and_drafts_and_autocomplete() {
        use crate::models::DraftInput;

        let (_dir, db, search) = setup_test_env(150);

        // Account-scoped search only returns messages belonging to account 1
        let scoped = execute_search(
            &db,
            &search,
            &SearchQueryRequest {
                query: "Alex".to_string(),
                account_id: Some(1),
                folder_id: None,
                threaded: false,
                sort: vec![],
                limit: 50,
            },
        )
        .unwrap();
        assert!(!scoped.items.is_empty());
        assert!(scoped.items.iter().all(|m| m.account_id == 1));

        let mut conn = db.conn().unwrap();

        // Drafts insert -> update -> list -> delete
        let created = queries::save_draft(
            &conn,
            &DraftInput {
                id: None,
                account_id: 1,
                reply_to_message_id: None,
                mode: "new".to_string(),
                to_addrs: "elena.rostova@linear.app".to_string(),
                cc_addrs: "".to_string(),
                bcc_addrs: "".to_string(),
                subject: "Draft v1".to_string(),
                body_html: "<p>Hello</p>".to_string(),
                body_text: "Hello".to_string(),
                forward_files_from: Some(5),
            },
        )
        .unwrap();

        let edited = DraftInput {
            id: Some(created.id),
            account_id: 1,
            reply_to_message_id: None,
            mode: "new".to_string(),
            to_addrs: "elena.rostova@linear.app".to_string(),
            cc_addrs: "team@acutis.dev".to_string(),
            bcc_addrs: "".to_string(),
            subject: "Draft v2".to_string(),
            body_html: "<p>Updated</p>".to_string(),
            body_text: "Updated".to_string(),
            forward_files_from: Some(5),
        };
        let updated = queries::save_draft(&conn, &edited).unwrap();
        assert_eq!(updated.id, created.id);
        assert_eq!(updated.subject, "Draft v2");

        let drafts = queries::list_drafts(&conn, Some(1)).unwrap();
        assert_eq!(drafts.len(), 1);
        assert_eq!(drafts[0].forward_files_from, Some(5));

        // Once the original's files are attached, they are not attached again, even if an older
        // edit is saved after that. Another message's files are never attached.
        let file = DraftFile {
            filename: "a.txt".to_string(),
            content_type: "text/plain".to_string(),
            data: b"a".to_vec(),
        };
        let files = [file];
        let mut forward = |from| draft_files::add_forwarded(&mut conn, created.id, from, &files);
        assert!(forward(6).unwrap().is_empty());
        let first = forward(5).unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(forward(5).unwrap().len(), 1);
        let missing = draft_files::add_forwarded(&mut conn, created.id + 1, 5, &files);
        assert!(missing.is_err());
        let saved = queries::save_draft(&conn, &edited).unwrap();
        assert_eq!(saved.forward_files_from, None);
        let draft = queries::get_draft(&conn, created.id).unwrap();
        assert_eq!(draft.forward_files_from, None);
        assert_eq!(draft.attachments.len(), 1);

        // Attachment ids aren't reused.
        draft_files::remove(&conn, first[0].id).unwrap();
        let second = draft_files::add(&mut conn, created.id, &files).unwrap();
        assert!(second[0].id > first[0].id);

        queries::delete_draft(&conn, created.id).unwrap();
        assert!(queries::list_drafts(&conn, Some(1)).unwrap().is_empty());

        // Address autocomplete from local SQLite history
        let suggestions = queries::autocomplete_addresses(&conn, "acutis.dev", 5).unwrap();
        assert!(!suggestions.is_empty());
        assert!(suggestions
            .iter()
            .all(|s| s.email.contains("acutis.dev") || s.name.to_lowercase().contains("acutis")));

        // NotFound error on missing message ID
        let err = queries::get_message_detail(&conn, 999_999);
        assert!(matches!(err, Err(crate::error::AppError::NotFound(_))));
    }
}
