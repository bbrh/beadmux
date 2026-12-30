#!/usr/bin/env bash
# Probes the slot of `bdm heavy` from the sandbox of an agent. Run it in the
# sandbox (for example, from the shell tool of the agent):
#
#   scripts/heavy-slot-probe.sh <bdm>
#
# <bdm> is the absolute path of bdm. The script needs `BDM_DATA_DIR`, which
# each agent session has. Each check prints "ok" or "FAILED". The exit code is
# 1 when a check failed. The probe commands use no memory.
#
# To check that two sandboxes share the slot, start this command first in
# another session or on the host, and then run the probe:
#
#   <bdm> heavy -- sleep 20
#
# "wait for the slot" then shows about the rest of the 20 seconds.
set -u

bdm=${1:?give the absolute path of bdm}
pool=${BDM_DATA_DIR:?BDM_DATA_DIR is not set}/pool
failed=0

result() {
  printf '%-40s %s\n' "$1" "$2"
  case $2 in FAILED*) failed=1 ;; esac
}

if [ -r "$pool/heavy-0" ]; then
  result "read the slot file" ok
else
  result "read the slot file" "FAILED ($pool/heavy-0)"
fi
if [ -r "$pool/limits.json" ]; then
  result "read the limits" ok
else
  result "read the limits" "FAILED ($pool/limits.json)"
fi

# The open does not change the file. A new file is removed at once.
if (: >>"$pool/heavy-0") 2>/dev/null; then
  result "the slot file is read-only" "FAILED (not in a sandbox?)"
else
  result "the slot file is read-only" ok
fi
if (: >"$pool/probe.$$") 2>/dev/null; then
  rm -f "$pool/probe.$$"
  result "the directory is read-only" "FAILED (not in a sandbox?)"
else
  result "the directory is read-only" ok
fi

begin=$SECONDS
"$bdm" heavy -- true
code=$?
result "wait for the slot" "$((SECONDS - begin)) s"
case $code in
  0) result "a heavy command runs" ok ;;
  75) result "a heavy command runs" "FAILED (75: no slot or no memory)" ;;
  *) result "a heavy command runs" "FAILED (exit code $code)" ;;
esac

# The outer command has the slot, so a second command without its variable
# must still wait after 2 seconds.
if [ "$code" = 0 ]; then
  # shellcheck disable=SC2016
  "$bdm" heavy -- env -u BDM_HEAVY_SLOT sh -c '
    "$1" heavy -- true & second=$!
    sleep 2
    if kill -0 "$second" 2>/dev/null; then kill "$second"; exit 0; fi
    exit 1' sh "$bdm" 2>/dev/null
  code=$?
  if [ "$code" = 0 ]; then
    result "a second heavy command waits" ok
  else
    result "a second heavy command waits" "FAILED (exit code $code)"
  fi
fi
exit "$failed"
