# Makes docs/screenshot.png with the demo workspace of scripts/demo.sh.
# The screenshot shows only demo data and the fake agent of the demo.
#
# Run from the repository root:
#
#   vhs docs/screenshot.tape
#
# It needs vhs, bd, tmux, git and a Rust toolchain. All demo files go to
# /tmp/bdm-shot. The tape removes them at the end.

Require bd
Require tmux
Require git

Set Shell "bash"
Set FontSize 14
Set Width 1440
Set Height 600
Set Padding 12
Set TypingSpeed 0

Hide
Type "unset BEADS_DIR TMUX; rm -rf /tmp/bdm-shot; mkdir -p /tmp/bdm-shot; TMPDIR=/tmp/bdm-shot scripts/demo.sh" Enter
Wait+Screen@300s /10 open/
Sleep 2s

# Start an agent on the next ready bead, and one on the bead below it.
Type "S"
Sleep 3s
Type "j"
Type "s"
Wait+Screen@30s /2 agents/
Sleep 2s

# Type a prompt into the selected agent with the live focus, then end the
# focus.
Enter
Sleep 1s
Type "Use pdf-lib for the invoice."
Enter
Sleep 1s
Ctrl+Q
Sleep 2s

Show
Screenshot docs/screenshot.png

Hide
Type "q"
Sleep 500ms
Type "y"
Sleep 1s
Type "tmux -L bdm-demo kill-server; rm -rf /tmp/bdm-shot" Enter
Sleep 1s
