---- MODULE Providers ----
EXTENDS Naturals, FiniteSets, TLC

CONSTANTS
    Accounts,
    MaxEpoch,
    AllowStaleEpoch,
    AllowDoubleRefresh,
    AllowRevokedRequest,
    AllowSecretLeak

VARIABLES
    status,
    epoch,
    selected_epoch,
    refresh_in_flight,
    dispatched_ok,
    dispatched_stale,
    dispatched_revoked,
    secret_in_view

vars == <<status, epoch, selected_epoch, refresh_in_flight,
          dispatched_ok, dispatched_stale, dispatched_revoked, secret_in_view>>

Init ==
    /\ status = [a \in Accounts |-> "Active"]
    /\ epoch = [a \in Accounts |-> 1]
    /\ selected_epoch = [a \in Accounts |-> 1]
    /\ refresh_in_flight = [a \in Accounts |-> 0]
    /\ dispatched_ok = 0
    /\ dispatched_stale = FALSE
    /\ dispatched_revoked = FALSE
    /\ secret_in_view = FALSE

\* Begin an OAuth token refresh for an active account at its current epoch.
\* Under single-flight discipline, at most one refresh may be in flight per account.
StartRefresh(a) ==
    /\ status[a] = "Active"
    /\ epoch[a] < MaxEpoch
    /\ IF AllowDoubleRefresh
       THEN refresh_in_flight[a] < 2
       ELSE refresh_in_flight[a] = 0
    /\ refresh_in_flight' = [refresh_in_flight EXCEPT ![a] = @ + 1]
    /\ UNCHANGED <<status, epoch, selected_epoch, dispatched_ok,
                   dispatched_stale, dispatched_revoked, secret_in_view>>

\* Complete an in-flight refresh: advance credential epoch and clear in-flight counter.
CompleteRefresh(a) ==
    /\ refresh_in_flight[a] > 0
    /\ epoch[a] < MaxEpoch
    /\ epoch' = [epoch EXCEPT ![a] = @ + 1]
    /\ refresh_in_flight' = [refresh_in_flight EXCEPT ![a] = @ - 1]
    /\ UNCHANGED <<status, selected_epoch, dispatched_ok,
                   dispatched_stale, dispatched_revoked, secret_in_view>>

\* Sync the active selection to the account's current credential epoch.
SelectActiveEpoch(a) ==
    /\ status[a] = "Active"
    /\ selected_epoch[a] # epoch[a]
    /\ selected_epoch' = [selected_epoch EXCEPT ![a] = epoch[a]]
    /\ UNCHANGED <<status, epoch, refresh_in_flight, dispatched_ok,
                   dispatched_stale, dispatched_revoked, secret_in_view>>

\* Revoke an account: immediately marks Revoked, bumps epoch (if below MaxEpoch),
\* and clears in-flight refresh state.
RevokeAccount(a) ==
    /\ status[a] = "Active"
    /\ status' = [status EXCEPT ![a] = "Revoked"]
    /\ epoch' = [epoch EXCEPT ![a] = IF @ < MaxEpoch THEN @ + 1 ELSE @]
    /\ refresh_in_flight' = [refresh_in_flight EXCEPT ![a] = 0]
    /\ UNCHANGED <<selected_epoch, dispatched_ok,
                   dispatched_stale, dispatched_revoked, secret_in_view>>

\* Dispatch a provider turn request using the selected epoch.
DispatchRequest(a) ==
    /\ dispatched_ok < 3
    /\ IF status[a] = "Revoked" THEN
           /\ AllowRevokedRequest
           /\ dispatched_revoked' = TRUE
           /\ UNCHANGED <<status, epoch, selected_epoch, refresh_in_flight,
                          dispatched_ok, dispatched_stale, secret_in_view>>
       ELSE IF selected_epoch[a] # epoch[a] THEN
           /\ AllowStaleEpoch
           /\ dispatched_stale' = TRUE
           /\ UNCHANGED <<status, epoch, selected_epoch, refresh_in_flight,
                          dispatched_ok, dispatched_revoked, secret_in_view>>
       ELSE
           /\ dispatched_ok' = dispatched_ok + 1
           /\ UNCHANGED <<status, epoch, selected_epoch, refresh_in_flight,
                          dispatched_stale, dispatched_revoked, secret_in_view>>

\* Project account state into a worker or UI view.
\* Never leaks raw secret material unless AllowSecretLeak is enabled.
ProjectWorkerView(a) ==
    /\ AllowSecretLeak
    /\ status[a] = "Active"
    /\ ~secret_in_view
    /\ secret_in_view' = TRUE
    /\ UNCHANGED <<status, epoch, selected_epoch, refresh_in_flight,
                   dispatched_ok, dispatched_stale, dispatched_revoked>>

Next ==
    \/ \E a \in Accounts : StartRefresh(a)
    \/ \E a \in Accounts : CompleteRefresh(a)
    \/ \E a \in Accounts : SelectActiveEpoch(a)
    \/ \E a \in Accounts : RevokeAccount(a)
    \/ \E a \in Accounts : DispatchRequest(a)
    \/ \E a \in Accounts : ProjectWorkerView(a)

Spec == Init /\ [][Next]_vars

InvActiveCredentialEpoch == ~dispatched_stale
InvSingleFlightRefresh == \A a \in Accounts : refresh_in_flight[a] <= 1
InvRevokedBlocksRequest == ~dispatched_revoked
InvNoRawSecretInView == ~secret_in_view

====
