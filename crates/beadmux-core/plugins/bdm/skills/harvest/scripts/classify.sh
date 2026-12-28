#!/usr/bin/env bash
# Put the bdm agent sessions of the workspace into groups by the state of their work,
# and list the open pull requests that hold the work of the sessions.
# The script writes one JSON object to stdout. The script changes nothing.
# Run it in the project root. BDM, BD and GH select other programs.
set -euo pipefail

bdm=${BDM:-$(command -v bdm || true)}
[ -n "$bdm" ] || bdm="$HOME/.cargo/bin/bdm"
bd=${BD:-bd}
gh=${GH:-gh}

for tool in "$bdm" "$bd" jq; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    echo "classify: the program $tool is not available" >&2
    exit 1
  fi
done

sessions=$("$bdm" ls --json)

# The open pull requests. Without gh, the list is empty.
prs=$("$bdm" prs --json --all 2>/dev/null) || prs='[]'
jq -e 'type == "array"' >/dev/null 2>&1 <<<"$prs" || prs='[]'

# The GitHub user of the operator. Without gh, the name is empty.
login=$("$gh" api user --jq .login 2>/dev/null) || login=''

# The record line in the body of a merge train pull request gives the sessions of the
# merge train, each with the head of its branch at the time of the push:
#   <!-- bdm-harvest: <session>=<head> <session>=<head> -->
# The last record line of a body applies.
records='{}'
while IFS= read -r number; do
  [ -n "$number" ] || continue
  body=$("$gh" pr view "$number" --json body --jq .body 2>/dev/null) || body=''
  record=$(jq -Rsc '
    ([scan("<!--\\s*bdm-harvest:(.*?)-->") | .[0]] | last // "")
    | [scan("([^\\s=]+)=([0-9a-f]{40})") | {session: .[0], recorded_head: .[1]}]
  ' <<<"$body" 2>/dev/null) || record='[]'
  records=$(jq -c --arg number "$number" --argjson record "$record" \
    '. + {($number): $record}' <<<"$records")
done < <(jq -r '.[] | select(.head | startswith("merge-train/")) | .number' <<<"$prs")

# The head of each session branch now.
heads='{}'
while IFS= read -r branch; do
  [ -n "$branch" ] || continue
  head=$(git rev-parse --verify --quiet "refs/heads/$branch" 2>/dev/null) || head=''
  heads=$(jq -c --arg branch "$branch" --arg head "$head" \
    '. + {($branch): (if $head == "" then null else $head end)}' <<<"$heads")
done < <(jq -r '[.[].branch | select(. != null)] | unique | .[]' <<<"$sessions")

# One record for each bead: status, type, title, and the children that are not closed.
beads='{}'
while IFS= read -r id; do
  [ -n "$id" ] || continue
  bead=$("$bd" show "$id" --json 2>/dev/null |
    jq -c '(if type == "array" then .[0] else . end) | {status, type: .issue_type, title}' 2>/dev/null) || bead=''
  [ -n "$bead" ] || bead='{"status":null,"type":null,"title":null}'
  open=$("$bd" children "$id" --json 2>/dev/null |
    jq -c '[.[] | select(.status != "closed") | .id] | sort' 2>/dev/null) || open=''
  [ -n "$open" ] || open='[]'
  beads=$(jq -c --arg id "$id" --argjson bead "$bead" --argjson open "$open" \
    '. + {($id): ($bead + {open_children: $open})}' <<<"$beads")
done < <(jq -r '[.[].bead_id | select(. != null)] | unique | .[]' <<<"$sessions")

jq -n --argjson sessions "$sessions" --argjson beads "$beads" --argjson prs "$prs" \
  --argjson records "$records" --argjson heads "$heads" --arg login "$login" '
  def group:
    if .status == "waiting" then "waiting"
    elif .bead_id == null or .worktree == null or .review != null or .review_branch != null then "other"
    elif .status != "idle" and .status != "exited" then "busy"
    elif .changed_files == null or .untracked_files == null or .unmerged_commits == null then "unknown"
    elif (.changed_files + .untracked_files) > 0 then "uncommitted"
    elif .unmerged_commits > 0 then "unmerged"
    elif $beads[.bead_id].status == "closed" then "merged"
    else "no_work" end;

  def kind:
    if .review != null or .review_branch != null then "review"
    elif .bead_id == null then "project"
    elif .worktree == null then "bead without a worktree"
    else "bead" end;

  def train: .head | startswith("merge-train/");

  # The record of a merge train pull request.
  def record: $records[.number | tostring] // [];

  # The pull request of the session branch, else the merge train that names the session.
  def pull_request_of($s):
    [$prs[]
     | select(.session == $s.session or ($s.branch != null and .head == $s.branch))
     | {number, url, draft, type: "session"}]
    + [$prs[]
       | select(train and any(record[]; .session == $s.session))
       | {number, url, draft, type: "merge_train"}]
    | first // null;

  def entry:
    . as $s
    | ($beads[$s.bead_id // ""] // {}) as $b
    | {
        session: $s.session,
        kind: ($s | kind),
        bead: $s.bead_id,
        bead_status: $b.status,
        bead_type: $b.type,
        title: $b.title,
        open_children: ($b.open_children // []),
        agent_status: $s.status,
        branch: $s.branch,
        base: $s.base,
        worktree: $s.worktree,
        changed: (if $s.changed_files == null or $s.untracked_files == null then null
                  else $s.changed_files + $s.untracked_files end),
        unmerged: $s.unmerged_commits,
        promote: (if $s.promote == "none" then null else $s.promote end),
        pull_request: pull_request_of($s),
        created_at: $s.created_at
      };

  # One session of a pull request. The session can be gone: then only the name and
  # the recorded head have a value.
  def pr_session($name; $recorded):
    ([$sessions[] | select(.session == $name)] | first) as $s
    | {
        session: $name,
        bead: ($s.bead_id // null),
        bead_status: ($beads[$s.bead_id // ""].status // null),
        group: (if $s == null then null else ($s | group) end),
        branch: ($s.branch // null),
        head: ($heads[$s.branch // ""] // null),
        recorded_head: $recorded
      };

  def pr_entry:
    . as $p
    | (if train then "merge_train" else "session" end) as $type
    | {
        number: $p.number,
        url: $p.url,
        title: $p.title,
        type: $type,
        head: $p.head,
        base: $p.base,
        author: $p.author,
        checks: $p.checks,
        review_decision: $p.review_decision,
        sessions: (if $type == "merge_train"
                   then [record[] | pr_session(.session; .recorded_head)]
                   else [$sessions[]
                         | select((kind == "bead")
                                  and (.session == $p.session or (.branch != null and .branch == $p.head)))
                         | pr_session(.session; $p.head_oid)]
                   end)
      };

  # A pull request holds the work of sessions when a session of the workspace is in it,
  # or when it is a merge train of the operator. A draft stays out.
  def holds_work:
    (.sessions | any(.group != null))
    or (.type == "merge_train" and ($login == "" or .author == $login));

  {unmerged: [], uncommitted: [], merged: [], waiting: [], busy: [], no_work: [], unknown: [], other: []}
  + ($sessions | sort_by(.created_at) | map({group: group, entry: entry})
     | group_by(.group) | map({(.[0].group): map(.entry)}) | add // {})
  + {pull_requests: [$prs[] | select(.draft | not) | pr_entry | select(holds_work)] | sort_by(.number)}
'
