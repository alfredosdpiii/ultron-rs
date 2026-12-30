---- MODULE PythonScope ----
EXTENDS Naturals, FiniteSets

CONSTANTS
  Sessions,
  Caps,
  MaxEpoch,
  ALLOW_CROSS_SESSION_KERNEL,
  ALLOW_UNGATED_CAPABILITY,
  ALLOW_POST_CANCEL_WRITE,
  ALLOW_ENABLED_WHEN_DISABLED

VARIABLES
  rlmEnabled,
  activeEpoch,
  revoked,
  cancelled,
  grantedCaps,
  kernelForSession,
  handleOwners,
  crossSessionLeak,
  ungatedCallback,
  postCancelWrite,
  spawnedWhileDisabled

vars == <<
  rlmEnabled,
  activeEpoch,
  revoked,
  cancelled,
  grantedCaps,
  kernelForSession,
  handleOwners,
  crossSessionLeak,
  ungatedCallback,
  postCancelWrite,
  spawnedWhileDisabled
>>

Epochs == 1..MaxEpoch
NoKernel == <<"none", 0>>
KernelIds == {<<s, e>> : s \in Sessions, e \in Epochs} \cup {NoKernel}

TypeOK ==
  /\ rlmEnabled \in BOOLEAN
  /\ activeEpoch \in [Sessions -> Epochs]
  /\ revoked \in [Sessions -> BOOLEAN]
  /\ cancelled \in [Sessions -> SUBSET Epochs]
  /\ grantedCaps \in [Sessions -> SUBSET Caps]
  /\ kernelForSession \in [Sessions -> KernelIds]
  /\ handleOwners \in SUBSET Sessions
  /\ crossSessionLeak \in BOOLEAN
  /\ ungatedCallback \in BOOLEAN
  /\ postCancelWrite \in BOOLEAN
  /\ spawnedWhileDisabled \in BOOLEAN

Init ==
  /\ rlmEnabled \in BOOLEAN
  /\ activeEpoch = [s \in Sessions |-> 1]
  /\ revoked = [s \in Sessions |-> FALSE]
  /\ cancelled = [s \in Sessions |-> {}]
  /\ grantedCaps = [s \in Sessions |-> {}]
  /\ kernelForSession = [s \in Sessions |-> NoKernel]
  /\ handleOwners = {}
  /\ crossSessionLeak = FALSE
  /\ ungatedCallback = FALSE
  /\ postCancelWrite = FALSE
  /\ spawnedWhileDisabled = FALSE

GrantCap(s, c) ==
  /\ grantedCaps' = [grantedCaps EXCEPT ![s] = @ \cup {c}]
  /\ UNCHANGED <<rlmEnabled, activeEpoch, revoked, cancelled, kernelForSession,
                 handleOwners, crossSessionLeak, ungatedCallback, postCancelWrite, spawnedWhileDisabled>>

RevokeCap(s, c) ==
  /\ grantedCaps' = [grantedCaps EXCEPT ![s] = @ \ {c}]
  /\ UNCHANGED <<rlmEnabled, activeEpoch, revoked, cancelled, kernelForSession,
                 handleOwners, crossSessionLeak, ungatedCallback, postCancelWrite, spawnedWhileDisabled>>

SpawnKernel(s) ==
  /\ ~revoked[s]
  /\ \/ (rlmEnabled /\ spawnedWhileDisabled' = spawnedWhileDisabled)
     \/ (~rlmEnabled /\ ALLOW_ENABLED_WHEN_DISABLED /\ spawnedWhileDisabled' = TRUE)
  /\ kernelForSession' = [kernelForSession EXCEPT ![s] = <<s, activeEpoch[s]>>]
  /\ UNCHANGED <<rlmEnabled, activeEpoch, revoked, cancelled, grantedCaps,
                 handleOwners, crossSessionLeak, ungatedCallback, postCancelWrite>>

CrossSessionReuse(s, other) ==
  /\ ALLOW_CROSS_SESSION_KERNEL
  /\ rlmEnabled
  /\ s /= other
  /\ kernelForSession[other] /= NoKernel
  /\ kernelForSession' = [kernelForSession EXCEPT ![s] = kernelForSession[other]]
  /\ crossSessionLeak' = TRUE
  /\ UNCHANGED <<rlmEnabled, activeEpoch, revoked, cancelled, grantedCaps,
                 handleOwners, ungatedCallback, postCancelWrite, spawnedWhileDisabled>>

CreateHandle(s) ==
  /\ rlmEnabled
  /\ kernelForSession[s] = <<s, activeEpoch[s]>>
  /\ ~revoked[s]
  /\ handleOwners' = handleOwners \cup {s}
  /\ UNCHANGED <<rlmEnabled, activeEpoch, revoked, cancelled, grantedCaps,
                 kernelForSession, crossSessionLeak, ungatedCallback, postCancelWrite, spawnedWhileDisabled>>

InvokeCallback(s, c) ==
  /\ rlmEnabled
  /\ kernelForSession[s] = <<s, activeEpoch[s]>>
  /\ ~revoked[s]
  /\ activeEpoch[s] \notin cancelled[s]
  /\ \/ (c \in grantedCaps[s] /\ ungatedCallback' = ungatedCallback)
     \/ (c \notin grantedCaps[s] /\ ALLOW_UNGATED_CAPABILITY /\ ungatedCallback' = TRUE)
  /\ UNCHANGED <<rlmEnabled, activeEpoch, revoked, cancelled, grantedCaps,
                 kernelForSession, handleOwners, crossSessionLeak, postCancelWrite, spawnedWhileDisabled>>

CancelAndBump(s) ==
  /\ activeEpoch[s] < MaxEpoch
  /\ cancelled' = [cancelled EXCEPT ![s] = @ \cup {activeEpoch[s]}]
  /\ activeEpoch' = [activeEpoch EXCEPT ![s] = @ + 1]
  /\ kernelForSession' = [kernelForSession EXCEPT ![s] = NoKernel]
  /\ UNCHANGED <<rlmEnabled, revoked, grantedCaps, handleOwners,
                 crossSessionLeak, ungatedCallback, postCancelWrite, spawnedWhileDisabled>>

PostCancelWrite(s, ep) ==
  /\ ALLOW_POST_CANCEL_WRITE
  /\ rlmEnabled
  /\ ep \in cancelled[s]
  /\ postCancelWrite' = TRUE
  /\ UNCHANGED <<rlmEnabled, activeEpoch, revoked, cancelled, grantedCaps,
                 kernelForSession, handleOwners, crossSessionLeak, ungatedCallback, spawnedWhileDisabled>>

ToggleRevoke(s) ==
  /\ revoked' = [revoked EXCEPT ![s] = ~@]
  /\ kernelForSession' = [kernelForSession EXCEPT ![s] = IF ~revoked[s] THEN NoKernel ELSE @]
  /\ UNCHANGED <<rlmEnabled, activeEpoch, cancelled, grantedCaps, handleOwners,
                 crossSessionLeak, ungatedCallback, postCancelWrite, spawnedWhileDisabled>>

Next ==
  \/ \E s \in Sessions, c \in Caps : GrantCap(s, c)
  \/ \E s \in Sessions, c \in Caps : RevokeCap(s, c)
  \/ \E s \in Sessions : SpawnKernel(s)
  \/ \E s, other \in Sessions : CrossSessionReuse(s, other)
  \/ \E s \in Sessions : CreateHandle(s)
  \/ \E s \in Sessions, c \in Caps : InvokeCallback(s, c)
  \/ \E s \in Sessions : CancelAndBump(s)
  \/ \E s \in Sessions, ep \in Epochs : PostCancelWrite(s, ep)
  \/ \E s \in Sessions : ToggleRevoke(s)

Spec == Init /\ [][Next]_vars

InvPerSessionKernelIsolation ==
  /\ ~crossSessionLeak
  /\ \A s1, s2 \in Sessions :
       (s1 /= s2 /\ kernelForSession[s1] /= NoKernel) =>
         kernelForSession[s1] /= kernelForSession[s2]

InvCapabilityGated ==
  ~ungatedCallback

InvNoPostCancelWrite ==
  ~postCancelWrite

InvOptionalWhenDisabled ==
  /\ ~spawnedWhileDisabled
  /\ (~rlmEnabled => \A s \in Sessions : kernelForSession[s] = NoKernel)

====
