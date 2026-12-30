use super::make_temp_dir;
use roam_data::sqlite::SqliteOpenOptions;
use roam_data::things::text::{
    AnchorRange, ChangeSet, CursorOwner, OwnerTextPort, SqliteTextStore, TextEngineError, TextPort, TextSession,
    ThingTextOptions, ThingTextOwner, mark_of,
};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

struct DisconnectablePort {
    inner: OwnerTextPort,
    disconnected: Arc<AtomicBool>,
}

impl TextPort for DisconnectablePort {
    fn open(&self, client: Option<u64>) -> Result<roam_data::things::text::TextOpened, TextEngineError> {
        if self.disconnected.load(Ordering::SeqCst) {
            return Err(TextEngineError::Transient("disconnected".into()));
        }
        self.inner.open(client)
    }

    fn log(&self) -> Result<roam_data::things::text::TextLog, TextEngineError> {
        if self.disconnected.load(Ordering::SeqCst) {
            return Err(TextEngineError::Transient("disconnected".into()));
        }
        self.inner.log()
    }

    fn edit(
        &self,
        args: &roam_data::things::text::TextEditArgs,
    ) -> Result<roam_data::things::text::TextEdited, TextEngineError> {
        if self.disconnected.load(Ordering::SeqCst) {
            return Err(TextEngineError::Transient("disconnected".into()));
        }
        self.inner.edit(args)
    }

    fn select(
        &self,
        lineage: &str,
        client: u64,
        selection: Option<roam_data::things::text::TextSelection>,
    ) -> Result<(), TextEngineError> {
        if self.disconnected.load(Ordering::SeqCst) {
            return Err(TextEngineError::Transient("disconnected".into()));
        }
        self.inner.select(lineage, client, selection)
    }
}

fn sha256_hex(s: &str) -> String {
    let d = Sha256::digest(s.as_bytes());
    let mut out = String::with_capacity(64);
    for b in d {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Live two-client loopback integration test over a 100 KiB SQLite-persisted document with concurrent edits,
/// comment anchors, in-window disconnect/reconnect, behind-window fold + checkpoint disconnect/reconnect,
/// and owner reload persistence check.
pub fn two_client_100kib_loopback_disconnect_reconnect_and_fold() {
    let dir = make_temp_dir();
    let db_path = dir.path().join("text_loopback.sqlite");
    let store = SqliteTextStore::open(&db_path, SqliteOpenOptions::normal()).expect("open sqlite");

    let mut initial = String::with_capacity(110_000);
    for i in 0..1600 {
        initial.push_str(&format!(
            "line-{i:04}: collaborative text engine anchor-target-{i:04} 🚀日本語
"
        ));
    }
    assert!(initial.len() >= 100 * 1024, "doc bytes = {}", initial.len());

    let owner = Arc::new(ThingTextOwner::new(
        store.clone(),
        "thing-100k",
        "",
        ThingTextOptions::default(),
    ));
    assert!(owner.start(&initial).expect("start 100k"));

    let disc_a = Arc::new(AtomicBool::new(false));
    let disc_b = Arc::new(AtomicBool::new(false));

    let port_a = DisconnectablePort {
        inner: OwnerTextPort::new(
            Arc::clone(&owner),
            mark_of("person:alice"),
            Some(CursorOwner::Person { name: "Alice".into() }),
            true,
        ),
        disconnected: Arc::clone(&disc_a),
    };
    let port_b = DisconnectablePort {
        inner: OwnerTextPort::new(
            Arc::clone(&owner),
            mark_of("person:bob"),
            Some(CursorOwner::Person { name: "Bob".into() }),
            true,
        ),
        disconnected: Arc::clone(&disc_b),
    };

    let mut alice = TextSession::open(port_a).expect("open alice");
    let mut bob = TextSession::open(port_b).expect("open bob");
    alice.sync_log().expect("sync a");
    bob.sync_log().expect("sync b");

    let mut anchors = Vec::new();
    let base_text = alice.text().as_string();
    for idx in (50..1550).step_by(75) {
        let needle = format!("anchor-target-{idx:04}");
        let byte_pos = base_text.find(&needle).expect("find needle");
        let from = base_text[..byte_pos].encode_utf16().count();
        let to = from + needle.encode_utf16().count();
        anchors.push((needle, alice.anchor(from, to).expect("create anchor")));
    }
    assert_eq!(anchors.len(), 20);

    for round in 0..25 {
        let a_len = alice.text().utf16_len();
        let b_len = bob.text().utf16_len();
        alice.edit(&ChangeSet::from_single(round * 3, round * 3, "[A😀]", a_len).expect("a edit"));
        bob.edit(&ChangeSet::from_single(b_len - 1, b_len - 1, "[B🎉]", b_len).expect("b edit"));
        alice.send_one().expect("a send");
        bob.send_one().expect("b send");
        alice.sync_log().expect("a sync");
        bob.sync_log().expect("b sync");
    }
    alice.flush().expect("a flush 1");
    bob.flush().expect("b flush 1");
    alice.sync_log().expect("a sync 1");
    bob.sync_log().expect("b sync 1");
    assert_eq!(alice.text().as_string(), bob.text().as_string());

    disc_b.store(true, Ordering::SeqCst);
    let b_offline_len = bob.text().utf16_len();
    bob.edit(&ChangeSet::from_single(0, 0, "OFFLINE-BOB-1 ", b_offline_len).expect("b offline"));
    assert!(bob.send_one().is_err());

    for k in 0..10 {
        let len = alice.text().utf16_len();
        alice.edit(&ChangeSet::from_single(len, len, &format!("A-inwin-{k};"), len).expect("a inwin"));
        alice.flush().expect("a flush inwin");
    }
    disc_b.store(false, Ordering::SeqCst);
    bob.sync_log().expect("b catchup in-window");
    bob.flush().expect("b flush in-window");
    alice.sync_log().expect("a sync after b");

    let owner_after_p2 = owner.read().expect("owner p2").text;
    assert_eq!(alice.text().as_string(), owner_after_p2);
    assert_eq!(bob.text().as_string(), owner_after_p2);
    assert!(owner_after_p2.contains("OFFLINE-BOB-1 "));
    assert_eq!(alice.inner().ids(), bob.inner().ids());

    for (needle, anchor) in &anchors {
        match alice.range_of(anchor) {
            AnchorRange::Range { from, to, .. } => {
                assert_eq!(alice.text().slice_utf16(from, to).as_deref(), Some(needle.as_str()));
            }
            other => panic!("expected Range for {needle}, got {other:?}"),
        }
    }

    disc_b.store(true, Ordering::SeqCst);
    let b_len3 = bob.text().utf16_len();
    bob.edit(&ChangeSet::from_single(0, 0, "BEHIND-WINDOW-BOB ", b_len3).expect("b behind"));

    let folded_lineage = owner.force_fold().expect("force fold");
    alice.sync_log().expect("alice sync fold");
    assert_eq!(alice.lineage(), folded_lineage);
    let mut remapped_anchors = Vec::new();
    for (needle, anchor) in &anchors {
        match alice.range_of(anchor) {
            AnchorRange::Range {
                from,
                to,
                anchor: new_a,
            } => {
                assert_eq!(new_a.lineage, folded_lineage);
                assert_eq!(alice.text().slice_utf16(from, to).as_deref(), Some(needle.as_str()));
                remapped_anchors.push((needle.clone(), new_a));
            }
            other => panic!("expected remapped anchor across fold for {needle}, got {other:?}"),
        }
    }

    let scratch_len = 4096usize;
    let init_tail = "X".repeat(scratch_len);
    let start_len = alice.text().utf16_len();
    alice.edit(&ChangeSet::from_single(start_len, start_len, &init_tail, start_len).expect("init tail"));
    alice.flush().expect("flush init tail");
    for round in 0..35u8 {
        let ch = (b'A' + (round % 26)) as char;
        let replacement: String = std::iter::repeat_n(ch, scratch_len).collect();
        let len = alice.text().utf16_len();
        alice.edit(&ChangeSet::from_single(len - scratch_len, len, &replacement, len).expect("replace tail"));
        alice.flush().expect("flush replace tail");
    }
    assert!(
        owner.log().expect("log").first > bob.counter(),
        "Bob must be behind log window (first={} <= bob={})",
        owner.log().expect("log").first,
        bob.counter()
    );

    disc_b.store(false, Ordering::SeqCst);
    bob.sync_log().expect("bob resync behind window");
    bob.flush().expect("bob flush after resync");
    alice.sync_log().expect("alice final sync");
    bob.sync_log().expect("bob final sync");

    let final_owner = owner.read().expect("final owner").text;
    let final_alice = alice.text().as_string();
    let final_bob = bob.text().as_string();
    assert_eq!(final_alice, final_owner);
    assert_eq!(final_bob, final_owner);
    assert_eq!(sha256_hex(&final_alice), sha256_hex(&final_bob));
    assert_eq!(alice.inner().ids(), bob.inner().ids());
    assert!(final_owner.contains("BEHIND-WINDOW-BOB "));

    for (needle, anchor) in &remapped_anchors {
        let ra = alice.range_of(anchor);
        let rb = bob.range_of(anchor);
        assert_eq!(ra, rb, "anchor mismatch between alice and bob for {needle}");
        match ra {
            AnchorRange::Range { from, to, .. } => {
                assert_eq!(alice.text().slice_utf16(from, to).as_deref(), Some(needle.as_str()));
            }
            other => panic!("expected Range for remapped {needle}, got {other:?}"),
        }
    }

    alice.close().expect("close alice");
    bob.close().expect("close bob");

    drop(owner);
    drop(store);
    let reopened_store = SqliteTextStore::open(&db_path, SqliteOpenOptions::normal()).expect("reopen sqlite");
    let reloaded_owner = ThingTextOwner::new(reopened_store, "thing-100k", "", ThingTextOptions::default());
    assert_eq!(reloaded_owner.read().expect("reloaded read").text, final_owner);
}
