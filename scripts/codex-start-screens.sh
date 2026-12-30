#!/usr/bin/env bash
# Captures the screens of the interactive Codex from its start to the end of
# its first turn, with the status of bdm for each screen (ARCHITECTURE 8.6).
# Run it on the host, not in a sandbox, from the root of this repository:
#
#   cargo build -p beadmux
#   PROBE_BDM=$PWD/target/debug/bdm scripts/codex-start-screens.sh OUT_DIR
#
# It uses no login and no model: scripts/codex-exec/mock_responses.py answers,
# and CODEX_HOME is a new directory. The bead session has the sandbox of bdm,
# and the repository has 5 small skills, because they make the start slow on
# Linux. The script accepts the "Folder access" dialog of its own directory.
#
# OUT_DIR gets one file for each different screen: <run>-<seconds>.txt. The
# runs are `prompt` and `no-prompt`. stdout gets one line for each screen: the
# time, the status of `bdm ls` (a new process, so a new tracker) and the file.
# The status is from a moment after the screen.
#
# The usual time is less than one minute. LIMIT (default 200) is the longest
# time of the run `prompt` in seconds, because a slow start takes more than
# two minutes. At the end the script removes its directory
# ~/bdm-screens-probe.* and its private tmux server.
#
# It needs bash, bd, bdm, codex, git, jq, python3, tmux and timeout.
set -u

out=${1:-}
[ -n "$out" ] || { sed -n '2,25p' "$0" >&2; exit 2; }
here=$(cd "$(dirname "$0")" && pwd)
bdm=${PROBE_BDM:-$(command -v bdm)}
limit=${LIMIT:-200}

fail() { echo "screens: $*" >&2; exit 1; }
for program in "$bdm" bd codex git jq python3 tmux timeout; do
  command -v "$program" >/dev/null 2>&1 || fail "$program is missing"
done
mkdir -p "$out" && out=$(cd "$out" && pwd) || exit 1

for name in $(compgen -e | grep -E '^(BDM|BEADS|CODEX|OPENAI|TMUX)(_|$)'); do unset "$name"; done
base=$(mktemp -d "$HOME/bdm-screens-probe.XXXXXX") || exit 1
base=$(cd "$base" && pwd -P)
root=$base/project
socket=bdm-test-$$-screens
mock_pid=
cleanup() {
  tmux -L "$socket" kill-server 2>/dev/null
  [ -n "$mock_pid" ] && kill "$mock_pid" 2>/dev/null
  rm -rf "$base"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

export BDM_CONFIG_DIR=$base/config BDM_DATA_DIR=$base/data DOLT_ROOT_PATH=$base/dolt
export CODEX_HOME=$base/codex-home
mkdir -p "$root" "$BDM_CONFIG_DIR" "$BDM_DATA_DIR" "$DOLT_ROOT_PATH" "$CODEX_HOME"

python3 "$here/codex-exec/mock_responses.py" "$base/port" "$base/requests.jsonl" 2>/dev/null &
mock_pid=$!
for _ in $(seq 50); do [ -s "$base/port" ] && break; sleep 0.1; done
port=$(cat "$base/port") || fail "the mock did not start"
provider="model_providers.mock={name=\"mock\",base_url=\"http://127.0.0.1:$port/v1\",wire_api=\"responses\",request_max_retries=0,stream_max_retries=0}"
printf "[agents.codex]\nargs = ['-c', 'model_provider=\"mock\"', '-c', '%s']\n" "$provider" \
  >"$BDM_CONFIG_DIR/config.toml"

cd "$root" || exit 1
git init -q -b main
git config user.name probe
git config user.email probe@example.invalid
for n in 1 2 3 4 5; do
  mkdir -p ".agents/skills/probe-$n"
  printf -- '---\nname: probe-%s\ndescription: A skill of the probe.\n---\nNothing.\n' "$n" \
    >".agents/skills/probe-$n/SKILL.md"
done
git add . && git commit -qm fixture
bd init --non-interactive --skip-agents --skip-hooks --prefix probe >"$base/init" 2>&1 ||
  fail "bd init failed: $(tail -n 3 "$base/init")"
[ "$(bd where --json | jq -r .path)" = "$root/.beads" ] || fail "bd uses another workspace"

codex --version; "$bdm" --version; tmux -V; uname -sr

b() { timeout 40 "$bdm" "$@" --socket "$socket"; }
status() { b ls --json | jq -r --arg id "$1" '[.. | objects | select(.bead_id? == $id) | .status][0]'; }

# Codex shows a path below the home directory with `~`.
neutral() {
  local tree='(/\.bdm/worktrees/[A-Za-z0-9._-]+)?'
  sed -E -e "s#$bdm#/usr/local/bin/bdm#g" -e "s#(~/${base##*/}|$base)/project$tree#/home/dev/repo#g" \
    -e "s#$HOME#/home/dev#g"
}

# screens RUN BEAD SECONDS: saves each different screen until the first turn
# ended or SECONDS passed. Digits do not count: a running turn has a clock.
screens() {
  local run=$1 bead=$2 end=$((SECONDS + $3)) from=$SECONDS last='' text key ran='' at file answered=''
  while [ "$SECONDS" -lt "$end" ]; do
    text=$(tmux -L "$socket" capture-pane -p -t "=bdm-$bead:" 2>/dev/null) || break
    key=$(tr -d '0-9' <<<"$text")
    if [ "$key" != "$last" ]; then
      last=$key
      at=$((SECONDS - from))
      file=$run-$(printf %03d "$at").txt
      while [ -e "$out/$file" ]; do file=${file%.txt}b.txt; done
      neutral <<<"$text" >"$out/$file"
      printf '%-10s %4s s  %-9s %s\n' "$run" "$at" "$(status "$bead")" "$file"
    fi
    case $text in
      *"1. Open restricted"*)
        [ -n "$answered" ] || { answered=1; tmux -L "$socket" send-keys -t "=bdm-$bead:" Enter; } ;;
      *"esc to interrupt"*) ran=1 ;;
      *) [ -z "$ran" ] || return 0 ;;
    esac
    sleep 0.2
  done
  [ "$run" = no-prompt ] || echo "$run: no end of the first turn in $3 seconds"
}

start() { # start BEAD [ARG...]
  local id=$1
  shift
  b start "$id" --agent codex --worktree --size 120x40 --json "$@" >"$base/start" 2>&1 ||
    fail "bdm start failed: $(tail -n 3 "$base/start" | sed "s|$HOME|~|g")"
}
bead() { bd create "$1" -d "$2" --json | jq -r 'if type == "array" then .[0].id else .id end'; }

first=$(bead "Screens" "RUN sleep 3")
second=$(bead "No prompt" "Nothing")
start "$first"
screens prompt "$first" "$limit"
b stop "$first" >/dev/null 2>&1
start "$second" --no-prompt
screens no-prompt "$second" 12
echo "The screens are in $out."
