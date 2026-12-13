pub mod indexer;
pub mod query;
pub mod schema;

use std::path::Path;
use std::sync::{Arc, Mutex};

use tantivy::directory::MmapDirectory;
use tantivy::{Index, IndexReader, IndexWriter, ReloadPolicy};
use tokio::sync::Notify;

use crate::error::AppResult;
use crate::search::schema::{build_schema, SearchFields};
use crate::security;

#[derive(Clone)]
pub struct SearchEngine {
    pub index_dir: std::path::PathBuf,
    pub index: Index,
    pub reader: IndexReader,
    pub writer: Arc<Mutex<IndexWriter>>,
    pub fields: SearchFields,
    pub notify: Arc<Notify>,
}

impl SearchEngine {
    pub fn open(index_dir: &Path) -> AppResult<Self> {
        security::create_private_dir(index_dir)?;
        let (schema, fields) = build_schema();
        let dir = MmapDirectory::open(index_dir)?;
        let index = Index::open_or_create(dir, schema)?;

        // 50 MB heap budget for fast batched indexing of 150k+ messages
        let writer = index.writer(50_000_000)?;
        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()?;

        security::restrict_dir_files_permissions(index_dir)?;

        Ok(Self {
            index_dir: index_dir.to_path_buf(),
            index,
            reader,
            writer: Arc::new(Mutex::new(writer)),
            fields,
            notify: Arc::new(Notify::new()),
        })
    }

    pub fn notify_indexer(&self) {
        self.notify.notify_one();
    }
}
