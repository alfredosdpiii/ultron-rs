use roam_core::PluginId;
use roam_core::ports::plugins::{CapabilityDescriptor, CapabilityKind, Generation};
use roam_plugins::runtime::{BuiltInCallable, OfferRef};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct OfferKey {
    pub contract: String,
    pub member: String,
}

impl OfferKey {
    pub fn new(contract: impl Into<String>, member: impl Into<String>) -> Self {
        Self {
            contract: contract.into(),
            member: member.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfferHandle {
    pub generation: Generation,
    pub plugin_id: PluginId,
    pub contract: String,
    pub member: String,
    pub version: u32,
    pub kind: CapabilityKind,
    pub requires_trusted: bool,
}

impl OfferHandle {
    pub fn key(&self) -> OfferKey {
        OfferKey {
            contract: self.contract.clone(),
            member: self.member.clone(),
        }
    }

    pub fn to_offer_ref(&self) -> OfferRef {
        OfferRef {
            generation: self.generation,
            plugin_id: self.plugin_id.clone(),
            contract: self.contract.clone(),
            member: self.member.clone(),
            version: self.version,
            kind: self.kind,
            requires_trusted: self.requires_trusted,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfferSummary {
    pub generation: u64,
    pub plugin_id: String,
    pub contract: String,
    pub member: String,
    pub version: u32,
    pub kind: CapabilityKind,
    pub requires_trusted: bool,
    pub callable: bool,
}

#[derive(Clone)]
pub struct RegisteredOffer {
    pub handle: OfferHandle,
    pub descriptor: CapabilityDescriptor,
    pub callable: Option<Arc<dyn BuiltInCallable>>,
}

impl RegisteredOffer {
    pub fn summary(&self) -> OfferSummary {
        OfferSummary {
            generation: self.handle.generation.0,
            plugin_id: self.handle.plugin_id.as_str().to_owned(),
            contract: self.handle.contract.clone(),
            member: self.handle.member.clone(),
            version: self.handle.version,
            kind: self.handle.kind,
            requires_trusted: self.handle.requires_trusted,
            callable: self.callable.is_some(),
        }
    }
}
