from pathlib import Path

import pytest

from core.store import Store, StoreError


def test_files_are_owner_only(desk):
    desk.register()
    desk.publish()
    desk.grant()

    written = list(desk.store.root.rglob("*"))
    files = [path for path in written if path.is_file()]
    assert len(files) >= 3
    assert {path.stat().st_mode & 0o777 for path in files} == {0o600}
    assert {path.stat().st_mode & 0o777 for path in written if path.is_dir()} == {0o700}


def test_open_directory_is_refused(tmp_path: Path):
    shared = tmp_path / "shared"
    shared.mkdir(mode=0o750)
    with pytest.raises(StoreError):
        Store.open(shared)


def test_linked_directory_is_refused(tmp_path: Path):
    real = tmp_path / "real"
    Store.open(real)
    link = tmp_path / "link"
    link.symlink_to(real)
    with pytest.raises(StoreError):
        Store.open(link)


def test_symlinked_record_is_refused(desk, tmp_path: Path):
    desk.grant()
    record = desk.store.root / "grants" / "grok" / "minotaur.json"
    moved = tmp_path / "elsewhere.json"
    record.rename(moved)
    record.symlink_to(moved)
    with pytest.raises(StoreError):
        desk.store.grants("grok")
