# Makes docs/demo.gif with the demo workspace of scripts/demo.sh. The demo
# uses a scripted agent and a fake gh, so it needs no model, no network and
# no GitHub account.
#
# Run from the repository root:
#
#   vhs docs/demo.tape
#
# It needs vhs, bd, tmux, git and a Rust toolchain. All demo files go to
# /tmp/bdm-demo-tape. The tape removes them at the end.

Output docs/demo.gif

Require bd
Require tmux
Require git

Set Shell "bash"
Set FontSize 14
Set Width 1280
Set Height 640
Set Padding 12
Set TypingSpeed 40ms
Set Framerate 12

Hide
Type "unset BEADS_DIR TMUX; rm -rf /tmp/bdm-demo-tape; mkdir -p /tmp/bdm-demo-tape; TMPDIR=/tmp/bdm-demo-tape scripts/demo.sh" Enter
Wait+Screen@300s /10 open/
Sleep 1s
Show
Sleep 1s

# 1. Start an agent in the project root.
Type "P"
Wait+Screen@30s /for shortcuts/
Sleep 1s

# 2. Ask the project agent to create a bead, then give the keys back to bdm.
Enter
Sleep 500ms
Type "Create a bead: Add a dark mode toggle"
Sleep 500ms
Enter
Wait+Screen@30s /Created demo-/
Sleep 1500ms
Ctrl+Q
Sleep 1s

# 3. Select the new bead and start an agent on it. The agent commits its
# work on the branch of the bead and closes the bead.
Type "/toggle"
Sleep 500ms
Enter
Type "G"
Sleep 1s
Type "t"
Sleep 1s
Enter
Wait+Screen@60s /The work is committed/
Sleep 2s

# 4. Push the branch and open a pull request.
Type "u"
Sleep 1s
Enter
Wait+Screen@60s /#1 /
Sleep 2s

# 5. Ask the project agent to merge the pull request.
Type "gj"
Sleep 1s
Enter
Sleep 500ms
Type "Merge pull request #1"
Sleep 500ms
Enter
Wait+Screen@30s /Squashed and merged/
Sleep 1500ms
Ctrl+Q
Type "R"
Sleep 2s

# Stop the bead agent, then remove its worktree and its merged branch.
Type "G"
Sleep 1s
Type "x"
Sleep 1s
Type "y"
Sleep 2s
Type "D"
Sleep 1500ms
Type "b"
Sleep 2s
Escape
Sleep 3s

Hide
Type "q"
Sleep 500ms
Type "y"
Sleep 1s
Type "tmux -L bdm-demo kill-server; rm -rf /tmp/bdm-demo-tape" Enter
Sleep 1s
