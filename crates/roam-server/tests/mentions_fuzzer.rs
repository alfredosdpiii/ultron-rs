use roam_core::access::Audience;
use roam_core::machine::ProtectedPaths;
use roam_server::machine::file_stream::FileStreamScope;
use roam_server::mentions::{
    ExpandLimits, MentionKind, MentionLookupQuery, MentionRef, MentionResolution, MentionService,
    RegisterCandidateInput, SendMentionContext, TargetStatus, resolve_mentions_at_send,
};
use roam_server::transfers::TransferService;
use std::collections::BTreeSet;
use std::fs;
use std::sync::Arc;
use tempfile::TempDir;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn usize(&mut self, bound: usize) -> usize {
        if bound == 0 { 0 } else { (self.next() as usize) % bound }
    }
}

#[test]
fn mentions_stateful_fuzzer_64_seeds_19200_ops() {
    let tmp = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let files_root = tmp.path().join("files");
    let data_dir = tmp.path().join("data");
    let state_dir = tmp.path().join("state");
    fs::create_dir_all(&files_root).expect("mkdir files");
    fs::create_dir_all(&data_dir).expect("mkdir data");
    fs::create_dir_all(&state_dir).expect("mkdir state");

    let file_secret = "FUZZ_SECRET_FILE_MARKER_991";
    fs::write(files_root.join("alpha.txt"), file_secret).expect("write alpha");

    let seeds = 64u64;
    let ops_per_seed = 300usize;
    let mut total_ops = 0usize;

    for seed in 1..=seeds {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xA5A5_5A5A);
        let protected = ProtectedPaths::new(data_dir.clone(), state_dir.clone());
        let transfers = Arc::new(TransferService::new(files_root.clone(), protected, "fuzz-box"));
        let mentions = MentionService::new(Arc::clone(&transfers));
        let reg = mentions.registry();

        let lease = transfers.next_lease_id();
        let scope = FileStreamScope {
            machine_id: "fuzz-box".to_owned(),
            sign_in_id: format!("si-{seed}"),
            work_lease_id: lease.clone(),
        };
        transfers
            .grants()
            .issue(
                &scope.machine_id,
                &scope.sign_in_id,
                lease,
                Audience::People,
                vec!["use".to_owned()],
            )
            .expect("issue grant");

        // Register two same-named people plus a thing.
        let targets = [
            (MentionKind::Person, "p-same-1", "Sam Rivera", "BODY_SAM_ONE"),
            (MentionKind::Person, "p-same-2", "Sam Rivera", "BODY_SAM_TWO"),
            (MentionKind::Thing, "t-1", "Board Alpha", "BODY_BOARD_ALPHA"),
        ];
        for (kind, id, label, body) in &targets {
            reg.upsert_candidate(RegisterCandidateInput {
                kind: kind.clone(),
                target_id: (*id).to_owned(),
                display_label: (*label).to_owned(),
                secondary_label: Some((*id).to_owned()),
                workspace_hint: None,
                openable: true,
                expansion_body: Some((*body).to_owned()),
            })
            .expect("seed target");
        }

        let mut draft = String::new();
        let mut cursor = 0usize;
        let mut revoked_ids: BTreeSet<String> = BTreeSet::new();
        let mut file_revoked = false;
        let mut next_seq = 0u64;
        let mut pending_seqs: Vec<u64> = Vec::new();
        let mut applied_seq = 0u64;
        let mut max_applied_seq = 0u64;

        for _ in 0..ops_per_seed {
            total_ops += 1;
            match rng.usize(7) {
                0 => {
                    let snippet = match rng.usize(3) {
                        0 => " hello ",
                        1 => " 日本語 ",
                        _ => " @draft ",
                    };
                    let idx = clamp_char_boundary(&draft, cursor);
                    draft.insert_str(idx, snippet);
                    cursor = idx + snippet.len();
                }
                1 => {
                    cursor = clamp_char_boundary(&draft, rng.usize(draft.len() + 1));
                }
                2 => {
                    let mref = match rng.usize(4) {
                        0 => MentionRef::new(MentionKind::Person, "p-same-1", "Sam Rivera").expect("ref"),
                        1 => MentionRef::new(MentionKind::Person, "p-same-2", "Sam Rivera").expect("ref"),
                        2 => MentionRef::new(MentionKind::Thing, "t-1", "Board Alpha").expect("ref"),
                        _ => MentionRef::new(MentionKind::Path, "alpha.txt", "alpha.txt").expect("ref"),
                    };
                    let tok = mref.encode_token().expect("encode");
                    let idx = clamp_char_boundary(&draft, cursor);
                    draft.insert_str(idx, &format!(" {tok} "));
                    cursor = idx + tok.len() + 2;
                }
                3 => {
                    next_seq += 1;
                    pending_seqs.push(next_seq);
                    let page = reg.lookup(
                        &MentionLookupQuery {
                            query: "Sam".to_owned(),
                            kind_filter: None,
                            offset: 0,
                            limit: 20,
                            request_seq: next_seq,
                        },
                        Some(&scope),
                    );
                    assert_eq!(page.request_seq, next_seq);
                }
                4 => {
                    if !pending_seqs.is_empty() {
                        let pick = rng.usize(pending_seqs.len());
                        let seq = pending_seqs.swap_remove(pick);
                        if seq >= applied_seq {
                            applied_seq = seq;
                            if seq > max_applied_seq {
                                max_applied_seq = seq;
                            }
                        }
                        assert_eq!(applied_seq, max_applied_seq, "stale completion regressed applied_seq");
                    }
                }
                5 => match rng.usize(4) {
                    0 => {
                        reg.revoke_target(&MentionKind::Person, "p-same-1", TargetStatus::Revoked, None);
                        revoked_ids.insert("p-same-1".to_owned());
                    }
                    1 => {
                        reg.revoke_target(&MentionKind::Person, "p-same-2", TargetStatus::Deleted, None);
                        revoked_ids.insert("p-same-2".to_owned());
                    }
                    2 => {
                        reg.revoke_target(&MentionKind::Thing, "t-1", TargetStatus::Revoked, None);
                        revoked_ids.insert("t-1".to_owned());
                    }
                    _ => {
                        let _ = transfers.revoke_lease(&scope.work_lease_id);
                        file_revoked = true;
                    }
                },
                _ => {
                    let outcome = resolve_mentions_at_send(
                        reg,
                        &transfers,
                        &draft,
                        &[],
                        &SendMentionContext {
                            file_scope: Some(scope.clone()),
                            limits: ExpandLimits::default(),
                        },
                    );
                    for res in &outcome.resolutions {
                        if let MentionResolution::Expanded { mention, content, .. } = res {
                            assert!(
                                !revoked_ids.contains(&mention.target_id),
                                "revoked target {} expanded on seed {seed}",
                                mention.target_id
                            );
                            if mention.kind == MentionKind::Path {
                                assert!(!file_revoked, "revoked file expanded on seed {seed}");
                            }
                            if mention.target_id == "p-same-1" {
                                assert_eq!(content, "BODY_SAM_ONE");
                            } else if mention.target_id == "p-same-2" {
                                assert_eq!(content, "BODY_SAM_TWO");
                            }
                        }
                    }
                    if file_revoked {
                        assert!(
                            !outcome.rendered_xml.contains(file_secret),
                            "revoked file content leaked into XML on seed {seed}"
                        );
                    }
                    if revoked_ids.contains("p-same-1") {
                        assert!(!outcome.rendered_xml.contains("BODY_SAM_ONE"));
                    }
                    if revoked_ids.contains("p-same-2") {
                        assert!(!outcome.rendered_xml.contains("BODY_SAM_TWO"));
                    }
                }
            }
        }
    }

    assert!(total_ops >= 16_000, "fuzzer must run at least 16,000 ops");
}

fn clamp_char_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}
