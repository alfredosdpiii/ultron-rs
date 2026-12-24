"""Client files, OAuth token checks and the HTTP app every bridge server is built on."""

import logging
import tomllib
from collections.abc import Mapping, Sequence
from pathlib import Path
from urllib.parse import urlsplit

import jwt
from anyio import to_thread
from mcp.server.auth.middleware.auth_context import get_access_token
from mcp.server.auth.provider import AccessToken
from mcp.server.auth.settings import AuthSettings
from mcp.server.mcpserver import Context, MCPServer
from mcp.server.transport_security import TransportSecuritySettings
from pydantic import ValidationError, field_validator
from starlette.applications import Starlette

from core.access import Principal
from core.records import Name, Record, Subject

ALGORITHMS = ["RS256", "PS256", "ES256", "EdDSA"]
LOOPBACK = ("127.0.0.1", "localhost")


logger = logging.getLogger("ultron_bridge.auth")


class ConfigError(Exception):
    pass


class ClientConfig(Record):
    """One OAuth client. `conversation_key` names the metadata that identifies the chat."""

    name: Name
    enabled: bool
    issuer: str
    jwks_url: str
    audience: str
    client_id: str
    subject: Subject
    conversation_key: str | None = None

    @field_validator("issuer", "jwks_url", "audience")
    @classmethod
    def check_url(cls, url: str) -> str:
        parts = urlsplit(url)
        local = parts.scheme == "http" and parts.hostname in LOOPBACK
        if not parts.hostname or not (parts.scheme == "https" or local):
            raise ValueError("must be an https URL")
        return url


def load_clients(paths: Sequence[Path]) -> list[ClientConfig]:
    try:
        return [ClientConfig.model_validate(tomllib.loads(path.read_text())) for path in paths]
    except (OSError, tomllib.TOMLDecodeError, ValidationError) as error:
        raise ConfigError(f"a client file is not usable: {error}") from error


def call_metadata(context: Context) -> Mapping[str | None, object]:
    metadata = context.request_context.meta
    return {} if metadata is None else dict(metadata)


class ClientTokens:
    """Accepts only tokens issued to an enabled client for its own subject and audience."""

    def __init__(self, clients: Sequence[ClientConfig]) -> None:
        self.clients = {client.client_id: client for client in clients}
        self.keys = {
            client.client_id: jwt.PyJWKClient(client.jwks_url, timeout=5) for client in clients
        }

    def _verify(self, token: str) -> AccessToken | None:
        try:
            claimed = jwt.decode(token, options={"verify_signature": False})
            client = self.clients.get(str(claimed.get("client_id", claimed.get("azp"))))
            if client is None:
                return None
            claims = jwt.decode(
                token,
                self.keys[client.client_id].get_signing_key_from_jwt(token),
                algorithms=ALGORITHMS,
                issuer=client.issuer,
                audience=client.audience,
                subject=client.subject,
                options={"require": ["exp", "iss", "aud", "sub"]},
            )
        except jwt.PyJWTError as error:
            logger.info("token refused: %s", type(error).__name__)
            return None

        return AccessToken(
            token=token,
            client_id=client.client_id,
            scopes=[],
            expires_at=int(claims["exp"]),
            resource=client.audience,
            subject=client.subject,
        )

    async def verify_token(self, token: str) -> AccessToken | None:
        return await to_thread.run_sync(self._verify, token)

    def principal(self, context: Context) -> Principal:
        """The caller of the current tool call. Tool arguments are never consulted."""
        access = get_access_token()
        if access is None:
            raise PermissionError("the call has no verified token")
        client = self.clients[access.client_id]
        conversation = call_metadata(context).get(client.conversation_key)
        known = isinstance(conversation, str) and conversation
        return Principal(client.name, client.subject, conversation if known else None)


def protected_server(
    name: str, clients: Sequence[ClientConfig]
) -> tuple[MCPServer, ClientTokens]:
    """An MCP server with no tools yet that refuses every caller but the enabled clients."""
    enabled = [client for client in clients if client.enabled]
    if not enabled:
        raise ConfigError("no client is enabled")
    if len({client.client_id for client in enabled}) < len(enabled):
        raise ConfigError("each client needs its own client_id")
    if len({(client.issuer, client.audience) for client in enabled}) > 1:
        raise ConfigError("clients of one server need the same issuer and audience")

    tokens = ClientTokens(enabled)
    settings = AuthSettings(
        issuer_url=enabled[0].issuer,
        resource_server_url=enabled[0].audience,
        validate_token_resource=True,
    )
    return MCPServer(name, token_verifier=tokens, auth=settings, log_level="WARNING"), tokens


def http_app(server: MCPServer, audience: str) -> Starlette:
    address = urlsplit(audience)
    hosts = [address.netloc, *(f"{host}:*" for host in LOOPBACK)]
    return server.streamable_http_app(
        streamable_http_path=address.path or "/",
        json_response=True,
        stateless_http=True,
        max_request_body_size=65536,
        transport_security=TransportSecuritySettings(allowed_hosts=hosts),
    )
