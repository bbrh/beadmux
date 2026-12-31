#!/bin/sh
# Runs the command of each new session in the background, next to the records
# of `fake_tmux`. A session reads its input from the pipe `<session>.in`, so a
# paste and `Enter` reach it as in a terminal.
dir='@BASE@/bin/records'
"$dir/tmux" "$@" || exit 1
target() {
  prev=''
  for arg; do
    if [ "$prev" = -t ]; then name=${arg#=}; echo "${name%:}"; return; fi
    prev=$arg
  done
}
case "$*" in
*load-buffer*) cat > "$dir/$(target "$@").in" ;;
*send-keys*Enter*) echo > "$dir/$(target "$@").in" ;;
*kill-session*)
  name=$(target "$@")
  rm -f "$dir/$name.pane"
  if [ -p "$dir/$name.in" ]; then echo quit > "$dir/$name.in"; fi
  ;;
*new-session*)
  name=''
  while [ "$#" -gt 0 ] && [ "$1" != "--" ]; do
    case "$1" in
    -e) shift; export "$1" ;;
    -s) name=${name:-$2} ;;
    -c) cd "$2" || exit 1 ;;
    esac
    shift
  done
  shift
  count=0
  for arg; do [ "$arg" = ";" ] && break; count=$((count + 1)); done
  at=0; total=$#
  for arg; do
    at=$((at + 1)); [ "$at" -le "$count" ] && set -- "$@" "$arg"
  done
  shift "$total"
  mkfifo "$dir/$name.in"
  # The pipe is open for writing too, so its reader never sees an end.
  (
    "$@" <> "$dir/$name.in"
    touch "$dir/$name.dead"
  ) >> "$dir/log" 2>&1 &
  ;;
esac
exit 0
