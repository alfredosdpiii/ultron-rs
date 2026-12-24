import asyncio
import tomllib
from pathlib import Path

import pytest
from cryptography.hazmat.primitives.asymmetric import ec
from pydantic import ValidationError
from support import PRIVATE_CHAT, SHARED_CHAT, RunningServer, call, tool_names

from core.auth import ClientConfig, ConfigError, load_clients
from core.store import Store
from server import create_app

CLIENTS = Path(__file__).parent.parent / "clients"


@pytest.fixture
def served(desk, issuer):
    desk.register()
    desk.publish()
    desk.grant("grok")
    desk.grant("dot")
    app = create_app(desk.store, [issuer.client("grok"), issuer.client("dot")])
    with RunningServer(app) as running:
        yield running


def ask(running, token, chat=PRIVATE_CHAT, **arguments):
    result = asyncio.run(
        call(
            running.url, token, "observe_workstream", {"project": "minotaur"} | arguments, chat
        )
    )
    assert not result.is_error, result.content
    return result.structured_content


def test_bad_tokens_are_refused(served, issuer):
    refused = {
        "missing": None,
        "existing notification token": "n0tify-" * 6,
        "wrong key": issuer.token("grok", key=ec.generate_private_key(ec.SECP256R1())),
        "expired": issuer.token("grok", exp=1),
        "no expiry": issuer.token("grok", exp=None),
        "wrong issuer": issuer.token("grok", iss="https://other.example"),
        "wrong audience": issuer.token("grok", aud="https://other.example/mcp"),
        "wrong subject": issuer.token("grok", sub="someone"),
        "unknown client": issuer.token("grok", client_id="other-client"),
    }
    assert {name: served.post(token) for name, token in refused.items()} == dict.fromkeys(
        refused, 401
    )
    assert served.post(issuer.token("grok")) == 200


def test_clients_read_same_revision(served, issuer):
    grok = ask(served, issuer.token("grok"))
    dot = ask(served, issuer.token("dot"))
    assert grok == dot
    assert (grok["status"], grok["revision"]) == ("current", 1)


def test_revoking_dot_spares_grok(served, issuer, desk):
    token = issuer.token("dot")
    assert ask(served, token)["status"] == "current"
    desk.store.delete_grant("dot", "minotaur")
    assert ask(served, token)["status"] == "example"
    assert ask(served, issuer.token("grok"))["status"] == "current"


def test_unpaired_chats_get_example(served, issuer):
    token = issuer.token("grok")
    assert ask(served, token, chat=SHARED_CHAT)["status"] == "example"
    assert ask(served, token, chat=None)["status"] == "example"


def test_claimed_conversation_is_ignored(served, issuer):
    answer = ask(served, issuer.token("grok"), chat=None, conversation=PRIVATE_CHAT)
    assert answer["status"] == "example"


def test_keyless_client_gets_example(desk, issuer):
    desk.publish()
    desk.grant("dot")
    app = create_app(desk.store, [issuer.client("dot", conversation_key=None)])
    with RunningServer(app) as running:
        assert ask(running, issuer.token("dot"))["status"] == "example"


def test_disabled_client_is_refused(desk, issuer):
    app = create_app(desk.store, [issuer.client("grok"), issuer.client("dot", enabled=False)])
    with RunningServer(app) as running:
        assert running.post(issuer.token("dot")) == 401
        assert running.post(issuer.token("grok")) == 200


def test_no_approval_tool_is_served(desk, issuer, served):
    token = issuer.token("grok")
    assert asyncio.run(tool_names(served.url, token)) == {"observe_workstream"}
    with RunningServer(
        create_app(desk.store, [issuer.client("grok")], allow_tasks=True)
    ) as running:
        names = asyncio.run(tool_names(running.url, token))
    assert names == {"observe_workstream", "request_task", "task_status"}


def test_remote_request_stays_pending(desk, issuer):
    desk.register()
    desk.publish()
    desk.grant()
    order = {
        "action": "fork",
        "project": "minotaur",
        "source": "desk-a",
        "revision": 1,
        "request_id": "request-0001",
    }
    with RunningServer(
        create_app(desk.store, [issuer.client("grok")], allow_tasks=True)
    ) as running:
        token = issuer.token("grok")
        first = asyncio.run(
            call(running.url, token, "request_task", order, PRIVATE_CHAT)
        ).structured_content
        again = asyncio.run(
            call(running.url, token, "request_task", order, PRIVATE_CHAT)
        ).structured_content
        altered = asyncio.run(
            call(running.url, token, "request_task", order | {"revision": 2}, PRIVATE_CHAT)
        )
        resumed = asyncio.run(
            call(
                running.url, token, "request_task", order | {"action": "continue"}, PRIVATE_CHAT
            )
        )
        looked_up = {"receipt_id": first["receipt_id"]}
        status = asyncio.run(
            call(running.url, token, "task_status", looked_up, PRIVATE_CHAT)
        ).structured_content
        elsewhere = asyncio.run(call(running.url, token, "task_status", looked_up, SHARED_CHAT))
    assert first == again == status
    assert first["state"] == "pending"
    assert altered.is_error and resumed.is_error and elsewhere.is_error


def test_logs_hold_no_content(served, issuer, caplog):
    caplog.set_level("INFO")
    token = issuer.token("grok")
    ask(served, token)
    assert "status=current" in caplog.text
    for private in ("breadth-first", PRIVATE_CHAT, token, "minotaur"):
        assert private not in caplog.text


@pytest.mark.parametrize("name", ["grok", "dot"])
def test_shipped_clients_are_disabled(name):
    shipped = ClientConfig.model_validate(tomllib.loads((CLIENTS / f"{name}.toml").read_text()))
    assert (shipped.name, shipped.enabled) == (name, False)


def test_unsafe_client_sets_are_refused(desk, issuer, tmp_path):
    with pytest.raises(ConfigError):
        create_app(desk.store, [issuer.client("grok", enabled=False)])
    with pytest.raises(ConfigError):
        create_app(
            desk.store, [issuer.client("grok"), issuer.client("dot", client_id="grok-client")]
        )
    with pytest.raises(ConfigError):
        create_app(
            desk.store,
            [issuer.client("grok"), issuer.client("dot", audience="http://127.0.0.1/other")],
        )
    insecure = tmp_path / "grok.toml"
    text = (CLIENTS / "grok.toml").read_text()
    insecure.write_text(text.replace("https://", "http://"))
    with pytest.raises(ConfigError):
        load_clients([insecure])


@pytest.mark.parametrize("url", ["http://issuer.example", "file://localhost/keys", "https://"])
def test_unsafe_urls_are_refused(issuer, url):
    with pytest.raises(ValidationError):
        issuer.client("grok", jwks_url=url)


def test_server_writes_only_requests(desk, issuer):
    desk.register()
    desk.publish()
    desk.grant()
    kept = [path for path in desk.store.root.rglob("*") if path.is_dir()]
    locked = [path for path in kept if path.name != "requests"]
    for path in locked:
        path.chmod(0o500)

    order = {"action": "fork", "project": "minotaur", "source": "desk-a", "revision": 1}
    order["request_id"] = "request-0001"
    app = create_app(Store.open(desk.store.root), [issuer.client("grok")], allow_tasks=True)
    try:
        with RunningServer(app) as running:
            token = issuer.token("grok")
            assert ask(running, token)["status"] == "current"
            asked = asyncio.run(call(running.url, token, "request_task", order, PRIVATE_CHAT))
    finally:
        for path in locked:
            path.chmod(0o700)
    assert asked.structured_content["state"] == "pending"
