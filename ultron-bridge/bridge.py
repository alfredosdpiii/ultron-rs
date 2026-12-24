"""Bryan's local controls: publish snapshots, grant access, and decide on tasks."""

import argparse
import shutil
import sys
from collections.abc import Callable
from datetime import UTC, datetime, timedelta
from pathlib import Path

from pydantic import ValidationError

from core.dispatch import TaskRefused, approve, cancel, deny, dispatch, reconcile
from core.publisher import PublishRefused, publish, register_source, review
from core.records import Draft, Grant, Source, TaskReceipt
from core.runner import UltronRunner
from core.store import DEFAULT_STATE_DIR, Store, StoreError

Options = argparse.Namespace


def _publish(store: Store, options: Options, now: datetime) -> None:
    draft = Draft.model_validate_json(options.draft.read_bytes())
    if options.approve:
        snapshot = publish(store, draft, options.approve, now)
        print(f"published: {draft.project}/{draft.source} revision {snapshot.revision}")
        return
    print(draft.model_dump_json(indent=1))
    print(f"digest: {review(draft, now)}")
    print(
        "Nothing is published yet. To let this text leave the desktop, add --approve <digest>."
    )


def _source(store: Store, options: Options, _now: datetime) -> None:
    source = Source(
        project=options.project,
        source=options.source,
        session_id=options.session_id,
        cwd=str(options.cwd.resolve(strict=True)),
    )
    register_source(store, source)
    print(f"registered: {source.project}/{source.source}")


def _grant(store: Store, options: Options, now: datetime) -> None:
    grant = Grant(
        client=options.client,
        subject=options.subject,
        project=options.project,
        sources=options.source,
        actions=options.action,
        conversations=options.conversation,
        expires_at=now + timedelta(days=options.days),
    )
    store.save_grant(grant)
    print(f"granted: {grant.client} on {grant.project} until {grant.expires_at:%F %H:%M} UTC")


def _revoke(store: Store, options: Options, _now: datetime) -> None:
    if not store.delete_grant(options.client, options.project):
        raise TaskRefused("There is no such grant.")
    print(f"revoked: {options.client} on {options.project}")


def _tasks(store: Store, _options: Options, _now: datetime) -> None:
    for receipt_id in sorted(store.request_ids()):
        request, receipt = store.request(receipt_id), store.receipt(receipt_id)
        if request is None or receipt is None:
            continue
        target = f"{request.project}/{request.source} revision {request.revision}"
        print(
            f"{receipt_id} {receipt.state} {request.client} asks to {request.action} {target}"
        )
        print(f"  digest: {request.digest}")


def _show(receipt: TaskReceipt) -> None:
    print(f"{receipt.receipt_id} {receipt.state} {receipt.outcome or ''}".rstrip())


def _approve(store: Store, options: Options, now: datetime) -> None:
    _show(approve(store, options.receipt_id, options.digest, now))


def _deny(store: Store, options: Options, now: datetime) -> None:
    _show(deny(store, options.receipt_id, now))


def _cancel(store: Store, options: Options, now: datetime) -> None:
    _show(cancel(store, options.receipt_id, now))


def _dispatch(store: Store, options: Options, now: datetime) -> None:
    _show(dispatch(store, options.receipt_id, UltronRunner(options.ultron), now))


def _reconcile(store: Store, options: Options, now: datetime) -> None:
    _show(reconcile(store, options.receipt_id, UltronRunner(options.ultron), now))


def _parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--state-dir", type=Path, default=DEFAULT_STATE_DIR)
    parser.add_argument(
        "--ultron", default=shutil.which("ultron") or "ultron", help="the ultron command"
    )
    commands = parser.add_subparsers(required=True, metavar="command")

    def command(
        name: str, run: Callable[[Store, Options, datetime], None], about: str, *names: str
    ):
        added = commands.add_parser(name, help=about)
        added.set_defaults(run=run)
        for positional in names:
            added.add_argument(positional)
        return added

    publishing = command("publish", _publish, "review a draft, or publish it with --approve")
    publishing.add_argument("draft", type=Path)
    publishing.add_argument("--approve", metavar="DIGEST")

    source = command(
        "source",
        _source,
        "name the session a source stands for",
        "project",
        "source",
        "session_id",
    )
    source.add_argument("cwd", type=Path)

    grant = command("grant", _grant, "let a client act on a project", "client", "project")
    grant.add_argument("--subject", required=True)
    grant.add_argument("--source", action="append", required=True)
    grant.add_argument("--conversation", action="append", required=True, metavar="PAIRING_CODE")
    grant.add_argument("--action", action="append", required=True, choices=["observe", "fork"])
    grant.add_argument("--days", type=float, required=True)

    command("revoke", _revoke, "remove a grant", "client", "project")
    command("tasks", _tasks, "list task requests")
    command("approve", _approve, "approve one request", "receipt_id", "digest")
    command("deny", _deny, "deny a request", "receipt_id")
    command("cancel", _cancel, "cancel a task that has not started", "receipt_id")
    command("dispatch", _dispatch, "start an approved fork", "receipt_id")
    command("reconcile", _reconcile, "look for the fork of an unknown outcome", "receipt_id")
    return parser


def main() -> int:
    options = _parser().parse_args()
    try:
        options.run(Store.open(options.state_dir), options, datetime.now(UTC))
    except (PublishRefused, TaskRefused, StoreError, ValidationError, OSError) as error:
        print(f"refused: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
