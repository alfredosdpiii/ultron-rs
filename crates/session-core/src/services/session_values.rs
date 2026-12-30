//! Ultron session values: local services, host modules, task journal, definition registry,
//! usage ledger, and memory journal stored as namespaced values via [`SessionStoragePort`].

use crate::storage_port::journal_adapter::SharedJournalSession;
use crate::storage_port::{IntoSharedSessionStorage, SharedSessionStorage, StorageWriteOp};
use kernel::store::DocumentStore;
use kernel_apis::artifacts::KeyedDocuments;
use serde_json::Value;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// An open session storage handle shared by the value stores; clones share it.
#[derive(Clone)]
pub struct SessionValues {
    storage: SharedSessionStorage,
    legacy_journal: Option<SharedJournalSession>,
    /// Set once the worker hands the session to a successor: subsequent writes through these values are dropped.
    handed_over: Option<Arc<AtomicBool>>,
}

impl SessionValues {
    pub fn from_storage(storage: SharedSessionStorage) -> Self {
        Self::from_storage_with_journal(storage, None, true)
    }

    pub(crate) fn from_storage_with_journal(
        storage: SharedSessionStorage,
        legacy_journal: Option<SharedJournalSession>,
        fenced: bool,
    ) -> Self {
        SessionValues {
            storage,
            legacy_journal,
            handed_over: fenced.then(|| Arc::new(AtomicBool::new(false))),
        }
    }

    pub(crate) fn legacy_journal_ref(&self) -> Option<&SharedJournalSession> {
        self.legacy_journal.as_ref()
    }

    /// Values of a session another owner holds open (the session actor's); clones share it.
    pub fn shared(session: impl IntoSharedSessionStorage) -> Self {
        Self::from_storage(session.into_shared_storage())
    }

    /// Hand the session to a successor: fence storage mutations and drop writes through these values.
    pub fn hand_over(&self) {
        self.storage.hand_over();
        if let Some(flag) = &self.handed_over {
            flag.store(true, Ordering::SeqCst);
        }
    }

    pub fn handed_over(&self) -> bool {
        self.storage.is_handed_over()
            || self
                .handed_over
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::SeqCst))
    }

    pub fn storage(&self) -> &SharedSessionStorage {
        &self.storage
    }

    pub fn get(&self, namespace: &str, key: &str) -> Option<Value> {
        self.storage.value(namespace, key).ok().flatten()
    }

    pub fn set(&self, namespace: &str, key: &str, value: &Value) -> Result<(), String> {
        if self.handed_over() {
            return Ok(());
        }
        self.storage
            .commit(&[StorageWriteOp::set_value(namespace, key, value.clone())])
            .map(drop)
            .map_err(|err| err.to_string())
    }

    pub fn document(&self, namespace: &str, key: &str) -> SessionDocument {
        SessionDocument {
            values: self.clone(),
            namespace: namespace.into(),
            key: key.into(),
        }
    }

    /// Keyed documents under `namespace` (the local services' `ultron.local`).
    pub fn keyed(&self, namespace: &str) -> SessionKeyed {
        SessionKeyed {
            values: self.clone(),
            namespace: namespace.into(),
        }
    }
}

/// One session value read and replaced whole (a module store, the task journal, the usage ledger).
#[derive(Clone)]
pub struct SessionDocument {
    values: SessionValues,
    namespace: String,
    key: String,
}

impl DocumentStore for SessionDocument {
    fn read(&self) -> Result<Option<Value>, String> {
        Ok(self.values.get(&self.namespace, &self.key))
    }
    fn write(&self, document: &Value) -> Result<(), String> {
        self.values.set(&self.namespace, &self.key, document)
    }
}

/// Keyed session values of one namespace; a listing scans keys with a prefix (`scan_values`).
#[derive(Clone)]
pub struct SessionKeyed {
    values: SessionValues,
    namespace: String,
}

impl KeyedDocuments for SessionKeyed {
    fn get(&self, key: &str) -> Result<Option<Value>, String> {
        Ok(self.values.get(&self.namespace, key))
    }
    fn set(&self, key: &str, value: &Value) -> Result<(), String> {
        self.values.set(&self.namespace, key, value)
    }
    fn list(&self, prefix: &str) -> Result<Vec<(String, Value)>, String> {
        self.values
            .storage
            .scan_values(&self.namespace, prefix)
            .map(|items| items.into_iter().map(|stored| (stored.key, stored.value)).collect())
            .map_err(|err| err.to_string())
    }
}
