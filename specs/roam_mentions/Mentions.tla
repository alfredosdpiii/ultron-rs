---- MODULE Mentions ----
EXTENDS Naturals, FiniteSets, Sequences

CONSTANTS
    Targets,
    SameNameTargets,
    MaxSeq,
    SKIP_RESOLVE_AT_SEND,
    COLLAPSE_SAME_NAME_IDS,
    EXPAND_REVOKED_TARGET,
    APPLY_STALE_COMPLETION

ASSUME SameNameTargets \subseteq Targets
ASSUME Cardinality(SameNameTargets) >= 2
ASSUME MaxSeq >= 2

VARIABLES
    access,
    draftTokens,
    nextSeq,
    appliedSeq,
    maxAppliedSeq,
    pendingSeqs,
    sentExpansions,
    sentRefusals

vars == <<access, draftTokens, nextSeq, appliedSeq, maxAppliedSeq, pendingSeqs, sentExpansions, sentRefusals>>

TypeOK ==
    /\ access \in [Targets -> {"allowed", "revoked"}]
    /\ draftTokens \subseteq Targets
    /\ nextSeq \in 0..MaxSeq
    /\ appliedSeq \in 0..MaxSeq
    /\ maxAppliedSeq \in 0..MaxSeq
    /\ pendingSeqs \subseteq (1..MaxSeq)
    /\ sentExpansions \subseteq [target: Targets, resolvedAtSend: BOOLEAN, wasAllowed: BOOLEAN, distinctId: BOOLEAN]
    /\ sentRefusals \subseteq Targets

Init ==
    /\ access = [t \in Targets |-> "allowed"]
    /\ draftTokens = {}
    /\ nextSeq = 0
    /\ appliedSeq = 0
    /\ maxAppliedSeq = 0
    /\ pendingSeqs = {}
    /\ sentExpansions = {}
    /\ sentRefusals = {}

RequestCompletion ==
    /\ nextSeq < MaxSeq
    /\ nextSeq' = nextSeq + 1
    /\ pendingSeqs' = pendingSeqs \cup {nextSeq + 1}
    /\ UNCHANGED <<access, draftTokens, appliedSeq, maxAppliedSeq, sentExpansions, sentRefusals>>

ReceiveCompletion(s) ==
    /\ s \in pendingSeqs
    /\ pendingSeqs' = pendingSeqs \ {s}
    /\ IF s >= appliedSeq
       THEN /\ appliedSeq' = s
            /\ maxAppliedSeq' = IF s > maxAppliedSeq THEN s ELSE maxAppliedSeq
       ELSE IF APPLY_STALE_COMPLETION
            THEN /\ appliedSeq' = s
                 /\ UNCHANGED maxAppliedSeq
            ELSE UNCHANGED <<appliedSeq, maxAppliedSeq>>
    /\ UNCHANGED <<access, draftTokens, nextSeq, sentExpansions, sentRefusals>>

InsertMention(t) ==
    /\ t \in Targets
    /\ draftTokens' = draftTokens \cup {t}
    /\ UNCHANGED <<access, nextSeq, appliedSeq, maxAppliedSeq, pendingSeqs, sentExpansions, sentRefusals>>

RevokeTarget(t) ==
    /\ t \in Targets
    /\ access[t] = "allowed"
    /\ access' = [access EXCEPT ![t] = "revoked"]
    /\ UNCHANGED <<draftTokens, nextSeq, appliedSeq, maxAppliedSeq, pendingSeqs, sentExpansions, sentRefusals>>

SendMention(t) ==
    /\ t \in draftTokens
    /\ LET isAllowed == access[t] = "allowed"
           isDistinct == ~(COLLAPSE_SAME_NAME_IDS /\ t \in SameNameTargets)
       IN IF isAllowed
          THEN /\ sentExpansions' = sentExpansions \cup
                      {[target |-> t,
                        resolvedAtSend |-> ~SKIP_RESOLVE_AT_SEND,
                        wasAllowed |-> TRUE,
                        distinctId |-> isDistinct]}
               /\ UNCHANGED sentRefusals
          ELSE IF EXPAND_REVOKED_TARGET
               THEN /\ sentExpansions' = sentExpansions \cup
                           {[target |-> t,
                             resolvedAtSend |-> TRUE,
                             wasAllowed |-> FALSE,
                             distinctId |-> isDistinct]}
                    /\ UNCHANGED sentRefusals
               ELSE /\ sentRefusals' = sentRefusals \cup {t}
                    /\ UNCHANGED sentExpansions
    /\ UNCHANGED <<access, draftTokens, nextSeq, appliedSeq, maxAppliedSeq, pendingSeqs>>

Next ==
    \/ RequestCompletion
    \/ \E s \in 1..MaxSeq : ReceiveCompletion(s)
    \/ \E t \in Targets : InsertMention(t)
    \/ \E t \in Targets : RevokeTarget(t)
    \/ \E t \in Targets : SendMention(t)

Spec == Init /\ [][Next]_vars

InvResolveAtSend ==
    \A e \in sentExpansions : e.resolvedAtSend

InvDistinctSameNameIds ==
    \A e \in sentExpansions : e.distinctId

InvRevokedNeverExpands ==
    \A e \in sentExpansions : e.wasAllowed

InvStaleCompletionIgnored ==
    appliedSeq = maxAppliedSeq

====
