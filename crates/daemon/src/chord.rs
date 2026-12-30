//! The Chord remote-service host the server and the session worker expose (packages/chord/src/services/provider.ts,
//! state.ts, state-codec.ts, wire.ts): singleton services whose members are methods or replicated JSON states, one
//! endpoint per consumer owning its subscriptions, and the per-subscription wire encoder the server applies.

use chord_delta::{Encoder, Op};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

/// A failure a service reports. With a code (a `RemoteServiceError`/`ServerError`) it crosses the wire as is;
/// without one it is an internal error the server reports as "Internal server error".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceError {
    pub code: Option<String>,
    pub message: String,
}

impl ServiceError {
    pub fn coded(code: &str, message: impl Into<String>) -> Self {
        ServiceError {
            code: Some(code.into()),
            message: message.into(),
        }
    }

    pub fn internal(message: impl Into<String>) -> Self {
        ServiceError {
            code: None,
            message: message.into(),
        }
    }
}

impl From<String> for ServiceError {
    fn from(message: String) -> Self {
        ServiceError::internal(message)
    }
}

pub type ServiceResult = Result<Option<Value>, ServiceError>;
pub type Method = Arc<dyn Fn(Vec<Value>) -> ServiceResult + Send + Sync>;
type StateListener = Arc<dyn Fn(&[Op], u64) + Send + Sync>;

struct StateInner {
    value: Value,
    sequence: u64,
    listeners: Vec<(u64, StateListener)>,
    next_listener: u64,
}

/// A replicated JSON value: every change publishes `diffRevisions(previous, next)` with the next sequence.
pub struct State {
    inner: Mutex<StateInner>,
}

impl State {
    /// A state at sequence 0, as `replicatedState(value)` starts.
    pub fn new(value: Value) -> Arc<State> {
        Self::with_sequence(value, 0)
    }

    /// A state whose value was already published `sequence` times.
    pub fn with_sequence(value: Value, sequence: u64) -> Arc<State> {
        Arc::new(State {
            inner: Mutex::new(StateInner {
                value,
                sequence,
                listeners: Vec::new(),
                next_listener: 0,
            }),
        })
    }

    pub fn value(&self) -> Value {
        self.lock().value.clone()
    }

    pub fn read<R>(&self, read: impl FnOnce(&Value) -> R) -> R {
        read(&self.lock().value)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, StateInner> {
        jsrt::sync::lock(&self.inner)
    }

    /// Mutate a copy of the value and publish the difference (nothing when it is unchanged).
    pub fn change(&self, mutate: impl FnOnce(&mut Value)) {
        let mut inner = self.lock();
        let mut next = inner.value.clone();
        mutate(&mut next);
        let ops = chord_delta::diff_revisions(&inner.value, &next);
        if ops.is_empty() {
            return;
        }
        inner.value = next;
        inner.sequence += 1;
        let sequence = inner.sequence;
        for (_, listener) in &inner.listeners {
            listener(&ops, sequence);
        }
    }

    /// [`State::change`] for a mutation that leaves the value at the JSON pointer `aside` alone: that value is set
    /// aside instead of copied and compared, as an unchanged value publishes nothing. A lane's transcript is the
    /// whole branch, and every streamed token changed the lane.
    pub fn change_beside(&self, aside: &str, mutate: impl FnOnce(&mut Value)) {
        let mut inner = self.lock();
        let Some(kept) = inner.value.pointer_mut(aside).map(Value::take) else {
            drop(inner);
            return self.change(mutate);
        };
        let mut aside = Aside {
            inner: &mut inner,
            pointer: aside,
            kept: Some(kept),
        };
        let mut next = aside.inner.value.clone();
        mutate(&mut next);
        let ops = chord_delta::diff_revisions(&aside.inner.value, &next);
        if ops.is_empty() {
            return;
        }
        if let Some(kept) = aside.kept.take() {
            restore(&mut next, aside.pointer, kept);
        }
        let inner = &mut *aside.inner;
        inner.value = next;
        inner.sequence += 1;
        let sequence = inner.sequence;
        for (_, listener) in &inner.listeners {
            listener(&ops, sequence);
        }
    }

    pub fn replace(&self, value: Value) {
        self.change(|current| *current = value);
    }

    /// The current `(sequence, value)` and a listener for later publications, taken atomically.
    fn subscribe(&self, listener: StateListener) -> (u64, Value, u64) {
        let mut inner = self.lock();
        let id = inner.next_listener;
        inner.next_listener += 1;
        inner.listeners.push((id, listener));
        (inner.sequence, inner.value.clone(), id)
    }

    fn unsubscribe(&self, id: u64) {
        self.lock().listeners.retain(|(i, _)| *i != id);
    }
}

/// The value [`State::change_beside`] set aside, put back into the state's value when dropped unpublished.
struct Aside<'a> {
    inner: &'a mut StateInner,
    pointer: &'a str,
    kept: Option<Value>,
}

impl Drop for Aside<'_> {
    fn drop(&mut self) {
        if let Some(kept) = self.kept.take() {
            restore(&mut self.inner.value, self.pointer, kept);
        }
    }
}

/// Put `kept` at `pointer` when the slot there is still the null it left.
fn restore(value: &mut Value, pointer: &str, kept: Value) {
    if let Some(slot) = value.pointer_mut(pointer).filter(|slot| slot.is_null()) {
        *slot = kept;
    }
}

#[derive(Clone)]
pub enum Member {
    Method(Method),
    State(Arc<State>),
}

/// One singleton service: members are listed by name, as upstream sorts an implementation's keys.
#[derive(Clone)]
pub struct Service {
    pub id: String,
    pub members: BTreeMap<String, Member>,
    /// Callable and subscribable but left out of the catalogue (a Rust-only service TypeScript clients never see).
    pub unlisted: bool,
}

impl Service {
    pub fn new(id: &str) -> Self {
        Service {
            id: id.into(),
            members: BTreeMap::new(),
            unlisted: false,
        }
    }

    pub fn unlisted(mut self) -> Self {
        self.unlisted = true;
        self
    }

    pub fn method(mut self, name: &str, method: impl Fn(Vec<Value>) -> ServiceResult + Send + Sync + 'static) -> Self {
        self.members.insert(name.into(), Member::Method(Arc::new(method)));
        self
    }

    pub fn state(mut self, name: &str, state: Arc<State>) -> Self {
        self.members.insert(name.into(), Member::State(state));
        self
    }
}

/// The services one provider publishes, in catalogue order.
#[derive(Clone, Default)]
pub struct Provider {
    pub services: Vec<Service>,
}

/// Receives `(subscriptionId, update)` for a consumer's subscriptions; updates carry plain (unencoded) ops.
pub type Publish = Arc<dyn Fn(&str, Value) + Send + Sync>;

/// A parsed strict service call (`parseServiceCall`).
pub struct Call {
    pub service_id: String,
    pub member: String,
    pub args: Vec<Value>,
    pub has_instance: bool,
}

impl Call {
    pub fn parse(value: &Value) -> Option<Call> {
        let map = value.as_object()?;
        if !map
            .keys()
            .all(|k| ["serviceId", "member", "args", "instance"].contains(&k.as_str()))
        {
            return None;
        }
        let id = |key: &str| map.get(key)?.as_str().filter(|s| !s.is_empty()).map(str::to_string);
        Some(Call {
            service_id: id("serviceId")?,
            member: id("member")?,
            args: map.get("args")?.as_array()?.clone(),
            has_instance: map.contains_key("instance"),
        })
    }
}

enum Control {
    Catalogue,
    Subscribe { id: String, service: String, mode: String },
    Unsubscribe { id: String },
}

fn nonempty_str(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| !s.is_empty())
}

fn parse_subscribe(args: &[Value]) -> Option<Control> {
    let [id, service, mode] = args else { return None };
    let id = nonempty_str(id)?;
    let service = nonempty_str(service)?;
    let mode = mode.as_str().filter(|m| matches!(*m, "singleton" | "keyed"))?;
    Some(Control::Subscribe {
        id: id.into(),
        service: service.into(),
        mode: mode.into(),
    })
}

fn control(call: &Call) -> Option<Control> {
    if call.service_id != protocol::names::CHORD_SERVICE || call.has_instance {
        return None;
    }
    match (call.member.as_str(), call.args.as_slice()) {
        ("catalogue", []) => Some(Control::Catalogue),
        ("subscribe", args) => parse_subscribe(args),
        ("unsubscribe", [id]) => Some(Control::Unsubscribe {
            id: nonempty_str(id)?.into(),
        }),
        _ => None,
    }
}

/// `true` when the call is a `$chord.service` subscribe; its subscription ID.
pub fn subscribe_id(call: &Value) -> Option<String> {
    match control(&Call::parse(call)?)? {
        Control::Subscribe { id, .. } => Some(id),
        _ => None,
    }
}

pub fn unsubscribe_id(call: &Value) -> Option<String> {
    match control(&Call::parse(call)?)? {
        Control::Unsubscribe { id } => Some(id),
        _ => None,
    }
}

type Subscription = Vec<(Arc<State>, u64)>;

/// One consumer of a provider (`createRemoteServiceEndpoint`).
pub struct Endpoint {
    provider: Arc<Provider>,
    subscriptions: Mutex<HashMap<String, Subscription>>,
}

impl Endpoint {
    pub fn new(provider: Arc<Provider>) -> Self {
        Endpoint {
            provider,
            subscriptions: Mutex::new(HashMap::new()),
        }
    }

    fn service(&self, id: &str) -> Result<&Service, ServiceError> {
        self.provider.services.iter().find(|s| s.id == id).ok_or_else(|| {
            ServiceError::coded("service_not_allowed", format!("Remote service {id} is not allowlisted"))
        })
    }

    pub fn invoke(&self, call: &Call, publish: Publish) -> ServiceResult {
        match control(call) {
            Some(Control::Catalogue) => Ok(Some(Value::Array(
                self.provider
                    .services
                    .iter()
                    .filter(|s| !s.unlisted)
                    .map(|s| json!({"serviceId": s.id, "mode": "singleton"}))
                    .collect(),
            ))),
            Some(Control::Subscribe { id, service, mode }) => self.subscribe(id, &service, &mode, publish),
            Some(Control::Unsubscribe { id }) => {
                let removed = self
                    .subscriptions
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&id);
                let Some(states) = removed else {
                    return Err(ServiceError::internal("Service subscription was not found"));
                };
                for (state, listener) in states {
                    state.unsubscribe(listener);
                }
                Ok(None)
            }
            None => {
                let service = self.service(&call.service_id)?;
                if call.has_instance {
                    return Err(ServiceError::coded(
                        "service_mode_mismatch",
                        format!("Remote service {} is singleton", service.id),
                    ));
                }
                match service.members.get(&call.member) {
                    None => Err(ServiceError::coded(
                        "service_member_not_found",
                        format!("Unknown remote service member {}.{}", call.service_id, call.member),
                    )),
                    Some(Member::State(_)) => Err(ServiceError::coded(
                        "service_member_mismatch",
                        format!(
                            "Remote service member {}.{} is not a method",
                            call.service_id, call.member
                        ),
                    )),
                    Some(Member::Method(method)) => method(call.args.clone()),
                }
            }
        }
    }

    fn subscribe(&self, id: String, service_id: &str, mode: &str, publish: Publish) -> ServiceResult {
        let mut subscriptions = self
            .subscriptions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if subscriptions.contains_key(&id) {
            return Err(ServiceError::internal("Service subscription ID is already active"));
        }
        let service = self.service(service_id)?;
        if mode != "singleton" {
            return Err(ServiceError::coded(
                "service_mode_mismatch",
                format!("Remote service {service_id} is singleton, not {mode}"),
            ));
        }
        let mut members = Vec::new();
        let mut listeners = Vec::new();
        for (name, member) in &service.members {
            match member {
                Member::Method(_) => members.push(json!({"name": name, "kind": "method"})),
                Member::State(state) => {
                    let (publish, subscription, member) = (publish.clone(), id.clone(), name.clone());
                    let listener: StateListener = Arc::new(move |ops: &[Op], sequence: u64| {
                        let ops: Vec<Value> = ops.iter().map(Op::to_json).collect();
                        publish(
                            &subscription,
                            json!({"type": "state", "member": member, "sequence": sequence, "ops": ops}),
                        );
                    });
                    let (sequence, value, listener) = state.subscribe(listener);
                    listeners.push((state.clone(), listener));
                    members.push(json!({"name": name, "kind": "state", "sequence": sequence, "ops": [["r", value]]}));
                }
            }
        }
        subscriptions.insert(id, listeners);
        Ok(Some(
            json!({"serviceId": service_id, "mode": "singleton", "instances": [{"members": members}]}),
        ))
    }

    /// Close every subscription (endpoint disposal).
    pub fn dispose(&self) {
        let all: Vec<Subscription> = self
            .subscriptions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain()
            .map(|(_, v)| v)
            .collect();
        for (state, listener) in all.into_iter().flatten() {
            state.unsubscribe(listener);
        }
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        self.dispose();
    }
}

/// The server's per-subscription state encoder (`createServiceStateEncoder`): plain ops in, wire ops out.
#[derive(Default)]
pub struct WireEncoder {
    members: HashMap<String, Encoder>,
}

fn encode_ops(encoder: &mut Encoder, ops: &Value) -> Result<Value, String> {
    let ops = ops
        .as_array()
        .ok_or("Invalid service state update")?
        .iter()
        .map(|op| Op::from_json(op).map_err(|e| e.to_string()))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Value::Array(encoder.encode(&ops)))
}

impl WireEncoder {
    fn encode_instance(&mut self, instance: &Value) -> Result<Value, String> {
        let mut instance = instance.clone();
        if let Some(members) = instance.get_mut("members").and_then(Value::as_array_mut) {
            for member in members {
                if member["kind"] == "state" {
                    let name = member["name"].as_str().unwrap_or_default().to_string();
                    let encoder = self.members.entry(name).or_default();
                    member["ops"] = encode_ops(encoder, &member["ops"])?;
                }
            }
        }
        Ok(instance)
    }

    pub fn encode_snapshot(&mut self, snapshot: &Value) -> Result<Value, String> {
        self.members.clear();
        let mut snapshot = snapshot.clone();
        if let Some(instances) = snapshot.get_mut("instances").and_then(Value::as_array_mut) {
            for instance in instances {
                *instance = self.encode_instance(instance)?;
            }
        }
        Ok(snapshot)
    }

    pub fn encode_update(&mut self, update: &Value) -> Result<Value, String> {
        let mut update = update.clone();
        match update["type"].as_str() {
            Some("state") => {
                let member = update["member"].as_str().unwrap_or_default().to_string();
                let encoder = self
                    .members
                    .get_mut(&member)
                    .ok_or_else(|| format!("Unknown service state {member}"))?;
                update["ops"] = encode_ops(encoder, &update["ops"])?;
            }
            Some("replaced") => {
                self.members.clear();
                update["snapshot"] = self.encode_instance(&update["snapshot"])?;
            }
            Some("unavailable") => self.members.clear(),
            _ => {}
        }
        Ok(update)
    }
}

/// Listener callback invoked with `(ops, sequence)` whenever a [`ChordStateSource`] mutates.
pub type StateDeltaListener = Arc<dyn Fn(&[Op], u64) + Send + Sync>;

/// Reusable state observation seam implemented by [`State`] for reactive Chord adapters.
pub trait ChordStateSource: Send + Sync {
    fn snapshot(&self) -> (u64, Value);
    fn subscribe_deltas(&self, listener: StateDeltaListener) -> (u64, Value, u64);
    fn unsubscribe_deltas(&self, token: u64);
}

impl ChordStateSource for State {
    fn snapshot(&self) -> (u64, Value) {
        let inner = self.lock();
        (inner.sequence, inner.value.clone())
    }

    fn subscribe_deltas(&self, listener: StateDeltaListener) -> (u64, Value, u64) {
        self.subscribe(listener)
    }

    fn unsubscribe_deltas(&self, token: u64) {
        self.unsubscribe(token);
    }
}

/// Reusable service-dispatch seam implemented by [`Endpoint`].
pub trait ChordServiceHost: Send + Sync {
    fn dispatch_call(&self, call: &Call, publish: Publish) -> ServiceResult;
    fn dispose_host(&self);
}

impl ChordServiceHost for Endpoint {
    fn dispatch_call(&self, call: &Call, publish: Publish) -> ServiceResult {
        self.invoke(call, publish)
    }

    fn dispose_host(&self) {
        self.dispose();
    }
}

/// Reusable per-subscription state wire encoder seam implemented by [`WireEncoder`].
pub trait ChordWireStateCodec: Send {
    fn encode_service_snapshot(&mut self, snapshot: &Value) -> Result<Value, String>;
    fn encode_service_update(&mut self, update: &Value) -> Result<Value, String>;
}

impl ChordWireStateCodec for WireEncoder {
    fn encode_service_snapshot(&mut self, snapshot: &Value) -> Result<Value, String> {
        self.encode_snapshot(snapshot)
    }

    fn encode_service_update(&mut self, update: &Value) -> Result<Value, String> {
        self.encode_update(update)
    }
}
