//! Seeded property tests for MCP JSON-RPC message classification/parsing and mcp.json oauth
//! key-order preservation.

use crate::common::{json_obj, parse_json, tempdir};
use mcp::edit::{add_server_config, remove_server_config, update_server_enabled};
use mcp::jsonrpc::{id_text, is_id, is_notification, is_request, is_response, parse_message};
use ultron_json::{JsonMap, JsonValue};

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed ^ 0x9E37_79B9_7F4A_7C15)
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        mixed ^ (mixed >> 31)
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() as usize) % bound
    }
}

#[test]
fn pbt_mcp_jsonrpc_and_config_edit() {
    for seed in 0..160_u64 {
        let mut rng = Rng::new(seed);
        let id = if rng.below(2) == 0 {
            JsonValue::from(seed)
        } else {
            JsonValue::from(format!("req-{seed}"))
        };
        assert!(is_id(&id));
        assert!(!id_text(&id).is_empty());

        let req = json_obj([
            ("jsonrpc", JsonValue::from("2.0")),
            ("id", id.clone()),
            ("method", JsonValue::from(format!("tools/call_{seed}"))),
            ("params", JsonValue::Object(JsonMap::new())),
        ]);
        assert!(is_request(&req) && !is_notification(&req) && !is_response(&req));
        assert!(parse_message(req).is_ok());

        let notif = json_obj([
            ("jsonrpc", JsonValue::from("2.0")),
            ("method", JsonValue::from("notifications/initialized")),
        ]);
        assert!(is_notification(&notif) && !is_request(&notif));
        assert!(parse_message(notif).is_ok());

        let resp = json_obj([
            ("jsonrpc", JsonValue::from("2.0")),
            ("id", id),
            ("result", json_obj([("ok", JsonValue::Bool(true))])),
        ]);
        assert!(is_response(&resp) && !is_request(&resp));
        assert!(parse_message(resp).is_ok());

        let malformed = match rng.below(4) {
            0 => JsonValue::Null,
            1 => json_obj([
                ("jsonrpc", JsonValue::from("1.0")),
                ("method", JsonValue::from("x")),
            ]),
            2 => json_obj([
                ("jsonrpc", JsonValue::from("2.0")),
                (
                    "id",
                    JsonValue::Array(vec![JsonValue::from(1), JsonValue::from(2)]),
                ),
                ("method", JsonValue::from("x")),
            ]),
            _ => json_obj([("jsonrpc", JsonValue::from("2.0"))]),
        };
        assert!(
            parse_message(malformed).is_err(),
            "seed {seed}: malformed JSON-RPC accepted"
        );
    }

    for seed in 0..50_u64 {
        let mut rng = Rng::new(seed);
        let dir = tempdir();
        let path = dir.path().join("mcp.json");

        let mut oauth = JsonMap::new();
        let oauth_keys = [
            format!("clientId_{seed}"),
            format!("authorizeUrl_{seed}"),
            format!("tokenUrl_{seed}"),
            format!("scopes_{seed}"),
        ];
        for key in &oauth_keys {
            oauth.insert(key.clone(), JsonValue::from("v"));
        }

        let mut server_cfg = JsonMap::new();
        server_cfg.insert(
            "url".into(),
            JsonValue::from(format!("https://mcp-{seed}.example")),
        );
        server_cfg.insert("oauth".into(), JsonValue::Object(oauth));

        let name = format!("srv-{seed}");
        assert!(!add_server_config(&path, &name, server_cfg.clone()).unwrap());
        assert!(add_server_config(&path, &name, server_cfg).unwrap());
        update_server_enabled(&path, &name, rng.below(2) == 0).unwrap();

        let disk = parse_json(&std::fs::read_to_string(&path).unwrap());
        let actual_keys: Vec<String> = disk
            .get("mcpServers")
            .unwrap()
            .get(&name)
            .unwrap()
            .get("oauth")
            .unwrap()
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        assert_eq!(
            actual_keys, oauth_keys,
            "seed {seed}: oauth key order was scrambled"
        );
        assert!(remove_server_config(&path, &name).unwrap());
    }
}
