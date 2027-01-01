#!/bin/sh
# Stands for each agent of the stories. It knows its task from its prompt.
#
# - Read bead: the bead is clear when it asks for rows.
# - Verify completeness: the second criterion is met when the diff adds rows.
# - Run tests: it runs `fake_validator` of beadmux-testutil, not `bdm run-checks`.
# - Each other prompt is work on the bead of the branch. The file `work` tells
#   how: `complete` makes the header and the rows, `omit` forgets the rows until
#   a correction, and `never` does not make them.
# - A project session, for example a coordinator, only reads its input. The test
#   runs its commands.
if [ "$1" = "--version" ]; then echo "9.9.9 (Fake Agent)"; exit 0; fi
for prompt; do :; done
base='@BASE@'
printf '%s' "$prompt" > "$base/prompts/$BDM_SESSION"
own="$BDM_DATA_DIR/sessions/$BDM_SESSION"
operation=$(printf '%s' "$prompt" | sed -n 's/^{"operation": "\([^"]*\)".*/\1/p')

status() { '@BDM@' hook --event "$1" --status "$2" < /dev/null; }

# `bdm` checks the start of the worktree after the start of a worker. An agent
# needs some seconds for its first commit, and this one waits for the check: the
# record of the voyage then has the session. A direct agent has no voyage.
# The worker of a coordinated run waits while the test keeps the file `hold`.
wait_for_the_voyage() {
  records=$(find "$BDM_DATA_DIR" -name worker.json)
  [ -n "$records" ] || return
  tries=0
  until grep -qs "\"$BDM_SESSION\"" $records || [ "$tries" -ge 300 ]; do
    sleep 0.1
    tries=$((tries + 1))
  done
}

wait_for_the_test() {
  tries=0
  while [ -e "$base/hold" ] && [ "$tries" -lt 600 ]; do
    sleep 0.1
    tries=$((tries + 1))
  done
}

work() {
  status UserPromptSubmit running
  mode=$(cat "$base/work")
  if [ ! -f export.txt ]; then
    echo header > export.txt
    if [ "$mode" = complete ]; then echo rows >> export.txt; fi
  elif [ "$mode" != never ] && ! grep -q rows export.txt; then
    echo rows >> export.txt
  else
    echo fixed >> export.txt
  fi
  git add export.txt
  git commit -q -m "Change the export"
  branch=$(git branch --show-current)
  bd close "${branch#bead/}" --reason "Done"
  if [ -d "$own/result" ]; then echo "Done" > "$own/result/result.md"; fi
  status Stop idle
}

case "$BDM_SESSION" in bdm-root-*) prompt='' ;; esac
case "$prompt" in
'') status Stop idle ;;
*"run-checks"*)
  '@BASE@/validator.sh' "$own/result"
  exit 0
  ;;
*"Check if one change"*)
  rows='"state": "missing", "detail": "Add the rows"'
  grep -q '^+rows' "$own/result/change.diff" && rows='"state": "met", "evidence": ["export.txt:2"]'
  printf '{"operation": "%s", "summary": "Seen", "criteria": [%s, {"criterion": 2, %s}]}' \
    "$operation" '{"criterion": 1, "state": "met", "evidence": ["export.txt:1"]}' "$rows" \
    > "$own/result/completeness.json"
  status Stop idle
  ;;
'{"operation"'* | *'
{"operation"'*)
  answer='"clear": false, "summary": "An export", "problems": ["CSV or JSON?"]'
  case "$prompt" in *"The export has rows"*) answer='"clear": true, "summary": "An export"' ;; esac
  printf '{"operation": "%s", %s}' "$operation" "$answer" > "$own/result/reading.json"
  status Stop idle
  ;;
*) wait_for_the_voyage; wait_for_the_test; work ;;
esac

while IFS= read -r line; do
  printf '%s\n' "$line" >> "$base/prompts/$BDM_SESSION.input"
  case "$line" in
  quit) exit 0 ;;
  # The last line of a correction.
  *"When no change is necessary"*) work ;;
  esac
done
