---- MODULE OAuth ----
EXTENDS Naturals, FiniteSets

CONSTANTS
    Attempts,
    Persons,
    Providers,
    BugAllowDoubleTerminal,
    BugAllowCrossBinding,
    BugStoreOnStaleOrDenied,
    BugKeepExpiredPending

VARIABLES
    state,
    owner,
    provider,
    credential,
    terminal_transitions,
    vault_bindings,
    clock,
    deadline,
    replayed_or_denied

vars == <<state, owner, provider, credential, terminal_transitions, vault_bindings, clock, deadline, replayed_or_denied>>

TerminalStates == {"Completed", "Cancelled", "Expired", "Denied"}
NonCompletedStates == {"Idle", "Pending", "Cancelled", "Expired", "Denied"}

Init ==
    /\ state = [a \in Attempts |-> "Idle"]
    /\ owner = [a \in Attempts |-> "none"]
    /\ provider = [a \in Attempts |-> "none"]
    /\ credential = [a \in Attempts |-> FALSE]
    /\ terminal_transitions = [a \in Attempts |-> 0]
    /\ vault_bindings = {}
    /\ clock = 0
    /\ deadline = [a \in Attempts |-> 0]
    /\ replayed_or_denied = [a \in Attempts |-> FALSE]

StartAttempt(a, p, pr) ==
    /\ state[a] = "Idle"
    /\ clock < 2
    /\ state' = [state EXCEPT ![a] = "Pending"]
    /\ owner' = [owner EXCEPT ![a] = p]
    /\ provider' = [provider EXCEPT ![a] = pr]
    /\ deadline' = [deadline EXCEPT ![a] = clock + 1]
    /\ UNCHANGED <<credential, terminal_transitions, vault_bindings, clock, replayed_or_denied>>

CompleteAttempt(a, p, pr) ==
    /\ state[a] = "Pending"
    /\ clock < deadline[a]
    /\ (BugAllowCrossBinding \/ (p = owner[a] /\ pr = provider[a]))
    /\ state' = [state EXCEPT ![a] = "Completed"]
    /\ credential' = [credential EXCEPT ![a] = TRUE]
    /\ terminal_transitions' = [terminal_transitions EXCEPT ![a] = @ + 1]
    /\ vault_bindings' = vault_bindings \cup {[attempt |-> a, person |-> p, provider |-> pr]}
    /\ UNCHANGED <<owner, provider, clock, deadline, replayed_or_denied>>

CancelAttempt(a) ==
    /\ state[a] = "Pending"
    /\ state' = [state EXCEPT ![a] = "Cancelled"]
    /\ terminal_transitions' = [terminal_transitions EXCEPT ![a] = @ + 1]
    /\ UNCHANGED <<owner, provider, credential, vault_bindings, clock, deadline, replayed_or_denied>>

DenyAttempt(a) ==
    /\ state[a] = "Pending"
    /\ state' = [state EXCEPT ![a] = "Denied"]
    /\ terminal_transitions' = [terminal_transitions EXCEPT ![a] = @ + 1]
    /\ replayed_or_denied' = [replayed_or_denied EXCEPT ![a] = TRUE]
    /\ credential' = IF BugStoreOnStaleOrDenied THEN [credential EXCEPT ![a] = TRUE] ELSE credential
    /\ UNCHANGED <<owner, provider, vault_bindings, clock, deadline>>

ReplayCallback(a) ==
    /\ state[a] \in TerminalStates
    /\ IF BugAllowDoubleTerminal
       THEN /\ terminal_transitions[a] < 2
            /\ terminal_transitions' = [terminal_transitions EXCEPT ![a] = @ + 1]
            /\ UNCHANGED <<state, owner, provider, credential, vault_bindings, clock, deadline, replayed_or_denied>>
       ELSE IF BugStoreOnStaleOrDenied /\ state[a] \in {"Cancelled", "Expired", "Denied"}
       THEN /\ replayed_or_denied' = [replayed_or_denied EXCEPT ![a] = TRUE]
            /\ credential' = [credential EXCEPT ![a] = TRUE]
            /\ UNCHANGED <<state, owner, provider, terminal_transitions, vault_bindings, clock, deadline>>
       ELSE UNCHANGED vars

AdvanceClock ==
    /\ clock < 2
    /\ clock' = clock + 1
    /\ IF BugKeepExpiredPending
       THEN UNCHANGED <<state, owner, provider, credential, terminal_transitions, vault_bindings, deadline, replayed_or_denied>>
       ELSE /\ state' = [a \in Attempts |->
                IF state[a] = "Pending" /\ clock + 1 >= deadline[a]
                THEN "Expired"
                ELSE state[a]]
            /\ terminal_transitions' = [a \in Attempts |->
                IF state[a] = "Pending" /\ clock + 1 >= deadline[a]
                THEN terminal_transitions[a] + 1
                ELSE terminal_transitions[a]]
            /\ UNCHANGED <<owner, provider, credential, vault_bindings, deadline, replayed_or_denied>>

Next ==
    \/ \E a \in Attempts, p \in Persons, pr \in Providers : StartAttempt(a, p, pr)
    \/ \E a \in Attempts, p \in Persons, pr \in Providers : CompleteAttempt(a, p, pr)
    \/ \E a \in Attempts : CancelAttempt(a)
    \/ \E a \in Attempts : DenyAttempt(a)
    \/ \E a \in Attempts : ReplayCallback(a)
    \/ AdvanceClock

Spec == Init /\ [][Next]_vars

InvSingleTerminalState ==
    \A a \in Attempts : terminal_transitions[a] <= 1

InvPersonProviderBound ==
    \A b \in vault_bindings :
        b.person = owner[b.attempt] /\ b.provider = provider[b.attempt]

InvNoCredentialOnStaleOrDenied ==
    \A a \in Attempts :
        (state[a] \in NonCompletedStates \/ replayed_or_denied[a]) => ~credential[a]

InvExpiredCleanedUp ==
    \A a \in Attempts :
        (state[a] = "Pending") => (clock < deadline[a])

====
