# Pane fixtures

These files are captures of real Claude Code 2.1.336 panes (macOS, tmux 3.8,
120x40), made on 2026-12-04 with `tmux capture-pane -p` (`-e` for `.ans`):

- `idle.txt`, `running.txt`, `running.ans`, `permission_prompt.txt`,
  `ask_user_question.txt`: one bdd agent session in the default permission
  mode.
- `trust_folder.txt`: the folder trust dialog of a project that Claude Code
  does not trust.

The project path is changed to `/home/dev/repo`.

These files are written by hand:

- `idle.ans`: an idle pane with escape sequences, for the test of
  `strip_ansi`.
- `running_with_question_text.txt`: a running pane with question text in the
  agent output.
- `trust_folder_old.txt`: the trust dialog of older Claude Code versions,
  from the strings in the binary.
- `exited.txt`: a shell prompt after the agent exited.

Capture new files when Claude Code changes its screen (ARCHITECTURE.md risk 3).
