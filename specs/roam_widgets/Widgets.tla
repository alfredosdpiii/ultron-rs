----------------------------- MODULE Widgets -----------------------------
(*
 * PR-51: Containment model for versioned HTML widgets.
 *
 * Models:
 *   - Immutable widget versions served via single-use one-time load tokens.
 *   - Live Read access checks on token issue, token consume, and active stream delivery
 *     (Read withdrawal immediately aborts any active load/stream).
 *   - Dual HTML + HTTP sandboxing (iframe sandbox attribute + HTTP CSP sandbox + frame-ancestors).
 *   - Strict postMessage parent-window identity check (event.source = frame.contentWindow),
 *     rejecting spoofed messages from hostile sibling iframes.
 *)
EXTENDS Naturals, FiniteSets, Sequences

CONSTANTS
    Principals,
    Frames,
    Tokens,
    BugAllowTokenReplay,
    BugSkipReadWithdrawalAbort,
    BugOmitDualSandboxHeader,
    BugSkipSourceVerification

VARIABLES
    read_access,         \* [Principals -> BOOLEAN]
    token_state,         \* [Tokens -> {"unused", "issued", "consumed", "expired"}]
    token_owner,         \* [Tokens -> Principals \cup {"none"}]
    token_uses,          \* [Tokens -> Nat]
    active_streams,      \* SUBSET (Frames \X Principals)
    served_headers_ok,   \* [Frames -> BOOLEAN]
    iframe_sandbox_ok,   \* [Frames -> BOOLEAN]
    accepted_messages,   \* Seq([frame: Frames, source_is_bound: BOOLEAN])
    frame_bound          \* [Frames -> BOOLEAN]

vars == <<
    read_access,
    token_state,
    token_owner,
    token_uses,
    active_streams,
    served_headers_ok,
    iframe_sandbox_ok,
    accepted_messages,
    frame_bound
>>

Init ==
    /\ read_access = [p \in Principals |-> TRUE]
    /\ token_state = [t \in Tokens |-> "unused"]
    /\ token_owner = [t \in Tokens |-> "none"]
    /\ token_uses = [t \in Tokens |-> 0]
    /\ active_streams = {}
    /\ served_headers_ok = [f \in Frames |-> TRUE]
    /\ iframe_sandbox_ok = [f \in Frames |-> TRUE]
    /\ accepted_messages = <<>>
    /\ frame_bound = [f \in Frames |-> FALSE]

IssueToken(t, p) ==
    /\ token_state[t] = "unused"
    /\ read_access[p] = TRUE
    /\ token_state' = [token_state EXCEPT ![t] = "issued"]
    /\ token_owner' = [token_owner EXCEPT ![t] = p]
    /\ UNCHANGED <<read_access, token_uses, active_streams, served_headers_ok, iframe_sandbox_ok, accepted_messages, frame_bound>>

ConsumeToken(t, f) ==
    /\ token_owner[t] # "none"
    /\ LET p == token_owner[t] IN
        /\ read_access[p] = TRUE
        /\ IF BugAllowTokenReplay
           THEN token_state[t] \in {"issued", "consumed"}
           ELSE token_state[t] = "issued"
        /\ token_uses[t] < 2
        /\ token_state' = [token_state EXCEPT ![t] = "consumed"]
        /\ token_uses' = [token_uses EXCEPT ![t] = @ + 1]
        /\ active_streams' = active_streams \cup {<<f, p>>}
        /\ served_headers_ok' = [served_headers_ok EXCEPT ![f] = ~BugOmitDualSandboxHeader]
        /\ iframe_sandbox_ok' = [iframe_sandbox_ok EXCEPT ![f] = TRUE]
        /\ frame_bound' = [frame_bound EXCEPT ![f] = TRUE]
        /\ UNCHANGED <<read_access, token_owner, accepted_messages>>

ExpireToken(t) ==
    /\ token_state[t] = "issued"
    /\ token_state' = [token_state EXCEPT ![t] = "expired"]
    /\ UNCHANGED <<read_access, token_owner, token_uses, active_streams, served_headers_ok, iframe_sandbox_ok, accepted_messages, frame_bound>>

RevokeRead(p) ==
    /\ read_access[p] = TRUE
    /\ read_access' = [read_access EXCEPT ![p] = FALSE]
    /\ active_streams' = IF BugSkipReadWithdrawalAbort
                         THEN active_streams
                         ELSE {pair \in active_streams : pair[2] # p}
    /\ frame_bound' = IF BugSkipReadWithdrawalAbort
                      THEN frame_bound
                      ELSE [f \in Frames |-> IF \E pair \in active_streams : pair[1] = f /\ pair[2] = p
                                             THEN FALSE
                                             ELSE frame_bound[f]]
    /\ UNCHANGED <<token_state, token_owner, token_uses, served_headers_ok, iframe_sandbox_ok, accepted_messages>>

GrantRead(p) ==
    /\ read_access[p] = FALSE
    /\ read_access' = [read_access EXCEPT ![p] = TRUE]
    /\ UNCHANGED <<token_state, token_owner, token_uses, active_streams, served_headers_ok, iframe_sandbox_ok, accepted_messages, frame_bound>>

CloseFrame(f) ==
    /\ frame_bound[f] = TRUE
    /\ frame_bound' = [frame_bound EXCEPT ![f] = FALSE]
    /\ active_streams' = {pair \in active_streams : pair[1] # f}
    /\ UNCHANGED <<read_access, token_state, token_owner, token_uses, served_headers_ok, iframe_sandbox_ok, accepted_messages>>

ReceivePostMessage(f, from_bound_frame) ==
    /\ Len(accepted_messages) < 3
    /\ frame_bound[f] = TRUE
    /\ IF from_bound_frame \/ BugSkipSourceVerification
       THEN accepted_messages' = Append(accepted_messages, [frame |-> f, source_is_bound |-> from_bound_frame])
       ELSE UNCHANGED accepted_messages
    /\ UNCHANGED <<read_access, token_state, token_owner, token_uses, active_streams, served_headers_ok, iframe_sandbox_ok, frame_bound>>

Next ==
    \/ \E t \in Tokens, p \in Principals : IssueToken(t, p)
    \/ \E t \in Tokens, f \in Frames : ConsumeToken(t, f)
    \/ \E t \in Tokens : ExpireToken(t)
    \/ \E p \in Principals : RevokeRead(p)
    \/ \E p \in Principals : GrantRead(p)
    \/ \E f \in Frames : CloseFrame(f)
    \/ \E f \in Frames, b \in BOOLEAN : ReceivePostMessage(f, b)

Spec == Init /\ [][Next]_vars

InvOneTimeTokenSingleUse ==
    \A t \in Tokens : token_uses[t] <= 1

InvReadWithdrawalAbortsStream ==
    \A pair \in active_streams : read_access[pair[2]] = TRUE

InvDualSandboxHeadersPresent ==
    \A pair \in active_streams :
        served_headers_ok[pair[1]] = TRUE /\ iframe_sandbox_ok[pair[1]] = TRUE

InvPostMessageSourceVerified ==
    \A i \in 1..Len(accepted_messages) :
        accepted_messages[i].source_is_bound = TRUE

=============================================================================
