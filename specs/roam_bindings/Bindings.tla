---- MODULE Bindings ----
EXTENDS Naturals, FiniteSets, Sequences

CONSTANTS
    Principals,
    Chords,
    Commands,
    Scopes,
    ALLOW_MULTI_FIRE,
    ALLOW_PRINCIPAL_LEAK,
    ALLOW_EDITABLE_FIRE,
    ALLOW_COMPOSITION_FIRE

VARIABLES
    bindings,
    activePrincipal,
    activeScopes,
    focusEditable,
    composing,
    lastFiredCount,
    lastFiredPrincipal,
    lastFiredEditable,
    lastFiredComposing,
    leakedBinding

vars == <<bindings, activePrincipal, activeScopes, focusEditable, composing,
          lastFiredCount, lastFiredPrincipal, lastFiredEditable, lastFiredComposing, leakedBinding>>

ScopeRank(s) ==
    IF s = "modal" THEN 4
    ELSE IF s = "palette" THEN 3
    ELSE IF s = "pane" THEN 2
    ELSE 1

Init ==
    /\ bindings = [p \in Principals |-> [c \in Chords |-> [s \in Scopes |-> "none"]]]
    /\ activePrincipal \in Principals
    /\ activeScopes = {"global"}
    /\ focusEditable = FALSE
    /\ composing = FALSE
    /\ lastFiredCount = 0
    /\ lastFiredPrincipal = activePrincipal
    /\ lastFiredEditable = FALSE
    /\ lastFiredComposing = FALSE
    /\ leakedBinding = FALSE

Remap(p, chord, scope, cmd) ==
    /\ p \in Principals
    /\ chord \in Chords
    /\ scope \in Scopes
    /\ cmd \in Commands
    /\ IF ALLOW_PRINCIPAL_LEAK
       THEN /\ bindings' = [q \in Principals |-> [bindings[q] EXCEPT ![chord][scope] = cmd]]
            /\ leakedBinding' = (Cardinality(Principals) > 1)
       ELSE /\ bindings' = [bindings EXCEPT ![p][chord][scope] = cmd]
            /\ leakedBinding' = leakedBinding
    /\ UNCHANGED <<activePrincipal, activeScopes, focusEditable, composing,
                   lastFiredCount, lastFiredPrincipal, lastFiredEditable, lastFiredComposing>>

SwitchPrincipal(p) ==
    /\ p \in Principals
    /\ p # activePrincipal
    /\ activePrincipal' = p
    /\ UNCHANGED <<bindings, activeScopes, focusEditable, composing,
                   lastFiredCount, lastFiredPrincipal, lastFiredEditable, lastFiredComposing, leakedBinding>>

ToggleScope(s) ==
    /\ s \in Scopes \ {"global"}
    /\ activeScopes' = IF s \in activeScopes THEN activeScopes \ {s} ELSE activeScopes \cup {s}
    /\ UNCHANGED <<bindings, activePrincipal, focusEditable, composing,
                   lastFiredCount, lastFiredPrincipal, lastFiredEditable, lastFiredComposing, leakedBinding>>

ToggleEditable ==
    /\ focusEditable' = ~focusEditable
    /\ UNCHANGED <<bindings, activePrincipal, activeScopes, composing,
                   lastFiredCount, lastFiredPrincipal, lastFiredEditable, lastFiredComposing, leakedBinding>>

ToggleComposing ==
    /\ composing' = ~composing
    /\ UNCHANGED <<bindings, activePrincipal, activeScopes, focusEditable,
                   lastFiredCount, lastFiredPrincipal, lastFiredEditable, lastFiredComposing, leakedBinding>>

MatchingScopes(p, chord) ==
    { s \in activeScopes : bindings[p][chord][s] # "none" }

DispatchKey(chord) ==
    /\ chord \in Chords
    /\ LET matches == MatchingScopes(activePrincipal, chord)
           blockedByCompose == composing /\ ~ALLOW_COMPOSITION_FIRE
           blockedByEditable == focusEditable /\ ~ALLOW_EDITABLE_FIRE
           firedCount ==
               IF matches = {} THEN 0
               ELSE IF blockedByCompose THEN 0
               ELSE IF blockedByEditable THEN 0
               ELSE IF ALLOW_MULTI_FIRE THEN Cardinality(matches)
               ELSE 1
       IN /\ lastFiredCount' = firedCount
          /\ lastFiredPrincipal' = activePrincipal
          /\ lastFiredEditable' = focusEditable
          /\ lastFiredComposing' = composing
    /\ UNCHANGED <<bindings, activePrincipal, activeScopes, focusEditable, composing, leakedBinding>>

Next ==
    \/ \E p \in Principals, chord \in Chords, scope \in Scopes, cmd \in Commands :
           Remap(p, chord, scope, cmd)
    \/ \E p \in Principals : SwitchPrincipal(p)
    \/ \E s \in Scopes \ {"global"} : ToggleScope(s)
    \/ ToggleEditable
    \/ ToggleComposing
    \/ \E chord \in Chords : DispatchKey(chord)

Spec == Init /\ [][Next]_vars

InvOneActionPerKeystroke ==
    lastFiredCount <= 1

InvPrincipalIsolated ==
    ~leakedBinding

InvEditableBlocksShortcut ==
    lastFiredEditable => lastFiredCount = 0

InvCompositionIgnored ==
    lastFiredComposing => lastFiredCount = 0

====
