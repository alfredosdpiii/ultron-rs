---- MODULE I18n ----
EXTENDS Naturals, FiniteSets, Sequences

CONSTANTS
  Locales,          \* e.g. {"en", "de", "zh-Hans"}
  DefaultLocale,    \* "en"
  Keys,             \* e.g. {"k1", "k2"}
  Panes,            \* e.g. {"p1", "p2"}
  MaxGen,           \* e.g. 2
  AllowRawKeyBug,
  AllowPlaceholderBug,
  AllowStaleLocaleBug,
  AllowNonDetFallbackBug

VARIABLES
  activeLocale,
  generation,
  loadedBundles,       \* set of [locale |-> l, gen |-> g]
  catalogHasKey,       \* [l \in Locales |-> [k \in Keys |-> BOOLEAN]]
  catalogPlaceholders, \* [l \in Locales |-> [k \in Keys |-> Nat]]
  paneLocale,          \* [p \in Panes |-> Locales]
  paneGen,             \* [p \in Panes |-> 0..MaxGen]
  paneLoaded,          \* [p \in Panes |-> BOOLEAN]
  lastResolved,        \* [req |-> Locales \cup {"unknown"}, key |-> Keys \cup {"missing"}, out |-> STRING]
  fallbackChoice       \* tracks deterministic fallback output per (req, key)

vars == <<
  activeLocale, generation, loadedBundles, catalogHasKey,
  catalogPlaceholders, paneLocale, paneGen, paneLoaded,
  lastResolved, fallbackChoice
>>

SafeFallback == "safe_human_fallback"
RawKeyToken == "raw.dotted.key"

CanonicalParent(l) ==
  IF l = "zh-Hans-SG" THEN "zh-Hans"
  ELSE DefaultLocale

DeterministicResolve(req, k) ==
  IF k \notin Keys THEN SafeFallback
  ELSE IF req \in Locales /\ catalogHasKey[req][k] THEN req
  ELSE IF CanonicalParent(req) \in Locales /\ catalogHasKey[CanonicalParent(req)][k] THEN CanonicalParent(req)
  ELSE IF catalogHasKey[DefaultLocale][k] THEN DefaultLocale
  ELSE SafeFallback

Init ==
  /\ activeLocale = DefaultLocale
  /\ generation = 0
  /\ loadedBundles = {[locale |-> DefaultLocale, gen |-> 0]}
  /\ catalogHasKey = [l \in Locales |-> [k \in Keys |-> TRUE]]
  /\ catalogPlaceholders = [l \in Locales |-> [k \in Keys |-> IF k = "k1" THEN 1 ELSE 0]]
  /\ paneLocale = [p \in Panes |-> DefaultLocale]
  /\ paneGen = [p \in Panes |-> 0]
  /\ paneLoaded = [p \in Panes |-> IF p = "p1" THEN TRUE ELSE FALSE]
  /\ lastResolved = [req |-> DefaultLocale, key |-> "k1", out |-> DefaultLocale]
  /\ fallbackChoice = [req \in (Locales \cup {"unknown"}) |-> [k \in (Keys \cup {"missing"}) |-> DeterministicResolve(req, k)]]

SwitchLocale(nextLoc) ==
  /\ nextLoc \in Locales
  /\ nextLoc # activeLocale
  /\ generation < MaxGen
  /\ LET nextGen == generation + 1 IN
     /\ activeLocale' = nextLoc
     /\ generation' = nextGen
     /\ loadedBundles' = loadedBundles \cup {[locale |-> nextLoc, gen |-> nextGen]}
     /\ paneLocale' = [p \in Panes |-> IF paneLoaded[p] THEN nextLoc ELSE paneLocale[p]]
     /\ paneGen' = [p \in Panes |-> IF paneLoaded[p] THEN nextGen ELSE paneGen[p]]
     /\ UNCHANGED <<catalogHasKey, catalogPlaceholders, paneLoaded, lastResolved, fallbackChoice>>

LoadFacet(p) ==
  /\ p \in Panes
  /\ ~paneLoaded[p]
  /\ paneLoaded' = [paneLoaded EXCEPT ![p] = TRUE]
  /\ paneLocale' = [paneLocale EXCEPT ![p] = activeLocale]
  /\ paneGen' = [paneGen EXCEPT ![p] = generation]
  /\ UNCHANGED <<activeLocale, generation, loadedBundles, catalogHasKey, catalogPlaceholders, lastResolved, fallbackChoice>>

StaleBundleArrives(b) ==
  /\ b \in loadedBundles
  /\ b.gen < generation
  /\ IF AllowStaleLocaleBug THEN
       /\ paneLocale' = [p \in Panes |-> IF paneLoaded[p] THEN b.locale ELSE paneLocale[p]]
       /\ paneGen' = [p \in Panes |-> IF paneLoaded[p] THEN b.gen ELSE paneGen[p]]
     ELSE
       /\ UNCHANGED <<paneLocale, paneGen>>
  /\ UNCHANGED <<activeLocale, generation, loadedBundles, catalogHasKey, catalogPlaceholders, paneLoaded, lastResolved, fallbackChoice>>

ResolveQuery(req, k) ==
  /\ req \in (Locales \cup {"unknown"})
  /\ k \in (Keys \cup {"missing"})
  /\ LET det == DeterministicResolve(req, k) IN
     IF AllowRawKeyBug /\ k = "missing" THEN
       /\ lastResolved' = [req |-> req, key |-> k, out |-> RawKeyToken]
       /\ UNCHANGED fallbackChoice
     ELSE IF AllowNonDetFallbackBug /\ req = "unknown" /\ k \in Keys THEN
       /\ lastResolved' = [req |-> req, key |-> k, out |-> "de"]
       /\ fallbackChoice' = [fallbackChoice EXCEPT ![req][k] = "de"]
     ELSE
       /\ lastResolved' = [req |-> req, key |-> k, out |-> det]
       /\ UNCHANGED fallbackChoice
  /\ UNCHANGED <<activeLocale, generation, loadedBundles, catalogHasKey, catalogPlaceholders, paneLocale, paneGen, paneLoaded>>

CorruptPlaceholder(l, k) ==
  /\ AllowPlaceholderBug
  /\ l \in Locales
  /\ l # DefaultLocale
  /\ k \in Keys
  /\ catalogPlaceholders' = [catalogPlaceholders EXCEPT ![l][k] = catalogPlaceholders[DefaultLocale][k] + 1]
  /\ UNCHANGED <<activeLocale, generation, loadedBundles, catalogHasKey, paneLocale, paneGen, paneLoaded, lastResolved, fallbackChoice>>

Next ==
  \/ \E l \in Locales : SwitchLocale(l)
  \/ \E p \in Panes : LoadFacet(p)
  \/ \E b \in loadedBundles : StaleBundleArrives(b)
  \/ \E req \in (Locales \cup {"unknown"}), k \in (Keys \cup {"missing"}) : ResolveQuery(req, k)
  \/ \E l \in Locales, k \in Keys : CorruptPlaceholder(l, k)

Spec == Init /\ [][Next]_vars

InvNeverEmitsRawKey ==
  lastResolved.out # RawKeyToken

InvPlaceholderParity ==
  \A l \in Locales, k \in Keys :
    catalogPlaceholders[l][k] = catalogPlaceholders[DefaultLocale][k]

InvLiveLocalePropagates ==
  \A p \in Panes :
    paneLoaded[p] => (paneLocale[p] = activeLocale /\ paneGen[p] = generation)

InvFallbackDeterministic ==
  \A req \in (Locales \cup {"unknown"}), k \in (Keys \cup {"missing"}) :
    fallbackChoice[req][k] = DeterministicResolve(req, k)

====
