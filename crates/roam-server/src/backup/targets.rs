use crate::backup::types::{BackupError, BackupTargetSpec};
use roam_data::snapshot_reader::{BackupTargetKind, validate_relative_path};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default)]
pub struct BackupTargetRegistry {
    targets: BTreeMap<String, BackupTargetSpec>,
}

impl BackupTargetRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_pinned_defaults() -> Self {
        let mut reg = Self::new();
        for (path, kind, optional) in [
            ("config.json", BackupTargetKind::Config, true),
            ("sessions.sqlite", BackupTargetKind::Sqlite, true),
            ("things.sqlite", BackupTargetKind::Sqlite, true),
            ("vault.enc", BackupTargetKind::SecretBundle, true),
        ] {
            let _ = reg.register(BackupTargetSpec {
                relative_path: path.to_owned(),
                kind,
                optional,
            });
        }
        reg
    }

    pub fn register(&mut self, spec: BackupTargetSpec) -> Result<(), BackupError> {
        validate_relative_path(&spec.relative_path)?;
        self.targets.insert(spec.relative_path.clone(), spec);
        Ok(())
    }

    pub fn unregister(&mut self, relative_path: &str) -> bool {
        self.targets.remove(relative_path).is_some()
    }

    pub fn list(&self) -> Vec<BackupTargetSpec> {
        self.targets.values().cloned().collect()
    }
}
