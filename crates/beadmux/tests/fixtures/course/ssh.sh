#!/bin/sh
# Serves the bare repositories of `remotes`. The last argument is the command.
for last; do :; done
echo "$last" >> '@BASE@/ssh.log'
cd '@BASE@/remotes' && exec sh -c "$last"
