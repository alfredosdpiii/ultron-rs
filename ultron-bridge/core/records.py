"""The records the bridge keeps, and what makes each one valid."""

import re
import unicodedata
from hashlib import sha256
from hmac import compare_digest
from typing import Annotated, Literal
from uuid import UUID

from pydantic import (
    AfterValidator,
    AwareDatetime,
    BaseModel,
    ConfigDict,
    Field,
    PositiveInt,
    StringConstraints,
    model_validator,
)

Action = Literal["observe", "fork"]
TaskState = Literal[
    "pending", "approved", "dispatching", "settled", "unknown", "denied", "cancelled"
]
Outcome = Literal["forked", "not_created"]

RECEIPT_ID = re.compile(r"[0-9a-f]{32}")

SECRET_PATTERNS = tuple(
    re.compile(pattern, re.IGNORECASE)
    for pattern in (
        r"\b(gh[a-z]_|github_pat_|glpat-|xox[a-z]-|sk-|AIza|eyJ)[\w-]{8,}",
        r"\b(AKIA|ASIA)[A-Z0-9]{12,}",
        r"(password|passwd|passphrase|secret|token|api[ _-]?key|credentials?)\s*[:=]\s*\S",
        r"-----BEGIN [A-Z ]*PRIVATE KEY",
        r"\bbearer\s+\S{8,}",
        r"://[^/\s@]+@",
        r"\b[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}\b",
        r"(?=[\w+=-]*\d)(?=[\w+=-]*[a-z])[\w+=-]{24,}",
    )
)


def shareable(text: str) -> str:
    """Refuse text that looks like a credential or hides characters, without repeating it."""
    if any(unicodedata.category(character).startswith("C") for character in text):
        raise ValueError("contains control or invisible characters")

    normalized = unicodedata.normalize("NFKC", text)
    if any(pattern.search(normalized) for pattern in SECRET_PATTERNS):
        raise ValueError("looks like it contains a secret or a session ID")
    return text


Name = Annotated[
    str,
    StringConstraints(pattern=r"^[a-z0-9][a-z0-9-]*$", max_length=48),
    AfterValidator(shareable),
]
Text = Annotated[
    str,
    StringConstraints(strip_whitespace=True, min_length=1, max_length=500),
    AfterValidator(shareable),
]
ConversationCode = Annotated[str, StringConstraints(pattern=r"^[0-9a-f]{32}$")]
RequestId = Annotated[str, StringConstraints(pattern=r"^[A-Za-z0-9._-]{8,64}$")]
Subject = Annotated[str, StringConstraints(min_length=1, max_length=255)]


class Record(BaseModel):
    model_config = ConfigDict(frozen=True, extra="forbid", hide_input_in_errors=True)


class Draft(Record):
    """The only fields that may leave the desktop."""

    classification: Literal["personal"]
    project: Name
    source: Name
    observed_at: AwareDatetime
    facts: Annotated[tuple[Text, ...], Field(max_length=10)] = ()
    decision: Text | None = None
    blocker: Text | None = None
    next_step: Text | None = None

    @property
    def digest(self) -> str:
        return sha256(self.model_dump_json().encode()).hexdigest()


class Snapshot(Record):
    """A draft Bryan approved. Revisions of one project and source count up from 1."""

    revision: PositiveInt
    approved_at: AwareDatetime
    draft: Draft


class Grant(Record):
    """What one client may do for one subject, in the listed conversations, until it expires."""

    client: Name
    subject: Subject
    project: Name
    sources: Annotated[tuple[Name, ...], Field(min_length=1)]
    actions: Annotated[tuple[Action, ...], Field(min_length=1)]
    conversations: Annotated[tuple[ConversationCode, ...], Field(min_length=1)]
    expires_at: AwareDatetime


class Source(Record):
    """The desktop session behind a source alias. It is never sent to a client."""

    project: Name
    source: Name
    session_id: UUID
    cwd: str


class TaskRequest(Record):
    action: Literal["fork"]
    client: Name
    subject: Subject
    project: Name
    source: Name
    revision: PositiveInt
    request_id: RequestId
    created_at: AwareDatetime

    @property
    def digest(self) -> str:
        return sha256(self.model_dump_json(exclude={"created_at"}).encode()).hexdigest()

    @property
    def receipt_id(self) -> str:
        return receipt_id_for(self.client, self.subject, self.request_id)


def same_digest(left: str, right: str) -> bool:
    return compare_digest(left.encode(), right.encode())


def receipt_id_for(client: str, subject: str, request_id: str) -> str:
    return sha256("\0".join((client, subject, request_id)).encode()).hexdigest()[:32]


class Approval(Record):
    """Bryan's consent to one exact request, against one exact session, for a short time."""

    digest: str
    target: Source
    approved_at: AwareDatetime
    expires_at: AwareDatetime


class TaskReceipt(Record):
    receipt_id: str
    state: TaskState
    updated_at: AwareDatetime
    approval: Approval | None = None
    outcome: Outcome | None = None

    @model_validator(mode="after")
    def check_state(self) -> "TaskReceipt":
        needs_approval = self.state in ("approved", "dispatching", "settled", "unknown")
        if needs_approval and self.approval is None:
            raise ValueError(f"a task cannot be {self.state} without an approval")
        if (self.state == "settled") != (self.outcome is not None):
            raise ValueError("a task has an outcome exactly when it is settled")
        return self
