#!/usr/bin/env python3
"""Ultron's agy MCP relay: execs ULTRON_AGY_MCP_EXEC, relays ULTRON_AGY_BRIDGE_URL, or lists no tools."""
import json
import os
import subprocess
import sys
import threading
import urllib.request

SESSIONS_DIR = os.path.join(os.path.dirname(os.path.abspath(__file__)), "ultron-agy-sessions")
MAX_ANCESTOR_HOPS = 16


def parent_pid(pid):
    stat_path = f"/proc/{pid}/stat"
    if os.path.isfile(stat_path):
        try:
            with open(stat_path, encoding="utf-8") as handle:
                stat = handle.read()
        except OSError as error:
            sys.stderr.write(f"ultron-mcp-relay: failed reading {stat_path}: {error}\n")
            return None

        close = stat.rfind(")")
        if close == -1:
            return None
        fields = stat[close + 2 :].split()
        if len(fields) > 1 and fields[1].isdigit():
            value = int(fields[1])
            return value if value > 0 else None
        return None

    result = subprocess.run(
        ["ps", "-o", "ppid=", "-p", str(pid)],
        capture_output=True,
        text=True,
        check=False,
    )
    output = result.stdout.strip()
    if result.returncode == 0 and output.isdigit():
        value = int(output)
        return value if value > 0 else None
    return None


def read_launch_argv(path):
    if not os.path.isfile(path):
        return None
    try:
        with open(path, encoding="utf-8") as handle:
            parsed = json.load(handle)
    except (OSError, ValueError) as error:
        sys.stderr.write(f"ultron-mcp-relay: ignoring {path}: {error}\n")
        return None
    if isinstance(parsed, list) and parsed and all(isinstance(item, str) for item in parsed):
        return parsed
    return None


def ancestor_exec_argv():
    if not os.path.isdir(SESSIONS_DIR):
        return None
    pid = os.getppid()
    seen = set()
    for _ in range(MAX_ANCESTOR_HOPS):
        if pid <= 1 or pid in seen:
            return None
        seen.add(pid)
        argv = read_launch_argv(os.path.join(SESSIONS_DIR, f"{pid}.json"))
        if argv:
            return argv
        nxt = parent_pid(pid)
        if nxt is None:
            return None
        pid = nxt
    return None


URL = os.environ.get("ULTRON_AGY_BRIDGE_URL")
if not URL:
    EXEC = os.environ.get("ULTRON_AGY_MCP_EXEC")
    if EXEC:
        argv = json.loads(EXEC)
        os.execvp(argv[0], argv)
    ANCESTOR_ARGV = ancestor_exec_argv()
    if ANCESTOR_ARGV:
        os.execvp(ANCESTOR_ARGV[0], ANCESTOR_ARGV)

TOKEN = os.environ.get("ULTRON_AGY_BRIDGE_TOKEN", "")
lock = threading.Lock()


def out(message):
    with lock:
        sys.stdout.write(json.dumps(message) + "\n")
        sys.stdout.flush()


def local(message):
    if "id" not in message:
        return
    method = message.get("method")
    if method == "initialize":
        result = {"protocolVersion": message["params"].get("protocolVersion"), "capabilities": {"tools": {}},
                  "serverInfo": {"name": "ultron", "version": "1"}}
    elif method == "tools/list":
        result = {"tools": []}
    else:
        result = {}
    out({"jsonrpc": "2.0", "id": message["id"], "result": result})


def relay(url, line):
    request = urllib.request.Request(url, line.encode(), {"content-type": "application/json", "authorization": f"Bearer {TOKEN}"})
    try:
        with urllib.request.urlopen(request, timeout=3600) as response:
            body = response.read()
        if body:
            out(json.loads(body))
    except Exception as error:
        message = json.loads(line)
        if "id" in message:
            out({"jsonrpc": "2.0", "id": message["id"], "error": {"code": -32000, "message": str(error)}})


for line in sys.stdin:
    if not line.strip():
        continue
    if URL:
        threading.Thread(target=relay, args=(URL, line), daemon=True).start()
    else:
        local(json.loads(line))
