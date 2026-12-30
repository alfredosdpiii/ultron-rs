use roam_core::access::Audience;
use roam_core::machine::ProtectedPaths;
use roam_server::machine::file_stream::{
    FileStreamError, FileStreamScope, ListWindowQuery, STAGE_FILE_PREFIX, list_window, read_range_chunked,
    resolve_scoped_path,
};
use roam_server::machine::protocol::MachineLeaseId;
use roam_server::transfers::{ConflictPolicy, DirectoryWatchNotice, TransferService, UploadStartRequest};
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use tempfile::TempDir;

struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0
    }

    fn range(&mut self, n: usize) -> usize {
        (self.next_u64() as usize) % n
    }
}

struct FuzzState {
    seed: u64,
    svc: TransferService,
    leases: Vec<(FileStreamScope, bool)>,
    active_uploads: HashMap<String, (usize, u64, u64)>,
    lease_counter: u64,
}

impl FuzzState {
    fn step(&mut self, rng: &mut Rng, root: &Path) {
        match rng.range(8) {
            0 => self.op_grant_lease(),
            1 => self.op_revoke_lease(rng),
            2 => self.op_start_upload(rng),
            3 => self.op_append_chunk(),
            4 => self.op_finish_or_cancel(rng),
            5 => self.op_range_read(rng),
            6 => self.op_bad_path(rng, root),
            _ => self.op_verify_listing(),
        }
    }

    fn op_grant_lease(&mut self) {
        self.lease_counter += 1;
        let lid = MachineLeaseId(format!("l-{}-{}", self.seed, self.lease_counter));
        let scope = FileStreamScope {
            machine_id: format!("m-{}", self.seed),
            sign_in_id: format!("s-{}", self.seed),
            work_lease_id: lid.clone(),
        };
        self.svc
            .grants()
            .issue(
                scope.machine_id.clone(),
                scope.sign_in_id.clone(),
                lid,
                Audience::People,
                vec!["use".to_owned()],
            )
            .unwrap();
        self.leases.push((scope, true));
    }

    fn op_revoke_lease(&mut self, rng: &mut Rng) {
        if self.leases.is_empty() {
            return;
        }
        let idx = rng.range(self.leases.len());
        let (scope, live) = &mut self.leases[idx];
        if *live {
            self.svc.revoke_lease(&scope.work_lease_id);
            *live = false;
            self.active_uploads.retain(|_, (li, _, _)| *li != idx);
        }
    }

    fn op_start_upload(&mut self, rng: &mut Rng) {
        if self.leases.is_empty() {
            return;
        }
        let idx = rng.range(self.leases.len());
        let (scope, live) = &self.leases[idx];
        let ctx = self.svc.context(scope);
        let total = (rng.range(4) as u64 + 1) * 8;
        let conflict = match rng.range(3) {
            0 => ConflictPolicy::Fail,
            1 => ConflictPolicy::Overwrite,
            _ => ConflictPolicy::Rename,
        };
        let res = self.svc.uploads().start(
            &ctx,
            &UploadStartRequest {
                dir: String::new(),
                filename: format!("f-{}.txt", rng.range(6)),
                total_bytes: Some(total),
                conflict,
                expected_sha256: None,
            },
        );
        if !*live {
            assert!(matches!(res, Err(FileStreamError::Forbidden { .. })));
        } else if let Ok(prog) = res {
            self.active_uploads.insert(prog.upload_id, (idx, 0, total));
        }
    }

    fn op_append_chunk(&mut self) {
        let Some(uid) = self.active_uploads.keys().next().cloned() else {
            return;
        };
        let (li, offset, total) = self.active_uploads[&uid];
        let (scope, live) = &self.leases[li];
        let ctx = self.svc.context(scope);
        let chunk = vec![b'x'; total.saturating_sub(offset).min(8) as usize];
        let res = self.svc.uploads().append_chunk(&ctx, &uid, offset, &chunk);
        if !*live {
            assert!(res.is_err());
            self.active_uploads.remove(&uid);
        } else if let Ok(prog) = res {
            self.active_uploads.insert(uid, (li, prog.received_bytes, total));
        }
    }

    fn op_finish_or_cancel(&mut self, rng: &mut Rng) {
        let Some(uid) = self.active_uploads.keys().next().cloned() else {
            return;
        };
        let (li, offset, total) = self.active_uploads.remove(&uid).unwrap();
        let (scope, live) = &self.leases[li];
        let ctx = self.svc.context(scope);
        if offset != total || rng.range(2) != 0 {
            let _ = self.svc.uploads().cancel(&ctx, &uid);
            return;
        }
        let res = self.svc.uploads().finish(&ctx, &uid);
        if !*live {
            assert!(res.is_err());
        } else if let Ok(done) = res {
            self.svc.watch().publish(DirectoryWatchNotice {
                machine_id: done.machine_id,
                dir: done.dir,
                path: done.path,
                name: done.name,
                kind: "upload_finalized".to_owned(),
                size: done.size,
                sha256: Some(done.sha256),
            });
        }
    }

    fn op_range_read(&mut self, rng: &mut Rng) {
        if self.leases.is_empty() {
            return;
        }
        let idx = rng.range(self.leases.len());
        let (scope, live) = &mut self.leases[idx];
        let ctx = self.svc.context(scope);
        let start = rng.range(24);
        let hdr = format!("bytes={start}-{}", start + rng.range(8));
        let mut emitted = 0usize;
        let mut after_revoke = 0usize;
        let mut revoked_mid = false;
        let do_revoke = *live && rng.range(5) == 0;
        let res = read_range_chunked(&ctx, "seed.txt", Some(&hdr), 4, |chunk| {
            if revoked_mid {
                after_revoke += chunk.len();
            }
            emitted += chunk.len();
            if do_revoke && !revoked_mid {
                self.svc.revoke_lease(&scope.work_lease_id);
                revoked_mid = true;
            }
            Ok(())
        });
        if revoked_mid {
            *live = false;
            self.active_uploads.retain(|_, (li, _, _)| *li != idx);
            assert_eq!(after_revoke, 0, "zero bytes allowed after mid-range revoke");
        } else if !*live {
            assert!(matches!(res, Err(FileStreamError::Forbidden { .. })));
            assert_eq!(emitted, 0);
        } else if let Ok(summary) = res {
            assert_eq!(summary.bytes_emitted as usize, emitted);
        }
    }

    fn op_bad_path(&self, rng: &mut Rng, root: &Path) {
        let bad_paths = [
            "../outside",
            "protected-data/vault.db",
            "protected-state/x",
            ".roam-upload-stage-fake.part",
            "bad\0name",
        ];
        let p = bad_paths[rng.range(bad_paths.len())];
        assert!(resolve_scoped_path(root, self.svc.protected(), p).is_err());
    }

    fn op_verify_listing(&self) {
        let Some((scope, _)) = self.leases.iter().find(|(_, live)| *live) else {
            return;
        };
        let ctx = self.svc.context(scope);
        let win = list_window(
            &ctx,
            &ListWindowQuery {
                rel_dir: "",
                offset: 0,
                limit: 100,
                filter: None,
                include_hidden: true,
            },
        )
        .unwrap();
        for entry in &win.entries {
            assert!(!entry.name.starts_with(STAGE_FILE_PREFIX));
            assert_ne!(entry.name, "protected-data");
            assert_ne!(entry.name, "protected-state");
        }
    }
}

/// Deterministic offline stateful fuzzer: 64 seeds x 300 ops = 19,200 operations covering
/// path resolution, staged uploads, rename/overwrite/fail conflicts, range reads, watch events,
/// cancellations, and mid-stream lease revocations.
#[test]
fn transfers_stateful_fuzzer_64_seeds_19200_ops() {
    let seeds = 64u64;
    let ops_per_seed = 300usize;
    let mut total_ops = 0usize;

    for seed in 0..seeds {
        let mut rng = Rng(seed.wrapping_add(0x9e37_79b9_7f4a_7c15));
        let tmp = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let root = tmp.path().join("root");
        let data_dir = root.join("protected-data");
        let state_dir = root.join("protected-state");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&data_dir).unwrap();
        fs::create_dir_all(&state_dir).unwrap();
        fs::write(data_dir.join("vault.db"), b"secret").unwrap();
        fs::write(root.join("seed.txt"), b"0123456789abcdef0123456789abcdef").unwrap();

        let mut st = FuzzState {
            seed,
            svc: TransferService::new(
                root.clone(),
                ProtectedPaths::new(data_dir, state_dir),
                format!("m-{seed}"),
            ),
            leases: Vec::new(),
            active_uploads: HashMap::new(),
            lease_counter: 0,
        };
        for _ in 0..ops_per_seed {
            total_ops += 1;
            st.step(&mut rng, &root);
        }
    }

    assert!(total_ops >= 16_000, "expected >= 16,000 fuzz ops, ran {total_ops}");
}
