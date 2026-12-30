----------------------------- MODULE Onboarding -----------------------------
EXTENDS Naturals, FiniteSets

CONSTANTS
    Providers,
    Projects,
    Sessions,
    AllowBadStepJump,
    AllowInviteeOwnerTour,
    AllowUnhandledZeroProvider,
    AllowStaleAfterRemoval

VARIABLES
    role,
    step,
    resumeStep,
    providers,
    selectedProvider,
    projects,
    tourProject,
    sessions,
    tourSession,
    duplicateCreated,
    zeroProviderHandled,
    surface

vars == <<
    role,
    step,
    resumeStep,
    providers,
    selectedProvider,
    projects,
    tourProject,
    sessions,
    tourSession,
    duplicateCreated,
    zeroProviderHandled,
    surface
>>

OwnerTourSteps == {"welcome", "choose_provider", "create_project", "first_session"}
AllSteps == OwnerTourSteps \cup {"done", "skipped"}
Surfaces == {"owner_tour", "owner_home", "invitee_home"}

TypeOK ==
    /\ role \in {"owner", "invitee"}
    /\ step \in AllSteps
    /\ resumeStep \in OwnerTourSteps
    /\ providers \subseteq Providers
    /\ selectedProvider \in Providers \cup {"none"}
    /\ projects \subseteq Projects
    /\ tourProject \in Projects \cup {"none"}
    /\ sessions \subseteq Sessions
    /\ tourSession \in Sessions \cup {"none"}
    /\ duplicateCreated \in BOOLEAN
    /\ zeroProviderHandled \in BOOLEAN
    /\ surface \in Surfaces

Init ==
    /\ role \in {"owner", "invitee"}
    /\ providers = {}
    /\ selectedProvider = "none"
    /\ projects = {}
    /\ tourProject = "none"
    /\ sessions = {}
    /\ tourSession = "none"
    /\ duplicateCreated = FALSE
    /\ zeroProviderHandled = TRUE
    /\ IF role = "owner" THEN
           /\ step = "welcome"
           /\ resumeStep = "welcome"
           /\ surface = "owner_tour"
       ELSE
           /\ step = "skipped"
           /\ resumeStep = "welcome"
           /\ surface = "invitee_home"

StartTour ==
    /\ role = "owner"
    /\ step = "welcome"
    /\ step' = "choose_provider"
    /\ resumeStep' = "choose_provider"
    /\ zeroProviderHandled' = TRUE
    /\ surface' = "owner_tour"
    /\ UNCHANGED <<role, providers, selectedProvider, projects, tourProject, sessions, tourSession, duplicateCreated>>

ConfigureProvider(p) ==
    /\ role = "owner"
    /\ step = "choose_provider"
    /\ p \in Providers
    /\ providers' = providers \cup {p}
    /\ selectedProvider' = p
    /\ step' = "create_project"
    /\ resumeStep' = "create_project"
    /\ zeroProviderHandled' = TRUE
    /\ surface' = "owner_tour"
    /\ UNCHANGED <<role, projects, tourProject, sessions, tourSession, duplicateCreated>>

CreateTourProject(pr) ==
    /\ role = "owner"
    /\ step = "create_project"
    /\ selectedProvider \in providers
    /\ pr \in Projects
    /\ IF tourProject = "none" THEN
           /\ projects' = projects \cup {pr}
           /\ tourProject' = pr
       ELSE
           /\ projects' = projects
           /\ tourProject' = tourProject
    /\ step' = "first_session"
    /\ resumeStep' = "first_session"
    /\ surface' = "owner_tour"
    /\ UNCHANGED <<role, providers, selectedProvider, sessions, tourSession, duplicateCreated, zeroProviderHandled>>

CreateTourSessionAndFinish(s) ==
    /\ role = "owner"
    /\ step = "first_session"
    /\ selectedProvider \in providers
    /\ tourProject \in projects
    /\ s \in Sessions
    /\ IF tourSession = "none" THEN
           /\ sessions' = sessions \cup {s}
           /\ tourSession' = s
       ELSE
           /\ sessions' = sessions
           /\ tourSession' = tourSession
    /\ step' = "done"
    /\ surface' = "owner_home"
    /\ UNCHANGED <<role, resumeStep, providers, selectedProvider, projects, tourProject, duplicateCreated, zeroProviderHandled>>

SkipTour ==
    /\ role = "owner"
    /\ step \in OwnerTourSteps
    /\ resumeStep' = step
    /\ step' = "skipped"
    /\ surface' = "owner_home"
    /\ UNCHANGED <<role, providers, selectedProvider, projects, tourProject, sessions, tourSession, duplicateCreated, zeroProviderHandled>>

ResumeTour ==
    /\ role = "owner"
    /\ step = "skipped"
    /\ step' =
        IF resumeStep = "first_session" /\ (tourProject = "none" \/ selectedProvider = "none") THEN
            IF selectedProvider = "none" THEN "choose_provider" ELSE "create_project"
        ELSE IF resumeStep = "create_project" /\ selectedProvider = "none" THEN
            "choose_provider"
        ELSE
            resumeStep
    /\ surface' = "owner_tour"
    /\ zeroProviderHandled' = TRUE
    /\ UNCHANGED <<role, resumeStep, providers, selectedProvider, projects, tourProject, sessions, tourSession, duplicateCreated>>

RefreshReload ==
    /\ UNCHANGED vars

SwitchToInvitee ==
    /\ role = "owner"
    /\ role' = "invitee"
    /\ step' = "skipped"
    /\ surface' = "invitee_home"
    /\ UNCHANGED <<resumeStep, providers, selectedProvider, projects, tourProject, sessions, tourSession, duplicateCreated, zeroProviderHandled>>

RemoveProviderMidTour(p) ==
    /\ role = "owner"
    /\ p \in providers
    /\ providers' = providers \ {p}
    /\ IF selectedProvider = p THEN
           /\ selectedProvider' = "none"
           /\ step' = IF step \in {"create_project", "first_session"} THEN "choose_provider" ELSE step
           /\ resumeStep' = IF resumeStep \in {"create_project", "first_session"} THEN "choose_provider" ELSE resumeStep
           /\ zeroProviderHandled' = TRUE
       ELSE
           /\ selectedProvider' = selectedProvider
           /\ step' = step
           /\ resumeStep' = resumeStep
           /\ zeroProviderHandled' = TRUE
    /\ UNCHANGED <<role, projects, tourProject, sessions, tourSession, duplicateCreated, surface>>

RemoveProjectMidTour(pr) ==
    /\ role = "owner"
    /\ pr \in projects
    /\ projects' = projects \ {pr}
    /\ IF tourProject = pr THEN
           /\ tourProject' = "none"
           /\ step' = IF step = "first_session" THEN
                          IF selectedProvider \in providers THEN "create_project" ELSE "choose_provider"
                      ELSE step
           /\ resumeStep' = IF resumeStep = "first_session" THEN "create_project" ELSE resumeStep
       ELSE
           /\ tourProject' = tourProject
           /\ step' = step
           /\ resumeStep' = resumeStep
    /\ UNCHANGED <<role, providers, selectedProvider, sessions, tourSession, duplicateCreated, zeroProviderHandled, surface>>

RemoveSessionMidTour(s) ==
    /\ role = "owner"
    /\ s \in sessions
    /\ sessions' = sessions \ {s}
    /\ tourSession' = IF tourSession = s THEN "none" ELSE tourSession
    /\ UNCHANGED <<role, step, resumeStep, providers, selectedProvider, projects, tourProject, duplicateCreated, zeroProviderHandled, surface>>

BadDuplicateProject ==
    /\ AllowBadStepJump
    /\ role = "owner"
    /\ tourProject /= "none"
    /\ duplicateCreated = FALSE
    /\ duplicateCreated' = TRUE
    /\ UNCHANGED <<role, step, resumeStep, providers, selectedProvider, projects, tourProject, sessions, tourSession, zeroProviderHandled, surface>>

BadInviteeEntersTour ==
    /\ AllowInviteeOwnerTour
    /\ role = "invitee"
    /\ step = "skipped"
    /\ step' = "welcome"
    /\ surface' = "owner_tour"
    /\ UNCHANGED <<role, resumeStep, providers, selectedProvider, projects, tourProject, sessions, tourSession, duplicateCreated, zeroProviderHandled>>

BadUnhandledZeroProvider ==
    /\ AllowUnhandledZeroProvider
    /\ role = "owner"
    /\ providers = {}
    /\ step = "choose_provider"
    /\ zeroProviderHandled = TRUE
    /\ zeroProviderHandled' = FALSE
    /\ UNCHANGED <<role, step, resumeStep, providers, selectedProvider, projects, tourProject, sessions, tourSession, duplicateCreated, surface>>

BadStaleAfterRemoval ==
    /\ AllowStaleAfterRemoval
    /\ role = "owner"
    /\ tourSession \in sessions
    /\ step = "done"
    /\ sessions' = sessions \ {tourSession}
    /\ UNCHANGED <<role, step, resumeStep, providers, selectedProvider, projects, tourProject, tourSession, duplicateCreated, zeroProviderHandled, surface>>

Next ==
    \/ StartTour
    \/ \E p \in Providers : ConfigureProvider(p)
    \/ \E pr \in Projects : CreateTourProject(pr)
    \/ \E s \in Sessions : CreateTourSessionAndFinish(s)
    \/ SkipTour
    \/ ResumeTour
    \/ RefreshReload
    \/ SwitchToInvitee
    \/ \E p \in Providers : RemoveProviderMidTour(p)
    \/ \E pr \in Projects : RemoveProjectMidTour(pr)
    \/ \E s \in Sessions : RemoveSessionMidTour(s)
    \/ BadDuplicateProject
    \/ BadInviteeEntersTour
    \/ BadUnhandledZeroProvider
    \/ BadStaleAfterRemoval

Spec == Init /\ [][Next]_vars

InvStepMonotonicOrResumable ==
    /\ duplicateCreated = FALSE
    /\ (step = "first_session" => tourProject /= "none")

InvInviteeSkipsOwnerTour ==
    role = "invitee" => (surface = "invitee_home" /\ step \notin OwnerTourSteps)

InvZeroProviderHandled ==
    (role = "owner" /\ providers = {}) =>
        (zeroProviderHandled = TRUE /\ step \notin {"create_project", "first_session"})

InvNoStaleTourAfterRemoval ==
    /\ (selectedProvider /= "none" => selectedProvider \in providers)
    /\ (tourProject /= "none" => tourProject \in projects)
    /\ (tourSession /= "none" => tourSession \in sessions)

=============================================================================
