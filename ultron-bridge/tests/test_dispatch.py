import random
from concurrent.futures import ThreadPoolExecutor
from contextlib import suppress
from datetime import timedelta
from uuid import uuid4

import pytest
from support import SHARED_CHAT, DeskFixture, FakeRunner, principal

from core.dispatch import (
    RECONCILE_GRACE,
    TaskRefused,
    approve,
    cancel,
    deny,
    dispatch,
    reconcile,
    request_task,
    task_status,
)
from core.records import TaskReceipt
from core.store import Store, StoreError

REQUEST_ID = "request-0001"


@pytest.fixture
def ready(desk):
    desk.register()
    desk.publish()
    desk.grant()
    return desk


def ask(
    desk,
    request_id: str = REQUEST_ID,
    who=None,
    action: str = "fork",
    source: str = "desk-a",
    revision: int = 1,
):
    return request_task(
        desk.store,
        who or principal(),
        action,
        "minotaur",
        source,
        revision,
        request_id,
        desk.now,
    )


def test_replay_survives_newer_revision(ready):
    first = ask(ready)
    ready.publish(decision="Switch to depth-first")
    replay = ask(ready)
    assert (replay.receipt_id, replay.revision, replay.state) == (
        first.receipt_id,
        1,
        "pending",
    )


def test_altered_retry_is_refused(ready):
    ready.publish(source="desk-b")
    ready.grant(sources=("desk-a", "desk-b"))
    ask(ready)
    with pytest.raises(TaskRefused):
        ask(ready, source="desk-b")


def test_request_ids_are_per_client(ready):
    ready.grant("dot")
    assert ask(ready).receipt_id != ask(ready, who=principal("dot")).receipt_id


@pytest.mark.parametrize(
    "who",
    [
        principal("dot"),
        principal(chat=SHARED_CHAT),
        principal(chat=None),
        principal(subject="someone"),
    ],
    ids=["other client", "shared chat", "unidentified chat", "other subject"],
)
def test_ungranted_caller_is_refused(ready, who):
    receipt_id = ask(ready).receipt_id
    with pytest.raises(TaskRefused):
        ask(ready, who=who)
    with pytest.raises(TaskRefused):
        task_status(ready.store, who, receipt_id, ready.now)


def test_observe_grant_cannot_fork(ready):
    ready.grant(actions=("observe",))
    with pytest.raises(TaskRefused):
        ask(ready)


def test_continue_is_refused(ready):
    with pytest.raises(TaskRefused, match="Continue is disabled"):
        ask(ready, action="continue")
    assert ready.store.request_ids() == set()


def test_old_revision_is_refused(ready):
    ready.publish(decision="Switch to depth-first")
    with pytest.raises(TaskRefused):
        ask(ready, revision=1)


def test_waiting_requests_are_limited(ready):
    for number in range(20):
        ask(ready, request_id=f"request-{number:04d}")
    with pytest.raises(TaskRefused):
        ask(ready, request_id="request-9999")


class Task:
    """One request on the ready desk, with the local commands bound to it."""

    def __init__(self, desk) -> None:
        self.desk = desk
        self.runner = FakeRunner()
        self.receipt_id = ask(desk).receipt_id

    @property
    def state(self) -> str:
        return self.desk.store.receipt(self.receipt_id).state

    def approve(self, digest: str | None = None):
        digest = digest or self.desk.store.request(self.receipt_id).digest
        return approve(self.desk.store, self.receipt_id, digest, self.desk.now)

    def dispatch(self, after: timedelta = timedelta(0)):
        return dispatch(self.desk.store, self.receipt_id, self.runner, self.desk.now + after)

    def reconcile(self, after: timedelta = timedelta(0)):
        return reconcile(self.desk.store, self.receipt_id, self.runner, self.desk.now + after)


@pytest.fixture
def task(ready) -> Task:
    ready.publish(source="desk-b")
    ready.grant(sources=("desk-a", "desk-b"))
    return Task(ready)


def test_replay_returns_first_receipt(task):
    task.approve()
    assert [task.dispatch().state, task.dispatch().state] == ["settled", "settled"]
    replay = ask(task.desk)
    assert (replay.receipt_id, replay.outcome) == (task.receipt_id, "forked")
    assert len(task.runner.forks) == 1


def test_nothing_runs_without_approval(task):
    with pytest.raises(TaskRefused):
        task.dispatch()
    with pytest.raises(TaskRefused):
        task.approve(digest="0" * 64)
    assert (task.state, task.runner.forks) == ("pending", [])


def test_forged_approval_is_refused(task):
    forged = TaskReceipt.model_construct(
        receipt_id=task.receipt_id, state="approved", updated_at=task.desk.now
    )
    task.desk.store.save_receipt(forged)
    with pytest.raises(StoreError):
        task.dispatch()
    assert task.runner.forks == []


def test_edited_request_is_refused(task):
    task.approve()
    record = task.desk.store.root / "requests" / f"{task.receipt_id}.json"
    record.write_text(record.read_text().replace("desk-a", "desk-b"))
    with pytest.raises(TaskRefused, match="changed after it was approved"):
        task.dispatch()
    assert task.runner.forks == []


LATE_CHANGES = {
    "revoked": lambda desk: desk.store.delete_grant("grok", "minotaur"),
    "superseded": lambda desk: desk.publish(decision="Switch to depth-first"),
    "retargeted": lambda desk: desk.register(session_id=uuid4()),
}


@pytest.mark.parametrize("change", LATE_CHANGES.values(), ids=LATE_CHANGES.keys())
def test_late_change_stops_dispatch(task, change):
    task.approve()
    change(task.desk)
    with pytest.raises(TaskRefused):
        task.dispatch()
    assert task.runner.forks == []


def test_expired_approval_is_refused(task):
    expires = task.approve().approval.expires_at - task.desk.now
    with pytest.raises(TaskRefused, match="expired"):
        task.dispatch(after=expires)
    assert task.runner.forks == []


@pytest.mark.parametrize(("stop", "state"), [(deny, "denied"), (cancel, "cancelled")])
def test_stopped_request_stays_stopped(task, stop, state):
    stop(task.desk.store, task.receipt_id, task.desk.now)
    for step in (task.approve, task.dispatch, task.reconcile):
        with pytest.raises(TaskRefused):
            step()
    assert (ask(task.desk).state, task.runner.forks) == (state, [])


def test_approved_task_can_be_cancelled(task):
    task.approve()
    cancel(task.desk.store, task.receipt_id, task.desk.now)
    with pytest.raises(TaskRefused):
        task.dispatch()
    assert task.runner.forks == []


def test_lost_reply_is_reconciled(task):
    task.approve()
    task.runner.fail_after_fork = True
    assert task.dispatch().state == "unknown"
    with pytest.raises(TaskRefused):
        task.dispatch()
    assert ask(task.desk).state == "unknown"
    assert task.reconcile().outcome == "forked"
    assert len(task.runner.forks) == 1


def test_crash_leaves_unknown_outcome(task):
    class CrashingRunner(FakeRunner):
        def fork(self, source, name):
            super().fork(source, name)
            raise KeyboardInterrupt

    task.approve()
    task.runner = CrashingRunner()
    with pytest.raises(KeyboardInterrupt):
        task.dispatch()

    task.desk.store = Store.open(task.desk.store.root)
    with pytest.raises(TaskRefused):
        task.dispatch()
    assert task.state == "unknown"
    assert task.reconcile().outcome == "forked"
    assert len(task.runner.forks) == 1


def test_absent_fork_needs_grace_period(task):
    task.approve()
    task.runner.fail_before_fork = True
    task.dispatch()
    assert task.reconcile().state == "unknown"
    assert task.reconcile(after=RECONCILE_GRACE).outcome == "not_created"
    assert task.dispatch(after=RECONCILE_GRACE).outcome == "not_created"
    assert task.runner.forks == []


def test_failed_lookup_settles_nothing(task):
    task.approve()
    task.runner.fail_after_fork = task.runner.lookup_fails = True
    task.dispatch()
    assert task.reconcile(after=RECONCILE_GRACE).state == "unknown"


def test_parallel_dispatches_fork_once(task):
    task.approve()
    with ThreadPoolExecutor(8) as pool:
        attempts = [pool.submit(task.dispatch) for _ in range(8)]
    assert {attempt.result().state for attempt in attempts} == {"settled"}
    assert len(task.runner.forks) == 1


def random_history(desk, seed: int) -> str:
    """Take 200 random steps on one request, checking the fork count after each one."""
    rng = random.Random(seed)
    runner = FakeRunner()
    receipt_id = ask(desk).receipt_id
    digest = desk.store.request(receipt_id).digest
    steps = {
        "ask": lambda _now: ask(desk),
        "approve": lambda now: approve(desk.store, receipt_id, digest, now),
        "stop": lambda now: rng.choice([deny, cancel])(desk.store, receipt_id, now),
        "dispatch": lambda now: dispatch(desk.store, receipt_id, runner, now),
        "reconcile": lambda now: reconcile(desk.store, receipt_id, runner, now),
    }
    ever_approved = False
    moment = desk.now

    for _ in range(200):
        moment += timedelta(seconds=rng.randrange(20))
        runner.fail_before_fork = rng.random() < 0.3
        runner.fail_after_fork = rng.random() < 0.3
        runner.lookup_fails = rng.random() < 0.3
        step = rng.choices(list(steps), [4, 2, 0.2, 3, 3])[0]
        with suppress(TaskRefused):
            steps[step](moment)

        receipt = desk.store.receipt(receipt_id)
        ever_approved = ever_approved or receipt.approval is not None
        assert len(runner.forks) <= int(ever_approved), f"seed {seed}"

    assert (receipt.outcome == "forked") <= (len(runner.forks) == 1), f"seed {seed}"
    return receipt.outcome or receipt.state


def test_random_histories_fork_once(tmp_path, now):
    endings = set()
    for seed in range(50):
        desk = DeskFixture(Store.open(tmp_path / str(seed)), now)
        desk.register()
        desk.publish()
        desk.grant()
        endings.add(random_history(desk, seed))
    assert {"forked", "not_created", "denied"} <= endings
