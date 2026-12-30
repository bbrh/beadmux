#!/bin/sh
# Measures the rebuild of the workspace crates with a warm dependency cache.
# Run it in the root of a worktree. One cargo command runs at a time. A run
# starts only on a quiet guest, else it prints "skipped".
# Usage: builds.sh <label>:<jobs>...
export CARGO_NET_OFFLINE=true
here=$(dirname "$0")
quiet() {
  n=0
  while [ $n -lt 150 ]; do
    read -r load _ </proc/loadavg
    room=$(python3 "$here/pool.py" status | sed -n 's/.*headroom_mib": \([0-9]*\).*/\1/p')
    [ "${load%.*}" -lt 6 ] && [ "$room" -gt 6000 ] && return 0
    n=$((n + 1)); sleep 2
  done
  return 1
}
for item in "$@"; do
  label=${item%:*}; jobs=${item#*:}
  quiet || { echo "$label skipped: the guest is not quiet"; continue; }
  cargo clean -p beadmux -p beadmux-core -p beadmux-beads -p beadmux-tmux \
    -p beadmux-testutil 2>/dev/null
  timeout 150 python3 "$here/measure.py" "$label" 2300 -- \
    cargo test --workspace --no-run "-j$jobs"
done
