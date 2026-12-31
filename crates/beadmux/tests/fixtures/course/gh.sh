#!/bin/sh
# The part of GitHub that a voyage uses, for the repository acme/app. The
# directory `github/<n>` has one pull request. The commits are those of the bare
# repository.
#
# - `github/event`: the event that starts the CI, `push` or `pull_request`.
# - `github/needs`: the CI passes only for a commit whose export has this word.
# - `github/passed/<commit>`: a second run of the CI passed for this commit.
# - `lose/<word>`: the next call with this word does its work, and its reply does
#   not arrive.
# - `crash/<word>`: as `lose`, and the driver that called stops too.
dir='@BASE@/github'
git="git --git-dir=@BASE@/remotes/acme/app.git"
case "$*" in "pr list --state merged "*) echo '[]'; exit 0 ;; esac
printf '%s\n' "$*" >> "$dir/calls.log"

text() { sed 's/\\/\\\\/g; s/"/\\"/g' "$1" | awk '{printf "%s%s", sep, $0; sep="\\n"}'; }
lose() {
  if [ -f "@BASE@/crash/$1" ]; then
    rm "@BASE@/crash/$1"
    kill -9 "$PPID"
    exit 1
  fi
  if [ -f "@BASE@/lose/$1" ]; then
    rm "@BASE@/lose/$1"
    echo 'read: connection reset by peer' >&2
    exit 1
  fi
}
head_of() { $git rev-parse -q --verify "refs/heads/$1"; }

draft=false
while [ "$#" -gt 0 ]; do
  case "$1" in
  --repo=github.test/acme/app | --hostname=github.test) host=ok ;;
  --head=*) head=${1#*=} ;;
  --base=*) base=${1#*=} ;;
  --title=*) title=${1#*=} ;;
  --body-file=*) body=${1#*=} ;;
  --input=*) input=${1#*=} ;;
  --title) title=$2; shift ;;
  --draft) draft=true ;;
  oid=*) oid=${1#*=} ;;
  --job=*) call="$call log" ;;
  --method=*) call="$call $1" ;;
  -*) ;;
  *) call="$call $1" ;;
  esac
  shift
done
if [ "$host" != ok ]; then echo 'fake gh: wrong host' >&2; exit 1; fi

case "$call" in
" pr list"*)
  sep=''
  printf '['
  for pull in "$dir"/[0-9]*; do
    [ -d "$pull" ] && [ "$(cat "$pull/head")" = "$head" ] || continue
    n=${pull##*/}
    printf '%s{"number": %s, "url": "https://github.test/acme/app/pull/%s", "state": "OPEN",' "$sep" "$n" "$n"
    printf '"headRefName": "%s", "headRefOid": "%s", "baseRefName": "%s",' "$head" "$(head_of "$head")" "$(cat "$pull/base")"
    printf '"isCrossRepository": false, "isDraft": %s,' "$(cat "$pull/draft")"
    printf '"title": "%s", "body": "%s"}' "$(text "$pull/title")" "$(text "$pull/body")"
    sep=','
  done
  echo ']'
  ;;
" pr create"*)
  n=1
  while [ -d "$dir/$n" ]; do n=$((n + 1)); done
  mkdir "$dir/$n"
  echo "$head" > "$dir/$n/head"
  echo "$base" > "$dir/$n/base"
  echo "$draft" > "$dir/$n/draft"
  echo "$title" > "$dir/$n/title"
  cp "$body" "$dir/$n/body"
  lose create
  echo "https://github.test/acme/app/pull/$n"
  ;;
" pr ready "*)
  echo false > "$dir/${call##* }/draft"
  lose ready
  ;;
" api repos/acme/app/branches/"*)
  echo '{"protection": {"required_status_checks": {"contexts": ["build"], "checks": [{"context": "build", "app_id": 15368}]}}}'
  ;;
" api repos/acme/app/rules/branches/"*) echo '[]' ;;
" api graphql"*)
  is_run=yes
  if [ "$(cat "$dir/event")" = pull_request ]; then
    is_run=''
    for pull in "$dir"/[0-9]*; do
      [ -d "$pull" ] && [ "$(head_of "$(cat "$pull/head")")" = "$oid" ] && is_run=yes
    done
  fi
  count=0
  if [ -n "$is_run" ]; then
    count=1
    result=FAILURE
    if [ -f "$dir/passed/$oid" ] || $git show "$oid:export.txt" | grep -q "$(cat "$dir/needs")"; then
      result=SUCCESS
    fi
    run=$(printf '{"id": "s1", "app": {"databaseId": 15368}, "workflowRun": {"event": "%s", "workflow": {"id": "w1", "name": "CI"}}}' "$(cat "$dir/event")")
    node=$(printf '{"__typename": "CheckRun", "databaseId": 71, "name": "build", "status": "COMPLETED", "conclusion": "%s", "title": null, "detailsUrl": "https://github.test/acme/app/runs/71", "checkSuite": %s}' "$result" "$run")
  fi
  printf '{"data": {"repository": {"object": {"oid": "%s",' "$oid"
  printf '"statusCheckRollup": {"contexts": {"totalCount": %s, "nodes": [%s]}},' "$count" "$node"
  printf '"checkSuites": {"totalCount": 0, "nodes": []}}}}}\n'
  ;;
" run view log"*) printf 'build\ttest\tthe export is not fixed\n' ;;
" api --method=PATCH "*)
  # Only the test of a correction with an open pull request needs this call.
  n=${call##*/}
  sed 's/.*"body":"\(.*\)","title".*/\1/; s/\\n/\n/g; s/\\"/"/g' "$input" > "$dir/$n/body"
  ;;
*) echo "fake gh: unknown call $call" >&2; exit 1 ;;
esac
