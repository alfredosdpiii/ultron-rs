//! Chord `parseServiceCall`: the server rejects any request whose opaque `call` is not a strict
//! service call before routing it.

use crate::cbor::Value;

#[derive(Debug, Clone, PartialEq)]
pub struct ServiceCall {
    pub service_id: String,
    /// Keyed instance address: `(key, generation)`.
    pub instance: Option<(String, i64)>,
    pub member: String,
    pub args: Vec<Value>,
}

fn strict(value: &Value, required: &[&str], optional: &[&str]) -> bool {
    let Value::Map(entries) = value else {
        return false;
    };
    let all_known = entries
        .iter()
        .all(|(key, _)| required.contains(&key.as_str()) || optional.contains(&key.as_str()));
    all_known && required.iter().all(|key| value.get(key).is_some())
}

fn non_empty_id(value: Option<&Value>) -> Option<String> {
    value?.as_str().filter(|text| !text.is_empty()).map(str::to_owned)
}

fn generation(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Int(number) if *number >= 1 => Some(*number),
        _ => None,
    }
}

fn parse_instance(address: &Value) -> Option<(String, i64)> {
    if !strict(address, &["key", "generation"], &[]) {
        return None;
    }
    Some((
        non_empty_id(address.get("key"))?,
        generation(address.get("generation"))?,
    ))
}

pub fn parse_service_call(value: &Value) -> Option<ServiceCall> {
    if !strict(value, &["serviceId", "member", "args"], &["instance"]) {
        return None;
    }
    let Some(Value::Array(args)) = value.get("args") else {
        return None;
    };
    let instance = match value.get("instance") {
        None => None,
        Some(address) => Some(parse_instance(address)?),
    };
    Some(ServiceCall {
        service_id: non_empty_id(value.get("serviceId"))?,
        instance,
        member: non_empty_id(value.get("member"))?,
        args: args.clone(),
    })
}
