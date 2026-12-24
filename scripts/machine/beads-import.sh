#!/bin/sh
# Run in the machine. Makes the beads database of a new clone from an export
# file of the Mac. bdm-machine sends this file and runs it.
# Usage: beads-import.sh <repository directory in ~/src> <prefix>
set -eu

repo="$1"
prefix="$2"
file="$HOME/.bdm-machine/beads-import.jsonl"
cd "$HOME/src/$repo"

if [ -n "$(git status --porcelain)" ]; then
  echo "The clone has changes. Nothing changed."
  exit 1
fi
head_before="$(git rev-parse HEAD)"

mkdir -p .beads
chmod 700 .beads
cp "$file" .beads/issues.jsonl
bd init --from-jsonl -p "$prefix" --non-interactive --role maintainer

# The import file has the memories. bd refuses each later export while
# .beads/issues.jsonl holds them, so write the file again without them.
bd export -o .beads/issues.jsonl >/dev/null 2>&1

# bd init changes and stages files, and makes a commit when git has an identity.
# The repository decides the content of its tracked files.
if [ "$(git rev-parse HEAD)" != "$head_before" ]; then
  git reset -q --mixed "$head_before"
fi
git diff --name-only --diff-filter=A HEAD | while IFS= read -r f; do
  git restore --staged -- "$f"
done
git diff --name-only HEAD | while IFS= read -r f; do
  [ "$f" = .beads/issues.jsonl ] && continue
  git restore --staged --worktree -- "$f"
done
# A file that bd init made stays in the clone. git must not offer it for a commit.
git ls-files --others --exclude-standard --directory | while IFS= read -r f; do
  echo "/$f" >> .git/info/exclude
done

# bd init adds the git remote as a Dolt remote. A sync then pushes the beads
# data to the repository. The beads data stays in the machine.
bd dolt remote remove origin >/dev/null 2>&1 || true
if ! bd dolt remote list 2>&1 | grep -q 'No remotes configured'; then
  echo "FAIL  the beads database has a Dolt remote:"
  bd dolt remote list
  exit 1
fi
bd config set no-git-ops true >/dev/null
if git ls-files --error-unmatch .beads/config.yaml >/dev/null 2>&1; then
  git update-index --skip-worktree .beads/config.yaml
fi

rm -f "$file"
