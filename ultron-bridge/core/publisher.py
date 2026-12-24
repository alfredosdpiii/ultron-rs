"""Publishes a draft once Bryan has approved the digest of exactly that text."""

from datetime import datetime

from core.records import Draft, Snapshot, Source, same_digest
from core.store import Store


class PublishRefused(Exception):
    pass


def review(draft: Draft, now: datetime) -> str:
    """The digest to approve. Publishing needs the same digest back."""
    if draft.observed_at > now:
        raise PublishRefused("observed_at is in the future")
    return draft.digest


def publish(store: Store, draft: Draft, approved_digest: str, now: datetime) -> Snapshot:
    if not same_digest(review(draft, now), approved_digest):
        raise PublishRefused("the approval is for different text; review the draft again")

    with store.lock("snapshots"):
        latest = store.latest(draft.project, draft.source)
        if latest is not None and latest.draft == draft:
            return latest
        if latest is not None and draft.observed_at < latest.draft.observed_at:
            raise PublishRefused(
                f"revision {latest.revision} was observed later than this draft"
            )

        revision = latest.revision + 1 if latest else 1
        snapshot = Snapshot(revision=revision, approved_at=now, draft=draft)
        store.save_snapshot(snapshot)
        return snapshot


def register_source(store: Store, source: Source) -> None:
    """Record which desktop session a source alias stands for, so that it can be forked."""
    store.save_source(source)
