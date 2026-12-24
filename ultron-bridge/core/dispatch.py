"""Fork requests: asked for remotely, approved locally, and started at most once.

pending -> approved -> dispatching -> settled
                                   -> unknown -> settled
"""

from collections.abc import Callable
from datetime import datetime, timedelta
from typing import Literal, Protocol

from pydantic import BaseModel, ConfigDict

from core.access import Principal, active_grants, paired_grants
from core.records import (
    RECEIPT_ID,
    Approval,
    Outcome,
    Source,
    TaskReceipt,
    TaskRequest,
    TaskState,
    receipt_id_for,
    same_digest,
)
from core.store import Store

APPROVAL_LIFETIME = timedelta(minutes=15)
RECONCILE_GRACE = timedelta(minutes=2)
MAX_WAITING = 20

TRANSITIONS: dict[TaskState, frozenset[TaskState]] = {
    "pending": frozenset({"approved", "denied", "cancelled"}),
    "approved": frozenset({"dispatching", "cancelled"}),
    "dispatching": frozenset({"settled", "unknown"}),
    "unknown": frozenset({"settled"}),
    "settled": frozenset(),
    "denied": frozenset(),
    "cancelled": frozenset(),
}


class TaskRefused(Exception):
    """The message is safe to show to a remote caller."""


class RunnerError(Exception):
    """The runner cannot say whether the fork exists."""


class ForkRunner(Protocol):
    def fork(self, source: Source, name: str) -> None: ...

    def count(self, source: Source, name: str) -> int: ...


class TaskView(BaseModel):
    """What a remote caller may see of a task."""

    model_config = ConfigDict(frozen=True)

    receipt_id: str
    action: str
    project: str
    source: str
    revision: int
    state: TaskState
    outcome: Outcome | None


def _view(request: TaskRequest, receipt: TaskReceipt) -> TaskView:
    return TaskView(
        receipt_id=receipt.receipt_id,
        action=request.action,
        project=request.project,
        source=request.source,
        revision=request.revision,
        state=receipt.state,
        outcome=receipt.outcome,
    )


def _load(store: Store, receipt_id: str) -> tuple[TaskRequest, TaskReceipt]:
    request = store.request(receipt_id) if RECEIPT_ID.fullmatch(receipt_id) else None
    receipt = store.receipt(receipt_id) if request else None
    if request is None or receipt is None:
        raise TaskRefused("There is no such task.")
    return request, receipt


def _move(
    store: Store, receipt: TaskReceipt, state: TaskState, now: datetime, **changes: object
) -> TaskReceipt:
    if state not in TRANSITIONS[receipt.state]:
        raise TaskRefused(f"A task that is {receipt.state} cannot become {state}.")
    fields = dict(receipt) | {"state": state, "updated_at": now} | changes
    moved = TaskReceipt.model_validate(fields)
    store.save_receipt(moved)
    return moved


def _waiting(store: Store, client: str) -> int:
    loaded = (_load(store, receipt_id) for receipt_id in store.request_ids())
    return sum(
        1
        for request, receipt in loaded
        if request.client == client and receipt.state == "pending"
    )


def request_task(
    store: Store,
    principal: Principal,
    action: Literal["fork", "continue"],
    project: str,
    source: str,
    revision: int,
    request_id: str,
    now: datetime,
) -> TaskView:
    if action == "continue":
        raise TaskRefused(
            "Continue is disabled: its result cannot be matched to the request yet."
        )
    grants = paired_grants(store, principal, "fork", now)
    if not any(grant.project == project and source in grant.sources for grant in grants):
        raise TaskRefused("This conversation may not request that.")

    request = TaskRequest(
        action=action,
        client=principal.client,
        subject=principal.subject,
        project=project,
        source=source,
        revision=revision,
        request_id=request_id,
        created_at=now,
    )
    with store.lock("requests"):
        if store.request(request.receipt_id) is None:
            _check_revision(store, request)
            if _waiting(store, principal.client) >= MAX_WAITING:
                raise TaskRefused("Too many tasks are waiting for approval.")
            store.save_request(request)

        existing, receipt = _load(store, request.receipt_id)
    if not same_digest(existing.digest, request.digest):
        raise TaskRefused("This request ID was already used for a different request.")
    return _view(existing, receipt)


def task_status(store: Store, principal: Principal, receipt_id: str, now: datetime) -> TaskView:
    request, receipt = _load(store, receipt_id)
    grants = paired_grants(store, principal, "fork", now)
    owned = receipt_id == receipt_id_for(
        principal.client, principal.subject, request.request_id
    )
    granted = any(
        grant.project == request.project and request.source in grant.sources for grant in grants
    )
    if not (owned and granted):
        raise TaskRefused("There is no such task.")
    return _view(request, receipt)


def _check_revision(store: Store, request: TaskRequest) -> None:
    latest = store.latest(request.project, request.source)
    if latest is None or latest.revision != request.revision:
        raise TaskRefused("That is not the latest approved revision.")


def _current_target(store: Store, request: TaskRequest, now: datetime) -> Source:
    """The session to fork, if the request is still granted and still the latest revision."""
    grants = active_grants(store, request.client, request.subject, "fork", now)
    if not any(
        grant.project == request.project and request.source in grant.sources for grant in grants
    ):
        raise TaskRefused("The grant for this task was revoked or has expired.")
    _check_revision(store, request)

    target = store.source(request.project, request.source)
    if target is None:
        raise TaskRefused("No desktop session is registered for this source.")
    return target


def approve(store: Store, receipt_id: str, digest: str, now: datetime) -> TaskReceipt:
    """Approve the request whose digest Bryan reviewed. Only local commands call this."""
    with store.lock("receipts"):
        request, receipt = _load(store, receipt_id)
        if not same_digest(request.digest, digest):
            raise TaskRefused("The approval is for a different request.")
        approval = Approval(
            digest=digest,
            target=_current_target(store, request, now),
            approved_at=now,
            expires_at=now + APPROVAL_LIFETIME,
        )
        return _move(store, receipt, "approved", now, approval=approval)


def _stopper(
    state: Literal["denied", "cancelled"],
) -> Callable[[Store, str, datetime], TaskReceipt]:
    def stop(store: Store, receipt_id: str, now: datetime) -> TaskReceipt:
        with store.lock("receipts"):
            _, receipt = _load(store, receipt_id)
            return _move(store, receipt, state, now)

    return stop


deny = _stopper("denied")
cancel = _stopper("cancelled")


def _fork_name(receipt_id: str) -> str:
    return f"bridge-{receipt_id}"


def _check_approval(
    store: Store, request: TaskRequest, approval: Approval, now: datetime
) -> None:
    if now >= approval.expires_at:
        raise TaskRefused("The approval has expired.")
    if not same_digest(request.digest, approval.digest):
        raise TaskRefused("The request changed after it was approved.")
    if _current_target(store, request, now) != approval.target:
        raise TaskRefused("The source points to a different session than the one approved.")


def dispatch(store: Store, receipt_id: str, runner: ForkRunner, now: datetime) -> TaskReceipt:
    """Start the approved fork.

    The lock lasts as long as the fork, so a receipt found `dispatching` was left by a crash.
    """
    with store.lock("receipts"):
        request, receipt = _load(store, receipt_id)
        if receipt.state == "settled":
            return receipt
        if receipt.state == "dispatching":
            receipt = _move(store, receipt, "unknown", now)
        if receipt.state == "unknown":
            raise TaskRefused("An earlier dispatch may have worked. Reconcile the task first.")
        if receipt.approval is None:
            raise TaskRefused("The task is not approved.")

        _check_approval(store, request, receipt.approval, now)
        receipt = _move(store, receipt, "dispatching", now)
        try:
            runner.fork(receipt.approval.target, _fork_name(receipt_id))
        except RunnerError:
            return _move(store, receipt, "unknown", now)
        return _move(store, receipt, "settled", now, outcome="forked")


def _find_outcome(receipt: TaskReceipt, runner: ForkRunner, now: datetime) -> Outcome | None:
    if receipt.approval is None:
        return None
    try:
        forks = runner.count(receipt.approval.target, _fork_name(receipt.receipt_id))
    except RunnerError:
        return None

    waited = now - receipt.updated_at >= RECONCILE_GRACE
    return {0: "not_created" if waited else None, 1: "forked"}.get(forks)


def reconcile(store: Store, receipt_id: str, runner: ForkRunner, now: datetime) -> TaskReceipt:
    """Settle an unknown outcome by looking for the fork. This never starts one."""
    with store.lock("receipts"):
        _, receipt = _load(store, receipt_id)
        if receipt.state == "settled":
            return receipt
        if receipt.state == "dispatching":
            receipt = _move(store, receipt, "unknown", now)
        if receipt.state != "unknown":
            raise TaskRefused(f"A task that is {receipt.state} has no outcome to look for.")

        outcome = _find_outcome(receipt, runner, now)
        return _move(store, receipt, "settled", now, outcome=outcome) if outcome else receipt
