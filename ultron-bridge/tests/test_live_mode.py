import asyncio
import os
import subprocess
import sys
import time
from pathlib import Path

import pytest
from support import RunningServer, call, tool_names

from core.live import LiveWorkstation
from core.store import Store
from server import create_live_app

SERVER = Path(__file__).parent.parent / "server.py"

HC = """#!/bin/sh
if [ "$1" = ls ]; then
    echo '{"terminals": [{"address": "t1a", "cwd": "/work/Minotaur"},
        {"address": "t2b", "cwd": "/work/atlas", "agent": "ultron"}]}'
else
    [ "$5" = gone ] && { echo "no such terminal" >&2; exit 3; }
    seq 1 400 | tail -n "$3"
fi
"""
ULTRON = """#!/bin/sh
[ "$1" = instances ] && { echo "instance-1"; exit 0; }
[ "$1 $2 $3" = "--no-session -p --" ] || exit 64
case "$4" in
    slow) echo started; until [ -e release ]; do sleep 0.05; done; echo released ;;
    fail) echo broken >&2; exit 7 ;;
    long) seq 1 5000 ;;
    *) echo "answer to $4" ;;
esac
"""
ULTRON_S = """#!/bin/sh
printf 'Session ID\\tName\\nabc\\tmaze work\\n'
"""


def install(directory: Path, **scripts: str) -> None:
    directory.mkdir(parents=True, exist_ok=True)
    for name, text in scripts.items():
        script = directory / name.replace("_", "-")
        script.write_text(text)
        script.chmod(0o755)


@pytest.fixture
def home(tmp_path):
    directory = tmp_path / "home"
    directory.mkdir()
    return directory


@pytest.fixture
def tools(tmp_path):
    directory = tmp_path / "tools"
    install(directory, hc=HC, ultron=ULTRON, ultron_s=ULTRON_S)
    return directory


@pytest.fixture
def workstation(tmp_path, home, tools):
    return LiveWorkstation(tmp_path / "live", home, (tools,))


class LiveClient:
    def __init__(self, server: RunningServer, token: str) -> None:
        self.server = server
        self.token = token

    def __call__(self, tool: str, **arguments: object):
        return asyncio.run(call(self.server.url, self.token, tool, arguments))


@pytest.fixture
def ask(tmp_path, home, issuer):
    """A client of a running live server, whose fake commands are in its home."""
    install(home / ".local/bin", hc=HC, ultron=ULTRON, ultron_s=ULTRON_S)
    with RunningServer(
        create_live_app(tmp_path / "live", [issuer.client("grok")], home=home)
    ) as running:
        yield LiveClient(running, issuer.token("grok"))


def content(result) -> dict:
    assert not result.is_error, result.content
    return result.structured_content


def refusal(result) -> str:
    assert result.is_error
    return result.content[0].text


def finished(read_job) -> dict:
    deadline = time.monotonic() + 10
    while (job := read_job())["status"] == "running":
        assert time.monotonic() < deadline, "the job did not finish"
    return job


def addresses(terminals: list[dict]) -> list[str]:
    return [terminal["address"] for terminal in terminals]


def test_live_server_needs_a_token(ask, issuer):
    assert ask.server.post(None) == 401
    assert ask.server.post(issuer.token("grok", exp=1)) == 401
    assert ask.server.post(issuer.token("grok")) == 200


def test_only_live_tools_are_served(ask, issuer):
    names = asyncio.run(tool_names(ask.server.url, issuer.token("grok")))
    assert names == {"observe_workstream", "read_terminal", "ask_ultron", "check_job"}


def test_observe_lists_everything(ask):
    view = content(ask("observe_workstream"))
    assert view["status"] == "live"
    assert addresses(view["all_terminals"]) == ["t1a", "t2b"]
    assert view["matching_terminals"] == view["all_terminals"]
    assert view["ultron_instances"] == ["instance-1"]
    assert view["recent_sessions"] == [{"session_id": "abc", "name": "maze work"}]
    assert view["recent_jobs"] == []
    assert "errors" not in view


@pytest.mark.parametrize(
    ("project", "matching"), [(" minotaur ", ["t1a"]), ("ULTRON", ["t2b"]), ("absent", [])]
)
def test_observe_filters_by_project(ask, project, matching):
    view = content(ask("observe_workstream", project=project))
    assert addresses(view["matching_terminals"]) == matching
    assert addresses(view["all_terminals"]) == ["t1a", "t2b"]


@pytest.mark.parametrize(
    ("script", "reason"),
    [
        ("#!/bin/sh\necho 'socket is closed' >&2; exit 1\n", "socket is closed"),
        ("#!/bin/sh\nexit 9\n", "code 9"),
        ("#!/bin/sh\necho not json\n", "cannot be read"),
        ("#!/nonexistent/interpreter\n", "did not start"),
    ],
)
def test_observe_survives_a_failed_command(ask, home, script, reason):
    install(home / ".local/bin", hc=script)
    view = content(ask("observe_workstream"))
    assert view["all_terminals"] == view["matching_terminals"] == []
    assert view["ultron_instances"] == ["instance-1"]
    assert list(view["errors"]) == ["all_terminals"]
    assert reason in view["errors"]["all_terminals"]


def test_observe_shows_five_recent_jobs(workstation):
    for number in range(6):
        workstation.start_job(f"job {number}")
    prompts = {job["prompt"] for job in workstation.observe()["recent_jobs"]}
    assert len(prompts) == 5


@pytest.mark.parametrize(("asked", "given"), [(3, 3), (0, 1), (-5, 1), (9999, 300)])
def test_read_terminal_clamps_lines(ask, asked, given):
    view = content(ask("read_terminal", address="t1a", tail_lines=asked))
    assert (view["address"], view["exit_code"], view["lines"]) == ("t1a", 0, given)
    assert view["output"].splitlines() == [str(n) for n in range(401 - given, 401)]


def test_read_terminal_reports_failure(workstation):
    view = workstation.read_terminal("gone")
    assert (view["exit_code"], view["output"]) == (3, "no such terminal")


@pytest.mark.parametrize("address", ["", "t1 a", "../t1a", "t1a\n", "a" * 33])
def test_bad_addresses_are_refused(ask, address):
    assert "terminal address" in refusal(ask("read_terminal", address=address))


def test_fast_job_returns_its_answer(ask, home):
    job = content(ask("ask_ultron", prompt="--help"))
    assert (job["status"], job["exit_code"], job["cwd"]) == ("done", 0, str(home))
    assert job["output"] == "answer to --help\n"
    kept = content(ask("check_job", job_id=job["job_id"]))
    assert (kept["status"], kept["output"]) == ("done", job["output"])
    assert kept["finished_at"]


def test_failed_job_keeps_its_exit_code(workstation):
    job = workstation.start_job("fail")
    assert (job["status"], job["exit_code"], job["output"]) == ("failed", 7, "broken\n")


def test_long_output_keeps_its_end(workstation):
    job = workstation.start_job("long")
    assert len(job["output"]) == 8000
    assert job["output"].endswith("5000\n")


def test_slow_job_is_polled(ask, tmp_path):
    job = content(ask("ask_ultron", prompt="slow", cwd=str(tmp_path), wait_seconds=0))
    assert (job["status"], job["exit_code"]) == ("running", None)
    assert content(ask("check_job", job_id=job["job_id"]))["status"] == "running"

    (tmp_path / "release").touch()
    done = finished(lambda: content(ask("check_job", job_id=job["job_id"])))
    assert (done["status"], done["exit_code"]) == ("done", 0)
    assert done["output"] == "started\nreleased\n"


def test_restart_fails_a_running_job(ask, workstation, home):
    job = workstation.start_job("slow", wait_seconds=0)
    try:
        orphan = content(ask("check_job", job_id=job["job_id"]))
        assert orphan["status"] == "failed"
        assert "restarted" in orphan["error"]
        listed = content(ask("check_job"))["jobs"]
        assert [entry["status"] for entry in listed] == ["failed"]
    finally:
        (home / "release").touch()
        finished(lambda: workstation.get_job(job["job_id"]))


def test_bad_jobs_are_refused(ask, tmp_path):
    assert "prompt is empty" in refusal(ask("ask_ultron", prompt=" \n"))
    missing = str(tmp_path / "missing")
    assert "existing directory" in refusal(ask("ask_ultron", prompt="hello", cwd=missing))
    assert content(ask("check_job")) == {"jobs": []}


def test_missing_ultron_leaves_no_job(workstation, tools):
    install(tools, ultron="#!/nonexistent/interpreter\n")
    with pytest.raises(ValueError, match="ultron did not start"):
        workstation.start_job("hello")
    assert list(workstation.jobs_dir.iterdir()) == []


def test_check_job_lists_ten_newest_first(ask, workstation):
    started = [workstation.start_job(f"job {number}")["job_id"] for number in range(11)]
    for age, job_id in enumerate(started):
        os.utime(workstation.jobs_dir / f"{job_id}.json", (1000 - age, 1000 - age))
    listed = content(ask("check_job"))["jobs"]
    assert [job["job_id"] for job in listed] == started[:10]


@pytest.mark.parametrize(
    ("job_id", "reason"),
    [("../secret", "not valid"), ("abc", "not valid"), ("abcdef123456", "no job")],
)
def test_bad_job_ids_are_refused(ask, job_id, reason):
    assert reason in refusal(ask("check_job", job_id=job_id))


def test_job_files_are_private(workstation):
    workstation.start_job("hello")
    assert workstation.jobs_dir.stat().st_mode & 0o777 == 0o700
    kept = list(workstation.jobs_dir.iterdir())
    assert len(kept) == 2
    assert {path.stat().st_mode & 0o777 for path in kept} == {0o600}
    Store.open(workstation.state_dir)


def test_live_logs_hold_no_content(ask, issuer, caplog):
    caplog.set_level("INFO")
    content(ask("ask_ultron", prompt="private words"))
    assert "tool=ask_ultron client=grok" in caplog.text
    assert "private words" not in caplog.text


def test_live_mode_excludes_tasks():
    command = [sys.executable, str(SERVER), "--client", "none.toml", "--live", "--allow-tasks"]
    done = subprocess.run(command, capture_output=True, text=True, timeout=30, check=False)
    assert done.returncode == 2
    assert "not allowed with argument" in done.stderr
