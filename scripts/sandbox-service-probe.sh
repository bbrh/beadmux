#!/usr/bin/env bash
# Checks that a sandboxed Claude Code command connects to a local Postgres
# through a Unix socket of `sandbox.network.allowUnixSockets`, the rule of
# the setting agent.sandbox_sockets (docs/sandbox.md, "Local services").
# Run it on the host, not in a sandbox:
#
#   scripts/sandbox-service-probe.sh
#
# The script starts a temporary Postgres with two socket directories and no
# TCP port. It starts the real `claude` one time (`claude -p`), with sandbox
# settings that allow only the first socket. The sandboxed command connects
# with psql to each socket. Expected result:
#
#   the socket of allowUnixSockets   connected
#   another socket                   blocked
#
# The script needs `claude`, `psql`, and `postgres` with its `initdb` and
# `pg_ctl`. It removes the temporary Postgres and its directory at the end.
set -u

fail() {
  echo "sandbox-service-probe: $*" >&2
  exit 1
}

for program in claude postgres psql; do
  command -v "$program" >/dev/null 2>&1 || fail "$program is not on the PATH"
done
# initdb and pg_ctl must have the version of the server.
bin=$(dirname "$(command -v postgres)")
for program in initdb pg_ctl; do
  [ -x "$bin/$program" ] || fail "$bin/$program is missing"
done
psql=$(command -v psql)

# A short path: the path of a Unix socket has a limit of 103 bytes. The
# directory is outside the home directory and outside /tmp/claude-<uid>.
dir=$(mktemp -d /tmp/bdm-svc.XXXXXX) || fail "cannot make a temporary directory"
real=$(cd "$dir" && pwd -P)
started=0
cleanup() {
  if [ "$started" = 1 ]; then
    "$bin/pg_ctl" -D "$dir/data" -m immediate stop >/dev/null 2>&1
  fi
  rm -rf "$dir"
}
trap cleanup EXIT

mkdir "$dir/open" "$dir/other" "$dir/work"
"$bin/initdb" -D "$dir/data" -A trust -U probe >"$dir/initdb.log" 2>&1 ||
  fail "initdb failed: $(tail -n 3 "$dir/initdb.log")"
"$bin/pg_ctl" -D "$dir/data" -w -l "$dir/postgres.log" \
  -o "-c port=5432 -c listen_addresses='' -c unix_socket_directories='$dir/open,$dir/other'" \
  start >/dev/null 2>&1 || fail "postgres did not start: $(tail -n 3 "$dir/postgres.log")"
started=1
"$psql" -h "$dir/open" -p 5432 -U probe -d postgres -Atc 'select 1' >/dev/null 2>&1 ||
  fail "psql on the host cannot connect to $dir/open"

# The sandbox settings of crates/beadmux-core/agents/claude.toml, with the
# first socket in its text form and in its real form.
cat >"$dir/settings.json" <<EOF
{
  "sandbox": {
    "enabled": true,
    "failIfUnavailable": true,
    "allowUnsandboxedCommands": false,
    "autoAllowBashIfSandboxed": true,
    "network": {
      "allowedDomains": [],
      "allowUnixSockets": ["$dir/open/.s.PGSQL.5432", "$real/open/.s.PGSQL.5432"]
    }
  },
  "permissions": { "disableBypassPermissionsMode": "disable" }
}
EOF

# The command of the sandboxed agent. It writes only "connected" or
# "blocked" for each socket.
cat >"$dir/work/probe.sh" <<EOF
#!/bin/sh
for name in open other; do
  if "$psql" -h "$dir/\$name" -p 5432 -U probe -d postgres -Atc 'select 1' >/dev/null 2>&1; then
    echo "\$name connected"
  else
    echo "\$name blocked"
  fi
done >result.txt
EOF
chmod +x "$dir/work/probe.sh"

# No variable of another Claude Code session or of bdm reaches the probe.
unset BEADS_DIR
for name in $(compgen -e | grep -E '^(CLAUDE|BDM_)'); do
  unset "$name"
done
(
  cd "$dir/work" &&
    claude -p 'Run the Bash command `sh ./probe.sh` one time. Then stop.' \
      --setting-sources user --strict-mcp-config \
      --settings "$dir/settings.json" </dev/null >"$dir/claude.log" 2>&1
) || echo "sandbox-service-probe: claude ended with an error: $(tail -n 3 "$dir/claude.log")" >&2

[ -f "$dir/work/result.txt" ] ||
  fail "the agent did not run the probe command: $(tail -n 3 "$dir/claude.log")"
open=$(awk '$1 == "open" { print $2 }' "$dir/work/result.txt")
other=$(awk '$1 == "other" { print $2 }' "$dir/work/result.txt")
printf '%-34s %s\n' "the socket of allowUnixSockets" "${open:-no result}"
printf '%-34s %s\n' "another socket" "${other:-no result}"
if [ "$open" = connected ] && [ "$other" = blocked ]; then
  echo "ok: the sandbox opens only the socket of allowUnixSockets"
else
  echo "FAILED: expected connected and blocked" >&2
  exit 1
fi
