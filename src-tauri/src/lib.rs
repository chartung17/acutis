pub mod commands;
pub mod db;
pub mod error;
pub mod models;
pub mod search;
pub mod sync;

use std::path::PathBuf;

use tauri::Manager;
use tracing::info;

use crate::db::{seed, Database};
use crate::search::indexer::spawn_indexer_worker;
use crate::search::SearchEngine;

pub struct AppState {
    pub db: Database,
    pub search: SearchEngine,
}

const INITIAL_SEED_COUNT: usize = 2_500;

fn init_app_state(data_dir: PathBuf) -> Result<AppState, Box<dyn std::error::Error>> {
    let db_path = data_dir.join("acutis.db");
    let index_dir = data_dir.join("tantivy_index");

    let db = Database::open(&db_path)?;
    let search = SearchEngine::open(&index_dir)?;

    // Seed initial realistic dataset on first launch so Phase 1 is immediately testable
    {
        let mut conn = db.conn()?;
        let count: i64 = conn.query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0))?;
        if count == 0 {
            info!(
                count = INITIAL_SEED_COUNT,
                "Seeding initial demo dataset for Acutis Mail"
            );
            seed::seed_messages(&mut conn, INITIAL_SEED_COUNT)?;
        }
    }

    Ok(AppState { db, search })
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "acutis_mail=info".into()),
        )
        .init();

    tauri::Builder::default()
        .setup(|app| {
            let data_dir = app
                .path()
                .app_data_dir()
                .unwrap_or_else(|_| PathBuf::from(".acutis-data"));

            let state = init_app_state(data_dir)?;
            spawn_indexer_worker(state.db.clone(), state.search.clone());
            state.search.notify_indexer();

            app.manage(state);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::accounts::list_accounts,
            commands::accounts::list_folders,
            commands::messages::list_messages,
            commands::messages::get_message_detail,
            commands::messages::get_thread_messages,
            commands::messages::set_messages_read,
            commands::messages::set_messages_starred,
            commands::messages::archive_messages,
            commands::messages::delete_messages,
            commands::messages::seed_mock_messages,
            commands::messages::get_index_status,
            commands::search::search_messages,
            commands::drafts::save_draft,
            commands::drafts::list_drafts,
            commands::drafts::delete_draft,
            commands::drafts::autocomplete_addresses,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Acutis Mail");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::queries;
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
}
