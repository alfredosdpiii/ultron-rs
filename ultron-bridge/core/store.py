"""Owner-only JSON files.

The server writes requests/ only. Local commands write everything else.
"""

import fcntl
import os
import stat
import tempfile
from collections.abc import Iterator
from contextlib import contextmanager
from pathlib import Path

from pydantic import ValidationError

from core.records import Grant, Record, Snapshot, Source, TaskReceipt, TaskRequest

DEFAULT_STATE_DIR = Path.home() / ".local" / "state" / "ultron-bridge"
AREAS = ("snapshots", "sources", "grants", "requests", "receipts")


class StoreError(Exception):
    """The state directory or a record in it cannot be trusted."""


def _check_owner_only(path: Path, status: os.stat_result) -> None:
    if status.st_uid != os.getuid() or stat.S_IMODE(status.st_mode) & 0o077:
        raise StoreError(f"{path.name} must belong to you and be closed to everyone else")


def _private_directory(path: Path) -> Path:
    path.mkdir(mode=0o700, exist_ok=True)
    status = path.lstat()
    if not stat.S_ISDIR(status.st_mode):
        raise StoreError(f"{path.name} is not a plain directory")
    _check_owner_only(path, status)
    return path


def _read[Kind: Record](path: Path, kind: type[Kind]) -> Kind | None:
    try:
        descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC)
    except FileNotFoundError:
        return None
    except OSError as error:
        raise StoreError(f"{path.name} cannot be opened safely") from error

    with os.fdopen(descriptor, "rb") as file:
        _check_owner_only(path, os.fstat(descriptor))
        content = file.read()

    try:
        return kind.model_validate_json(content)
    except ValidationError as error:
        raise StoreError(f"{path.name} is not a valid {kind.__name__}") from error


def _write(path: Path, record: Record) -> None:
    """Replace `path` in one step, so a reader or a crash sees the old record or the new one."""
    descriptor, temporary = tempfile.mkstemp(dir=path.parent, suffix=".tmp")
    try:
        with os.fdopen(descriptor, "wb") as file:
            file.write(record.model_dump_json(indent=1).encode())
            file.flush()
            os.fsync(descriptor)
        os.replace(temporary, path)
    except BaseException:
        os.unlink(temporary)
        raise

    directory = os.open(path.parent, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(directory)
    finally:
        os.close(directory)


class Store:
    def __init__(self, root: Path) -> None:
        self.root = root

    @classmethod
    def open(cls, root: Path) -> "Store":
        root.parent.mkdir(parents=True, exist_ok=True)
        _private_directory(root)
        for area in AREAS:
            _private_directory(root / area)
        return cls(root)

    @contextmanager
    def lock(self, area: str) -> Iterator[None]:
        """Held until the block ends or the process dies."""
        flags = os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW | os.O_CLOEXEC
        descriptor = os.open(self.root / area / ".lock", flags, 0o600)
        try:
            fcntl.flock(descriptor, fcntl.LOCK_EX)
            yield
        finally:
            os.close(descriptor)

    def latest(self, project: str, source: str) -> Snapshot | None:
        revisions = (self.root / "snapshots" / project / source).glob("*.json")
        newest = max(revisions, default=None, key=lambda path: path.name)
        return _read(newest, Snapshot) if newest else None

    def save_snapshot(self, snapshot: Snapshot) -> None:
        project = _private_directory(self.root / "snapshots" / snapshot.draft.project)
        source = _private_directory(project / snapshot.draft.source)
        _write(source / f"{snapshot.revision:08d}.json", snapshot)

    def source(self, project: str, source: str) -> Source | None:
        return _read(self.root / "sources" / project / f"{source}.json", Source)

    def save_source(self, source: Source) -> None:
        project = _private_directory(self.root / "sources" / source.project)
        _write(project / f"{source.source}.json", source)

    def grants(self, client: str) -> list[Grant]:
        paths = sorted((self.root / "grants" / client).glob("*.json"))
        found = (_read(path, Grant) for path in paths)
        return [grant for grant in found if grant is not None]

    def save_grant(self, grant: Grant) -> None:
        client = _private_directory(self.root / "grants" / grant.client)
        _write(client / f"{grant.project}.json", grant)

    def delete_grant(self, client: str, project: str) -> bool:
        try:
            (self.root / "grants" / client / f"{project}.json").unlink()
        except FileNotFoundError:
            return False
        return True

    def request_ids(self) -> set[str]:
        return {path.stem for path in (self.root / "requests").glob("*.json")}

    def request(self, receipt_id: str) -> TaskRequest | None:
        request = _read(self.root / "requests" / f"{receipt_id}.json", TaskRequest)
        if request is not None and request.receipt_id != receipt_id:
            raise StoreError(f"{receipt_id}.json holds another request")
        return request

    def save_request(self, request: TaskRequest) -> None:
        _write(self.root / "requests" / f"{request.receipt_id}.json", request)

    def receipt(self, receipt_id: str) -> TaskReceipt | None:
        """A request without a receipt file has not been decided, so it is pending."""
        receipt = _read(self.root / "receipts" / f"{receipt_id}.json", TaskReceipt)
        if receipt is not None:
            return receipt
        request = self.request(receipt_id)
        if request is None:
            return None
        return TaskReceipt(
            receipt_id=receipt_id, state="pending", updated_at=request.created_at
        )

    def save_receipt(self, receipt: TaskReceipt) -> None:
        _write(self.root / "receipts" / f"{receipt.receipt_id}.json", receipt)
