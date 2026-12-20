//! Replays `crates/daemon/fixtures/traffic.json` (recorded by `generate-traffic.mjs` from the TypeScript client
//! runtime, server generation, coordinator and session worker): the Rust client runtime runs the same scripted
//! exchanges against the Rust server process (coordinator and worker processes included) through a recording proxy.
//!
//! Every frame is decoded and normalized the way the generator normalizes it; frames are then compared in order and,
//! when equal, re-encoded with the protocol encoder so the bytes match too. Two kinds of frames are compared by
//! projection, because what fills them is not ported: the `ultron.models` snapshot (the TypeScript model registry's
//! catalog) and the `ultron.transcript` updates (the format-4 lane runtime's ops, ids and `seq` numbers); for those the
//! decoded lane-watch event sequence and the final transcript are compared instead.

use crate::json_ext::JsonExt;
use crate::daemon_common as common;

use chord_delta::Decoder;
use common::{HANG_GUARD, Home, assert_no_processes, processes_mentioning, provider, start_server, text_reply};
use ultron_regex::Regex;
use ultron_json::{JsonMap as Map, JsonValue as Value};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

fn cbor_json(value: &protocol::Value) -> Value {
    protocol::json::to_json(value)
}

/// The generator's `normalize`.
fn normalize(frames: &[(String, Value)], tmp: &str) -> Vec<(String, Value)> {
    let uuid = Regex::new(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}").unwrap();
    let file_time = Regex::new(r"\d{4}-\d\d-\d\dT\d\d-\d\d-\d\d-\d{3}Z").unwrap();
    let port = Regex::new(r"127\.0\.0\.1:\d+").unwrap();
    let tmp_name = tmp.trim_start_matches('/').replace(['/', '\\', ':'], "-");
    let mut ids: HashMap<String, String> = HashMap::new();
    fn walk(value: &Value, key: Option<&str>, text: &mut dyn FnMut(&str) -> String) -> Value {
        if key == Some("availableModels")
            && let Value::Array(items) = value
        {
            return json!({"count": items.len()});
        }
        match value {
            Value::String(s) => Value::String(text(s)),
            Value::Number(n) if n.as_f64().is_some_and(|f| f > 1e12) => json!("<time>"),
            Value::Array(items) => Value::Array(items.iter().map(|v| walk(v, None, text)).collect()),
            Value::Object(map) => Value::Object(
                map.iter()
                    .map(|(k, v)| (k.clone(), walk(v, Some(k), text)))
                    .collect::<Map>(),
            ),
            other => other.clone(),
        }
    }
    let mut text = |s: &str| -> String {
        let s = s.replace(tmp, "<TMP>").replace(&tmp_name, "<TMPNAME>");
        let s = file_time.replace_all(&s, "<FILETIME>");
        let s = port.replace_all(&s, "127.0.0.1:<PORT>");
        let mut out = String::with_capacity(s.len());
        let mut last = 0;
        for m in uuid.find_iter(&s) {
            out.push_str(&s[last..m.start()]);
            let id = m.as_str().to_string();
            let next = format!("<id:{}>", ids.len());
            out.push_str(ids.entry(id).or_insert(next));
            last = m.end();
        }
        out.push_str(&s[last..]);
        out
    };
    frames
        .iter()
        .map(|(dir, frame)| (dir.clone(), walk(frame, None, &mut text)))
        .collect()
}

/// Counts of proxy pump threads started and finished.
type Pumps = Arc<(Mutex<(usize, usize)>, Condvar)>;

/// Waits until every pump the proxy started has finished: each connection's frames are then all recorded, both
/// ways (hang guard [`HANG_GUARD`]).
fn wait_drained(pumps: &Pumps) {
    let (counts, changed) = &**pumps;
    let counts = counts.lock().unwrap();
    let (counts, _) = changed
        .wait_timeout_while(counts, HANG_GUARD, |(started, finished)| {
            *started == 0 || finished < started
        })
        .unwrap();
    assert!(
        counts.0 > 0 && counts.1 == counts.0,
        "proxy connections never ended: {counts:?}"
    );
}

/// Waits until no session worker of this test is running: the idle worker retired, as between two separate
/// `ultron` runs (the generator waits 1.5 s for the same; here the condition itself, hang guard [`HANG_GUARD`]).
fn wait_workers_retired(root: &Path) {
    let deadline = Instant::now() + HANG_GUARD;
    loop {
        let workers: Vec<u32> = processes_mentioning(root)
            .into_iter()
            .filter(|pid| {
                std::fs::read(format!("/proc/{pid}/cmdline"))
                    .is_ok_and(|cmdline| String::from_utf8_lossy(&cmdline).contains("\0session-worker\0"))
            })
            .collect();
        if workers.is_empty() {
            return;
        }
        assert!(Instant::now() < deadline, "session workers never retired: {workers:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Decoded frames in arrival order, each with the direction it travelled.
type Frames = Arc<Mutex<Vec<(String, Value)>>>;

/// A recording proxy in front of `upstream`: decoded frames in arrival order.
fn proxy(path: &Path, upstream: &Path) -> (Frames, Pumps) {
    let frames = Arc::new(Mutex::new(Vec::new()));
    let pumps: Pumps = Arc::default();
    let listener = UnixListener::bind(path).unwrap();
    let (seen, upstream, counts) = (frames.clone(), upstream.to_path_buf(), pumps.clone());
    std::thread::spawn(move || {
        for client in listener.incoming().flatten() {
            let server = UnixStream::connect(&upstream).unwrap();
            counts.0.lock().unwrap().0 += 2;
            for (dir, mut from, mut to) in [
                ("c2s", client.try_clone().unwrap(), server.try_clone().unwrap()),
                ("s2c", server.try_clone().unwrap(), client.try_clone().unwrap()),
            ] {
                let (seen, counts) = (seen.clone(), counts.clone());
                std::thread::spawn(move || {
                    let mut decoder = protocol::FrameDecoder::default();
                    let mut buffer = vec![0u8; 65536];
                    loop {
                        let n = match from.read(&mut buffer) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => n,
                        };
                        // Record before forwarding, so a frame is recorded before anything it causes.
                        let mut seen = seen.lock().unwrap();
                        for frame in decoder.push(&buffer[..n]).unwrap() {
                            let value = protocol::decode_cbor(&frame, &Default::default()).unwrap();
                            seen.push((dir.to_string(), cbor_json(&value)));
                        }
                        if to.write_all(&buffer[..n]).is_err() {
                            break;
                        }
                    }
                    let _ = to.shutdown(std::net::Shutdown::Both);
                    counts.0.lock().unwrap().1 += 1;
                    counts.1.notify_all();
                });
            }
        }
    });
    (frames, pumps)
}

/// `got` reordered into `want`'s interleaving of directions, keeping each direction's own order. Frames of one
/// direction are ordered by the protocol; how the two directions interleave is timing (a pipelined request may reach
/// the proxy after the response to the one before it), so the comparison does not depend on it. Frames beyond
/// `want`'s pattern keep their order at the end, so a count mismatch still shows.
fn interleave_like(got: Vec<(String, Value)>, want: &[(String, Value)]) -> Vec<(String, Value)> {
    let mut queues: HashMap<String, std::collections::VecDeque<(String, Value)>> = HashMap::new();
    let mut order = Vec::new();
    for frame in got {
        if !queues.contains_key(&frame.0) {
            order.push(frame.0.clone());
        }
        queues.entry(frame.0.clone()).or_default().push_back(frame);
    }
    let mut out = Vec::new();
    for (dir, _) in want {
        if let Some(frame) = queues.get_mut(dir).and_then(std::collections::VecDeque::pop_front) {
            out.push(frame);
        }
    }
    for dir in order {
        out.extend(queues.remove(&dir).into_iter().flatten());
    }
    out
}

fn is_transcript_update(frame: &Value, transcript: Option<&str>) -> bool {
    frame.at("type") == "service_update" && transcript.is_some_and(|t| frame.at("subscriptionId") == t)
}

/// The subscription ID the client chose for `service` in these frames.
fn subscription_for(frames: &[(String, Value)], service: &str) -> Option<String> {
    frames.iter().find_map(|(_, f)| {
        let args = f.at("call").at("args").as_value();
        (f.at("call").at("member") == "subscribe" && args.idx(1) == service).then(|| args.idx(0).as_str().unwrap().to_string())
    })
}

/// The lane-watch events the transcript updates carry, and the final snapshot's comparable part.
fn transcript_projection(frames: &[(String, Value)], transcript: &str) -> (Vec<Value>, Value) {
    let mut decoder = Decoder::default();
    let mut state = Value::Null;
    let mut events = Vec::new();
    for (_, frame) in frames {
        let ops = if frame.at("type") == "response" && frame.at("result").at("serviceId") == protocol::names::TRANSCRIPT {
            frame.at("result").at("instances").idx(0).at("members").idx(0).at("ops").clone()
        } else if is_transcript_update(frame, Some(transcript)) {
            frame.at("update").at("ops").clone()
        } else {
            continue;
        };
        let ops = decoder.decode(ops.as_array().unwrap()).unwrap();
        state = chord_delta::apply(state, ops).unwrap();
        if !state.at("event").is_null() {
            let event = state.at("event").as_value();
            let mut summary = json!({"type": event.at("type")});
            // Rust-only: a `message_update` carries its frame and usage, not the message (protocol::watch::stream_fold), so
            // the recorded updates' role is not compared; every update is the assistant's.
            if let Some(role) = event.at("message").at("role").as_str()
                && event.at("type") != "message_update"
            {
                summary.set("role", json!(role));
            }
            if let Some(status) = event.at("status").as_str() {
                summary.set("status", json!(status));
            }
            events.push(summary);
        }
    }
    let snapshot = state.at("snapshot").as_value();
    let messages: Vec<Value> = snapshot.at("transcript")
        .as_array()
        .into_iter()
        .flatten()
        .map(|e| json!({"role": e.at("message").at("role"), "content": e.at("message").at("content")}))
        .collect();
    let final_part = json!({
        "messages": messages, "configuration": snapshot.at("configuration"),
        "messageCount": snapshot.at("stats").at("messageCount"), "operation": snapshot.at("operation"),
        "lastResult": snapshot.at("lastResult").at("status"), "usage": snapshot.at("stats").at("usage"),
    });
    (events, final_part)
}

/// Frames compared one to one: everything but the transcript updates, with the models snapshot reduced to its
/// configuration and the transcript snapshot to its member shape.
fn comparable(frames: &[(String, Value)]) -> Vec<(String, Value)> {
    let transcript = subscription_for(frames, protocol::names::TRANSCRIPT);
    let kept = frames
        .iter()
        .filter(|(_, f)| !is_transcript_update(f, transcript.as_deref()))
        .map(|(dir, f)| {
            let mut f = f.clone();
            if f.at("result").at("serviceId") == protocol::names::TRANSCRIPT
                && let Some(members) = f.pointer_mut("/result/instances/0/members").and_then(Value::as_array_mut)
            {
                // The snapshot's entries come from the session store, compared by `transcript_projection`.
                for member in members {
                    member.set("ops", json!("<transcript>"));
                }
            }
            if f.at("result").at("serviceId") == protocol::names::MODELS
                && let Some(members) = f.pointer_mut("/result/instances/0/members").and_then(Value::as_array_mut)
            {
                for member in members {
                    if member.at("kind") == "state" {
                        let ops_val = member.at("ops").idx(0).idx(1).clone();
                        member.set("ops", json!({"configuration": ops_val.at("configuration"), "refresh": ops_val.at("refresh")}));
                    }
                }
            }
            (dir.clone(), f)
        })
        .collect();
    renumber_all(kept)
}

/// Number `<id:N>` placeholders again by first appearance among the compared frames only, so IDs that appear only
/// in projected frames do not shift the others.
fn renumber_all(frames: Vec<(String, Value)>) -> Vec<(String, Value)> {
    let mut ids = HashMap::new();
    frames
        .into_iter()
        .map(|(dir, f)| (dir, renumber(&f, &mut ids)))
        .collect()
}

fn renumber(value: &Value, ids: &mut HashMap<String, String>) -> Value {
    let placeholder = Regex::new(r"<id:\d+>").unwrap();
    match value {
        Value::String(s) => {
            let mut out = String::with_capacity(s.len());
            let mut last = 0;
            for m in placeholder.find_iter(s) {
                out.push_str(&s[last..m.start()]);
                let next = format!("<n:{}>", ids.len());
                out.push_str(ids.entry(m.as_str().to_string()).or_insert(next));
                last = m.end();
            }
            out.push_str(&s[last..]);
            Value::String(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(|v| renumber(v, ids)).collect()),
        Value::Object(map) => Value::Object(map.iter().map(|(k, v)| (k.clone(), renumber(v, ids))).collect()),
        other => other.clone(),
    }
}

fn command_for(case: &Value, session_id: Option<String>) -> cli::client::runtime::ClientCommand {
    cli::client::runtime::ClientCommand {
        session_id: if case.at("resume") == true { session_id } else { None },
        prompt: case.at("command").at("prompt").as_str().map(str::to_string),
        no_session: case.at("noSession") == true,
        ..Default::default()
    }
}

/// Every server log (`server-<id>.log`, where an "Internal server error" answer records its cause) under `dir`.
fn server_logs(dir: &Path) -> String {
    let mut text = String::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if path.is_dir() {
            text.push_str(&server_logs(&path));
        } else if name.starts_with("server-") && name.ends_with(".log") {
            text.push_str(&format!(
                "{}:\n{}\n",
                path.display(),
                std::fs::read_to_string(&path).unwrap_or_default()
            ));
        }
    }
    text
}

#[test]
fn cli_daemon_traffic_matches_typescript() {
    let fixture: Value = ultron_json::from_json_str(include_str!("../../daemon/fixtures/traffic.json")).unwrap();
    for recorded in fixture.as_array().unwrap() {
        let name = recorded.at("name").as_str().unwrap();
        let case = recorded;
        let replies = case.at("replies")
            .as_array()
            .unwrap()
            .iter()
            .map(|r| text_reply(r.as_str().unwrap()))
            .collect();
        let provider = provider(replies, Duration::ZERO);
        let home = Home::new(provider.port);
        let tmp = home.root.display().to_string();
        let mut server = start_server(&home, common::SERVER_ID);
        let mut session_id = None;
        if case.get("setup").is_some() {
            let setup = cli::client::runtime::ClientCommand {
                prompt: case.at("setup").at("prompt").as_str().map(str::to_string),
                ..Default::default()
            };
            match cli::client::runtime::run_client(&setup, &server.route())
                .unwrap_or_else(|e| panic!("{name} setup: {e:?}\nserver logs:\n{}", server_logs(&home.root)))
            {
                cli::client::runtime::ClientResult::Prompted { session_id: id, .. } => session_id = Some(id),
                other => panic!("{name} setup: {other:?}"),
            }
            wait_workers_retired(&home.root);
        }
        let proxy_path = home.server_dir().join("proxy.sock");
        let (frames, pumps) = proxy(&proxy_path, &server.socket);
        let route = protocol::Route {
            server_id: server.server_id.clone(),
            path: proxy_path,
        };
        let result = cli::client::runtime::run_client(&command_for(case, session_id), &route)
            .unwrap_or_else(|e| panic!("{name}: {e:?}\nserver logs:\n{}", server_logs(&home.root)));
        wait_drained(&pumps);
        let mut got = frames.lock().unwrap().clone();
        got.push(("result".into(), result.to_json()));
        server.stop();
        let got = normalize(&got, &tmp);
        let want: Vec<(String, Value)> = recorded.at("frames")
            .as_array()
            .unwrap()
            .iter()
            .map(|f| (f.at("dir").as_str().unwrap().to_string(), f.at("frame").clone()))
            .collect();
        // Transcript updates are compared by projection, so their count may differ: leave them out before
        // aligning the interleaving.
        let strip = |frames: &[(String, Value)]| -> Vec<(String, Value)> {
            let transcript = subscription_for(frames, protocol::names::TRANSCRIPT);
            frames
                .iter()
                .filter(|(_, f)| !is_transcript_update(f, transcript.as_deref()))
                .cloned()
                .collect()
        };
        let want_core = strip(&want);
        let got_core = interleave_like(strip(&got), &want_core);
        let (got_cmp, want_cmp) = (comparable(&got_core), comparable(&want_core));
        for (i, (g, w)) in got_cmp.iter().zip(&want_cmp).enumerate() {
            assert_eq!(g, w, "{name} frame {i}");
            let encode = |v: &Value| protocol::encode_cbor(&protocol::json::to_cbor(v), &Default::default()).unwrap();
            assert_eq!(encode(&g.1), encode(&w.1), "{name} frame {i} bytes");
        }
        assert_eq!(got_cmp.len(), want_cmp.len(), "{name} frame count");
        if let (Some(gt), Some(wt)) = (
            subscription_for(&got, protocol::names::TRANSCRIPT),
            subscription_for(&want, protocol::names::TRANSCRIPT),
        ) {
            let (g_events, g_final) = transcript_projection(&got, &gt);
            let (w_events, w_final) = transcript_projection(&want, &wt);
            assert_eq!(g_events, w_events, "{name} transcript events");
            assert_eq!(g_final, w_final, "{name} final transcript");
        }
        drop(server);
        assert_no_processes(&home.root, Duration::from_secs(10));
    }
}
