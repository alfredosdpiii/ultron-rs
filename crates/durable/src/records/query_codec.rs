//! Monomorphic JSON codecs for durable query and read-result types.

use super::codec::{insert_optional, reject_unknown_fields};
use super::{
    ConversationQuery, DocumentAddress, DocumentQuery, EntryQuery, Page, StoredDocument,
    StoredEntry, SubmissionQuery, TaskQuery,
};
use ultron_json::{
    JsonDecode, JsonDecodeError, JsonEncode, JsonMap, JsonValue as Value, expect_object,
    optional_field, require_field,
};

impl JsonEncode for ConversationQuery {
    fn to_json(&self) -> Value {
        let mut map = JsonMap::with_capacity(3);
        map.insert(
            String::from("ownerConversationId"),
            self.owner_conversation_id.to_json(),
        );
        map.insert(String::from("ownerTaskId"), self.owner_task_id.to_json());
        map.insert(String::from("order"), self.order.to_json());
        Value::Object(map)
    }
}

impl JsonDecode for ConversationQuery {
    fn from_json(value: &Value) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        reject_unknown_fields(object, &["ownerConversationId", "ownerTaskId", "order"])?;
        Ok(Self {
            owner_conversation_id: optional_field(object, "ownerConversationId")?,
            owner_task_id: optional_field(object, "ownerTaskId")?,
            order: optional_field(object, "order")?,
        })
    }
}

impl JsonEncode for EntryQuery {
    fn to_json(&self) -> Value {
        let mut map = JsonMap::with_capacity(4);
        map.insert(
            String::from("conversationId"),
            self.conversation_id.to_json(),
        );
        map.insert(String::from("minEntryId"), self.min_entry_id.to_json());
        map.insert(String::from("maxEntryId"), self.max_entry_id.to_json());
        map.insert(String::from("order"), self.order.to_json());
        Value::Object(map)
    }
}

impl JsonDecode for EntryQuery {
    fn from_json(value: &Value) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        reject_unknown_fields(
            object,
            &["conversationId", "minEntryId", "maxEntryId", "order"],
        )?;
        Ok(Self {
            conversation_id: require_field(object, "conversationId")?,
            min_entry_id: optional_field(object, "minEntryId")?,
            max_entry_id: optional_field(object, "maxEntryId")?,
            order: optional_field(object, "order")?,
        })
    }
}

impl JsonEncode for TaskQuery {
    fn to_json(&self) -> Value {
        let mut map = JsonMap::with_capacity(6);
        map.insert(
            String::from("conversationId"),
            self.conversation_id.to_json(),
        );
        map.insert(String::from("kind"), self.kind.to_json());
        map.insert(String::from("status"), self.status.to_json());
        map.insert(
            String::from("abortRequested"),
            self.abort_requested.to_json(),
        );
        map.insert(String::from("background"), self.background.to_json());
        map.insert(String::from("order"), self.order.to_json());
        Value::Object(map)
    }
}

impl JsonDecode for TaskQuery {
    fn from_json(value: &Value) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        reject_unknown_fields(
            object,
            &[
                "conversationId",
                "kind",
                "status",
                "abortRequested",
                "background",
                "order",
            ],
        )?;
        Ok(Self {
            conversation_id: optional_field(object, "conversationId")?,
            kind: optional_field(object, "kind")?,
            status: optional_field(object, "status")?,
            abort_requested: optional_field(object, "abortRequested")?,
            background: optional_field(object, "background")?,
            order: optional_field(object, "order")?,
        })
    }
}

impl JsonEncode for SubmissionQuery {
    fn to_json(&self) -> Value {
        let mut map = JsonMap::with_capacity(3);
        map.insert(
            String::from("conversationId"),
            self.conversation_id.to_json(),
        );
        map.insert(String::from("status"), self.status.to_json());
        map.insert(String::from("order"), self.order.to_json());
        Value::Object(map)
    }
}

impl JsonDecode for SubmissionQuery {
    fn from_json(value: &Value) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        reject_unknown_fields(object, &["conversationId", "status", "order"])?;
        Ok(Self {
            conversation_id: optional_field(object, "conversationId")?,
            status: optional_field(object, "status")?,
            order: optional_field(object, "order")?,
        })
    }
}

impl JsonEncode for DocumentAddress {
    fn to_json(&self) -> Value {
        let mut map = JsonMap::with_capacity(3);
        map.insert(String::from("kind"), self.kind.to_json());
        map.insert(String::from("scope"), self.scope.to_json());
        map.insert(String::from("key"), self.key.to_json());
        Value::Object(map)
    }
}

impl JsonDecode for DocumentAddress {
    fn from_json(value: &Value) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        reject_unknown_fields(object, &["kind", "scope", "key"])?;
        Ok(Self {
            kind: require_field(object, "kind")?,
            scope: require_field(object, "scope")?,
            key: optional_field(object, "key")?,
        })
    }
}

impl JsonEncode for DocumentQuery {
    fn to_json(&self) -> Value {
        let mut map = JsonMap::with_capacity(3);
        map.insert(String::from("scope"), self.scope.to_json());
        map.insert(String::from("at"), self.at.to_json());
        map.insert(String::from("kind"), self.kind.to_json());
        Value::Object(map)
    }
}

impl JsonDecode for DocumentQuery {
    fn from_json(value: &Value) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        reject_unknown_fields(object, &["scope", "at", "kind"])?;
        Ok(Self {
            scope: require_field(object, "scope")?,
            at: require_field(object, "at")?,
            kind: optional_field(object, "kind")?,
        })
    }
}

impl<T: JsonEncode> JsonEncode for Page<T> {
    fn to_json(&self) -> Value {
        let mut map = JsonMap::with_capacity(2);
        map.insert(String::from("items"), self.items.to_json());
        insert_optional(&mut map, "next", &self.next);
        Value::Object(map)
    }
}

impl JsonEncode for StoredEntry {
    fn to_json(&self) -> Value {
        let mut map = JsonMap::with_capacity(2);
        map.insert(String::from("entry"), self.entry.to_json());
        map.insert(String::from("commitSeq"), self.commit_seq.to_json());
        Value::Object(map)
    }
}

impl JsonEncode for StoredDocument {
    fn to_json(&self) -> Value {
        let mut map = JsonMap::with_capacity(4);
        map.insert(String::from("record"), self.record.to_json());
        map.insert(String::from("version"), self.version.to_json());
        map.insert(String::from("value"), Value::Object(self.value.clone()));
        map.insert(
            String::from("deltasSinceBase"),
            self.deltas_since_base.to_json(),
        );
        Value::Object(map)
    }
}
