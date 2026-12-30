use roam_core::ThingId;
use roam_server::identity::wall_now_ms;
use roam_server::providers::{
    AccountStatus, ModelsJsonFile, ModelsJsonModelEntry, ProviderError, ProviderKind, ProviderRegistry,
    RegisterApiKeyParams, RegisterOAuthParams, RequiredCapabilities,
};
use roam_server::vault::{FileVaultBackend, SecretVault};
use std::collections::BTreeMap;
use std::sync::Arc;
use tempfile::TempDir;

fn make_scratch_dir() -> TempDir {
    let base = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    std::fs::create_dir_all(&base).unwrap();
    TempDir::new_in(base).unwrap()
}

struct SplitMix64(u64);

impl SplitMix64 {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn next_usize(&mut self, bound: usize) -> usize {
        (self.next_u64() as usize) % bound
    }
}

#[tokio::test]
async fn stateful_fuzzer_64_seeds_16640_ops_preserves_provider_invariants() {
    const SEEDS: u64 = 64;
    const OPS_PER_SEED: usize = 260;

    let dir = make_scratch_dir();
    let backend = Arc::new(FileVaultBackend::new(dir.path().join("vault_keys")));
    let vault_id = ThingId::try_from("th_provider_fuzz_vault").unwrap();
    let vault = Arc::new(SecretVault::open(&dir.path().join("vault.db"), backend, &vault_id).unwrap());

    let mut total_ops = 0usize;
    let secret_sentinel = "FUZZ_RAW_SECRET_DO_NOT_LEAK";
    let models = ["fixture-model-a", "fixture-model-b", "claude-sub-sonnet", "gpt-5-codex"];

    for seed in 1..=SEEDS {
        let seed_dir = dir.path().join(format!("seed-{seed}"));
        let reg = ProviderRegistry::open(&seed_dir, Arc::clone(&vault)).unwrap();
        let mut rng = SplitMix64(seed.wrapping_mul(0x517c_c1b7_2722_0a95));

        let mut acct_status: BTreeMap<String, AccountStatus> = BTreeMap::new();
        let mut acct_epoch: BTreeMap<String, u64> = BTreeMap::new();

        for op_idx in 0..OPS_PER_SEED {
            total_ops += 1;
            let acct = format!("acct-{}", rng.next_usize(3));
            let model = models[rng.next_usize(models.len())];

            match rng.next_usize(8) {
                0 => {
                    let res = reg.register_api_key_account(RegisterApiKeyParams {
                        person_id: "p-fuzz".to_owned(),
                        account_id: acct.clone(),
                        provider_kind: ProviderKind::OpenAiCompatible,
                        label: "Fuzz Key".to_owned(),
                        api_key: format!("{secret_sentinel}-{seed}-{op_idx}"),
                        endpoint_url: Some(format!("http://127.0.0.1:{}/v1", 10000 + (op_idx % 500))),
                    });
                    let view = res.unwrap();
                    let next_ep = acct_epoch.get(&acct).copied().unwrap_or(0) + 1;
                    assert_eq!(view.credential_epoch, next_ep);
                    acct_status.insert(acct, AccountStatus::Active);
                    acct_epoch.insert(view.account_id, next_ep);
                }
                1 => {
                    let res = reg.register_oauth_account(RegisterOAuthParams {
                        person_id: "p-fuzz".to_owned(),
                        account_id: acct.clone(),
                        provider_kind: ProviderKind::ClaudeSubscription,
                        label: "Fuzz OAuth".to_owned(),
                        grant_id: format!("g-{seed}-{op_idx}"),
                        access_token: format!("{secret_sentinel}-oauth-{seed}-{op_idx}"),
                        expires_at_ms: Some(wall_now_ms() + 120_000),
                        endpoint_url: None,
                    });
                    let view = res.unwrap();
                    let next_ep = acct_epoch.get(&acct).copied().unwrap_or(0) + 1;
                    assert_eq!(view.credential_epoch, next_ep);
                    acct_status.insert(acct, AccountStatus::Active);
                    acct_epoch.insert(view.account_id, next_ep);
                }
                2 => {
                    let res = reg.select_model("p-fuzz", &acct, model);
                    match acct_status.get(&acct) {
                        Some(AccountStatus::Revoked) => {
                            assert!(matches!(res, Err(ProviderError::AccountRevoked { .. })));
                        }
                        None => {
                            assert!(matches!(res, Err(ProviderError::AccountNotFound(_))));
                        }
                        Some(_) => {
                            let sel = res.unwrap();
                            assert_eq!(sel.credential_epoch, *acct_epoch.get(&acct).unwrap());
                        }
                    }
                }
                3 => {
                    let _ = reg.mark_expired("p-fuzz", &acct, 1);
                    if acct_status.get(&acct) == Some(&AccountStatus::Active) {
                        acct_status.insert(acct, AccountStatus::Expired);
                    }
                }
                4 => {
                    let expected_ep = acct_epoch.get(&acct).copied();
                    let r1 = reg.refresh_oauth_account("p-fuzz", &acct, expected_ep);
                    let r2 = reg.refresh_oauth_account("p-fuzz", &acct, expected_ep);
                    let (o1, o2) = tokio::join!(r1, r2);
                    assert_eq!(reg.in_flight_refresh_count(), 0);
                    if let (Ok(a), Ok(b)) = (&o1, &o2) {
                        assert_eq!(a.new_epoch, b.new_epoch);
                    }
                    if let Ok(done) = o1.or(o2) {
                        acct_epoch.insert(acct.clone(), done.new_epoch);
                        acct_status.insert(acct, AccountStatus::Active);
                    }
                }
                5 => {
                    let ep = format!("http://127.0.0.1:{}/v1/custom", 20000 + (op_idx % 500));
                    let res = reg.update_custom_endpoint("p-fuzz", &acct, &ep);
                    if acct_status.get(&acct) == Some(&AccountStatus::Revoked) {
                        assert!(matches!(res, Err(ProviderError::AccountRevoked { .. })));
                    }
                }
                6 => {
                    let file = ModelsJsonFile {
                        version: 1,
                        providers: BTreeMap::new(),
                        models: vec![ModelsJsonModelEntry {
                            id: format!("mj-{seed}-{op_idx}"),
                            provider_kind: ProviderKind::OpenAiCompatible,
                            display_name: "Fuzz Model".to_owned(),
                            context_window: 64_000,
                            max_output_tokens: 4_096,
                            cost: Default::default(),
                            capabilities: Default::default(),
                            endpoint_override: None,
                        }],
                    };
                    let _ = reg.write_models_json(file).unwrap();
                    let _ = reg.reload_models_json().unwrap();
                }
                _ => {
                    let res = reg.revoke_account("p-fuzz", &acct);
                    if acct_status.contains_key(&acct) {
                        let view = res.unwrap();
                        assert_eq!(view.status, AccountStatus::Revoked);
                        acct_status.insert(acct.clone(), AccountStatus::Revoked);
                        acct_epoch.insert(acct, view.credential_epoch);
                    }
                }
            }

            let snap = reg.snapshot("p-fuzz").unwrap();
            if let Some(sel) = &snap.selected {
                let resolved =
                    reg.resolve_for_turn("p-fuzz", None, None, RequiredCapabilities::default(), wall_now_ms());
                let cur_status = acct_status.get(&sel.account_id).copied();
                let cur_epoch = acct_epoch.get(&sel.account_id).copied().unwrap_or(0);
                if cur_status == Some(AccountStatus::Revoked) {
                    assert!(
                        matches!(resolved, Err(ProviderError::AccountRevoked { .. })),
                        "InvRevokedBlocksRequest violated for {}",
                        sel.account_id
                    );
                } else if sel.credential_epoch != cur_epoch {
                    assert!(
                        matches!(resolved, Err(ProviderError::StaleCredentialEpoch { .. })),
                        "InvActiveCredentialEpoch violated"
                    );
                }
            }

            if op_idx % 20 == 0 {
                let wv = serde_json::to_string(&reg.worker_view("p-fuzz").unwrap()).unwrap();
                assert!(!wv.contains(secret_sentinel), "InvNoRawSecretInView violated!");
            }
        }
    }

    assert!(total_ops >= 16_000, "expected >= 16,000 fuzz ops, ran {total_ops}");
}
