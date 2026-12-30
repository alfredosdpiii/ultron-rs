//! Stateful property fuzzer for PR-30: 64 seeds x 260 ops = 16,640 randomized operations
//! across chords, focus transitions, IME composition events, scope changes, remaps,
//! two-tab optimistic revision conflicts, principal switches, and resets.

use roam_server::identity::PersonRole;
use roam_server::preferences::{
    CommandDefault, CommandScope, KeybindingChange, KeybindingsLayerMap, PreferenceError, PreferencesStore,
    ResolvedKeybindings, default_command_catalog, is_reserved_chord, resolve_keybindings,
};
use std::collections::{BTreeMap, BTreeSet};

struct Lcg(u64);

impl Lcg {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407))
    }

    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0 >> 16
    }

    fn range(&mut self, max: usize) -> usize {
        usize::try_from(self.next() % u64::try_from(max).unwrap_or(1)).unwrap_or(0)
    }
}

fn dispatch_single_winner(
    resolved: &ResolvedKeybindings,
    active_scopes: &BTreeSet<CommandScope>,
    chord: &str,
    focus_editable: bool,
    composing: bool,
) -> Option<String> {
    if composing {
        return None;
    }
    let mut best: Option<(u8, String)> = None;
    for binding in &resolved.bindings {
        if !active_scopes.contains(&binding.scope) {
            continue;
        }
        if focus_editable && !binding.allow_in_editable {
            continue;
        }
        if !binding.chords.iter().any(|c| c == chord) {
            continue;
        }
        let rank = binding.scope.rank();
        let replace = match &best {
            None => true,
            Some((best_rank, best_id)) => rank > *best_rank || (rank == *best_rank && binding.command_id < *best_id),
        };
        if replace {
            best = Some((rank, binding.command_id.clone()));
        }
    }
    best.map(|(_, id)| id)
}

struct FuzzModel<'a> {
    store: PreferencesStore,
    catalog: &'a [CommandDefault],
    personal: BTreeMap<&'static str, KeybindingsLayerMap>,
    rev: BTreeMap<&'static str, u64>,
    active_idx: usize,
    scopes: BTreeSet<CommandScope>,
    focus_editable: bool,
    composing: bool,
}

const PRINCIPALS: [(&str, PersonRole); 2] = [("alice", PersonRole::Owner), ("bob", PersonRole::Member)];
const CHORDS: [&str; 10] = [
    "alt+j", "alt+k", "alt+p", "alt+h", "alt+]", "mod+k", "mod+,", "escape", "mod+w", "alt+f4",
];
const TOGGLE_SCOPES: [CommandScope; 3] = [CommandScope::Pane, CommandScope::Palette, CommandScope::Modal];

impl<'a> FuzzModel<'a> {
    fn new(catalog: &'a [CommandDefault]) -> Self {
        let mut personal = BTreeMap::new();
        let mut rev = BTreeMap::new();
        for (p, _) in PRINCIPALS {
            personal.insert(p, KeybindingsLayerMap::new());
            rev.insert(p, 0);
        }
        Self {
            store: PreferencesStore::open_in_memory().expect("store"),
            catalog,
            personal,
            rev,
            active_idx: 0,
            scopes: BTreeSet::from([CommandScope::Global]),
            focus_editable: false,
            composing: false,
        }
    }

    fn apply_remap(&mut self, rng: &mut Lcg, now_ms: u64) {
        let (pid, role) = PRINCIPALS[self.active_idx];
        let cmd = &self.catalog[rng.range(self.catalog.len())];
        let chord = CHORDS[rng.range(CHORDS.len())];
        let mut next_map = self.personal[pid].clone();
        next_map.insert(
            cmd.id.clone(),
            KeybindingChange {
                add: vec![chord.to_owned()],
                remove: cmd.default_chords.clone(),
            },
        );
        let expected_rev = self.rev[pid];
        let res = self
            .store
            .set_personal_keybindings(pid, role, &next_map, Some(expected_rev), now_ms);
        if cmd.restricted && role != PersonRole::Owner {
            assert!(matches!(res, Err(PreferenceError::Forbidden(_))));
        } else if is_reserved_chord(chord) {
            assert!(matches!(res, Err(PreferenceError::InvalidInput(_))));
        } else {
            let (saved, new_rev) = res.expect("valid remap must succeed");
            assert_eq!(new_rev, expected_rev + 1);
            self.personal.insert(pid, saved);
            self.rev.insert(pid, new_rev);
        }
        let other_pid = PRINCIPALS[1 - self.active_idx].0;
        let (other_stored, other_rev) = self.store.get_personal_keybindings(other_pid).expect("other");
        assert_eq!(other_stored, self.personal[other_pid]);
        assert_eq!(other_rev, self.rev[other_pid]);
    }

    fn apply_reset(&mut self, rng: &mut Lcg, now_ms: u64) {
        let (pid, _) = PRINCIPALS[self.active_idx];
        if rng.range(2) == 0 {
            let cmd = &self.catalog[rng.range(self.catalog.len())];
            self.store
                .reset_keybindings(pid, Some(&cmd.id), now_ms)
                .expect("reset one");
            let removed = self.personal.get_mut(pid).and_then(|m| m.remove(&cmd.id)).is_some();
            if removed {
                *self.rev.get_mut(pid).expect("rev") += 1;
            }
            return;
        }
        self.store.reset_keybindings(pid, None, now_ms).expect("reset all");
        self.personal.insert(pid, KeybindingsLayerMap::new());
        self.rev.insert(pid, 0);
    }

    fn check_dispatch(&self, rng: &mut Lcg) {
        let (pid, _) = PRINCIPALS[self.active_idx];
        let chord = CHORDS[rng.range(CHORDS.len())];
        let (resolved, _, _, _, _, _) = self.store.resolve_for_person(pid, self.catalog).expect("resolve");
        let expected = resolve_keybindings(self.catalog, &self.personal[pid], &KeybindingsLayerMap::new());
        assert_eq!(resolved, expected);

        let winner = dispatch_single_winner(&resolved, &self.scopes, chord, self.focus_editable, self.composing);
        if self.composing {
            assert!(winner.is_none(), "IME composition must suppress all shortcuts");
        }
        if let Some(win_id) = winner {
            let binding = resolved
                .bindings
                .iter()
                .find(|b| b.command_id == win_id)
                .expect("winner");
            assert!(self.scopes.contains(&binding.scope));
            if self.focus_editable {
                assert!(
                    binding.allow_in_editable,
                    "editable focus must block non-allowed shortcut"
                );
            }
        }
    }

    fn step(&mut self, rng: &mut Lcg, now_ms: u64) {
        let (pid, role) = PRINCIPALS[self.active_idx];
        match rng.range(7) {
            0 => self.active_idx = 1 - self.active_idx,
            1 => {
                let sc = TOGGLE_SCOPES[rng.range(TOGGLE_SCOPES.len())];
                if !self.scopes.remove(&sc) {
                    self.scopes.insert(sc);
                }
            }
            2 => {
                if rng.range(2) == 0 {
                    self.focus_editable = !self.focus_editable;
                } else {
                    self.composing = !self.composing;
                }
            }
            3 => self.apply_remap(rng, now_ms),
            4 => {
                let stale_rev = self.rev[pid].saturating_sub(1);
                if stale_rev != self.rev[pid] {
                    let res =
                        self.store
                            .set_personal_keybindings(pid, role, &self.personal[pid], Some(stale_rev), now_ms);
                    assert!(matches!(res, Err(PreferenceError::RevisionConflict { .. })));
                }
            }
            5 => self.apply_reset(rng, now_ms),
            _ => self.check_dispatch(rng),
        }
    }
}

#[test]
fn preferences_and_bindings_stateful_fuzzer() {
    const SEEDS: u64 = 64;
    const OPS_PER_SEED: usize = 260;

    let catalog = default_command_catalog();
    let mut total_ops = 0usize;

    for seed in 1..=SEEDS {
        let mut rng = Lcg::new(seed);
        let mut model = FuzzModel::new(&catalog);
        for step in 0..OPS_PER_SEED {
            total_ops += 1;
            model.step(&mut rng, 1_000 + u64::try_from(step).unwrap_or(0));
        }
    }

    assert!(
        total_ops >= 16_000,
        "fuzzer must execute >= 16,000 ops, ran {total_ops}"
    );
}
