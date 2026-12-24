"""Stand-ins for what is outside the bridge: an OAuth issuer, a desktop and a fork runner."""

import json
import threading
import time
from contextlib import asynccontextmanager
from datetime import datetime, timedelta
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from uuid import UUID

import httpx2
import jwt
import uvicorn
from cryptography.hazmat.primitives.asymmetric import ec
from mcp import Client
from mcp.client.streamable_http import streamable_http_client

from core.access import Principal, conversation_code
from core.auth import ClientConfig
from core.dispatch import RunnerError
from core.publisher import publish, register_source, review
from core.records import Draft, Grant, Source
from core.store import Store

AUDIENCE = "http://127.0.0.1/mcp"
BRYAN = "bryan-subject"
PRIVATE_CHAT = "private-chat-id"
SHARED_CHAT = "shared-chat-id"
CONVERSATION_KEY = "gen_ai.conversation.id"
SESSION = UUID("01a2a6b7-6634-7432-8e60-6996791e667e")


class OAuthIssuer:
    def __init__(self) -> None:
        self.key = ec.generate_private_key(ec.SECP256R1())
        public = json.loads(jwt.algorithms.ECAlgorithm.to_jwk(self.key.public_key()))
        body = json.dumps(
            {"keys": [public | {"kid": "test-key", "alg": "ES256", "use": "sig"}]}
        ).encode()

        class Handler(BaseHTTPRequestHandler):
            def do_GET(self) -> None:
                self.send_response(200)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *_args: object) -> None:
                return

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_port}"

    def __enter__(self) -> "OAuthIssuer":
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        return self

    def __exit__(self, *_args: object) -> None:
        self.server.shutdown()
        self.server.server_close()

    def client(self, name: str, **changes: object) -> ClientConfig:
        fields = {
            "name": name,
            "enabled": True,
            "issuer": self.url,
            "jwks_url": f"{self.url}/jwks.json",
            "audience": AUDIENCE,
            "client_id": f"{name}-client",
            "subject": BRYAN,
            "conversation_key": CONVERSATION_KEY,
        }
        return ClientConfig.model_validate(fields | changes)

    def token(self, name: str, key: object = None, **changes: object) -> str:
        issued = int(time.time())
        claims = {
            "iss": self.url,
            "aud": AUDIENCE,
            "sub": BRYAN,
            "client_id": f"{name}-client",
            "iat": issued,
            "exp": issued + 300,
        }
        kept = {
            claim: value for claim, value in (claims | changes).items() if value is not None
        }
        return jwt.encode(kept, key or self.key, algorithm="ES256", headers={"kid": "test-key"})


class DeskFixture:
    """Bryan at the desktop, using the functions that the command line calls."""

    def __init__(self, store: Store, now: datetime) -> None:
        self.store = store
        self.now = now

    def draft(self, **changes: object) -> dict[str, object]:
        fields: dict[str, object] = {
            "classification": "personal",
            "project": "minotaur",
            "source": "desk-a",
            "observed_at": self.now.isoformat(),
            "facts": ["The maze solver passes its tests"],
            "decision": "Keep the breadth-first solver",
            "blocker": "No sample mazes over 100 rooms",
            "next_step": "Generate large mazes",
        }
        return fields | changes

    def publish(self, **changes: object):
        draft = Draft.model_validate_json(json.dumps(self.draft(**changes)))
        return publish(self.store, draft, review(draft, self.now), self.now)

    def grant(self, client: str = "grok", **changes: object) -> Grant:
        fields = {
            "client": client,
            "subject": BRYAN,
            "project": "minotaur",
            "sources": ("desk-a",),
            "actions": ("observe", "fork"),
            "conversations": (conversation_code(PRIVATE_CHAT),),
            "expires_at": self.now + timedelta(days=1),
        }
        grant = Grant.model_validate(fields | changes)
        self.store.save_grant(grant)
        return grant

    def register(self, session_id: UUID = SESSION, cwd: str | None = None) -> Source:
        directory = cwd or str(self.store.root)
        source = Source(
            project="minotaur", source="desk-a", session_id=session_id, cwd=directory
        )
        register_source(self.store, source)
        return source


def principal(
    client: str = "grok", chat: str | None = PRIVATE_CHAT, subject: str = BRYAN
) -> Principal:
    return Principal(client=client, subject=subject, conversation=chat)


class FakeRunner:
    """Keeps forks in memory. `fail_after_fork` loses the reply once the fork exists."""

    def __init__(self) -> None:
        self.forks: list[tuple[UUID, str]] = []
        self.fail_before_fork = False
        self.fail_after_fork = False
        self.lookup_fails = False

    def fork(self, source: Source, name: str) -> None:
        if self.fail_before_fork:
            raise RunnerError("did not start")
        self.forks.append((source.session_id, name))
        if self.fail_after_fork:
            raise RunnerError("lost the reply")

    def count(self, _source: Source, name: str) -> int:
        if self.lookup_fails:
            raise RunnerError("cannot list sessions")
        return sum(1 for _, fork_name in self.forks if fork_name == name)


class SignallingServer(uvicorn.Server):
    def __init__(self, config: uvicorn.Config) -> None:
        super().__init__(config)
        self.ready = threading.Event()

    async def startup(self, sockets: list | None = None) -> None:
        await super().startup(sockets)
        self.ready.set()


class RunningServer:
    """Serves an ASGI app on a real loopback socket."""

    def __init__(self, app: object) -> None:
        self.server = SignallingServer(
            uvicorn.Config(app, host="127.0.0.1", port=0, log_level="error")
        )
        self.thread = threading.Thread(target=self.server.run, daemon=True)
        self.url = ""

    def __enter__(self) -> "RunningServer":
        self.thread.start()
        if not self.server.ready.wait(timeout=10):
            raise RuntimeError("the test server did not start")
        port = self.server.servers[0].sockets[0].getsockname()[1]
        self.url = f"http://127.0.0.1:{port}/mcp"
        return self

    def __exit__(self, *_args: object) -> None:
        self.server.should_exit = True
        self.thread.join(timeout=10)

    def post(self, token: str | None) -> int:
        """The HTTP status of a plain tools/list call."""
        headers = {"Accept": "application/json, text/event-stream"}
        if token is not None:
            headers["Authorization"] = f"Bearer {token}"
        message = {"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}}
        return httpx2.post(self.url, json=message, headers=headers).status_code


@asynccontextmanager
async def connected(url: str, token: str):
    headers = {"Authorization": f"Bearer {token}"}
    async with (
        httpx2.AsyncClient(headers=headers) as http,
        Client(streamable_http_client(url, http_client=http)) as client,
    ):
        yield client


async def call(url: str, token: str, tool: str, arguments: dict, chat: str | None = None):
    meta = {CONVERSATION_KEY: chat} if chat else None
    async with connected(url, token) as client:
        return await client.call_tool(tool, arguments, meta=meta)


async def tool_names(url: str, token: str) -> set[str]:
    async with connected(url, token) as client:
        return {tool.name for tool in (await client.list_tools()).tools}
