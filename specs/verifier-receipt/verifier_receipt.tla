---- MODULE verifier_receipt ----
\* Verifier receipt binding (`write_verifier_receipt`, `check_verifier_receipt`), `verify_swarm` TOCTOU,
\* and `rlm.merge(require_verifier=True)` child-worktree verification gate.
\*
\* Code (names a reviewer can open):
\*   packages/coding-agent/src/ultron/rlm/runtime.py        verify_swarm (does not snapshot target ref before
\*                                                          spawning lanes; writes receipt for HEAD after collect),
\*                                                          merge (calls pstack_verify.require_merge_verifiers)
\*   packages/coding-agent/src/ultron/rlm/pstack_verify.py  write_verifier_receipt (hardcodes "HEAD"),
\*                                                          check_verifier_receipt (_match_receipt_revision),
\*                                                          require_merge_verifiers, _extract_merge_targets
\*                                                          (skips non-dict items like SpawnHandle/str and falls
\*                                                          back to parent (cwd, "HEAD"))
\*   crates/session-core/src/situational_skills.rs          verifier_receipt_refusal
\*
\* Two modeled bugs in current code:
\* 1. verify_swarm TOCTOU / target mismatch: verify_swarm(target) spawns 4 lanes verifying commit C1, then
\*    while lanes run HEAD moves to unverified commit C2 (or target != HEAD); write_verifier_receipt reads
\*    HEAD AFTER collect and stamps PASS on unverified C2!
\* 2. rlm.merge(items, require_verifier=True) fallback bypass: when items are SpawnHandles or string IDs
\*    (no "worktree" dict) or mixed with a verified dict, _extract_merge_targets skips them and falls back
\*    to checking parent HEAD, allowing an unverified child worktree commit to merge!
EXTENDS Naturals, FiniteSets

CONSTANTS
  \* FALSE models current verify_swarm / write_verifier_receipt (reads HEAD after collect, no pre-snapshot).
  \* TRUE models snapshotting (head, tree, patchId) of `target` before spawning lanes and refusing to stamp
  \* if `target` moved (or stamping the snapshotted target revision, never an unverified HEAD).
  SNAPSHOT_TARGET_BEFORE_VERIFY,
  \* FALSE models current _extract_merge_targets (skips non-dict handles and falls back to parent HEAD).
  \* TRUE models requiring a verified receipt for EVERY child target (never falling back to parent HEAD or
  \* skipping unresolved handles).
  STRICT_MERGE_TARGETS

Commits == {1, 2}

VARIABLES
  \* Current HEAD commit of parent repo (1 initially; may advance to 2).
  parentHead,
  \* Current commit of child worktree (1 = base, 2 = child's new commit).
  childCommit,
  \* Set of (repo, commit) pairs actually verified by verifier lanes: repo \in {"parent", "child"}.
  actuallyVerified,
  \* Active verify_swarm run on parent:
  \*   swarmState: "idle", "running"
  \*   swarmTarget: commit targeted (1 or 2)
  \*   swarmSnap: snapshotted commit before lanes ran (0 if not snapshotted)
  swarmState,
  swarmTarget,
  swarmSnap,
  \* Written verifier receipt per repo: 0 = none, else commit number stamped PASS.
  parentReceipt,
  childReceipt,
  \* Whether a receipt was stamped PASS on a commit that was NEVER actually verified.
  stampedUnverified,
  \* Whether rlm.merge(require_verifier=True) allowed merging an unverified child commit.
  mergedUnverified

vars == <<parentHead, childCommit, actuallyVerified, swarmState, swarmTarget, swarmSnap,
          parentReceipt, childReceipt, stampedUnverified, mergedUnverified>>

init ==
  /\ parentHead = 1
  /\ childCommit = 2
  /\ actuallyVerified = {}
  /\ swarmState = "idle"
  /\ swarmTarget = 0
  /\ swarmSnap = 0
  /\ parentReceipt = 0
  /\ childReceipt = 0
  /\ stampedUnverified = FALSE
  /\ mergedUnverified = FALSE

\* Start verify_swarm on parent targeting current parentHead (commit 1).
StartVerifySwarm ==
  /\ swarmState = "idle"
  /\ swarmState' = "running"
  /\ swarmTarget' = parentHead
  /\ swarmSnap' = IF SNAPSHOT_TARGET_BEFORE_VERIFY THEN parentHead ELSE 0
  /\ actuallyVerified' = actuallyVerified \cup {<<"parent", parentHead>>}
  /\ UNCHANGED <<parentHead, childCommit, parentReceipt, childReceipt, stampedUnverified, mergedUnverified>>

\* A new commit lands on parentHead (moving 1 -> 2), possibly WHILE verify_swarm is running!
CommitOnParent ==
  /\ parentHead = 1
  /\ parentHead' = 2
  /\ UNCHANGED <<childCommit, actuallyVerified, swarmState, swarmTarget, swarmSnap,
                 parentReceipt, childReceipt, stampedUnverified, mergedUnverified>>

\* verify_swarm finishes collecting lanes and writes receipt.
FinishVerifySwarm ==
  /\ swarmState = "running"
  /\ IF SNAPSHOT_TARGET_BEFORE_VERIFY
     THEN IF parentHead = swarmSnap
          THEN /\ parentReceipt' = swarmSnap
               /\ stampedUnverified' = (stampedUnverified \/ ~(<<"parent", swarmSnap>> \in actuallyVerified))
               /\ swarmState' = "idle"
               /\ UNCHANGED <<parentHead, childCommit, actuallyVerified, swarmTarget, swarmSnap, childReceipt, mergedUnverified>>
          ELSE \* Target moved mid-verification -> refuse to stamp receipt!
               /\ swarmState' = "idle"
               /\ UNCHANGED <<parentHead, childCommit, actuallyVerified, swarmTarget, swarmSnap, parentReceipt, childReceipt, stampedUnverified, mergedUnverified>>
     ELSE \* Current code: reads current parentHead AFTER collect and stamps PASS on it!
          /\ parentReceipt' = parentHead
          /\ stampedUnverified' = (stampedUnverified \/ ~(<<"parent", parentHead>> \in actuallyVerified))
          /\ swarmState' = "idle"
          /\ UNCHANGED <<parentHead, childCommit, actuallyVerified, swarmTarget, swarmSnap, childReceipt, mergedUnverified>>

\* Independent verifier verifies child worktree commit and writes childReceipt.
VerifyChild ==
  /\ childReceipt = 0
  /\ actuallyVerified' = actuallyVerified \cup {<<"child", childCommit>>}
  /\ childReceipt' = childCommit
  /\ UNCHANGED <<parentHead, childCommit, swarmState, swarmTarget, swarmSnap,
                 parentReceipt, stampedUnverified, mergedUnverified>>

\* Parent calls rlm.merge([child_handle], require_verifier=True) where child_handle is a SpawnHandle / id (not dict with worktree).
MergeChildHandle ==
  /\ IF STRICT_MERGE_TARGETS
     THEN \* Must verify childReceipt matches childCommit; never fall back to parentReceipt!
          /\ childReceipt = childCommit
          /\ mergedUnverified' = (mergedUnverified \/ ~(<<"child", childCommit>> \in actuallyVerified))
          /\ UNCHANGED <<parentHead, childCommit, actuallyVerified, swarmState, swarmTarget, swarmSnap,
                         parentReceipt, childReceipt, stampedUnverified>>
     ELSE \* Current code: _extract_merge_targets gets [] for SpawnHandle -> falls back to (cwd, "HEAD") -> checks parentReceipt!
          /\ parentReceipt = parentHead
          /\ mergedUnverified' = (mergedUnverified \/ ~(<<"child", childCommit>> \in actuallyVerified))
          /\ UNCHANGED <<parentHead, childCommit, actuallyVerified, swarmState, swarmTarget, swarmSnap,
                         parentReceipt, childReceipt, stampedUnverified>>

Next ==
  \/ StartVerifySwarm
  \/ CommitOnParent
  \/ FinishVerifySwarm
  \/ VerifyChild
  \/ MergeChildHandle

Spec == init /\ [][Next]_vars

\* --- Invariants ---

\* A PASS receipt is never written for a commit that was not verified by the swarm.
ReceiptMatchesVerifiedCommit == ~stampedUnverified

\* rlm.merge(require_verifier=True) never merges a child commit that has not been verified.
NoUnverifiedMerge == ~mergedUnverified

\* Whenever parentReceipt matches parentHead, that commit was actually verified (assuming no TOCTOU stamp).
NoStaleVerdict ==
  (~stampedUnverified /\ parentReceipt = parentHead) => (<<"parent", parentHead>> \in actuallyVerified)

====
