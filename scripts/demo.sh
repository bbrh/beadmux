#!/bin/sh
# Opens bdm on a new demo beads workspace.
#
#   scripts/demo.sh          use a fake agent (no Claude Code, no cost)
#   scripts/demo.sh --real   use the real `claude`
#
# All files go to one temporary directory: the workspace, the bdm config and
# the bdm data. The agents run on the private tmux socket `bdm-demo`.
set -eu

REAL=0
[ "${1:-}" = "--real" ] && REAL=1

ROOT=$(cd "$(dirname "$0")/.." && pwd)
DIR=$(mktemp -d "${TMPDIR:-/tmp}/bdm-demo.XXXXXX")
WS="$DIR/project"
mkdir -p "$WS" "$DIR/config" "$DIR/data" "$DIR/bin"

echo "Make the demo workspace in $WS"
cd "$WS"
export BEADS_DIR="$WS/.beads"
bd init --quiet --stealth --skip-agents --prefix demo >/dev/null 2>&1
new() { bd create --silent "$@" 2>/dev/null; }

E1=$(new "Epic: authentication" -t epic -p 1 -d "Add login, sessions and logout.")
A=$(new "Session store in redis" --parent "$E1" -p 1 -d "Store sessions in redis with a 24h TTL." --acceptance "Sessions survive a restart.")
B=$(new "Login form" --parent "$E1" -p 2 -d "Email and password form. Show errors inline.")
C=$(new "Logout button" --parent "$E1" -p 3)
new "Password reset email" --parent "$E1" -p 2 -t feature >/dev/null
bd dep add "$B" "$A" >/dev/null 2>&1
bd dep add "$C" "$B" >/dev/null 2>&1
E2=$(new "Epic: billing" -t epic -p 2 -d "Stripe integration.")
new "Stripe webhook handler" --parent "$E2" -p 1 >/dev/null
G=$(new "Invoice PDF" --parent "$E2" -p 3)
new "Pick a PDF library" --parent "$G" -p 3 -t chore >/dev/null
H=$(new "Fix typo in footer" -t bug -p 4)
I=$(new "Upgrade to Postgres 17" -t chore -p 2)
bd update "$A" --claim >/dev/null 2>&1
bd close "$H" --reason "Fixed" >/dev/null 2>&1
bd defer "$I" >/dev/null 2>&1
bd comments add "$A" "Use the existing redis cluster." >/dev/null 2>&1
unset BEADS_DIR

# A git repository with one commit, so that `w` can make worktrees.
echo "# Demo project" > README.md
git init -q .
echo ".beads/" >> .git/info/exclude
git add -A
git -c user.name=bdm-demo -c user.email=bdm-demo@localhost commit -qm "Initial commit"

if [ "$REAL" -eq 0 ]; then
  # The fake agent prints its arguments, shows an idle prompt, and echoes
  # each line that it receives.
  cat > "$DIR/bin/fake-claude" <<'EOF'
#!/bin/sh
echo "fake claude started with $# arguments:"
for a in "$@"; do printf '  [%s]\n' "$a" | cut -c1-100; done
echo
echo "> waiting for input   ? for shortcuts"
while IFS= read -r line; do
  echo "got: $line"
  echo "● working... (esc to interrupt)"
done
EOF
  chmod +x "$DIR/bin/fake-claude"
  printf '[agents.claude]\ncommand = "%s"\n' "$DIR/bin/fake-claude" > "$DIR/config/config.toml"
fi

echo "Build bdm"
cargo build -q -p beadmux --manifest-path "$ROOT/Cargo.toml"

cat <<EOF

The TUI opens now. Press ? for help and q to quit.
After you quit, the agents continue to run. Remove everything with:
  tmux -L bdm-demo kill-server; rm -rf "$DIR"

EOF
BDM_CONFIG_DIR="$DIR/config" BDM_DATA_DIR="$DIR/data" \
  "$ROOT/target/debug/bdm" -C "$WS" --socket bdm-demo
