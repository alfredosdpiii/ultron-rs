import json
from datetime import timedelta

import pytest
from pydantic import ValidationError

from core.publisher import PublishRefused, publish, review
from core.records import Draft

SECRETS = {
    "github token": "ghp_" + "a1B2" * 9,
    "api key": "sk-" + "proj-" + "x9Y8" * 6,
    "aws key": "AKIA" + "ABCDEFGH12345678",
    "assignment": "password" + ": hunter2",
    "private key": "-----BEGIN " + "OPENSSH PRIVATE KEY-----",
    "bearer header": "Bearer " + "abc.def.ghi",
    "opaque value": "0f1e2d3c" * 4,
    "session id": "01a2a6b7-6634-7432-8e60-6996791e667e",
    "url login": "https://bryan:" + "hunter2@example.com/",
    "token hidden by a zero-width space": "ghp_" + "a1B2\u200b" * 9,
}


def parse(desk, **changes) -> Draft:
    return Draft.model_validate_json(json.dumps(desk.draft(**changes)))


@pytest.mark.parametrize("field", ["transcript", "session_id", "cwd", "live_status"])
def test_extra_field_is_refused(desk, field):
    with pytest.raises(ValidationError):
        parse(desk, **{field: "anything"})


@pytest.mark.parametrize("secret", SECRETS.values(), ids=SECRETS.keys())
@pytest.mark.parametrize("field", ["facts", "decision", "blocker", "next_step"])
def test_secret_is_refused_unrepeated(desk, field, secret):
    text = f"Use {secret} here"
    with pytest.raises(ValidationError) as refusal:
        parse(desk, **{field: [text] if field == "facts" else text})
    assert secret not in str(refusal.value)


@pytest.mark.parametrize("classification", ["company", "", None])
def test_company_project_is_refused(desk, classification):
    with pytest.raises(ValidationError):
        parse(desk, classification=classification)


def test_approval_binds_the_text(desk, now):
    reviewed = review(parse(desk), now)
    changed = parse(desk, decision="Switch to depth-first")
    with pytest.raises(PublishRefused):
        publish(desk.store, changed, reviewed, now)
    assert desk.store.latest("minotaur", "desk-a") is None


def test_future_observation_is_refused(desk, now):
    with pytest.raises(PublishRefused):
        review(parse(desk, observed_at=(now + timedelta(hours=1)).isoformat()), now)


def test_revisions_count_up(desk, now):
    first = desk.publish(observed_at=(now - timedelta(hours=1)).isoformat())
    second = desk.publish(decision="Switch to depth-first")
    assert (first.revision, second.revision) == (1, 2)
    assert desk.store.latest("minotaur", "desk-a") == second


def test_publishing_twice_is_harmless(desk):
    assert [desk.publish().revision, desk.publish().revision] == [1, 1]


def test_older_observation_is_refused(desk, now):
    latest = desk.publish()
    with pytest.raises(PublishRefused):
        desk.publish(observed_at=(now - timedelta(hours=2)).isoformat())
    assert desk.store.latest("minotaur", "desk-a") == latest
