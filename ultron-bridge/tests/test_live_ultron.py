import pytest
from live import ULTRON, IsolatedUltron
from support import principal

from core.dispatch import RECONCILE_GRACE, approve, dispatch, reconcile, request_task
from core.observe import observe
from core.runner import RunnerError, UltronRunner


@pytest.fixture
def isolated():
    with IsolatedUltron() as ultron:
        yield ultron


class LostReply(UltronRunner):
    def fork(self, source, name):
        super().fork(source, name)
        raise RunnerError("the reply was lost")


def test_live_fork_happens_once(desk, isolated):
    first = isolated.new_session("desk-a")
    isolated.new_session("desk-b")
    before = isolated.journals()
    assert len(before) == 2

    desk.register(first, str(isolated.work))
    desk.publish()
    desk.publish(source="desk-b", decision="Stay private")
    desk.grant()
    answer = observe(desk.store, principal(), "minotaur", None, desk.now)
    assert (answer.source, answer.decision) == ("desk-a", "Keep the breadth-first solver")
    assert observe(desk.store, principal(), "minotaur", "desk-b", desk.now).status == "unknown"
    assert isolated.journals() == before

    def order():
        return request_task(
            desk.store, principal(), "fork", "minotaur", "desk-a", 1, "request-0001", desk.now
        )

    receipt_id = order().receipt_id
    approve(desk.store, receipt_id, desk.store.request(receipt_id).digest, desk.now)
    assert (
        dispatch(desk.store, receipt_id, LostReply(ULTRON, isolated.env), desk.now).state
        == "unknown"
    )
    assert order().state == "unknown"

    runner = UltronRunner(ULTRON, isolated.env)
    settled = reconcile(desk.store, receipt_id, runner, desk.now + RECONCILE_GRACE)
    assert (settled.state, settled.outcome) == ("settled", "forked")
    assert dispatch(desk.store, receipt_id, runner, desk.now) == settled

    after = isolated.journals()
    assert len(after) == 3, "exactly one session was added"
    assert before.items() <= after.items(), "the original sessions are unchanged"
