"""Live views of this workstation, and the Ultron jobs started from it."""

import json
import os
import re
import subprocess
import threading
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from datetime import UTC, datetime
from pathlib import Path

from core.store import DEFAULT_STATE_DIR

TERMINAL_ADDRESS = re.compile(r"[A-Za-z0-9_-]{1,32}")
JOB_ID = re.compile(r"[a-f0-9]{6,32}")
SEARCHED_FIELDS = ("cwd", "where", "agent", "address")
OBSERVE_TIMEOUT_SECONDS = 25
READ_TIMEOUT_SECONDS = 5
MAX_WAIT_SECONDS = 25
MAX_TAIL_LINES = 300
OUTPUT_CHARS = 8000


def _now() -> str:
    return datetime.now(UTC).isoformat()


def _terminals(listing: str) -> list[dict]:
    return json.loads(listing)["terminals"]


def _sessions(listing: str) -> list[dict]:
    header, *rows = listing.splitlines() or [""]
    names = [name.lower().replace(" ", "_") for name in header.split("\t")]
    return [dict(zip(names, row.split("\t"), strict=False)) for row in rows[:10]]


SOURCES = {
    "all_terminals": (["hc", "ls"], _terminals),
    "ultron_instances": (["ultron", "instances"], str.splitlines),
    "recent_sessions": (["ultron-s", "--list"], _sessions),
}


def _matches(terminal: dict, wanted: str) -> bool:
    return any(wanted in str(terminal.get(field, "")).lower() for field in SEARCHED_FIELDS)


def _open_private(path: Path):
    return os.fdopen(os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600), "w")


class LiveWorkstation:
    def __init__(
        self,
        state_dir: Path = DEFAULT_STATE_DIR,
        home: Path | None = None,
        extra_path: tuple[Path, ...] = (),
    ) -> None:
        self.state_dir = state_dir
        self.jobs_dir = state_dir / "jobs"
        self.home = home or Path.home()
        self.extra_path = extra_path
        self._pool = ThreadPoolExecutor(len(SOURCES))
        # A job recorded as running but absent here was cut off by a restart.
        self._watched: set[str] = set()

    def _tool_env(self) -> dict[str, str]:
        own = [*self.extra_path, self.home / ".local/bin", self.home / ".cargo/bin"]
        inherited = os.environ.get("PATH", "/usr/local/bin:/usr/bin:/bin")
        path = os.pathsep.join([*map(str, own), inherited])
        return {**os.environ, "HOME": str(self.home), "PATH": path}

    def _run(self, command: list[str], timeout: float) -> tuple[int, str]:
        try:
            done = subprocess.run(
                command,
                timeout=timeout,
                env=self._tool_env(),
                cwd=self.home,
                stdin=subprocess.DEVNULL,
                capture_output=True,
                text=True,
                errors="replace",
                check=False,
            )
        except subprocess.TimeoutExpired:
            return 124, f"{command[0]} gave no answer within {timeout:g} s"
        except OSError as error:
            return 127, f"{command[0]} did not start: {error.strerror}"
        text = done.stdout if done.returncode == 0 else done.stdout + done.stderr
        return done.returncode, text

    def _consult(self, name: str) -> tuple[list, str | None]:
        """What one source lists, and why it lists nothing if it failed."""
        command, parse = SOURCES[name]
        exit_code, text = self._run(command, OBSERVE_TIMEOUT_SECONDS)
        if exit_code != 0:
            return [], text[-500:] or f"{command[0]} exited with code {exit_code}"
        try:
            return parse(text), None
        except (ValueError, KeyError, TypeError):
            return [], f"{command[0]} sent a reply that cannot be read"

    def observe(self, project: str = "") -> dict:
        replies = dict(zip(SOURCES, self._pool.map(self._consult, SOURCES), strict=True))

        wanted = project.strip().lower()
        terminals, _ = replies["all_terminals"]
        view = {
            "status": "live",
            "observed_at": _now(),
            "matching_terminals": [
                terminal for terminal in terminals if _matches(terminal, wanted)
            ],
            **{name: found for name, (found, _) in replies.items()},
            "recent_jobs": self._recent_jobs(5),
        }
        errors = {name: error for name, (_, error) in replies.items() if error}
        return view | ({"errors": errors} if errors else {})

    def read_terminal(self, address: str, tail_lines: int = 80) -> dict:
        if not TERMINAL_ADDRESS.fullmatch(address):
            raise ValueError("address must be a terminal address such as t10c")
        wanted = min(max(tail_lines, 1), MAX_TAIL_LINES)
        command = ["hc", "read", "--lines", str(wanted), "--", address]
        exit_code, text = self._run(command, READ_TIMEOUT_SECONDS)
        lines = text.rstrip().splitlines()[-wanted:]
        return {
            "address": address,
            "exit_code": exit_code,
            "lines": len(lines),
            "output": "\n".join(lines),
        }

    def _save(self, job: dict) -> None:
        path = self.jobs_dir / f"{job['job_id']}.json"
        partial = path.with_suffix(".partial")
        with _open_private(partial) as file:
            json.dump(job, file)
        partial.replace(path)

    def _load(self, job_id: str) -> dict:
        # Checked before the read: the watcher saves the result first and forgets the job after.
        watched = job_id in self._watched
        job = json.loads((self.jobs_dir / f"{job_id}.json").read_text())
        if job["status"] == "running" and not watched:
            job.update(status="failed", error="the bridge restarted while this job was running")
        return job

    def _recent_jobs(self, count: int) -> list[dict]:
        paths = sorted(
            self.jobs_dir.glob("*.json"), key=lambda path: path.stat().st_mtime, reverse=True
        )
        return [self._load(path.stem) for path in paths[:count]]

    def _output(self, job_id: str) -> str:
        text = (self.jobs_dir / f"{job_id}.log").read_text(errors="replace")
        return text[-OUTPUT_CHARS:]

    def _spawn(self, prompt: str, directory: Path, log_path: Path) -> subprocess.Popen:
        with _open_private(log_path) as log:
            try:
                return subprocess.Popen(
                    ["ultron", "--no-session", "-p", "--", prompt],
                    env=self._tool_env(),
                    cwd=directory,
                    stdin=subprocess.DEVNULL,
                    stdout=log,
                    stderr=subprocess.STDOUT,
                )
            except OSError as error:
                log_path.unlink()
                raise ValueError(f"ultron did not start: {error.strerror}") from error

    def _watch(self, process: subprocess.Popen, job: dict) -> None:
        exit_code = process.wait()
        status = "done" if exit_code == 0 else "failed"
        self._save({**job, "status": status, "exit_code": exit_code, "finished_at": _now()})
        self._watched.discard(job["job_id"])

    def start_job(self, prompt: str, cwd: str | None = None, wait_seconds: int = 20) -> dict:
        if not prompt.strip():
            raise ValueError("prompt is empty")
        directory = Path(cwd).expanduser() if cwd else self.home
        if not directory.is_dir():
            raise ValueError("cwd is not an existing directory")

        # The snapshot store refuses a state directory that others can read.
        self.state_dir.mkdir(mode=0o700, parents=True, exist_ok=True)
        self.jobs_dir.mkdir(mode=0o700, exist_ok=True)
        started = time.monotonic()
        job_id = uuid.uuid4().hex[:12]
        job = {
            "job_id": job_id,
            "status": "running",
            "exit_code": None,
            "cwd": str(directory),
            "prompt": prompt[:500],
            "started_at": _now(),
            "finished_at": None,
        }
        process = self._spawn(prompt, directory, self.jobs_dir / f"{job_id}.log")
        self._watched.add(job_id)
        self._save(job)
        watcher = threading.Thread(target=self._watch, args=(process, job), daemon=True)
        watcher.start()
        watcher.join(min(max(wait_seconds, 0), MAX_WAIT_SECONDS))

        current = self._load(job_id)
        return {
            **{key: current[key] for key in ("job_id", "status", "exit_code", "cwd")},
            "elapsed_s": round(time.monotonic() - started, 1),
            "output": self._output(job_id),
        }

    def get_job(self, job_id: str | None = None) -> dict:
        if job_id is None:
            return {"jobs": self._recent_jobs(10)}
        if not JOB_ID.fullmatch(job_id):
            raise ValueError("job_id is not valid")
        try:
            return {**self._load(job_id), "output": self._output(job_id)}
        except FileNotFoundError:
            raise ValueError("no job has this job_id") from None
