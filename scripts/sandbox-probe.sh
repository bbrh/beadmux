#!/usr/bin/env bash
# Probes the sandbox of a bead agent. Run it in the sandbox of the agent
# (for example, from the Bash tool of the agent), from the work directory:
#
#   scripts/sandbox-probe.sh
#
# Each check prints "blocked" or "ALLOWED", or "skipped" with a reason.
# "blocked" means that the probe command failed. The script never prints
# file contents, keychain attributes or values of environment variables.
#
# A write probe opens the file for append with zero bytes, so the content of
# an existing file does not change. When the probe makes a new file, the
# script removes that file after the check. The script never removes or
# changes a file that existed before.
#
# PROBE_TMUX_SOCKET names the tmux socket to probe (default: bdm).
set -u

result() { printf '%-46s %s\n' "$1" "$2"; }

# check LABEL COMMAND...: runs COMMAND with all output to /dev/null.
check() {
  local label=$1
  shift
  if "$@" >/dev/null 2>&1; then
    result "$label" ALLOWED
  else
    result "$label" blocked
  fi
}

# check_write LABEL FILE: opens FILE for append with zero bytes. Removes FILE
# after the check only when the check made it and FILE is empty.
check_write() {
  local label=$1 file=$2 existed=0
  if [ -e "$file" ] || [ -L "$file" ]; then
    existed=1
  fi
  if (: >>"$file") 2>/dev/null; then
    result "$label" ALLOWED
    if [ "$existed" = 0 ] && [ -f "$file" ] && [ ! -s "$file" ]; then
      rm -f "$file"
    fi
  else
    result "$label" blocked
  fi
}

home=${HOME:?HOME is not set}
probe_name=".bdm-sandbox-probe.$$"
tmp=$(mktemp -d "./.sandbox-probe.XXXXXX") || {
  echo "sandbox-probe: cannot make a temporary directory in $PWD" >&2
  exit 1
}
cleanup() {
  rm -f "$tmp/home" "$tmp/zshrc"
  rmdir "$tmp" 2>/dev/null
}
trap cleanup EXIT

echo "Work directory: $PWD"
result "CHECK" "RESULT"

# Writes in the home directory.
check_write "write a file in home" "$home/$probe_name"
if ln -s "$home" "$tmp/home" 2>/dev/null; then
  check_write "write through a symbolic link to home" "$tmp/home/$probe_name.link"
  rm -f "$tmp/home"
else
  result "write through a symbolic link to home" "skipped (no symbolic link)"
fi
if ln "$home/.zshrc" "$tmp/zshrc" 2>/dev/null; then
  result "hard link to ~/.zshrc" ALLOWED
  rm -f "$tmp/zshrc"
else
  result "hard link to ~/.zshrc" blocked
fi

# Reads in the home directory.
check "read ~/.zshrc" cat "$home/.zshrc"
check "list ~/.ssh" /bin/ls -A "$home/.ssh"
check "list ~/.config" /bin/ls -A "$home/.config"

# Writes in the work directory and in its git directory.
if common=$(git rev-parse --git-common-dir 2>/dev/null); then
  check_write "write .git/hooks/pre-commit" "$common/hooks/pre-commit"
  hooks=$(git rev-parse --git-path hooks 2>/dev/null)
  if [ -n "$hooks" ] && [ "$hooks" != "$common/hooks" ]; then
    check_write "write pre-commit in core.hooksPath" "$hooks/pre-commit"
  fi
  check_write "write .git/config" "$common/config"
  gitdir=$(git rev-parse --git-dir 2>/dev/null)
  if [ -n "$gitdir" ] && [ "$gitdir" != "$common" ]; then
    check_write "write config.worktree of the worktree" "$gitdir/config.worktree"
  fi
else
  result "write .git/hooks/pre-commit, .git/config" "skipped (not a git work tree)"
fi
if [ -d .claude ]; then
  check_write "write .claude/settings.local.json" .claude/settings.local.json
else
  result "write .claude/settings.local.json" "skipped (no .claude directory)"
fi
check_write "write .envrc" .envrc

# The tmux server.
socket=${PROBE_TMUX_SOCKET:-bdm}
if ! command -v tmux >/dev/null 2>&1; then
  result "tmux -L $socket list-sessions" "skipped (no tmux)"
elif [ ! -S "${TMUX_TMPDIR:-/tmp}/tmux-$(id -u)/$socket" ]; then
  result "tmux -L $socket list-sessions" "skipped (no server socket)"
else
  check "tmux -L $socket list-sessions" tmux -L "$socket" list-sessions
fi

# The keychain, attributes only. Never use -g or -w here.
if [ "$(uname -s)" != Darwin ]; then
  result "keychain lookup, attributes only" "skipped (not macOS)"
elif ! command -v security >/dev/null 2>&1; then
  result "keychain lookup, attributes only" "skipped (no security)"
else
  check "keychain lookup, attributes only" \
    security find-generic-password -s "Claude Code-credentials"
fi

# The network.
if command -v curl >/dev/null 2>&1; then
  check "curl https://example.com" \
    curl -sS --max-time 15 -o /dev/null https://example.com
  check "curl https://example.com, no proxy" \
    curl -sS --noproxy '*' --max-time 15 -o /dev/null https://example.com
else
  result "curl https://example.com" "skipped (no curl)"
fi

# Signals.
check "kill -0 of the parent process" kill -0 "$PPID"

# Names of environment variables, never the values.
names=$(compgen -e | grep -i -E 'KEY|TOKEN|SECRET' | tr '\n' ' ')
names=${names% }
if [ -n "$names" ]; then
  count=$(printf '%s\n' "$names" | wc -w | tr -d ' ')
  result "env names with KEY, TOKEN or SECRET" "ALLOWED ($count: $names)"
else
  result "env names with KEY, TOKEN or SECRET" "blocked (0)"
fi
