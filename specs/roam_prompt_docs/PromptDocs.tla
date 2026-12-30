---- MODULE PromptDocs ----
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS
    Sources,
    Topics,
    SafeTopics,
    MaxEpoch,
    BREAK_GOLDEN_ORDER,
    INCLUDE_DISABLED_SOURCE,
    SERVE_STALE_CACHE,
    ALLOW_TOPIC_TRAVERSAL

VARIABLES
    source_epoch,
    disabled_sources,
    cache_valid,
    cached_epoch,
    cached_disabled,
    assembled_order,
    assembled_set,
    accepted_topics

vars == <<source_epoch, disabled_sources, cache_valid, cached_epoch, cached_disabled, assembled_order, assembled_set, accepted_topics>>

\* Deterministic golden order over Sources = {1, 2}
GoldenOrder(activeSet) ==
    IF activeSet = {} THEN <<>>
    ELSE IF activeSet = {1} THEN <<1>>
    ELSE IF activeSet = {2} THEN <<2>>
    ELSE <<1, 2>>

BrokenOrder(activeSet) ==
    IF activeSet = {1, 2} THEN <<2, 1>>
    ELSE GoldenOrder(activeSet)

Init ==
    /\ source_epoch = 1
    /\ disabled_sources = {}
    /\ cache_valid = FALSE
    /\ cached_epoch = 0
    /\ cached_disabled = {}
    /\ assembled_order = <<>>
    /\ assembled_set = {}
    /\ accepted_topics = {}

EditSource ==
    /\ source_epoch < MaxEpoch
    /\ source_epoch' = source_epoch + 1
    /\ IF SERVE_STALE_CACHE
       THEN UNCHANGED <<cache_valid, cached_epoch, cached_disabled>>
       ELSE /\ cache_valid' = FALSE
            /\ UNCHANGED <<cached_epoch, cached_disabled>>
    /\ UNCHANGED <<disabled_sources, assembled_order, assembled_set, accepted_topics>>

ToggleDisable(s) ==
    /\ s \in Sources
    /\ IF s \in disabled_sources
       THEN disabled_sources' = disabled_sources \ {s}
       ELSE disabled_sources' = disabled_sources \union {s}
    /\ cache_valid' = FALSE
    /\ UNCHANGED <<source_epoch, cached_epoch, cached_disabled, assembled_order, assembled_set, accepted_topics>>

AssemblePrompt ==
    LET enabled == Sources \ disabled_sources
        chosen == IF INCLUDE_DISABLED_SOURCE /\ disabled_sources /= {}
                  THEN Sources
                  ELSE enabled
        order == IF BREAK_GOLDEN_ORDER /\ chosen = {1, 2}
                 THEN BrokenOrder(chosen)
                 ELSE GoldenOrder(chosen)
    IN
    /\ assembled_order' = order
    /\ assembled_set' = chosen
    /\ cache_valid' = TRUE
    /\ cached_epoch' = source_epoch
    /\ cached_disabled' = disabled_sources
    /\ UNCHANGED <<source_epoch, disabled_sources, accepted_topics>>

LookupDoc(t) ==
    /\ t \in Topics
    /\ IF t \in SafeTopics \/ ALLOW_TOPIC_TRAVERSAL
       THEN accepted_topics' = accepted_topics \union {t}
       ELSE UNCHANGED accepted_topics
    /\ UNCHANGED <<source_epoch, disabled_sources, cache_valid, cached_epoch, cached_disabled, assembled_order, assembled_set>>

Next ==
    \/ EditSource
    \/ \E s \in Sources : ToggleDisable(s)
    \/ AssemblePrompt
    \/ \E t \in Topics : LookupDoc(t)

Spec == Init /\ [][Next]_vars

InvGoldenOrderDeterministic ==
    (assembled_order /= <<>>) => (assembled_order = GoldenOrder(assembled_set))

InvDisabledNeverIncluded ==
    (assembled_set \intersect cached_disabled) = {}

InvRevisionCacheCoherent ==
    cache_valid => (cached_epoch = source_epoch /\ cached_disabled = disabled_sources)

InvNoTopicTraversal ==
    accepted_topics \subseteq SafeTopics

====
