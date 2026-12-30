---- MODULE ChordEphemeral ----
EXTENDS Naturals, FiniteSets

\* Models Chord PR-10 ephemeral presence cursors and transient event channels:
\*   1. TeardownClearsCursors: no disconnected link retains an active presence cursor.
\*   2. TtlBounds: every live cursor has a bounded expiry strictly in (clock, clock + Ttl]
\*      and never lingers after clock reaches expires_at (bounded expiry liveness).
\*   3. ZeroPhantomPersistence: neither presence updates, teardowns, expiries, nor transient
\*      event emissions ever write durable store rows.
\*   4. NoHistoricalEventReplay: a connected link only observes events emitted strictly after
\*      its bound_at counter watermark.

CONSTANTS
    ALLOW_NO_TEARDOWN,
    ALLOW_PHANTOM_PERSIST

VARIABLES
    clock,
    connected,
    has_cursor,
    expires_at,
    event_counter,
    bound_at,
    delivered_events,
    durable_rows

Links == {1, 2}
MaxClock == 5
Ttl == 2
MaxEvents == 4

vars == <<clock, connected, has_cursor, expires_at, event_counter, bound_at, delivered_events, durable_rows>>

Init ==
    /\ clock = 0
    /\ connected = [l \in Links |-> FALSE]
    /\ has_cursor = [l \in Links |-> FALSE]
    /\ expires_at = [l \in Links |-> 0]
    /\ event_counter = 0
    /\ bound_at = [l \in Links |-> 0]
    /\ delivered_events = [l \in Links |-> {}]
    /\ durable_rows = 0

Connect(l) ==
    /\ ~connected[l]
    /\ connected' = [connected EXCEPT ![l] = TRUE]
    /\ bound_at' = [bound_at EXCEPT ![l] = event_counter]
    /\ delivered_events' = [delivered_events EXCEPT ![l] = {}]
    /\ UNCHANGED <<clock, has_cursor, expires_at, event_counter, durable_rows>>

Disconnect(l) ==
    /\ connected[l]
    /\ connected' = [connected EXCEPT ![l] = FALSE]
    /\ has_cursor' = [has_cursor EXCEPT ![l] = FALSE]
    /\ expires_at' = [expires_at EXCEPT ![l] = 0]
    /\ delivered_events' = [delivered_events EXCEPT ![l] = {}]
    /\ UNCHANGED <<clock, event_counter, bound_at, durable_rows>>

DisconnectNoTeardownBug(l) ==
    /\ ALLOW_NO_TEARDOWN
    /\ connected[l]
    /\ has_cursor[l]
    /\ connected' = [connected EXCEPT ![l] = FALSE]
    /\ delivered_events' = [delivered_events EXCEPT ![l] = {}]
    /\ UNCHANGED <<clock, has_cursor, expires_at, event_counter, bound_at, durable_rows>>

UpsertPresence(l) ==
    /\ connected[l]
    /\ has_cursor' = [has_cursor EXCEPT ![l] = TRUE]
    /\ expires_at' = [expires_at EXCEPT ![l] = clock + Ttl]
    /\ UNCHANGED <<clock, connected, event_counter, bound_at, delivered_events, durable_rows>>

UpsertPhantomPersistBug(l) ==
    /\ ALLOW_PHANTOM_PERSIST
    /\ connected[l]
    /\ durable_rows < 2
    /\ has_cursor' = [has_cursor EXCEPT ![l] = TRUE]
    /\ expires_at' = [expires_at EXCEPT ![l] = clock + Ttl]
    /\ durable_rows' = durable_rows + 1
    /\ UNCHANGED <<clock, connected, event_counter, bound_at, delivered_events>>

ClearPresence(l) ==
    /\ connected[l]
    /\ has_cursor[l]
    /\ has_cursor' = [has_cursor EXCEPT ![l] = FALSE]
    /\ expires_at' = [expires_at EXCEPT ![l] = 0]
    /\ UNCHANGED <<clock, connected, event_counter, bound_at, delivered_events, durable_rows>>

EmitEvent(l) ==
    /\ connected[l]
    /\ event_counter < MaxEvents
    /\ LET next_n == event_counter + 1 IN
       /\ event_counter' = next_n
       /\ delivered_events' = [x \in Links |->
            IF connected[x] /\ next_n > bound_at[x]
            THEN delivered_events[x] \cup {next_n}
            ELSE delivered_events[x]]
    /\ UNCHANGED <<clock, connected, has_cursor, expires_at, bound_at, durable_rows>>

TickAndSweep ==
    /\ clock < MaxClock
    /\ LET next_clock == clock + 1 IN
       /\ clock' = next_clock
       /\ has_cursor' = [l \in Links |-> has_cursor[l] /\ (expires_at[l] > next_clock)]
       /\ expires_at' = [l \in Links |-> IF has_cursor[l] /\ (expires_at[l] > next_clock) THEN expires_at[l] ELSE 0]
    /\ UNCHANGED <<connected, event_counter, bound_at, delivered_events, durable_rows>>

Next ==
    \/ TickAndSweep
    \/ \E l \in Links :
        \/ Connect(l)
        \/ Disconnect(l)
        \/ DisconnectNoTeardownBug(l)
        \/ UpsertPresence(l)
        \/ UpsertPhantomPersistBug(l)
        \/ ClearPresence(l)
        \/ EmitEvent(l)

Spec == Init /\ [][Next]_vars

TeardownClearsCursors ==
    \A l \in Links : ~connected[l] => ~has_cursor[l]

TtlBounds ==
    \A l \in Links :
        has_cursor[l] => (expires_at[l] > clock /\ expires_at[l] <= clock + Ttl)

ZeroPhantomPersistence ==
    durable_rows = 0

NoHistoricalEventReplay ==
    \A l \in Links :
        connected[l] => (\A n \in delivered_events[l] : n > bound_at[l])

====
