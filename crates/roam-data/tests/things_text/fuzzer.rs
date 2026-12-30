use roam_data::things::text::{
    AnchorRange, ChangeSet, FoldWatch, OutgoingBatch, OwnerState, Received, RopeText, StoredSnapshot, TextAnchor,
    TextClient, TextLog, TextOpened, TextRow, appended, apply_batch, fold_due, fold_step, fold_watch,
    fresh_owner_state, joined, snapshot_of_owner, stored_of, take,
};

struct SplitMix64(u64);

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_add(0x9E37_79B9_7F4A_7C15))
    }

    fn next_u64(&mut self) -> u64 {
        let mut z = self.0;
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn gen_range(&mut self, upper: usize) -> usize {
        if upper == 0 {
            return 0;
        }
        (self.next_u64() as usize) % upper
    }

    fn chance(&mut self, num: u64, den: u64) -> bool {
        (self.next_u64() % den) < num
    }
}

struct FuzzOwner {
    state: OwnerState,
    stored_log: TextLog,
    stored_snapshot: StoredSnapshot,
    weight: usize,
    all_rows: Vec<TextRow>,
    logs: Vec<TextLog>,
    window: usize,
    watch: FoldWatch,
    lineage_seq: u64,
}

impl FuzzOwner {
    fn new(initial: &str, window: usize) -> Self {
        let state = fresh_owner_state(initial, "l1".into());
        let stored_snapshot = stored_of(&state);
        let stored_log = TextLog {
            lineage: "l1".into(),
            first: 0,
            rows: Vec::new(),
        };
        let mut owner = Self {
            state,
            stored_log,
            stored_snapshot,
            weight: 0,
            all_rows: Vec::new(),
            logs: Vec::new(),
            window,
            watch: fold_watch(),
            lineage_seq: 1,
        };
        owner.publish();
        owner
    }

    fn open(&mut self, client_hint: Option<u64>) -> TextOpened {
        if let Some(cid) = client_hint
            && let Some(m) = self.state.members.get(cid)
        {
            return TextOpened {
                snapshot: snapshot_of_owner(&self.state),
                client: cid,
                taken: m.seq,
            };
        }
        let (step, cid) = joined(&self.state, "fuzz-mark");
        self.commit(step.state, step.row);
        TextOpened {
            snapshot: snapshot_of_owner(&self.state),
            client: cid,
            taken: 0,
        }
    }

    fn edit(&mut self, batch: &OutgoingBatch) -> bool {
        let Some(member) = self.state.members.get(batch.client) else {
            return false;
        };
        if batch.lineage != self.state.lineage {
            return false;
        }
        if batch.seq <= member.seq {
            return true;
        }
        let mut step = apply_batch(&self.state, batch.client, batch.seq, &batch.mutations);
        let counter = step.state.counter;
        take(&mut step.state, batch.client, batch.seq, counter);
        self.commit(step.state, step.row);
        let log_state = self.state.as_log_state();
        if fold_due(&log_state, batch.mutations.len(), &mut self.watch) {
            self.fold();
        }
        true
    }

    fn fold(&mut self) {
        self.lineage_seq += 1;
        let step = fold_step(&self.state, format!("l{}", self.lineage_seq));
        self.commit(step.state, step.row);
    }

    fn commit(&mut self, state: OwnerState, row: TextRow) {
        self.state = state;
        self.all_rows.push(row.clone());
        self.weight = appended(
            &mut self.stored_log,
            &mut self.stored_snapshot,
            &self.state,
            row,
            self.weight,
        );
        self.publish();
    }

    fn publish(&mut self) {
        let start = self.all_rows.len().saturating_sub(self.window);
        let kept = self.all_rows[start..].to_vec();
        let first = self.state.counter - kept.len() as u64;
        self.logs.push(TextLog {
            lineage: self.state.lineage.clone(),
            first,
            rows: kept,
        });
    }

    fn latest_log(&self) -> &TextLog {
        self.logs.last().expect("at least one published log")
    }
}

struct FuzzClient {
    client: TextClient,
    editor: RopeText,
    seen_log: usize,
    in_flight: Option<OutgoingBatch>,
    needs_resync: bool,
    ack_count: usize,
}

impl FuzzClient {
    fn open(owner: &mut FuzzOwner) -> Self {
        let opened = owner.open(None);
        let client = TextClient::new(&opened).expect("client");
        let editor = client.text().clone();
        Self {
            client,
            editor,
            seen_log: owner.logs.len() - 1,
            in_flight: None,
            needs_resync: false,
            ack_count: 0,
        }
    }

    fn apply_editor_changes(&mut self, cs: Option<ChangeSet>) {
        if let Some(changes) = cs {
            self.editor = changes.apply(&self.editor).expect("apply changes to editor");
        }
        assert_eq!(
            self.editor.as_string(),
            self.client.text().as_string(),
            "editor rope diverged from TextClient.text()"
        );
    }

    fn random_edit(&mut self, rng: &mut SplitMix64) {
        const TOKENS: &[&str] = &[
            "a",
            "bc",
            " ",
            "
",
            "😀",
            "🚀",
            "日本語",
            "x_y",
            "🎉!",
        ];
        let len = self.editor.utf16_len();
        let mut from = rng.gen_range(len + 1);
        if self.editor.splits_pair(from) {
            from -= 1;
        }
        let del_max = (len - from).min(6);
        let mut to = if del_max > 0 && rng.chance(1, 3) {
            from + 1 + rng.gen_range(del_max)
        } else {
            from
        };
        if self.editor.splits_pair(to) {
            to = (to + 1).min(len);
        }
        let ins = if to == from || rng.chance(1, 2) {
            TOKENS[rng.gen_range(TOKENS.len())]
        } else {
            ""
        };
        if from == to && ins.is_empty() {
            return;
        }
        let cs = ChangeSet::from_single(from, to, ins, len).expect("edit cs");
        self.editor = cs.apply(&self.editor).expect("editor apply");
        let corr = self.client.edit(&cs);
        self.apply_editor_changes(corr);
    }

    fn step_network(&mut self, owner: &mut FuzzOwner, rng: &mut SplitMix64) {
        if self.needs_resync && self.in_flight.is_none() {
            let opened = owner.open(Some(self.client.client()));
            let res = self.client.resync(&opened).expect("resync");
            assert_eq!(res.unconfirmed, 0);
            self.seen_log = owner.logs.len() - 1;
            self.needs_resync = false;
            self.apply_editor_changes(res.changes);
            return;
        }
        if let Some(batch) = self.in_flight.take() {
            let ok = owner.edit(&batch);
            if ok {
                self.ack_count += 1;
                if rng.chance(1, 5) {
                    self.client.failed(batch.seq);
                } else {
                    self.client.answered(batch.seq);
                }
            } else {
                self.client.declined(batch.seq);
                self.needs_resync = true;
            }
            return;
        }
        if self.seen_log + 1 < owner.logs.len() && rng.chance(1, 2) {
            let next_idx = self.seen_log + 1 + rng.gen_range(owner.logs.len() - self.seen_log - 1);
            let log = owner.logs[next_idx].clone();
            self.seen_log = next_idx;
            match self.client.receive(&log) {
                Received::Resync => self.needs_resync = true,
                Received::Changes { changes, .. } => self.apply_editor_changes(changes),
            }
            return;
        }
        if !self.needs_resync
            && let Some(batch) = self.client.send()
        {
            self.in_flight = Some(batch);
        }
    }

    fn settle(&mut self, owner: &mut FuzzOwner) {
        for _ in 0..500 {
            if let Some(batch) = self.in_flight.take() {
                if owner.edit(&batch) {
                    self.client.answered(batch.seq);
                } else {
                    self.client.declined(batch.seq);
                    self.needs_resync = true;
                }
            }
            if self.needs_resync {
                let opened = owner.open(Some(self.client.client()));
                let res = self.client.resync(&opened).expect("settle resync");
                assert_eq!(res.unconfirmed, 0);
                self.seen_log = owner.logs.len() - 1;
                self.needs_resync = false;
                self.apply_editor_changes(res.changes);
            }
            let log = owner.latest_log().clone();
            self.seen_log = owner.logs.len() - 1;
            match self.client.receive(&log) {
                Received::Resync => {
                    self.needs_resync = true;
                    continue;
                }
                Received::Changes { changes, .. } => self.apply_editor_changes(changes),
            }
            if let Some(batch) = self.client.send() {
                self.in_flight = Some(batch);
                continue;
            }
            if !self.client.pending() && self.client.counter() == owner.state.counter {
                break;
            }
        }
    }
}

fn maybe_add_anchor(c: &FuzzClient, rng: &mut SplitMix64, anchors: &mut Vec<TextAnchor>) {
    let len = c.editor.utf16_len();
    if len < 2 {
        return;
    }
    let mut from = rng.gen_range(len - 1);
    if c.editor.splits_pair(from) {
        from = from.saturating_sub(1);
    }
    let mut to = (from + 1 + rng.gen_range(4)).min(len);
    if c.editor.splits_pair(to) {
        to = (to + 1).min(len);
    }
    if from < to
        && let Some(a) = c.client.anchor(from, to)
    {
        anchors.push(a);
    }
}

fn check_anchors_monotone(client: &TextClient, anchors: &mut Vec<TextAnchor>) {
    let mut updated = Vec::with_capacity(anchors.len());
    for anchor in anchors.drain(..) {
        match client.range_of(&anchor) {
            AnchorRange::Range {
                from,
                to,
                anchor: renamed,
            } => {
                assert!(from < to && to <= client.text().utf16_len());
                assert!(!client.text().splits_pair(from) && !client.text().splits_pair(to));
                assert!(client.text().slice_utf16(from, to).is_some());
                updated.push(renamed);
            }
            AnchorRange::Deleted | AnchorRange::Lost => {}
        }
    }
    *anchors = updated;
}

/// Runs 64 deterministic seeds x 260 ops (16,640 ops) verifying convergence, zero lost solo edits,
/// monotone anchor preservation, and fold determinism.
pub fn run_things_text_property_fuzzer() {
    const SEEDS: u64 = 64;
    const OPS_PER_SEED: usize = 260;
    let mut total_ops = 0usize;

    for seed in 1..=SEEDS {
        let mut rng = SplitMix64::new(seed * 7919);
        let window = 4 + rng.gen_range(28);
        let mut owner = FuzzOwner::new(
            "seed😀 start
line two 🚀",
            window,
        );
        let n_clients = 2 + rng.gen_range(3);
        let mut clients: Vec<FuzzClient> = (0..n_clients).map(|_| FuzzClient::open(&mut owner)).collect();
        let mut anchors: Vec<TextAnchor> = Vec::new();

        for _ in 0..OPS_PER_SEED {
            total_ops += 1;
            let ci = rng.gen_range(clients.len());
            let roll = rng.gen_range(20);
            if roll < 8 {
                clients[ci].random_edit(&mut rng);
            } else if roll < 17 {
                clients[ci].step_network(&mut owner, &mut rng);
            } else if roll == 17 {
                maybe_add_anchor(&clients[0], &mut rng, &mut anchors);
            } else if roll == 18 {
                owner.fold();
            } else {
                check_anchors_monotone(&clients[0].client, &mut anchors);
            }
        }

        for c in &mut clients {
            c.settle(&mut owner);
        }
        for c in &mut clients {
            c.settle(&mut owner);
        }

        let expected_text = owner.state.text.text.as_string();
        for (idx, c) in clients.iter().enumerate() {
            assert!(!c.client.pending(), "seed {seed} client {idx} still pending");
            assert_eq!(
                c.client.text().as_string(),
                expected_text,
                "seed {seed} client {idx} text divergence"
            );
            assert_eq!(
                c.editor.as_string(),
                expected_text,
                "seed {seed} client {idx} editor divergence"
            );
            assert_eq!(
                c.client.ids(),
                &owner.state.text.ids,
                "seed {seed} client {idx} IdList divergence"
            );
        }
        check_anchors_monotone(&clients[0].client, &mut anchors);

        owner.fold();
        for c in &mut clients {
            c.settle(&mut owner);
            let (present_runs, deleted_runs) = c.client.ids().run_counts();
            assert_eq!(deleted_runs, 0, "seed {seed} fold left tombstones");
            assert!(present_runs <= 1, "seed {seed} fold left {present_runs} runs");
            assert_eq!(c.client.ids(), &owner.state.text.ids);
        }
    }

    let mut solo_owner = FuzzOwner::new("", 2);
    let mut solo = FuzzClient::open(&mut solo_owner);
    let mut rng = SplitMix64::new(0x5010_C11E);
    let mut expected_solo = String::new();
    for i in 0..80 {
        let token = format!("k{i}😀");
        let len = solo.editor.utf16_len();
        let cs = ChangeSet::from_single(len, len, &token, len).expect("solo cs");
        solo.editor = cs.apply(&solo.editor).expect("solo apply");
        let corr = solo.client.edit(&cs);
        solo.apply_editor_changes(corr);
        expected_solo.push_str(&token);
        if i % 5 == 0 {
            solo.step_network(&mut solo_owner, &mut rng);
        }
        if i % 11 == 0 {
            solo_owner.fold();
        }
    }
    solo.settle(&mut solo_owner);
    assert_eq!(solo_owner.state.text.text.as_string(), expected_solo);
    assert_eq!(solo.client.text().as_string(), expected_solo);
    assert!(total_ops >= 15_000, "executed {total_ops} ops");
}
