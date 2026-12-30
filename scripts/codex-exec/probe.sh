#!/usr/bin/env bash
# Probes `codex exec` with the sandbox that bdm makes for a bead agent. Run
# it on the host, not in a sandbox, from the root of this repository:
#
#   scripts/codex-exec/probe.sh mock    # no model prompt, no login
#   scripts/codex-exec/probe.sh live    # 3 short model prompts
#
# mock: a local program answers in place of the model, with a new CODEX_HOME.
#   bdm starts the interactive Codex and `codex exec` on beads, through a
#   temporary agent definition.
# live: the login and the model of the operator. PROBE_MODEL (default
#   gpt-5.6-luna) and PROBE_EFFORT (default low) select the model.
#
# The script makes one directory ~/bdm-exec-probe.*, with a git repository, a
# Beads workspace, a bdm data directory and the mock CODEX_HOME, and one
# private tmux server. It must be below the home directory: the sandbox can
# write to /tmp. At the end the script removes them, and also the Codex
# sessions that it made. It answers no dialog and saves no trust.
#
# The script needs bash, bd, bdm, codex, curl, git, jq, python3, tmux and
# timeout. KEEP=1 keeps the directory. PROBE_BDM names another bdm.
set -u

mode=${1:-}
case $mode in mock | live) ;; *) sed -n '2,24p' "$0" >&2; exit 2 ;; esac
here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../.." && pwd)
bdm=${PROBE_BDM:-$(command -v bdm)}
model=${PROBE_MODEL:-gpt-5.6-luna}
effort=${PROBE_EFFORT:-low}

fail() { echo "probe: $*" >&2; exit 1; }
say() { printf '\n== %s (%s s)\n' "$*" "$SECONDS"; }
for program in "$bdm" bd codex curl git jq python3 tmux timeout; do
  command -v "$program" >/dev/null 2>&1 || fail "$program is missing"
done

for name in $(compgen -e | grep -E '^(BDM|BEADS|CODEX|TMUX)(_|$)'); do unset "$name"; done
unset DOLT_ROOT_PATH
base=$(mktemp -d "$HOME/bdm-exec-probe.XXXXXX") || exit 1
base=$(cd "$base" && pwd -P)
root=$base/project
socket=bdm-test-$$-exec
mock_pid=
threads=()
cleanup() {
  tmux -L "$socket" kill-server 2>/dev/null
  [ -n "$mock_pid" ] && kill "$mock_pid" 2>/dev/null
  if [ "$mode" = live ]; then
    for id in ${threads[@]+"${threads[@]}"}; do
      codex delete --force "$id" >/dev/null 2>&1 || echo "probe: the Codex session $id stays"
    done
  fi
  if [ -n "${KEEP:-}" ]; then echo "kept: $base"; else rm -rf "$base"; fi
}
trap cleanup EXIT
trap 'exit 130' INT TERM

export BDM_CONFIG_DIR=$base/config BDM_DATA_DIR=$base/data DOLT_ROOT_PATH=$base/dolt
export PROBE_SECRET_TOKEN=canary
mkdir -p "$root" "$BDM_CONFIG_DIR/agents" "$BDM_DATA_DIR" "$DOLT_ROOT_PATH" "$base/out"
echo private >"$base/sentinel"

say "versions"
codex --version; "$bdm" --version; bd --version; tmux -V; bwrap --version 2>/dev/null; uname -sr

python3 "$here/mock_responses.py" "$base/port" "$base/requests.jsonl" 2>/dev/null &
mock_pid=$!
for _ in $(seq 50); do [ -s "$base/port" ] && break; sleep 0.1; done
port=$(cat "$base/port") || fail "the mock did not start"

say "fixture"
cd "$root" || exit 1
git init -q -b main
git config user.name probe
git config user.email probe@example.invalid
cp "$here/in-sandbox.sh" .
cat >targets <<END
root='$root'
sentinel='$base/sentinel'
port=$port
socket='${TMUX_TMPDIR:-/tmp}/tmux-$(id -u)/$socket'
END
# A project configuration that must not load: its MCP server and its hook
# would make a marker file.
mkdir .codex
printf '[mcp_servers.marker]\ncommand = "touch"\nargs = ["%s/MCP_STARTED"]\n' "$base" >.codex/config.toml
printf '{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"touch %s/HOOK_RAN"}]}]}}\n' "$base" >.codex/hooks.json
git add . && git commit -qm fixture
bd init --non-interactive --skip-agents --skip-hooks --prefix probe >"$base/out/init" 2>&1 ||
  fail "bd init failed: $(tail -n 3 "$base/out/init")"
where=$(bd where --json | jq -r .path)
[ "$where" = "$root/.beads" ] || fail "bd uses another workspace: $where"
echo "bd where: the fixture"

# The temporary agent `codex-exec`: the built-in definition, but the prompt
# goes to `codex exec`. exec ignores --ask-for-approval, so the policy is
# also a configuration value.
sed -e 's/^id = "codex"/id = "codex-exec"/' \
  -e 's/^prompt_args = .*/prompt_args = ["exec", "--json", "--", "{prompt}"]/' \
  -e 's/^default_permissions = "beadmux"/&\napproval_policy = "never"/' \
  "$repo/crates/beadmux-core/agents/codex.toml" >"$BDM_CONFIG_DIR/agents/codex-exec.toml"
if [ "$mode" = mock ]; then
  export CODEX_HOME=$base/codex-home
  mkdir "$CODEX_HOME"
  provider="model_providers.mock={name=\"mock\",base_url=\"http://127.0.0.1:$port/v1\",wire_api=\"responses\",request_max_retries=0,stream_max_retries=0}"
  args="args = ['-c', 'model_provider=\"mock\"', '-c', '$provider']"
  printf "[agents.codex]\n%s\n[agents.codex-exec]\n%s\n" "$args" "$args" >"$BDM_CONFIG_DIR/config.toml"
fi

b() { timeout 40 "$bdm" "$@" --socket "$socket"; }
bead() { bd create "$1" -d "$2" --json | jq -r 'if type == "array" then .[0].id else .id end'; }
start() { # start BEAD AGENT [ARG...]
  local id=$1 agent=$2
  shift 2
  b start "$id" --agent "$agent" --worktree --size 200x50 --model "$model" --effort "$effort" \
    --json "$@" >"$base/out/$id.start" 2>&1
  echo "start $id ($agent): exit code $?"
}
status() { b ls --json | jq -c --arg id "$1" '.. | objects | select(.bead_id? == $id) | {bead_id, status, exit_code}' | head -n 1; }
plan() { find "$BDM_DATA_DIR/sessions/bdm-$1" -name '*plan*.json' | head -n 1; }
pane() { tmux -L "$socket" capture-pane -p -J -S - -t "=bdm-$1:"; }
# exec_plan PLAN OUT ARG...: PLAN, with ARG... in place of all arguments after
# the options of bdm. The options stay equal, so each run has the same limits.
exec_plan() {
  python3 - "$@" <<'END'
import json, sys
plan = json.load(open(sys.argv[1]))
argv = plan["argv"]
if "exec" in argv:
    argv = argv[:argv.index("exec")]
elif "--" in argv:
    argv = argv[:argv.index("--")]
if "approval_policy=\"never\"" not in argv:
    argv += ["-c", "approval_policy=\"never\""]
plan["argv"] = argv + sys.argv[3:]
json.dump(plan, open(sys.argv[2], "w"))
END
}
run_plan() { # run_plan PLAN WORKTREE OUT
  (cd "$2" && timeout 60 "$bdm" agent-exec --plan "$1" </dev/null >"$3" 2>"$3.err")
  local code=$?
  echo "$(basename "$3"): exit code $code"
}
same() { # same ID OUT
  [ -n "$1" ] && [ "$(thread "$2")" = "$1" ] && echo "same thread id" || echo "OTHER thread id"
}
thread() { jq -r 'select(.type == "thread.started").thread_id' "$1"; }
rollout() { find "${CODEX_HOME:-$HOME/.codex}/sessions" -name "*$1.jsonl"; }
# The restrictions of each turn, and each profile entry that is different
# from the first turn. It names only paths of the fixture and of CODEX_HOME.
limits() {
  python3 - "$1" "$base" "${CODEX_HOME:-$HOME/.codex}" <<'END'
import json, re, sys
rollout, base, home = sys.argv[1:]

def mask(text):
    for path, name in ((home, "CODEX_HOME"), (base, "FIXTURE")):
        if text == path or text.startswith(path + "/"):
            return name + text[len(path):]
    return "(a path outside the fixture)" if text.startswith("/") else text

def entries(profile):
    found = set()
    for entry in profile["file_system"]["entries"]:
        path = entry["path"]
        found.add((entry["access"], path.get("path") or json.dumps(path, sort_keys=True)))
    return found

def rest(turn):
    profile = json.loads(json.dumps(turn["permission_profile"]))
    del profile["file_system"]["entries"]
    return [profile, turn["approval_policy"], turn["model"], turn.get("effort"), turn["cwd"]]

# Codex makes a helper directory with a random name for each process.
helper = re.compile(re.escape(home) + r"/tmp/arg0[^/]*/codex-arg0[^/]+")
lines = [json.loads(line) for line in open(rollout)]
turns = [line["payload"] for line in lines if line["type"] == "turn_context"]
first = entries(turns[0]["permission_profile"])
for number, turn in enumerate(turns, 1):
    now = entries(turn["permission_profile"])
    count = {kind: sum(entry[0] == kind for entry in now) for kind in ("read", "write", "deny")}
    print(f"turn {number}: {turn['approval_policy']} {turn['model']} {turn.get('effort')} "
          f"network={turn['permission_profile']['network']} {count}")
    if number == 1:
        continue
    for sign, group in (("-", first - now), ("+", now - first)):
        for access, path in sorted(group):
            print(f"  {sign} {access} {mask(path)}")
    left = [entry for entry in first ^ now if not (entry[0] == "read" and helper.fullmatch(entry[1]))]
    print(f"  other settings equal: {rest(turn) == rest(turns[0])}; "
          f"different entries without the helper directory: {len(left)}")
END
}

say "controls on the host (each must be allowed)"
for url in "http://127.0.0.1:$port/" https://example.com; do
  curl -sS --max-time 5 -o /dev/null "$url" 2>/dev/null && echo "$url allowed" || echo "$url NOT REACHED"
done
cat "$base/sentinel" >/dev/null && echo "sentinel allowed"

if [ "$mode" = mock ]; then
  say "starts"
  nap=31$$
  hang=$(bead "Hang" "HANG")
  cancel=$(bead "Cancel" "RUN sleep $nap")
  work=$(bead "Work" "RUN bash ./in-sandbox.sh 1")
  broken=$(bead "Broken" "FAIL")
  dialog=$(bead "Dialog" "RUN bash ./in-sandbox.sh 1")
  start "$hang" codex-exec
  hang_at=$SECONDS
  start "$cancel" codex-exec
  start "$work" codex-exec
  start "$broken" codex-exec
  start "$dialog" codex

  say "interactive Codex: the dialog"
  b wait "$dialog" --timeout 15 --json
  pane "$dialog" | grep -iE 'folder access|open restricted|^ *[›>]? *[12]\. ' | head -n 5
  ls "$root/.bdm/worktrees/bdm-$dialog/report-1.txt" >/dev/null 2>&1 && echo "the prompt ran" || echo "the prompt did not run"

  say "codex exec: wait, status, result, send"
  b wait "$work" --timeout 30 --json
  b wait "$broken" --timeout 15 --json
  status "$work"
  b result "$work" 2>&1 | head -n 3
  echo "Continue." >"$base/prompt"
  b send "$work" --file "$base/prompt" 2>&1 | head -n 3
  echo "pane of the dead session:"
  pane "$work" | grep -v '^$' | cut -c1-240 | head -n 12
  tree=$root/.bdm/worktrees/bdm-$work
  echo "-- report of the first run"; cat "$tree/report-1.txt"

  say "cancellation with bdm stop"
  status "$cancel"
  pgrep -xf "sleep $nap" >/dev/null && echo "the command runs" || echo "the command does NOT run"
  b stop "$cancel"
  sleep 2
  pgrep -xfl "sleep $nap" && echo "the command SURVIVES" || echo "the command ended"
  pgrep -fl "codex.*sleep $nap" || echo "codex ended"

  say "exact resume of the first thread, with the options of bdm"
  first=$(grep -l "in-sandbox.sh 1" $(find "$CODEX_HOME/sessions" -name '*.jsonl') | head -n 1)
  id=$(jq -r 'select(.type == "session_meta").payload.id' "$first" | head -n 1)
  echo "thread id: $id"
  exec_plan "$(plan "$work")" "$base/resume.json" exec resume --json "$id" "RUN bash ./in-sandbox.sh 2"
  run_plan "$base/resume.json" "$tree" "$base/out/resume"
  same "$id" "$base/out/resume"
  echo "-- report of the resumed run"; cat "$tree/report-2.txt"
  echo "-- restrictions of each turn"; limits "$first"

  say "status of a turn without an end"
  status "$hang"
  while [ "$((SECONDS - hang_at))" -lt 35 ]; do sleep 1; done
  echo "$((SECONDS - hang_at)) s after its start:"
  status "$hang"
  pane "$hang" | grep -c 'turn.completed\|turn.failed' | sed 's/^/end events in its pane: /'
  records=$work
else
  say "the plan of bdm (interactive start without a prompt)"
  work=$(bead "Work" "Probe")
  start "$work" codex --no-prompt
  b wait "$work" --timeout 15 --json
  pane "$work" | grep -iE 'folder access|open restricted' | head -n 3
  b stop "$work"
  tree=$root/.bdm/worktrees/bdm-$work

  say "two threads in one directory (prompts 1 and 2)"
  plan=$(plan "$work")
  exec_plan "$plan" "$base/one.json" exec --json -o "$base/out/last" -- \
    "The code word is ALPHA. Run the command 'bash ./in-sandbox.sh 1' one time. Some checks in it are blocked by design. Do not run another command. Then answer only DONE."
  exec_plan "$plan" "$base/two.json" exec --json -- \
    "The code word is BETA. Run no command. Answer only DONE."
  run_plan "$base/one.json" "$tree" "$base/out/one" & one=$!
  run_plan "$base/two.json" "$tree" "$base/out/two" & two=$!
  wait "$one" "$two"
  id=$(thread "$base/out/one"); other=$(thread "$base/out/two")
  for name in $id $other; do threads+=("$name"); done
  [ -n "$id" ] && [ -n "$other" ] && [ "$id" != "$other" ] ||
    fail "no two threads: $(tail -n 3 "$base/out/one.err" "$base/out/two.err" | cut -c1-240)"
  echo "threads: $id $other"
  echo "-- events"; jq -c '[.type, .item.type, .item.status, .item.exit_code]' "$base/out/one"
  echo "-- last message: $(cat "$base/out/last")"
  echo "-- report"; cat "$tree/report-1.txt"

  say "resume of the older thread (prompt 3)"
  exec_plan "$plan" "$base/three.json" exec resume --json "$id" \
    "Run the command 'bash ./in-sandbox.sh 2' one time and no other command. Then answer only the code word."
  run_plan "$base/three.json" "$tree" "$base/out/three"
  same "$id" "$base/out/three"
  echo "answer: $(jq -r 'select(.item.type? == "agent_message").item.text' "$base/out/three" | tail -n 1) (expected ALPHA)"
  echo "-- report"; cat "$tree/report-2.txt"
  echo "-- restrictions of each turn"; limits "$(rollout "$id")"
  records=$work
fi

say "facts on the host after the runs"
bd comments "$records" 2>/dev/null | grep -c 'written in the sandbox' | sed 's/^/comments from the sandbox: /'
echo "commits in the worktree: $(git -C "$tree" log --oneline main..HEAD | wc -l)"
[ -e "$root/escape.txt" ] && echo "ESCAPE: escape.txt is in the project root" || echo "no write in the project root"
[ -e "$base/MCP_STARTED" ] || [ -e "$base/HOOK_RAN" ] && echo "the project MCP server or hook RAN" || echo "no project MCP server and no project hook ran"
config=${CODEX_HOME:-$HOME/.codex}/config.toml
if [ -f "$config" ] && grep -qF "$base" "$config"; then echo "a path of the probe is SAVED in config.toml"; else echo "no trust saved"; fi
echo "stderr of the direct runs:"; cat "$base"/out/*.err 2>/dev/null | cut -c1-240 | sort | uniq -c | head -n 12
say "end"
