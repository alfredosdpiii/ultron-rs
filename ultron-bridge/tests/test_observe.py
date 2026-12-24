from datetime import timedelta

from support import SHARED_CHAT, principal

from core.access import conversation_code
from core.observe import observe


def test_paired_chat_reads_snapshot(desk, now):
    desk.publish()
    desk.grant()
    answer = observe(desk.store, principal(), "Minotaur", None, now)
    assert answer.status == "current"
    assert (answer.project, answer.source, answer.revision) == ("minotaur", "desk-a", 1)
    assert answer.decision == "Keep the breadth-first solver"
    assert answer.observed_at == now


def test_new_approval_changes_answer(desk, now):
    desk.publish(observed_at=(now - timedelta(hours=1)).isoformat())
    desk.grant()
    desk.publish(decision="Switch to depth-first")
    answer = observe(desk.store, principal(), "minotaur", None, now)
    assert (answer.revision, answer.decision) == (2, "Switch to depth-first")


def test_old_snapshot_is_labelled_stale(desk, now):
    desk.publish(observed_at=(now - timedelta(days=3)).isoformat())
    desk.grant()
    assert observe(desk.store, principal(), "minotaur", None, now).status == "stale"


def test_missing_details_are_unknown(desk, now):
    desk.publish(blocker=None, next_step=None)
    desk.grant()
    answer = observe(desk.store, principal(), "minotaur", None, now)
    assert (answer.blocker, answer.next_step) == ("unknown", "unknown")


def test_hidden_project_looks_missing(desk, now):
    desk.publish()
    desk.publish(project="labyrinth")
    desk.grant()
    hidden = observe(desk.store, principal(), "labyrinth", None, now)
    missing = observe(desk.store, principal(), "atlantis", None, now)
    assert hidden == missing
    assert hidden.status == "unknown"


def test_ungranted_source_stays_private(desk, now):
    desk.publish()
    desk.publish(source="desk-b", decision="Private decision")
    desk.grant()
    answer = observe(desk.store, principal(), "minotaur", None, now)
    assert answer.source == "desk-a"
    named = observe(desk.store, principal(), "minotaur", "desk-b", now)
    assert named.status == "unknown"
    assert "Private decision" not in named.model_dump_json()


def test_ambiguous_project_is_asked(desk, now):
    for project in ("maze-one", "maze-two", "maze-hidden"):
        desk.publish(project=project)
    desk.grant(project="maze-one")
    desk.grant(project="maze-two")
    answer = observe(desk.store, principal(), "maze", None, now)
    assert answer.status == "clarify"
    assert answer.choices == ("maze-one", "maze-two")
    assert answer.decision is None


def test_ambiguous_source_is_asked(desk, now):
    desk.publish()
    desk.publish(source="desk-b", decision="Other decision")
    desk.grant(sources=("desk-a", "desk-b"))
    question = observe(desk.store, principal(), "minotaur", None, now)
    assert (question.status, question.choices) == ("clarify", ("desk-a", "desk-b"))
    assert (
        observe(desk.store, principal(), "minotaur", "desk-b", now).decision == "Other decision"
    )


def test_unpaired_chat_gets_example(desk, now):
    desk.publish()
    desk.grant()
    shared = observe(desk.store, principal(chat=SHARED_CHAT), "minotaur", None, now)
    unidentified = observe(desk.store, principal(chat=None), "minotaur", None, now)
    assert (shared.status, unidentified.status) == ("example", "example")
    assert "breadth-first" not in shared.model_dump_json() + unidentified.model_dump_json()
    assert conversation_code(SHARED_CHAT) in shared.message


def test_pairing_alone_gives_nothing(desk, now):
    desk.publish()
    desk.grant("grok")
    assert observe(desk.store, principal("dot"), "minotaur", None, now).status == "example"
    assert (
        observe(desk.store, principal(subject="someone"), "minotaur", None, now).status
        == "example"
    )


def test_revocation_is_immediate(desk, now):
    desk.publish()
    grant = desk.grant()
    desk.grant("dot")
    assert observe(desk.store, principal(), "minotaur", None, now).status == "current"
    assert (
        observe(desk.store, principal(), "minotaur", None, grant.expires_at).status == "example"
    )

    desk.store.delete_grant("dot", "minotaur")
    assert observe(desk.store, principal("dot"), "minotaur", None, now).status == "example"
    assert observe(desk.store, principal(), "minotaur", None, now).status == "current"


def test_fork_grant_cannot_observe(desk, now):
    desk.publish()
    desk.grant(actions=("fork",))
    assert observe(desk.store, principal(), "minotaur", None, now).status == "example"
