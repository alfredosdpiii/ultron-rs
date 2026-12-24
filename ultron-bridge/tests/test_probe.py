import asyncio
import re

from cryptography.hazmat.primitives.asymmetric import ec
from support import PRIVATE_CHAT, SHARED_CHAT, RunningServer, call, tool_names

from probes.dot_probe import create_probe


def test_probe_refuses_bad_credentials(issuer):
    refused = [
        None,
        "not-a-token",
        issuer.token("dot", exp=1),
        issuer.token("dot", iss="https://other.example"),
        issuer.token("dot", aud="https://other.example/mcp"),
        issuer.token("dot", key=ec.generate_private_key(ec.SECP256R1())),
        issuer.token("grok"),
    ]
    with RunningServer(create_probe(issuer.client("dot"))) as running:
        assert [running.post(token) for token in refused] == [401] * len(refused)
        assert running.post(issuer.token("dot")) == 200


def test_probe_reply_never_changes(issuer):
    token = issuer.token("dot")
    with RunningServer(create_probe(issuer.client("dot"))) as running:
        assert asyncio.run(tool_names(running.url, token)) == {"bridge_probe"}
        replies = [
            asyncio.run(call(running.url, token, "bridge_probe", arguments, chat))
            .content[0]
            .text
            for arguments, chat in [
                ({}, PRIVATE_CHAT),
                ({}, PRIVATE_CHAT),
                ({"say": "secret"}, SHARED_CHAT),
                ({}, None),
            ]
        ]
    assert len(set(replies)) == 1
    assert "dummy" in replies[0]


def test_probe_log_tells_chats_apart(issuer, caplog):
    caplog.set_level("INFO", logger="ultron_bridge.probe")
    token = issuer.token("dot")
    with RunningServer(create_probe(issuer.client("dot"))) as running:
        for chat in (PRIVATE_CHAT, PRIVATE_CHAT, SHARED_CHAT):
            asyncio.run(call(running.url, token, "bridge_probe", {}, chat))

    pattern = r"'gen_ai\.conversation\.id': '(\w{8})'"
    first, second, shared = re.findall(pattern, caplog.text)
    assert first == second != shared
    assert PRIVATE_CHAT not in caplog.text and SHARED_CHAT not in caplog.text
