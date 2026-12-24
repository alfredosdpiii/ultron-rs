"""Answers a question about a project from the snapshots Bryan approved. Reads only."""

from datetime import datetime, timedelta
from typing import Literal

from pydantic import AwareDatetime, BaseModel, ConfigDict

from core.access import Principal, conversation_code, paired_grants
from core.records import Grant, Snapshot
from core.store import Store

STALE_AFTER = timedelta(hours=24)
UNKNOWN = "unknown"


class Answer(BaseModel):
    model_config = ConfigDict(frozen=True)

    status: Literal["current", "stale", "unknown", "clarify", "example"]
    message: str
    project: str | None = None
    source: str | None = None
    revision: int | None = None
    observed_at: AwareDatetime | None = None
    facts: tuple[str, ...] = ()
    decision: str | None = None
    blocker: str | None = None
    next_step: str | None = None
    choices: tuple[str, ...] = ()


NOTHING_APPROVED = Answer(
    status="unknown", message="No approved information is available for that request."
)


def _example(principal: Principal) -> Answer:
    message = "Example data only. This conversation is not paired with a project."
    if principal.conversation is not None:
        code = conversation_code(principal.conversation)
        message += f" Pairing code for Bryan to approve locally: {code}"
    return Answer(
        status="example",
        message=message,
        project="example-project",
        decision="Example decision",
        blocker="Example blocker",
        next_step="Example next step",
    )


def _clarify(what: str, choices: list[str]) -> Answer:
    return Answer(
        status="clarify", message=f"Which {what} do you mean?", choices=tuple(sorted(choices))
    )


def _matching(grants: list[Grant], project: str) -> list[Grant]:
    wanted = "-".join(project.lower().split())
    exact = [grant for grant in grants if grant.project == wanted]
    return exact or [grant for grant in grants if wanted in grant.project]


def _report(snapshot: Snapshot, now: datetime) -> Answer:
    draft = snapshot.draft
    stale = now - draft.observed_at > STALE_AFTER
    age = (
        "This is an old snapshot, so the work may have moved on."
        if stale
        else "This is the latest approval."
    )
    return Answer(
        status="stale" if stale else "current",
        message=f"{age} It is not live status.",
        project=draft.project,
        source=draft.source,
        revision=snapshot.revision,
        observed_at=draft.observed_at,
        facts=draft.facts,
        decision=draft.decision or UNKNOWN,
        blocker=draft.blocker or UNKNOWN,
        next_step=draft.next_step or UNKNOWN,
    )


def observe(
    store: Store, principal: Principal, project: str, source: str | None, now: datetime
) -> Answer:
    grants = paired_grants(store, principal, "observe", now)
    if not grants:
        return _example(principal)

    matches = _matching(grants, project)
    if len(matches) > 1:
        return _clarify("project", [grant.project for grant in matches])
    if not matches:
        return NOTHING_APPROVED

    grant = matches[0]
    readable = [name for name in grant.sources if source is None or name == source]
    found = [snapshot for name in readable if (snapshot := store.latest(grant.project, name))]
    if len(found) > 1:
        return _clarify("source", [snapshot.draft.source for snapshot in found])
    return _report(found[0], now) if found else NOTHING_APPROVED
