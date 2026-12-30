# Pane fixtures

These files are captures of real Claude Code 2.1.336 panes (macOS, tmux 3.8,
120x40), made on 2026-12-04 with `tmux capture-pane -p` (`-e` for `.ans`):

- `idle.txt`, `running.txt`, `running.ans`, `permission_prompt.txt`,
  `ask_user_question.txt`: one bdm agent session in the default permission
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

## Codex

The files in `codex/` are captures of real codex-cli 0.170.0 panes (macOS,
tmux 3.8, 120x40), made on 2026-12-04 in a throwaway git repository. Codex ran
with `-s read-only -a on-request` and a folder trust from `-c`, so the
configuration of the user did not change:

- `trust_folder.txt`: the folder trust dialog, without the trust.
- `idle.txt`, `idle.ans`: an idle pane after a turn. Codex shows an update
  notice above the input.
- `running.txt`: a turn that runs.
- `approval.txt`: the approval question of a command.
- `update_prompt.txt`: the update dialog at the start.
- `hooks_review.txt`: the review dialog of a hook that a `-c hooks.Stop=…`
  value gave.

These files are captures of codex-cli 0.180.0 (Linux, 120x40), made on
2026-12-31 with `scripts/codex-start-screens.sh`. A mock model answered. The
paths are changed, and the lines are not wrapped again:

- `start_screen_logo.txt`, `start_screen.txt`: before Codex submits the start
  prompt, before and after the "Folder access" dialog.
- `submitted.txt`: Codex submitted the start prompt, and the turn did not
  start yet.
- `running_command.txt`: the first turn runs a command.
- `idle_after_start_prompt.txt`: after the first turn.

## OpenCode

The files in `opencode/` are captures of real OpenCode 1.18.3 panes (macOS,
tmux 3.8, 120x40), made on 2026-12-04 in a throwaway git repository. The
OpenAI login of OpenCode had expired, so OpenCode ran with the free model
`opencode/big-pickle`. `OPENCODE_CONFIG_CONTENT` set the permissions `edit`
and `bash` to `ask`:

- `start_screen.txt`: the start screen before the first prompt.
- `running.txt`, `running_tool_output.txt`: a turn that runs, before and
  after a tool output.
- `permission.txt`: the permission dialog of a command.
- `idle.txt`, `idle.ans`: an idle pane after a turn.
- `idle_after_error.txt`: an idle pane after a failed turn of the expired
  OpenAI login.
- `update_prompt.txt`, `update_prompt_idle.txt`: the update dialog over an
  idle session.
- `update_prompt_running.txt`: the update dialog over a turn that runs. The
  `Running` rule wins.
- `exited.txt`: the screen after one `Ctrl-c`, with the
  `opencode -s <id>` line, and the dead pane line of tmux.

In all files, the path of the repository is changed to `/home/dev/repo`, and
the user name is changed to `dev`.
