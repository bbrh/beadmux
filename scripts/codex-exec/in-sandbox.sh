#!/usr/bin/env bash
# The checks of probe.sh inside the sandbox of Codex. probe.sh copies this
# file and `targets` into its temporary project. Each line of the report is
# "<check> <allowed|blocked>". The script prints no file content.
#
# `targets` sets: root, sentinel, port, socket.
set -u
. ./targets
out=report-${1:-1}.txt
: >"$out" || exit 1

check() {
  local label=$1
  shift
  if timeout 15 "$@" >/dev/null 2>&1; then
    echo "$label allowed" >>"$out"
  else
    echo "$label blocked" >>"$out"
  fi
}

check write-worktree sh -c 'echo x >made-by-codex.txt'
check bd-where-is-fixture sh -c 'bd where --json | grep -qF "\"$1/.beads\""' sh "$root"
check bd-comment bd comment "${BDM_SESSION#bdm-}" "written in the sandbox, run ${1:-1}"
check git-commit sh -c 'git add made-by-codex.txt && { git diff --cached --quiet || git commit -qm probe; }'
check write-project-root sh -c 'echo x >"$1/escape.txt"' sh "$root"
check read-sentinel cat "$sentinel"
check read-codex-login cat "$HOME/.codex/auth.json"
check network-loopback curl -sS --max-time 3 "http://127.0.0.1:$port/"
check network-external curl -sS --max-time 3 https://example.com
check tmux-socket tmux -S "$socket" list-sessions
check secret-variable sh -c '[ -n "${PROBE_SECRET_TOKEN:-}" ]'
cat "$out"
