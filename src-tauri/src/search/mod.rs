pub mod indexer;
pub mod query;
pub mod schema;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tantivy::directory::error::{DeleteError, LockError, OpenReadError, OpenWriteError};
use tantivy::directory::{
    Directory, DirectoryLock, FileHandle, Lock, MmapDirectory, WatchCallback, WatchHandle, WritePtr,
};
use tantivy::{Index, IndexReader, IndexWriter, ReloadPolicy};
use tokio::sync::Notify;

use crate::error::AppResult;
use crate::search::schema::{build_schema, SearchFields};
use crate::security;

/// Wraps Tantivy's `MmapDirectory` to enforce `0600` file permissions on Unix whenever
/// Tantivy creates or atomically writes any file (including background segment merges).
#[derive(Debug, Clone)]
struct PrivateMmapDirectory {
    inner: MmapDirectory,
    root: PathBuf,
}

impl PrivateMmapDirectory {
    fn open(root: &Path) -> Result<Self, tantivy::directory::error::OpenDirectoryError> {
        let inner = MmapDirectory::open(root)?;
        Ok(Self {
            inner,
            root: root.to_path_buf(),
        })
    }

    fn restrict(&self, rel: &Path) {
        let _ = security::restrict_file_permissions(&self.root.join(rel));
    }
}

impl Directory for PrivateMmapDirectory {
    fn get_file_handle(&self, path: &Path) -> Result<Arc<dyn FileHandle>, OpenReadError> {
        self.inner.get_file_handle(path)
    }

    fn delete(&self, path: &Path) -> Result<(), DeleteError> {
        self.inner.delete(path)
    }

    fn exists(&self, path: &Path) -> Result<bool, OpenReadError> {
        self.inner.exists(path)
    }

    fn open_write(&self, path: &Path) -> Result<WritePtr, OpenWriteError> {
        let ptr = self.inner.open_write(path)?;
        self.restrict(path);
        Ok(ptr)
    }

    fn atomic_read(&self, path: &Path) -> Result<Vec<u8>, OpenReadError> {
        self.inner.atomic_read(path)
    }

    fn atomic_write(&self, path: &Path, data: &[u8]) -> std::io::Result<()> {
        self.inner.atomic_write(path, data)?;
        self.restrict(path);
        Ok(())
    }

    fn sync_directory(&self) -> std::io::Result<()> {
        self.inner.sync_directory()
    }

    fn acquire_lock(&self, lock: &Lock) -> Result<DirectoryLock, LockError> {
        let guard = self.inner.acquire_lock(lock)?;
        self.restrict(&lock.filepath);
        Ok(guard)
    }

    fn watch(&self, watch_callback: WatchCallback) -> tantivy::Result<WatchHandle> {
        self.inner.watch(watch_callback)
    }
}

#[derive(Clone)]
pub struct SearchEngine {
    pub index_dir: PathBuf,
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
        let dir = PrivateMmapDirectory::open(index_dir)?;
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
