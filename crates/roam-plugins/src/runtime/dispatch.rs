use roam_core::PluginId;
use roam_core::plugin::{CallContext, FacetError};
use roam_core::ports::plugins::{CapabilityKind, ChordTxHandle, Generation};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfferRef {
    pub generation: Generation,
    pub plugin_id: PluginId,
    pub contract: String,
    pub member: String,
    pub version: u32,
    pub kind: CapabilityKind,
    pub requires_trusted: bool,
}

pub trait BuiltInCallable: Send + Sync {
    fn contract(&self) -> &str;
    fn member(&self) -> &str;
    fn requires_trusted(&self) -> bool {
        false
    }
    fn call(&self, ctx: &CallContext, tx: &mut dyn ChordTxHandle, args: Value) -> Result<Value, FacetError>;
}

pub trait BuiltInWorkerCallable: Send + Sync {
    fn contract(&self) -> &str;
    fn member(&self) -> &str;
    fn requires_trusted(&self) -> bool {
        false
    }
    fn call(&self, ctx: &CallContext, args: Value) -> Result<Value, FacetError>;
}

type ServerCallFn = Box<dyn Fn(&CallContext, &mut dyn ChordTxHandle, Value) -> Result<Value, FacetError> + Send + Sync>;
type WorkerCallFn = Box<dyn Fn(&CallContext, Value) -> Result<Value, FacetError> + Send + Sync>;

pub struct FnServerCallable {
    contract: String,
    member: String,
    requires_trusted: bool,
    handler: ServerCallFn,
}

impl FnServerCallable {
    pub fn new<F>(contract: impl Into<String>, member: impl Into<String>, requires_trusted: bool, handler: F) -> Self
    where
        F: Fn(&CallContext, &mut dyn ChordTxHandle, Value) -> Result<Value, FacetError> + Send + Sync + 'static,
    {
        Self {
            contract: contract.into(),
            member: member.into(),
            requires_trusted,
            handler: Box::new(handler),
        }
    }
}

impl BuiltInCallable for FnServerCallable {
    fn contract(&self) -> &str {
        &self.contract
    }

    fn member(&self) -> &str {
        &self.member
    }

    fn requires_trusted(&self) -> bool {
        self.requires_trusted
    }

    fn call(&self, ctx: &CallContext, tx: &mut dyn ChordTxHandle, args: Value) -> Result<Value, FacetError> {
        (self.handler)(ctx, tx, args)
    }
}

pub struct FnWorkerCallable {
    contract: String,
    member: String,
    requires_trusted: bool,
    handler: WorkerCallFn,
}

impl FnWorkerCallable {
    pub fn new<F>(contract: impl Into<String>, member: impl Into<String>, requires_trusted: bool, handler: F) -> Self
    where
        F: Fn(&CallContext, Value) -> Result<Value, FacetError> + Send + Sync + 'static,
    {
        Self {
            contract: contract.into(),
            member: member.into(),
            requires_trusted,
            handler: Box::new(handler),
        }
    }
}

impl BuiltInWorkerCallable for FnWorkerCallable {
    fn contract(&self) -> &str {
        &self.contract
    }

    fn member(&self) -> &str {
        &self.member
    }

    fn requires_trusted(&self) -> bool {
        self.requires_trusted
    }

    fn call(&self, ctx: &CallContext, args: Value) -> Result<Value, FacetError> {
        (self.handler)(ctx, args)
    }
}
