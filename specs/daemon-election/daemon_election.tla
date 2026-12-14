---- MODULE daemon_election ----
\* Daemon coordinator election, socket lifecycle, and legacy /tmp socket migration.
\*
\* Code (names a reviewer can open):
\*   crates/daemon/src/server.rs       activate_server (checks reachable(own), reachable(legacy), spawns Role::Server,
\*                                     calls wait_for_activation(own_route, pid, exited)),
\*                                     start_generation (calls legacy_sockets -> join_coordinator(&legacy.control),
\*                                     falls back to ensure_coordinator(&own))
\*   crates/daemon/src/coordinator.rs  run (remove_stale_socket, sockets::listen(control), sockets::listen(public),
\*                                     on Err calls cleanup_socket(control) and cleanup_socket(public))
\*   crates/daemon/src/instance.rs     sockets (agent_dir/run/<hex>), legacy_sockets (/tmp/ultron-<uid>/<hex>,
\*                                     connect-only, never created)
\*
\* Two modeled fault surfaces:
\* 1. Activation vs legacy coordinator join: when a legacy /tmp coordinator's control socket is live without a
\*    registered server generation, activate_server sees reachable(legacy)=FALSE, spawns Role::Server, Role::Server
\*    joins legacy.control and serves on legacy.endpoint, while wait_for_activation polls ONLY own.endpoint, times
\*    out, and SIGKILLs the live healthy server.
\* 2. Coordinator bind race: if a second coordinator tries to bind control/public while a winner already bound
\*    them, unconditional cleanup_socket in the Err arm deletes the winning coordinator's live sockets.
EXTENDS Naturals, FiniteSets

CONSTANTS
  \* FALSE models current wait_for_activation (polls only own.endpoint).
  \* TRUE models polling both own.endpoint and legacy.endpoint (returning whichever becomes reachable).
  POLL_LEGACY_ROUTE,
  \* FALSE models current coordinator::run Err branch (unlinks control and public even if not bound by self).
  \* TRUE models only cleaning up sockets that THIS coordinator successfully bound.
  SAFE_CLEANUP_OWNED

Coords == {"C1", "C2"}

VARIABLES
  \* Legacy /tmp coordinator state: "none", "control_only" (alive, no server registered), "serving" (server registered).
  legacyState,
  \* Private <agent_dir>/run coordinator state: "none", "bound", "serving".
  ownState,
  \* Which coordinator ("", "C1", "C2") bound own's control and public sockets.
  ownControlOwner,
  ownPublicOwner,
  \* Per-coordinator startup pc: "idle", "bound_control", "running", "err_cleanup", "done".
  coordPc,
  \* Client activate_server pc: "idle", "spawned", "succeeded", "killed_live", "failed".
  actPc,
  \* Spawned Role::Server state: "none", "starting", "serving_legacy", "serving_own", "killed".
  serverState,
  \* Set TRUE if a losing coordinator unlinked a socket owned by a live winning coordinator.
  unlinkedLiveSocket

vars == <<legacyState, ownState, ownControlOwner, ownPublicOwner, coordPc, actPc, serverState, unlinkedLiveSocket>>

init ==
  /\ legacyState \in {"none", "control_only"}
  /\ ownState = "none"
  /\ ownControlOwner = ""
  /\ ownPublicOwner = ""
  /\ coordPc = [c \in Coords |-> "idle"]
  /\ actPc = "idle"
  /\ serverState = "none"
  /\ unlinkedLiveSocket = FALSE

\* --- Part A: activate_server & Role::Server legacy join ---

\* activate_server: reachable(own) and reachable(legacy) are both FALSE -> spawns Role::Server.
ActivateSpawn ==
  /\ actPc = "idle"
  /\ ownState # "serving"
  /\ legacyState # "serving"
  /\ actPc' = "spawned"
  /\ serverState' = "starting"
  /\ UNCHANGED <<legacyState, ownState, ownControlOwner, ownPublicOwner, coordPc, unlinkedLiveSocket>>

\* Spawned Role::Server runs start_generation:
\* If legacy control socket is live ("control_only"), join_coordinator(&legacy.control) succeeds and server
\* registers on legacy.endpoint! Otherwise it binds & registers on own.endpoint.
ServerRegister ==
  /\ serverState = "starting"
  /\ IF legacyState = "control_only"
     THEN /\ legacyState' = "serving"
          /\ serverState' = "serving_legacy"
          /\ UNCHANGED <<ownState, ownControlOwner, ownPublicOwner, coordPc, actPc, unlinkedLiveSocket>>
     ELSE /\ ownState' = "serving"
          /\ serverState' = "serving_own"
          /\ UNCHANGED <<legacyState, ownControlOwner, ownPublicOwner, coordPc, actPc, unlinkedLiveSocket>>

\* wait_for_activation polls: if target route is reachable, activation succeeds.
ActivatePollOk ==
  /\ actPc = "spawned"
  /\ (ownState = "serving" \/ (POLL_LEGACY_ROUTE /\ legacyState = "serving"))
  /\ actPc' = "succeeded"
  /\ UNCHANGED <<legacyState, ownState, ownControlOwner, ownPublicOwner, coordPc, serverState, unlinkedLiveSocket>>

\* wait_for_activation times out (when its polled route(s) are NOT serving) and SIGKILLs the spawned server!
ActivateTimeoutKill ==
  /\ actPc = "spawned"
  /\ serverState \in {"serving_legacy", "serving_own"}
  /\ ownState # "serving"
  /\ (~POLL_LEGACY_ROUTE \/ legacyState # "serving")
  /\ actPc' = "killed_live"
  /\ serverState' = "killed"
  /\ legacyState' = IF legacyState = "serving" THEN "control_only" ELSE legacyState
  /\ UNCHANGED <<ownState, ownControlOwner, ownPublicOwner, coordPc, unlinkedLiveSocket>>

\* --- Part B: Two coordinators racing sockets::listen on own control/public ---

\* Coordinator c attempts sockets::listen(control_path).
CoordBindControl(c) ==
  /\ coordPc[c] = "idle"
  /\ IF ownControlOwner = ""
     THEN /\ ownControlOwner' = c
          /\ coordPc' = [coordPc EXCEPT ![c] = "bound_control"]
     ELSE \* AddrInUse -> enters Err cleanup branch!
          /\ coordPc' = [coordPc EXCEPT ![c] = "err_cleanup"]
          /\ UNCHANGED ownControlOwner
  /\ UNCHANGED <<legacyState, ownState, ownPublicOwner, actPc, serverState, unlinkedLiveSocket>>

\* Coordinator c (having bound control) attempts sockets::listen(public_path).
CoordBindPublic(c) ==
  /\ coordPc[c] = "bound_control"
  /\ IF ownPublicOwner = ""
     THEN /\ ownPublicOwner' = c
          /\ ownState' = IF ownState = "none" THEN "bound" ELSE ownState
          /\ coordPc' = [coordPc EXCEPT ![c] = "running"]
     ELSE /\ coordPc' = [coordPc EXCEPT ![c] = "err_cleanup"]
          /\ UNCHANGED <<ownPublicOwner, ownState>>
  /\ UNCHANGED <<legacyState, ownControlOwner, actPc, serverState, unlinkedLiveSocket>>

\* Coordinator c executes the Err cleanup branch (coordinator.rs:68-69).
CoordErrCleanup(c) ==
  /\ coordPc[c] = "err_cleanup"
  /\ LET badControl == ~SAFE_CLEANUP_OWNED /\ ownControlOwner # "" /\ ownControlOwner # c
         badPublic  == ~SAFE_CLEANUP_OWNED /\ ownPublicOwner # "" /\ ownPublicOwner # c
     IN /\ unlinkedLiveSocket' = (unlinkedLiveSocket \/ badControl \/ badPublic)
        /\ ownControlOwner' = IF ownControlOwner = c \/ badControl THEN "" ELSE ownControlOwner
        /\ ownPublicOwner' = IF ownPublicOwner = c \/ badPublic THEN "" ELSE ownPublicOwner
        /\ coordPc' = [coordPc EXCEPT ![c] = "done"]
        /\ UNCHANGED <<legacyState, ownState, actPc, serverState>>

Next ==
  \/ ActivateSpawn
  \/ ServerRegister
  \/ ActivatePollOk
  \/ ActivateTimeoutKill
  \/ \E c \in Coords : CoordBindControl(c)
  \/ \E c \in Coords : CoordBindPublic(c)
  \/ \E c \in Coords : CoordErrCleanup(c)

Spec == init /\ [][Next]_vars

\* --- Invariants ---

\* activate_server must never SIGKILL a live server that successfully registered on a valid coordinator.
NoLiveServerKilled == actPc # "killed_live"

\* A losing coordinator must never unlink a socket owned by a live winning coordinator.
LiveSocketsProtected == ~unlinkedLiveSocket

\* At most one coordinator reaches "running" on own's sockets.
SingleActiveCoordinator ==
  Cardinality({c \in Coords : coordPc[c] = "running"}) <= 1

====
