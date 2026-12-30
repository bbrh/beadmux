#!/usr/bin/env python3
"""Checks the sources of the usage limits with the real providers
(ARCHITECTURE 8.35). The sandbox of an agent has no login and no provider
network, so run it outside the sandbox, in the VM:

  scripts/capacity-check.py codex
  scripts/capacity-check.py claude [<directory>]

The script sends no prompt. It changes no file itself, but the real programs can
write their usual state files, as at each start.

codex
  Starts `codex app-server` in an empty temporary directory, with your login.
  It sends `initialize`, `initialized`, `account/read` (refreshToken: false)
  and `account/rateLimits/read` (excludeResetCreditDetails: true). The server
  asks the provider for the limits.

claude
  Starts `claude --settings <temporary file>` in <directory> (default: the
  current one), in a private tmux server, and stops it after at most 30
  seconds. Claude Code must already trust the directory. The temporary file
  has a status line command: this script. It shows whether `--settings` wins
  over the status line of your settings. For this, the script reads if the
  field `statusLine` is in your settings.json. Claude Code connects to its
  provider as at each start. The script shows if `rate_limits` is there
  without a prompt (2.1.358: yes). It cannot tell how old these values are.

Printed: the names and the types of the fields, percentages, durations, reset
times, the type of the login, the versions and the numbers of errors. Not
printed: the email, account ids, limit ids and names, amounts, and texts of a
provider.
"""

import json
import os
import re
import select
import shlex
import subprocess
import sys
import tempfile
import time

SHOWN = {
    "usedPercent", "windowDurationMins", "resetsAt", "remainingPercent",
    "used_percentage", "resets_at", "ordinaryUsageAllowed",
}
LOGINS = {"chatgpt", "apiKey", "amazonBedrock", "gcp"}


def shape(value, path):
    """Prints the fields of `value` without other values."""
    if isinstance(value, dict):
        print(f"  {path}: object")
        for number, (key, item) in enumerate(value.items(), 1):
            if path.endswith("rateLimitsByLimitId"):
                fits = bool(re.fullmatch(r"[A-Za-z0-9_.:-]{1,64}", key))
                print(f"  limit {number}: bdm accepts its id: {fits}")
                key = f"<limit {number}>"
            shape(item, f"{path}.{key}")
    elif isinstance(value, list):
        print(f"  {path}: array of {len(value)}")
    else:
        text = "null" if value is None else type(value).__name__
        last = path.rsplit(".", 1)[-1]
        if last in SHOWN and isinstance(value, (bool, int, float)):
            text += f" = {value}"
        print(f"  {path}: {text}")


def version(program):
    try:
        out = subprocess.run([program, "--version"], capture_output=True, text=True, timeout=20)
    except (OSError, subprocess.TimeoutExpired):
        sys.exit(f"{program} does not run")
    found = re.search(r"\d+\.\d+\.\d+", out.stdout)
    print(f"{program} version: {found.group(0) if found else 'unknown'}")


def codex():
    version("codex")
    with tempfile.TemporaryDirectory() as empty:
        server = subprocess.Popen(
            ["codex", "app-server"], cwd=empty, bufsize=0,
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
        )
        try:
            codex_answers(server)
        finally:
            server.stdin.close()
            try:
                server.wait(5)
            except subprocess.TimeoutExpired:
                server.kill()
                server.wait()


def codex_answers(server):
    end = time.monotonic() + 30
    buffer = b""

    def send(message):
        server.stdin.write(json.dumps(message).encode() + b"\n")

    def ask(number, method, params):
        nonlocal buffer
        start = time.monotonic()
        send({"id": number, "method": method, "params": params})
        while True:
            while b"\n" in buffer:
                line, buffer = buffer.split(b"\n", 1)
                message = json.loads(line)
                if "method" in message or message.get("id") != number:
                    continue
                print(f"{method}: answer after {time.monotonic() - start:.1f}s")
                if "error" in message:
                    print(f"  error code {message['error'].get('code')}")
                    return None
                return message["result"]
            left = end - time.monotonic()
            if left <= 0 or not select.select([server.stdout], [], [], left)[0]:
                sys.exit(f"{method}: no answer in time")
            data = os.read(server.stdout.fileno(), 65536)
            if not data:
                sys.exit(f"{method}: the server ended")
            buffer += data

    ask(1, "initialize", {"clientInfo": {"name": "bdm", "title": "beadmux", "version": "check"}})
    send({"method": "initialized"})
    login = ask(2, "account/read", {"refreshToken": False}) or {}
    kind = (login.get("account") or {}).get("type")
    if kind is not None and kind not in LOGINS:
        kind = "another type"
    print(f"  login type: {kind}, requiresOpenaiAuth: {login.get('requiresOpenaiAuth') is True}")
    limits = ask(3, "account/rateLimits/read", {"excludeResetCreditDetails": True})
    if limits is not None:
        shape(limits, "result")


def claude(directory):
    version("claude")
    config = os.environ.get("CLAUDE_CONFIG_DIR") or os.path.expanduser("~/.claude")
    try:
        with open(os.path.join(config, "settings.json"), encoding="utf-8") as file:
            own = "statusLine" in json.load(file)
    except FileNotFoundError:
        own = False
    except (OSError, ValueError):
        sys.exit("your settings.json is not readable")
    print(f"your settings.json has a statusLine: {own}")
    with tempfile.TemporaryDirectory() as temp:
        out = os.path.join(temp, "input.txt")
        command = shlex.join([sys.executable, os.path.abspath(__file__), "record", out])
        settings = os.path.join(temp, "settings.json")
        with open(settings, "w", encoding="utf-8") as file:
            json.dump({"statusLine": {"type": "command", "command": command}}, file)
        tmux = ["tmux", "-L", f"bdm-capacity-check-{os.getpid()}", "-f", "/dev/null"]
        subprocess.run(
            [*tmux, "new-session", "-d", "-x", "120", "-y", "40", "-c", directory,
             "claude", "--settings", settings],
            check=True,
        )
        try:
            end = time.monotonic() + 30
            while not os.path.exists(out) and time.monotonic() < end:
                time.sleep(0.2)
        finally:
            subprocess.run([*tmux, "kill-server"], check=False)
        if not os.path.exists(out):
            print("the status line of --settings did not run in 30 seconds")
            print("(a dialog, for example the folder trust, also stops it)")
            return
        with open(out, encoding="utf-8") as file:
            print(file.read(), end="")
    print("the status line of --settings ran")
    if own:
        print("so --settings wins over your statusLine")
    else:
        print("this does not show if it wins over a statusLine of your settings")


def record(out):
    """The status line command: writes the shape of the needed fields."""
    data = json.load(sys.stdin)
    with open(out + ".new", "w", encoding="utf-8") as file:
        sys.stdout = file
        print(f"  session_id: {type(data.get('session_id')).__name__}")
        api = (data.get("cost") or {}).get("total_api_duration_ms")
        print(f"  cost.total_api_duration_ms: {type(api).__name__}")
        if "rate_limits" in data:
            shape(data["rate_limits"], "rate_limits")
        else:
            print("  rate_limits: absent")
    os.replace(out + ".new", out)


if __name__ == "__main__":
    args = sys.argv[1:]
    if args == ["codex"]:
        codex()
    elif args[:1] == ["claude"] and len(args) <= 2:
        claude(os.path.abspath(args[1] if len(args) == 2 else "."))
    elif args[:1] == ["record"] and len(args) == 2:
        record(args[1])
    else:
        sys.exit(__doc__)
