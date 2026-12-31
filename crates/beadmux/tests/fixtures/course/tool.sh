#!/bin/sh
# Runs the real program, then stops the driver that called it when a file
# `crash/<word>` names an argument: the effect exists, and nobody recorded it.
'@REAL@' "$@"
code=$?
for arg; do
  if [ -f "@BASE@/crash/$arg" ]; then
    rm "@BASE@/crash/$arg"
    kill -9 "$PPID"
  fi
done
exit "$code"
