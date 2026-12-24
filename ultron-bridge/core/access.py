"""Who is asking, and which grants apply to them now."""

from dataclasses import dataclass
from datetime import datetime
from hashlib import sha256

from core.records import Action, Grant
from core.store import Store


@dataclass(frozen=True)
class Principal:
    """A caller with a verified token. `conversation` comes from the provider's metadata."""

    client: str
    subject: str
    conversation: str | None


def conversation_code(conversation: str) -> str:
    """The code Bryan adds to a grant to pair a conversation. It hides the provider's ID."""
    return sha256(f"ultron-bridge conversation {conversation}".encode()).hexdigest()[:32]


def active_grants(
    store: Store, client: str, subject: str, action: Action, now: datetime
) -> list[Grant]:
    return [
        grant
        for grant in store.grants(client)
        if grant.client == client
        and grant.subject == subject
        and action in grant.actions
        and now < grant.expires_at
    ]


def paired_grants(
    store: Store, principal: Principal, action: Action, now: datetime
) -> list[Grant]:
    if principal.conversation is None:
        return []
    code = conversation_code(principal.conversation)
    grants = active_grants(store, principal.client, principal.subject, action, now)
    return [grant for grant in grants if code in grant.conversations]
