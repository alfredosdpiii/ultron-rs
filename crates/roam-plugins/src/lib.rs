#![forbid(unsafe_code)]

pub mod runtime;
pub mod scanner;

use roam_core::{IdError, PluginId};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuiltinPluginDescriptor {
    pub slug: &'static str,
    pub id: &'static str,
    pub title: &'static str,
    pub version: &'static str,
}

impl BuiltinPluginDescriptor {
    pub fn plugin_id(&self) -> Result<PluginId, IdError> {
        self.id.parse()
    }
}

include!(concat!(env!("OUT_DIR"), "/builtin_registry.rs"));
