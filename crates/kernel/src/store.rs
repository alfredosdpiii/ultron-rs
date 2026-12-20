//! One JSON document replaced whole on every write: host module documents, shell job journal,
//! task journal, and typed agent definitions and usage ledger.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use ultron_json::JsonValue;

pub trait DocumentStore: Send + Sync {
    /// Returns the stored document, or `None` before the first write.
    fn read(&self) -> Result<Option<JsonValue>, String>;
    fn write(&self, document: &JsonValue) -> Result<(), String>;
}

impl<T: DocumentStore + ?Sized> DocumentStore for Box<T> {
    fn read(&self) -> Result<Option<JsonValue>, String> {
        (**self).read()
    }

    fn write(&self, document: &JsonValue) -> Result<(), String> {
        (**self).write(document)
    }
}

impl<T: DocumentStore + ?Sized> DocumentStore for Arc<T> {
    fn read(&self) -> Result<Option<JsonValue>, String> {
        (**self).read()
    }

    fn write(&self, document: &JsonValue) -> Result<(), String> {
        (**self).write(document)
    }
}

/// In-memory document store for sessions without a journal and tests.
#[derive(Default)]
pub struct MemoryDocumentStore {
    document: Mutex<Option<JsonValue>>,
}

impl MemoryDocumentStore {
    pub fn new(initial: Option<JsonValue>) -> Self {
        Self {
            document: Mutex::new(initial),
        }
    }
}

impl DocumentStore for MemoryDocumentStore {
    fn read(&self) -> Result<Option<JsonValue>, String> {
        Ok(jsrt::sync::lock(&self.document).clone())
    }

    fn write(&self, document: &JsonValue) -> Result<(), String> {
        *jsrt::sync::lock(&self.document) = Some(document.clone());
        Ok(())
    }
}

/// JSON file replaced atomically (temporary file, then rename) on every write.
pub struct FileDocumentStore {
    path: PathBuf,
}

impl FileDocumentStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }
}

impl DocumentStore for FileDocumentStore {
    fn read(&self) -> Result<Option<JsonValue>, String> {
        match std::fs::read_to_string(&self.path) {
            Ok(text) => ultron_json::parse(&text)
                .map(Some)
                .map_err(|error| format!("{}: {error}", self.path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(format!("{}: {error}", self.path.display())),
        }
    }

    fn write(&self, document: &JsonValue) -> Result<(), String> {
        let encoded = ultron_json::stringify_exact(document);
        jsrt::fs::atomic_write(&self.path, encoded).map_err(|error| error.to_string())
    }
}
