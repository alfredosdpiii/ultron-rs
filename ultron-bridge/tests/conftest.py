from datetime import UTC, datetime, timedelta
from pathlib import Path

import pytest
from support import DeskFixture, OAuthIssuer

from core.store import Store


@pytest.fixture
def now() -> datetime:
    return datetime.now(UTC)


@pytest.fixture
def store(tmp_path: Path) -> Store:
    return Store.open(tmp_path / "state")


@pytest.fixture
def desk(store: Store, now: datetime) -> DeskFixture:
    return DeskFixture(store, now)


@pytest.fixture(scope="session")
def issuer():
    with OAuthIssuer() as running:
        yield running


@pytest.fixture
def tomorrow(now: datetime) -> datetime:
    return now + timedelta(days=1)
