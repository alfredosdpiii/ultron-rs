---- MODULE AgentNetwork ----
EXTENDS Naturals, FiniteSets

CONSTANTS
    Sessions,
    Networks,
    MaxMsgs,
    ALLOW_UNAUTHORIZED_NETWORK,
    ALLOW_CYCLE_ASK,
    ALLOW_DOUBLE_ANSWER,
    ALLOW_REVOKED_DELIVERY

VARIABLES
    net,
    held,
    msgs,
    next_id

vars == <<net, held, msgs, next_id>>

MsgIds == 1..MaxMsgs
NetOrNone == Networks \cup {"none"}
Statuses == {"none", "pending", "held", "delivered", "answered", "blocked"}

EmptyMsg == [
    exists |-> FALSE,
    sender |-> CHOOSE s \in Sessions : TRUE,
    recipient |-> CHOOSE s \in Sessions : TRUE,
    network |-> CHOOSE n \in Networks : TRUE,
    status |-> "none",
    answers |-> 0,
    auth_at_create |-> TRUE,
    delivered_after_revoke |-> FALSE
]

TypeOK ==
    /\ net \in [Sessions -> NetOrNone]
    /\ held \in [Sessions -> BOOLEAN]
    /\ next_id \in 1..(MaxMsgs + 1)
    /\ \A m \in MsgIds :
        /\ msgs[m].exists \in BOOLEAN
        /\ msgs[m].sender \in Sessions
        /\ msgs[m].recipient \in Sessions
        /\ msgs[m].network \in Networks
        /\ msgs[m].status \in Statuses
        /\ msgs[m].answers \in 0..2
        /\ msgs[m].auth_at_create \in BOOLEAN
        /\ msgs[m].delivered_after_revoke \in BOOLEAN

OpenAskEdge(a, b) ==
    \E m \in MsgIds :
        /\ msgs[m].exists
        /\ msgs[m].status \in {"pending", "held", "delivered"}
        /\ msgs[m].sender = a
        /\ msgs[m].recipient = b

WouldCreateCycle(s, r) ==
    \/ s = r
    \/ OpenAskEdge(r, s)

Init ==
    /\ net = [s \in Sessions |-> CHOOSE n \in Networks : TRUE]
    /\ held = [s \in Sessions |-> FALSE]
    /\ msgs = [m \in MsgIds |-> EmptyMsg]
    /\ next_id = 1

ToggleHold(s) ==
    /\ net[s] # "none"
    /\ held' = [held EXCEPT ![s] = ~@]
    /\ IF held[s] = TRUE
       THEN msgs' = [m \in MsgIds |->
                IF msgs[m].exists /\ msgs[m].recipient = s /\ msgs[m].status = "held"
                THEN IF net[msgs[m].sender] = msgs[m].network /\ net[msgs[m].recipient] = msgs[m].network
                     THEN [msgs[m] EXCEPT !.status = "pending"]
                     ELSE [msgs[m] EXCEPT !.status = "blocked"]
                ELSE msgs[m]]
       ELSE UNCHANGED msgs
    /\ UNCHANGED <<net, next_id>>

LeaveNetwork(s) ==
    /\ net[s] # "none"
    /\ net' = [net EXCEPT ![s] = "none"]
    /\ IF ALLOW_REVOKED_DELIVERY
       THEN UNCHANGED msgs
       ELSE msgs' = [m \in MsgIds |->
                IF msgs[m].exists
                   /\ msgs[m].status \in {"pending", "held"}
                   /\ (msgs[m].sender = s \/ msgs[m].recipient = s)
                THEN [msgs[m] EXCEPT !.status = "blocked"]
                ELSE msgs[m]]
    /\ UNCHANGED <<held, next_id>>

AskAuthorized(s, r) ==
    /\ next_id <= MaxMsgs
    /\ net[s] # "none"
    /\ net[s] = net[r]
    /\ IF ALLOW_CYCLE_ASK THEN TRUE ELSE ~WouldCreateCycle(s, r)
    /\ msgs' = [msgs EXCEPT ![next_id] = [
            exists |-> TRUE,
            sender |-> s,
            recipient |-> r,
            network |-> net[s],
            status |-> IF held[r] THEN "held" ELSE "pending",
            answers |-> 0,
            auth_at_create |-> TRUE,
            delivered_after_revoke |-> FALSE
       ]]
    /\ next_id' = next_id + 1
    /\ UNCHANGED <<net, held>>

AskUnauthorizedBug(s, r) ==
    /\ ALLOW_UNAUTHORIZED_NETWORK
    /\ next_id <= MaxMsgs
    /\ s # r
    /\ ~WouldCreateCycle(s, r)
    /\ (net[s] = "none" \/ net[r] = "none" \/ net[s] # net[r])
    /\ msgs' = [msgs EXCEPT ![next_id] = [
            exists |-> TRUE,
            sender |-> s,
            recipient |-> r,
            network |-> CHOOSE n \in Networks : TRUE,
            status |-> "delivered",
            answers |-> 0,
            auth_at_create |-> FALSE,
            delivered_after_revoke |-> FALSE
       ]]
    /\ next_id' = next_id + 1
    /\ UNCHANGED <<net, held>>

Deliver(m) ==
    /\ msgs[m].exists
    /\ msgs[m].status = "pending"
    /\ LET stillAuth == net[msgs[m].sender] = msgs[m].network /\ net[msgs[m].recipient] = msgs[m].network
       IN IF stillAuth
          THEN msgs' = [msgs EXCEPT ![m].status = "delivered"]
          ELSE IF ALLOW_REVOKED_DELIVERY
               THEN msgs' = [msgs EXCEPT ![m].status = "delivered", ![m].delivered_after_revoke = TRUE]
               ELSE msgs' = [msgs EXCEPT ![m].status = "blocked"]
    /\ UNCHANGED <<net, held, next_id>>

Answer(m) ==
    /\ msgs[m].exists
    /\ IF ALLOW_DOUBLE_ANSWER
       THEN msgs[m].status \in {"delivered", "answered"} /\ msgs[m].answers < 2
       ELSE msgs[m].status = "delivered" /\ msgs[m].answers = 0
    /\ msgs' = [msgs EXCEPT ![m].status = "answered", ![m].answers = @ + 1]
    /\ UNCHANGED <<net, held, next_id>>

Next ==
    \/ \E s \in Sessions : ToggleHold(s)
    \/ \E s \in Sessions : LeaveNetwork(s)
    \/ \E s \in Sessions, r \in Sessions : AskAuthorized(s, r)
    \/ \E s \in Sessions, r \in Sessions : AskUnauthorizedBug(s, r)
    \/ \E m \in MsgIds : Deliver(m)
    \/ \E m \in MsgIds : Answer(m)

Spec == Init /\ [][Next]_vars

InvAuthorizedNetworkOnly ==
    \A m \in MsgIds : msgs[m].exists => msgs[m].auth_at_create = TRUE

InvNoSelfOrCycleAsk ==
    /\ \A s \in Sessions : ~OpenAskEdge(s, s)
    /\ \A a, b \in Sessions : ~(OpenAskEdge(a, b) /\ OpenAskEdge(b, a))

InvSingleAnswerPerAsk ==
    \A m \in MsgIds : msgs[m].exists => msgs[m].answers <= 1

InvRevokedBlocksPendingDelivery ==
    \A m \in MsgIds :
        msgs[m].exists =>
            /\ ~msgs[m].delivered_after_revoke
            /\ (msgs[m].status \in {"pending", "held"} =>
                    (net[msgs[m].sender] = msgs[m].network /\ net[msgs[m].recipient] = msgs[m].network))
====
