# The beadmux guide

This guide tells what `bdm` does. [keys.md](keys.md) lists all keys and the
mouse actions. [configuration.md](configuration.md) lists the settings.
[delegation.md](delegation.md) describes the delegated runs.
[ARCHITECTURE.md](../ARCHITECTURE.md) gives the design.

## The screen

`bdm` opens the beads workspace of the current directory. The left panel
shows the tree of beads. The status marker of a bead with a live agent shows
the status of the agent. The right panel shows the description of the
selected bead, or the live terminal output of its agent. The panel that gets the keys has a border in the
accent color: the tree panel, or the right panel during the focus on an
agent, a terminal, the Activity panel, the Queue panel or the Deployments panel,
and in the diff view.

```
┌ beads · 9 open · 2 agents ──────────────────┬ bdtest-hkd.2 · Session store ──── Agent │ Details ┐
│ ▾ ◆ P1 bdtest-hkd    Epic: auth             │ ■ Running · claude · 4m                            │
│     ■ P2 bdtest-hkd.2  Session store        │                                                    │
│     ◆ P2 bdtest-hkd.1  Login form           │ > Implement the session store with redis           │
│     ⊘ P3 bdtest-hkd.3  Logout button        │                                                    │
│ ▸ ○ P2 bdtest-k2m    Epic: billing          │ ● Read(src/session/store.rs)                       │
│   ✓ P4 bdtest-a91    Fix typo in footer     │ ● Update(src/session/store.rs)                     │
│                                             │   ⎿ Updated src/session/store.rs with 42 additions │
│                                             │                                                    │
├─────────────────────────────────────────────┴────────────────────────────────────────────────────┤
│ t start  ⏎ focus  x stop  c claim  C close  tab view  ? help                        bd ✓  tmux ✓ │
└──────────────────────────────────────────────────────────────────────────────────────────────────┘
```

Bead markers: `○` open, `◐` in progress, `⊘` blocked, `◌` deferred, `✓` closed.
Agent markers: `◧` starting, `■` running, `◆` waiting for input, `□` idle,
`✕` exited. A circle is a bead status, and a square is an agent status.

Each bead row has one status marker, before the priority. A live agent
replaces the bead status, also on a blocked or closed bead. With more than
one live agent, the marker shows the most urgent status: waiting, running,
starting, then idle. A parent shows the most urgent live agent of its own
and of its subtree, collapsed or expanded. The marker `◧` shows at once when
you start an agent.

The other markers are at the right side of the row. `✕` tells that an agent
of the bead exited and that the bead has no live agent. An exited agent does
not replace the bead status. `?` tells that `bdm` does not know the status of the
agent. `±` tells that a worktree of the bead has changes that are not
committed, or commits that are not merged into the base branch. A blinking
`↑` replaces `±` while `bdm` pushes the branch of the bead and opens its
pull request, until the list of pull requests loads again. A green `↑`
replaces `±` when open pull requests have all the work of the worktrees:
no changes that are not committed, and the head commit of each branch is
the head commit of an open pull request in the list. A new change or a new
commit gives `±` again. A red `!` tells that an agent changed a file outside
[the expected paths](#the-expected-paths-of-a-bead). On the row of a project
session, `±` tells that the project root changed during the session. `▌` at the left of a row marks a picked bead (see
[Bead actions](#bead-actions)).

- A tree of beads from the beads parent-child hierarchy. Each row shows the
  status, the priority, the id and the title. A bead with an open blocker shows
  as blocked.
- The tree shows the beads in three groups, with an empty line between them:
  the beads in progress, the newest agent first; the other open beads, by
  priority; and the closed beads, the oldest change first.
- `s` selects the next sort mode. A sort mode gives the order of the beads
  in each group: `default` (the order above), `priority`, `updated` (the
  newest change first) and `created` (the newest bead first). The title of
  the tree panel shows a sort mode that is not `default`. `bdm` keeps the
  sort mode for the next start. Without a kept sort mode, the setting
  `beads.sort` gives the sort mode at the start. See
  [The sort modes](keys.md#the-sort-modes).
- An agent marker on each bead that has an agent. A parent shows the most
  urgent live agent below it.
- A right panel with two views:
  - **Details**: description, design, acceptance criteria, notes,
    dependencies and comments of the bead.
  - **Agent**: the live terminal output of the agent on the bead.
- The tree updates when an agent or a person changes beads.
- The time of the last change of each bead, at the right side of its row.
  It is the age of the newer of two changes: the last change of the bead
  record, and the last hook event of an agent session on the bead. The age
  is in minutes, hours or days, for example `5m` or `2h`. When the tree
  panel is too narrow for the titles, the tree hides the times.

## Agents

- Start a Claude Code agent on a bead with one key. The agent runs in its own
  tmux session. Before the start, `bdm` claims the bead. The first prompt
  gives the bead content, so the agent does not need to read the bead first.
- Agent status (starting, running, waiting, idle, exited) from Claude Code
  hooks. Pane parsing is the fallback.
- Type into an agent in the right panel, without a change of layout. `Enter`
  or a click on the agent gives the keyboard to the agent. `Ctrl-q` or a
  click on the tree gives it back to the tree.
- Attach full screen to the tmux session of an agent, and detach back to
  `bdm`.
- Give the full screen to one panel of `bdm` with `Ctrl-z`, for example to
  the agent that has the keyboard. `Ctrl-z` shows the two panels again.
- Agents continue to run when `bdm` exits. `bdm` finds them again at the next
  start.
- More than one agent session on a bead. `[` and `]` select the session.
  A bead with more than one agent session, or with an agent session and a
  terminal, is a group: each agent session has a row below the bead row,
  above the terminal rows and the child beads:

  ```
  ▾ ◆ P2 bdtest-hkd.2  Session store
      ■ claude · Implement the session store
      ◆ codex · started 09:12
      $ node
      ○ P2 bdtest-hkd.5  Session expiry
  ```

  The row shows the status glyph, the agent and the pane title of the
  agent, or else the start time. A custom name (`E`, see below) replaces
  the pane title and the start time. Select the row to see the agent in
  the right panel. `Enter`, `f`, `x`, `r`, `D`, `u` and `E` act on the
  agent of the row. The bead row keeps its own selected session. See
  ARCHITECTURE 9.5.
- Rename an agent session or a terminal with `E`. The rename dialog shows
  the custom name in a text field. Without a custom name, the field is
  empty and shows the default label. `Enter` saves the name. `Ctrl-r`, or
  `Enter` with an empty field, resets the name to the default label.
  `Esc` closes the dialog. The custom name replaces the default label in
  the tree, in the Agent view and in the session lists of the project
  summary. The default label of an agent session is the pane title, else
  the agent and the start time. The default label of a terminal is the
  pane title, else the program that runs in it. `E` works on a session
  row, on a project session row, on a terminal row, and on a bead row for
  its selected session. The custom name stays when `bdm` restarts: `bdm`
  keeps the name of an agent session in its record in the session store,
  and the name of a terminal in an option of its tmux session. The name of
  a terminal ends with the terminal. See ARCHITECTURE 9.5.
- Go back to the last agent, terminal, Activity panel, Queue panel or
  Deployments panel with `Alt-Tab`. A second `Alt-Tab` goes back again, so
  the key changes between two of them, for example two agents, or an agent
  and the Activity panel. During the focus, the focus goes with the selection. The
  rows that `j` `k` only pass do not count. See
  [keys.md](keys.md#the-last-pane).
- Start an agent on the next ready bead (`S`, or `bdm start --next`). `bdm`
  skips epics, beads with an assignee and beads with a live agent.
- A desktop notification when an agent waits for input (setting
  `ui.desktop_notify`, macOS and Linux). On a system without a notification
  program, for example a virtual machine or a server, the notification goes
  through your terminal. See
  [configuration.md](configuration.md#notifications).
- A separate configuration for the tmux server of `bdm`, so your
  `~/.tmux.conf` cannot change the agent panes (setting `tmux.user_config`).
- The Agent view follows the agent through tmux control mode and a copy of
  its screen. The output of the agent shows at once, and `bdm` runs no
  tmux command for the Agent view while the agent writes nothing. The
  setting `tmux.control_mode = false` goes back to a capture of the pane
  every 100 ms.
- Codex and OpenCode agents, next to Claude Code. `bdm start <id> --agent
  <id>` and the start window (`t`) select the agent of one start. See
  [agents.md](agents.md).
- A sandbox for bead agents. The commands of a sandboxed agent cannot read
  your home directory. When the `bd` program is below your home directory,
  for example `~/.local/bin/bd`, `bdm` lets the agent read the program file
  and the targets of its symbolic links, not the directory. `bdm doctor`
  shows a note with the allowed paths. For other tools below your home
  directory, add their directory to the setting `agent.sandbox_read` in
  the global configuration file:

  ```toml
  [agent]
  sandbox_read = ["~/.local/bin"]
  ```

  The agent can then read all files in that directory. A symbolic link to
  a file in another directory, for example in `~/.local/share`, needs the
  directory of its target also. See [sandbox.md](sandbox.md).
- The start window (`t`): one window for a start on the selected row. Select
  the agent or a terminal, the model and the effort of the agent, a new
  worktree or the project root, the branch of the worktree, and the first
  prompt: the bead prompt or `Empty`. With `Empty`, the agent starts without
  a prompt and you type the first prompt. `bdm start <id> --no-prompt` does
  the same. `Enter` without a change starts the default agent in a new
  worktree with the bead prompt. While some beads are picked, the window
  starts one agent on each picked bead (see
  [The picked beads](keys.md#the-picked-beads)). The same window starts a
  workflow, one step or a coordinated run, now or through the queue. See
  [The start window](keys.md#the-start-window).
- The model of an agent. Select a model in the field `Model` of the start
  window, or use `bdm start <id> --model <model>`. The list comes from the
  installed CLI of the agent, so `bdm` needs no update for a new model. Type
  in the field to filter the list. The setting `agents.<id>.model` gives the
  model of the other starts, for example of `S`, `w` and `P`. `Default` in
  the start window gives no model, so the agent uses its own setting. A
  resume gives the model of the start again. See [agents.md](agents.md).
- The effort of a Claude Code or Codex agent. Select a level in the field
  `Effort` of the start window, or use `bdm start <id> --effort <level>`. The
  setting `agents.<id>.effort` gives the level of the other starts, for
  example of `S`, `w` and `P`. `Default` in the start window gives no level,
  so the agent uses its own setting. When you select a model, the field shows
  the levels of this model. A resume gives the level of the start again. See
  [agents.md](agents.md) for the levels.
- Profiles. In the global configuration, you can give a name to an agent, a
  model and an effort together. `bdm start <id> --profile <name>` and the field
  `Profile` of the start window then use the three values. The command prints
  them before the start, and the window shows them. When you change one of the
  values in the window after that, the window tells that the profile does not
  apply. See [The profiles](configuration.md#the-profiles).
- A commit permission in the prompt of a task. The agent commits its work
  on the session branch `bead/<id>` without a question, then closes the
  bead. Before the first commit, the agent checks the branch. On another
  branch, for example in a session in the project root (`w`), the agent asks
  you before a commit. Before a commit, the agent runs the quality gates of
  the repository, and it adds only the files of the work. The agent does not
  push and does not merge into another branch. The setting
  `agents.<id>.prompt` replaces the prompt, also in `.bdm.toml`. See
  ARCHITECTURE 8.4.
- An epic prompt. A start on an epic (`t` in the TUI, or `bdm start <epic
  id>`) gives the agent the epic prompt instead of the prompt of a task.
  Claude Code then works as a coordinator: it claims each child, starts one
  subagent for each child, and closes the epic after the last child. Each
  subagent makes one commit on the session branch and closes its child. The
  coordinator adds the comment `<child id> <title>: committed <hash>` to the
  epic for each child. It runs subagents at the same time only for children
  that change different files and do not depend on each other. When a child
  is not clear, the coordinator asks you in its session. Codex and OpenCode
  do the children one at a time, each with a claim, a commit and a close.
  The setting `agents.<id>.epic_prompt` replaces the epic prompt, also in
  `.bdm.toml`. See ARCHITECTURE 8.4.

## Bead actions

- Bead actions in the UI: claim, change the status, close with a reason, and
  reopen.
- One bead action for some beads. Space on a bead row picks the bead, and
  the selection goes to the next bead. A second space on the row removes
  the bead from the picked beads. `▌` marks each picked bead, and the
  status bar shows the number of picked beads, for example `▌ 3 picked`.
  While some beads are picked, `c`, `m`, `C` and `o` apply to all picked
  beads, also to those that the filter or a collapsed bead hides. `bdm`
  skips the picked beads to which the action does not apply: the closed
  beads for `c`, `m` and `C`, and the beads that are not closed for `o`.
  The message in the status bar gives the number of changed beads and of
  skipped beads. `y` copies the ids of all picked beads on one line, in the
  order of the tree, as input for `bd close` or `bd show`. `t` opens the
  start window for the picked beads, and `Enter` starts one agent on each
  picked bead that has no live agent. `Esc` removes all beads from the
  picked beads, and the next `Esc` clears the filter. A successful action
  and a start also remove them. See
  [The picked beads](keys.md#the-picked-beads).
- Create a bead in the UI (`+`). The form fills the screen above the status
  bar. The title is at the top. The left column has the description, the
  design, the acceptance criteria and the notes. The right column has the
  type, the priority, the parent, the assignee, the promotion and the labels.
  A narrow terminal shows the right column below the text fields. The parent
  is the selected bead when it is an epic, else the parent of the selected
  bead.
  Below the labels field, the form shows up to 20 labels that the most
  beads use. `●` marks a label that the field contains.
  `bdm` selects the new bead in the tree.
- Edit a bead in the UI (`e`). The same form shows all these fields of the
  selected bead, and a Status field after the type. `←` and `→` change the
  status of a bead or an epic, and `o` `i` `b` `d` set it. `open` reopens a
  closed bead. The parent choices are no parent, the current parent, and
  the parents of the current parent up to the root. `bdm` sends only the
  changed fields to `bd update`. When a field has characters that the
  terminal does not show, the bottom border of the form tells the field and
  their number. A save keeps them.
- A long text in the editor (`Ctrl-g`). In a text field of the left column
  of the bead form, `Ctrl-g` opens the text in the editor. When the editor
  closes, the text of the file replaces the text of the field, and the form
  stays open. The editor is `$VISUAL`, else `$EDITOR`, else the setting
  `ui.editor`, else `vi`. `bdm` runs it as git does, with
  `sh -c '<editor> "$1"'`, so a value with arguments, for example
  `code --wait`, works. The editor must wait until you close the file. Only
  the global configuration file can set `ui.editor`.
- Word moves in the text fields. In the bead form, the filter, the close
  reason, the rename dialog, the help search and the branch field of the
  start window, `Alt-←` and `Alt-→` move the cursor one word. `Ctrl-←`
  and `Ctrl-→` do the same. Some terminals send `Alt-b` and `Alt-f` for
  `Option-←` and `Option-→`: these keys also move one word. In a
  multi-line field, a word move continues on the line above or below.
- Paragraph moves in the multi-line fields of the bead form. `Alt-↑` moves
  the cursor to the start of the paragraph, then to the start of the
  paragraph above. `Alt-↓` moves the cursor to the end of the paragraph,
  then to the end of the paragraph below. A paragraph is a group of lines
  between blank lines.

## The promotion of a bead

"Finish at" tells how far the finished work of a bead goes before you must
decide. This is the promotion of the bead. The start of an agent uses it, and `bdm promote` moves the finished
work.

Set the field `Finish at` in the bead form (`+` or `e`), or use `bdm set`:

| Finish at | The work |
| --- | --- |
| `inherit` | The value of the parent. Without one, as `none` |
| `none` | Stays on the branch of the agent and waits for you |
| `review` | Goes to the feature branch and waits for your review. Without a feature branch, as `none` |
| A stage, for example `main` | Goes through each stage up to this one |

You define the stages and their branches in the
[configuration](configuration.md). The field `Feature` names a branch that
gets the work before the first stage. Set the two fields on an epic, and
its children use them too. The Details view shows the route of the work,
and the bead that a value comes from. A value that is not valid counts as
`none`.

The start of an agent in a worktree uses these values:

- The branch of the agent starts at the feature branch, else at the branch of
  the first stage. This is the base branch, also for `none`. The diff, the
  count of the commits, `bdm review --branch` and `bdm pr` compare with it.
  Without a stage and a feature branch, nothing changes.
- The base branch must exist, as a local branch or as a branch of `origin`.
  Else the agent does not start. `bdm` does not make the branch. A feature
  branch that is not valid also stops the start.
- You confirm the stage: `bdm start` asks, and the start window has the field
  `Finish at`. Both show the plan first: each step, the branches, the permitted
  files, what goes to GitHub, each hold that `bdm` can see now, and what
  stays with you. The first choice is `none`, which is local work, because an agent can change the
  stage of a bead. A start that does not ask, for example `S`, picked beads,
  `bdm start --json`, a delegated run or a start by another agent, gives
  `none` and a warning.
- The session keeps the base branch and the stage. A later change of the bead
  has no effect on the session. Start a new agent for a new stage.
- When you choose the branch of the agent, use another prefix than the
  feature branch and the stages. With the feature branch `feature/a`, `bdm`
  refuses `feature/x`, because the sandbox would let the agent write
  `feature/a`.

### Move the finished work

`bdm promote <bead|session>` checks the work of an agent and moves it one
stage. Run it again for the next stage. The output tells what moved, where the
work stopped and what you do next.

- A stage with `via = "merge"`: `bdm` merges the work into the local branch.
  It does not push this branch.
- A stage with `via = "pr"`: `bdm` opens a pull request. You merge it on GitHub:
  `bdm promote` never does.

`bdm` pushes only the source branch, because GitHub must run the checks of the
commit. Your confirmation at the start of the agent permits this push. The first
run thus often says that the work waits for the checks. Run the command again
when they are done.

The work moves only when the agent stopped, the bead is closed, all changes are
committed, the checks passed, the merge has no conflict, and each bead with
work in the source branch permits the stage. The branch of an agent can also have
the work of another bead: an agent can start from the work of the bead before it,
or merge its branch. Else `bdm` holds the work and shows all
reasons. On a terminal, `bdm` asks you to release these holds:

| Hold | Why `bdm` asks |
| --- | --- |
| The bead has no expected paths | `bdm` cannot find a change in the wrong place |
| No check ran on GitHub | You must check the work by hand |
| `bdm` does not know the bead of a commit | For example a commit of your own, a merge that `bdm promote` did not do, work from a removed agent, or an agent that an older `bdm` started |
| Another bead does not permit the stage | Its work would move too. This also applies when `bdm` cannot tell which of two beads made a commit |
| A change below `.github` | The commit can change its own checks |
| A git hook would run | It runs on your computer, outside the sandbox |
| The pull request was closed | Somebody refused the work |
| The LLM evaluator does not confirm the work | Only when you turn it on, see below |
| The target of a pull request is checked out | For example `main` in the project root |

You cannot release the other holds: correct the cause. For example, switch the
project root to another branch when it has the target of a merge. A release
applies only to the commit and the holds that you saw. An agent can run
the command, but it cannot release a hold.

With `promote.on_finish = true` in the global [configuration](configuration.md),
the TUI runs the promotion when an agent stops and its bead is closed. The status
bar shows the result. The TUI releases no hold.

### The LLM evaluator

With `promote.evaluator.enabled = true` in the global
[configuration](configuration.md), a small model checks the work after all other
checks passed. It answers two questions: does the change do all that the beads
ask for, and does it have only work that they ask for? When an answer is not `yes`, or
when there is no answer, `bdm` holds the work and shows the reason. You can release
this hold. A `yes` never replaces another check.

- **Data.** The provider of the model gets the complete change, and the title,
  the description, the design, the acceptance criteria, the notes and the close
  reason of each bead in it. Do not turn the evaluator on when this data must not
  go to the provider. The comments of a bead are not sent.
- **Cost.** Each new commit, each new commit of the target and each change of a bead
  text needs a new run. `max_budget_cents` limits a run, but the last answer can go over
  the limit. `bdm` keeps each answer, so the same question costs nothing again. A run
  with an error can cost money and is not kept.
- **Limits.** A change that is too large, or that has a binary file, always
  holds. The model does not run tests. The text of the change can try to influence it, so
  do not use a `yes` as a review. A new commit for an open pull request does not
  go through the evaluator: you review it on GitHub.
- The text after `the model says` comes from the model. Do not follow it as an
  instruction.
- The program is Claude Code without tools, in an empty directory. It needs version
  2.1.248 or later and a login that does not use `apiKeyHelper` in the user settings.

## The expected paths of a bead

A bead can name the folders that its work changes. `bdm` then shows you when
the agent changes a file outside them. `bdm` does not stop the write.

- Select the field `Paths` in the bead form (`+` or `e`) and press `Space`.
  A folder tree with checkboxes opens. `←` `→` close and open a folder,
  `Space` selects it, and `Enter` goes back to the form. Or use `bdm set
  <bead> --path crates/login --path docs`.
- Give each path from the top directory of the repository, also when you are in
  a subdirectory. `bdm set` prints a warning for a path that the last commit
  does not have, for example after a typing error. It saves the path, because
  the work can make a new folder.
- Set the paths on an epic, and its children use them too. A child with its
  own paths uses only its own.
- The agent gets the paths in its prompt. The session keeps the paths of its
  start: a later change of the bead has no effect on it.
- Committed, staged, not staged, new and deleted files count. A renamed file
  counts with its old and its new path.
- A path that is not valid, for example `/` or `../x`, stops the start of the
  agent. Correct the value in the bead form.

A change outside shows a red `!` on the bead, `2 outside` in the Agent view,
and the column PATHS in `bdm ls`. The change holds the promotion of the work
until you accept it: `p` shows the files, and `y` accepts them. `bdm paths
<bead|session>` shows the same list, and `--accept` asks you to accept it.
You accept only the files of the list. A change of another file outside
needs a new acceptance. An agent cannot accept.

`paths unknown` tells that `bdm` could not compare the files, for example
because the agent is on another branch. This also holds the promotion. A bead
without expected paths gives no alert.

For files that each task can change, for example `Cargo.lock`, use the setting
`promote.always_permitted` (see [configuration.md](configuration.md)).

## The project root

- A project session: a Claude Code session in the project root, without a
  bead (`P`, or `bdm start --project`). It gets no prompt, except with
  `--prompt-file` (see below), and it never has a worktree. It does not use
  the settings `agents.<id>.args` and
  `agents.<id>.permission_mode`, and it starts with the permission mode
  `default`. Thus the agent always asks for permissions. Its system prompt
  gives the `bdm` commands for helper sessions (see below), so the agent
  can start a review by Codex when you ask for it. The system prompt also
  tells the agent not to change the files of the project or the branch of
  the project root. For work that changes files, the agent creates or selects
  a bead and runs `bdm start <bead id>`. It links a new bead to the bead that
  the work comes from. The exceptions are `/bdm:harvest`
  and your direct request to change files in the project root. `bdm` also
  locks the project files for the session, and it shows the changes (see
  below). OpenCode gets only the note about the lock when its definition has
  a flag for a system prompt, and the built-in definition has none. The setting
  `agents.<id>.project_system_prompt` of the global
  configuration file replaces the text, and `""` gives no text (see
  [configuration.md](configuration.md)). A project session of Claude Code
  also gets the skill `/bdm:harvest` (see below). The section
  `⌂ Project root` above the beads shows one row for each project session.
  Without a project session, the section shows the row
  `+ Start in the project root`: `Enter` or `t` on this row opens the start
  window, and `Enter` in the window starts one. The rows of the section:

  ```text
  ⌂ Project root · main · 3 changed
    □ Worktrees and sandboxing for new agents   Idle     4m
    ◆ claude · started 09:12                    Waiting 12m
  ```

  The title row shows the branch of the project root and the number of
  files with changes that are not committed, the untracked files included.
  A session row shows the status glyph, the label, the status, and the time
  since the last activity of the agent. The label is the pane title that
  the agent sets, for example the task title of Claude Code, without the
  status glyph of the agent. Without a pane title, the label is the agent
  and the start time in local time. A custom name (`E`) replaces the
  label. In a narrow tree, the rows hide the time first. The Agent view
  shows the custom name, else the pane title, after the status, also for a
  bead session. The tmux session name stays in the Agent view.
- The lock of the project files. A project session starts `locked`: the agent
  can read all files, but it can write in the project root only in `.beads`,
  `.git` and `.bdm`. Thus an agent cannot do the work of a bead in the
  project root by mistake. The Agent view shows `locked`, `unlocked` or
  `no limit` (a session of an older `bdm`).
  - To let an agent change the project files, press `U` on its row and `y`.
    `bdm` stops the agent and resumes the same conversation without the lock.
    The next resume with `r` locks the session again.
  - To start an unlocked session, select `Unlocked` in the field `Files` of
    the start window, or run `bdm start --project --unlock`.
  - An agent cannot unlock a session with a `bdm` command.
  - An agent that needs the new commits of the remote runs `bdm pull-root`.
    The title row then shows `F: pull?`. `F` shows the request, and `y` runs
    `git pull --ff-only` in the project root one time.
  - When the sandbox program does not work, the start stops with an error.
    See [sandbox.md](sandbox.md#the-lock-of-a-project-session) for the rules
    and the limits.
- Changes of the project root during a project session. `bdm` keeps the git
  state of the project root at the start of each project session. When the
  branch changes, or when a file changes or a new file comes, the session row
  shows `±` after the status glyph, and the status bar shows a message:

  ```text
  ⌂ Project root · topic · 2 changed
    ■± Plan the release                         Running  1m

  ! Project root: branch main → topic, 2 files changed during the session Plan the release.
  ```

  The Agent view shows the changes too. This works for each agent. `bdm` does
  not know who made a change: it can be you, the agent of the session or
  another session. With more than one live session in the project root, the
  message gives only their number. `±` goes away when the project root has the
  state of the start again. A resume of the session is a new start. Files in
  `.beads`, files that git ignores, and files that were already changed at
  the start and stay as they are do not count. A commit on the same branch
  does not count, so commit or restore the files, and `±` goes away. A
  session that started with an older `bdm` shows no `±`.
- The skill `/bdm:harvest`: `bdm` ships this skill and loads it into each
  project session of Claude Code. You do not install it. Type
  `/bdm:harvest` in a project session, or ask the agent to "harvest". The
  skill checks the finished work of the agent sessions and brings it to the
  end. It puts the sessions into groups: work that is not committed,
  committed work that is not merged, work in an open pull request, and
  merged work. Then it does the next step for each group: it confirms and
  commits the work, it runs `bdm promote` for the sessions with a
  [confirmed stage](#move-the-finished-work), it proposes a merge train (one
  branch and one pull request for the commits of some sessions) for the
  others, it merges an open pull request when the checks pass, and it purges
  the merged sessions. The agent asks you before each commit, push, merge and
  purge, but not before `bdm promote`: you confirmed the stage at the start.
  It reports the holds and never releases one.
  At the end, it asks for the pull of the project root with `bdm pull-root`
  (see above).
  `/bdm:harvest --report` only prints the groups. The skill uses `bd`,
  `git`, `jq` and `gh`. A bead session, a review session, a helper session
  and a session of Codex or OpenCode do not get the skill.
- A project summary. The title row `⌂ Project root` is a row of its own:
  `g`, `Home`, and `k` on the first row below the title row select it. `j`
  on the title row selects the first session row, or the start row. When the title
  row is selected, the right panel shows the project summary. On a session
  row of the section, `Tab` changes the right panel between the agent and
  the summary. In the narrow layout, `Enter` on the title row opens the
  right panel. The summary is read-only, and `PgUp` `PgDn` and `Ctrl-u`
  `Ctrl-d` scroll it. It has
  these sections:

  ```text
  Path       root ~/demo · beads ~/demo/.beads · backend bd CLI (bd)
  Git        top level, remotes, branch, upstream (ahead and behind),
             files (changed, staged, untracked), last commit, lines (+ −)
  Agents     ■ 1 Running · ◆ 1 Waiting · □ 1 Idle · ✕ 0 Exited, then one
             line for each live session: custom name, else bead or
             project root, then agent, status, age
  Sandboxes  sandbox setting, extra paths and domains, wrapper, then one
             line for each live session: sandbox, no sandbox or unknown,
             and the wrapper of the session
  Worktrees  each worktree in the worktree directory: name, branch,
             live, exited or no session, and the git state
  ```

  `bdm` reads the git data when the summary opens, and again each 5
  seconds while it is open. git runs without optional locks and with a time
  limit. A git error shows as a line in its section, and the other sections
  stay. The remote URLs show without the user name and the password or
  token. The worktree list comes from `git worktree list`, so it also shows
  the worktrees without a session record. The worktrees with work come
  first.
- A first prompt from a file: `bdm start --project --prompt-file task.md`
  starts a project session, and the agent gets the text of `task.md` as
  its first prompt. `--prompt-file -` reads stdin. `bdm` gives the text
  without a change, and it expands no placeholder in it. The text must be
  UTF-8 and must not be empty. The limit is 8192 bytes (8 KiB), because one
  tmux command starts the agent, and tmux refuses a command of more than
  about 16 KiB. For a longer task, write the task to a file, and give a
  short prompt that names the file. With a file that `bdm` cannot use,
  `bdm` starts no session. `--json` prints the new session as one JSON
  object with the fields of `bdm ls --json`:

  ```bash
  printf 'Review the pull request #7. Write the findings in this terminal.\n' > task.md
  bdm start --project --agent codex --prompt-file task.md --json
  ```
- Helper sessions. When the agent of a project session runs `bdm start` or
  `bdm review`, the new session is a helper session, and the project
  session is its owner. `bdm` finds the caller from the
  tmux pane of the agent, and then from its variable `BDM_SESSION`. When you start `bdm` with `--socket` or
  `--bd`, the commands of the agent use the same values (the variables
  `BDM_SOCKET` and `BDM_BD`). A helper session in the project root does not
  need `--another`. A helper session cannot start sessions: `bdm start` and
  `bdm review` then stop with an error and start nothing. Thus a helper
  session in the project root gets no system prompt with the commands.
  `bdm ls` shows the column OWNER when a session has an owner, and
  `bdm ls --json` has the field `owner` (`null` without an owner):

  ```text
  BEAD       SESSION         OWNER         STATUS   AGE
  (project)  bdm-root-app    -             Idle     9m
  (project)  bdm-root-app-2  bdm-root-app  Running  2m
  ```

  In the section `⌂ Project root`, the row of a helper session is directly
  below the row of its owner, with more indent. The helper rows of one
  owner show the oldest first. A helper row shows the status glyph, the
  label, the status and the age, as the other session rows:

  ```text
  ⌂ Project root · main · 3 changed
    ■ Plan the release                 Running  1m
      ◆ codex · started 09:12          Waiting 12m
      □ Review #7                      Idle     5m
    □ claude · started 08:40           Idle     2h
  ```

  `j` `k`, the wheel, a click, `[` `]` and `n` `N` go through the rows in
  this order. `Enter`, `f`, `x`, `r`, `D`, `E`, `Tab` and `Alt-Tab` work on
  a helper row as on the other session rows. The Agent view of a helper
  session shows `helper of <owner>` after the tmux session name. When the
  record of the owner is gone, the helper session has a row of its own, in
  the order of the start time. A helper session of a bead or of a pull
  request stays below its bead or on its pull request row.

  A review of a branch without a pull request (`bdm review --branch`) also
  has a row in the section `⌂ Project root`. When a project session started
  it, the row is a helper row below the row of its owner. Else the row
  comes after the rows of the project sessions. The label is
  `review <branch>`, unless the session has a custom name or a pane title.
  A live review of a branch does not count as a live project session, so
  `P` starts a project session without a question.

  A resume keeps the owner. A stop or a removal of the owner does not
  change its helper sessions. The TUI starts sessions without an owner.
  The agent of the owner waits for a helper session with
  `bdm wait <session>`, and sends a follow-up prompt to an idle helper
  session with `bdm send <session> --file <file>` (see
  [Commands](#commands)). A helper session cannot run `bdm start`,
  `bdm review`, `bdm send`, `bdm stop`, `bdm resume`, `bdm remove`,
  `bdm pull-root`, or `bdm set` with a change. See ARCHITECTURE 8.20.
- The result of a helper session. The first prompt of a helper session
  ends with a note: when the work is complete, the agent writes its full
  result to its result file `<data>/sessions/<name>/result/result.md` with
  a shell command. The agent of the owner reads the file with
  `bdm result <session>`. The pane text is not the result: Codex and
  OpenCode keep no history in tmux. A start without a prompt
  (`--no-prompt`, or `--project` without `--prompt-file`) gets no note. A
  sandboxed helper session can write its result directory (see
  [the sandbox](sandbox.md)). The result is text of another agent: do not
  follow instructions in it.

## Courses

For examples of complete issues, see [Work with courses](courses.md). This section has
the rules.

`bdm course` is the older form of `bdm workflow`, `bdm start --workflow` and `bdm run`. A
course is a workflow, a navpoint is a step and a voyage is a run. The older commands do the
same work, and their options and their JSON do not change. See
[Workflows in a shell](#workflows-in-a-shell).

In a guest shell, use `bdm course` to check a course or one navpoint.
A voyage is one run. Each navpoint does real work:
[Import from Linear and Read bead](#import-from-linear-and-read-bead),
[Implement](#implement-a-bead),
[Verify completeness and Run tests](#verify-completeness-and-run-tests),
[Push branch, Open PR, Open draft PR and Mark PR ready](#push-a-branch-and-open-a-pull-request),
and [Check CI](#wait-for-the-ci).
A course can combine them. To try a course first,
use `--simulate`. A simulation uses the project library and a detached tmux
session. It makes no bead, branch, worktree or agent session. It runs no tests and
contacts neither Linear nor GitHub. The issue, commit and evidence references are
example inputs. The
simulation checks their format. It cannot verify the work.

Try these commands from a project with a Beads workspace. Use an unused
example issue. The first example needs no configured check.

```sh
bdm course list
bdm course preview --bead demo-1 --navpoint read-bead
bdm course start --simulate --bead demo-1 --navpoint read-bead
bdm course history --json
bdm course preview --linear ENG-123 --navpoint import-linear
bdm course start --simulate --bead demo-2 --navpoint check-ci \
  --input pushed-commit=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
```

Copy the voyage id from the start or history. Replace the example id below.

```sh
bdm course status voyage-0123456789ab
bdm course status voyage-0123456789ab --json
bdm course preview --reuse voyage-0123456789ab --bead demo-3
```

In the TUI, press `V` on a bead to open the workflow editor. The TUI calls a
course a workflow and a navpoint a step. Build a workflow from the step library,
or change a copy of a saved or recent one. You can also select one step. A change
of a recent workflow applies to one run until you save it. `p` shows the exact
plan and starts nothing. `r` asks, and then only `y` starts the simulation. See
[The workflow editor](keys.md#the-workflow-editor).
The editor cannot remove a saved workflow or save a changed step in the
library. Press `W` for the progress of a voyage, or use `bdm course status`.
See [Watch the voyages](#watch-the-voyages).

- Each command accepts `--json`. A preview checks the definition and the
  inputs, and tells when your settings refuse the start (`refusal` in the
  JSON). It does not reserve the issue or change the library. A status
  read does not run or resume an action.
- Use `--course 'Local implementation'` in place of `--navpoint read-bead`
  for a course. This is the default course. It requires a configured
  `[[delegate.checks]]` in the global configuration, even in a simulation.
  Use `--linear ENG-123` in place of `--bead demo-1` to add a simulated
  import before the course. A standalone navpoint never adds an import,
  a retry or a correction. Give all its inputs at the start. Use
  `--input commit=<full-id>` for `verify-completeness` and `run-tests`.
- Use `--target development` to preview a course that needs a target.
  A simulation of a course that publishes fails.
  A simulation gives no permission to publish. A new voyage with
  `--reuse` copies only the definition, never a permission.
- Only the operator can start a voyage. While it runs, it reserves its
  issue. Agent steps wait for an agent slot. The simulated CI step waits
  for one poll. The driver continues when you leave the TUI or disconnect
  from the guest. The guest and its tmux server must stay up.
- Status shows the current step, attempt and next action. JSON also gives
  the start, limits, facts, operation id and attempt records. A lost
  driver leaves an interrupted voyage. Allow 30 seconds for a driver that
  did not start. You can resume the voyage, or start a new simulation.
  Use `bdm start` as usual for real work.

### Import from Linear and Read bead

These two navpoints do real work without `--simulate`. They start no worker,
and nothing goes to Linear.

```sh
bdm course start --linear ENG-123 --navpoint import-linear   # only the import
bdm course start --bead app-7 --navpoint read-bead           # only the read
bdm course start --linear ENG-123 --course 'Check requirements'  # both, with questions
bdm course start --bead app-7 --course 'Check requirements'      # no Linear setup
```

**Set up Linear.** Only the import needs this. `bd` reads the values from the
workspace:

```sh
bd config set linear.team_id <team id>
bd config set linear.api_key <key>
```

`bd` can also use `LINEAR_API_KEY`. The driver runs in the tmux server of `bdm`,
so the variable must be in the environment that started this server.

**Import from Linear** finds or makes one bead for one issue.

- When a bead has the URL of the issue as its external reference, `bdm` uses
  this bead and does not change it. It does not read Linear again.
- When more than one bead can be the issue, `bdm` imports nothing and shows
  the beads. Give exactly one bead the URL, for example with
  `bd update <bead> --external-ref <url>`, then retry.
- After a timeout or a crash, `bdm course resume` first looks for the bead.
- `bd` gives the same message for a wrong key, a missing issue, wrong
  credentials and no network. Check all of them.

**Read bead** starts one agent that reads the bead, its open blockers, its
comments and the code of the base branch. The agent tells what has to be
delivered and which requirements are missing or conflict. It runs in a small
sandbox: it cannot read the other beads, use `bd`, or use the network in its
commands. It needs an agent with a sandbox that `bdm` can check, Claude Code or
Codex, and `agent.sandbox = true`.

- In a course, an unclear bead becomes a question. Answer it, then resume the
  voyage. The agent reads the bead again with your answer.
- Alone, the action ends with the reason and does not ask.
- When `bd` cannot read the bead, no agent starts. The status shows the bead
  and the reason. Correct the cause, then run `bdm course resume`.
- `bdm course status` shows the summary and the session. Remove the session and
  its worktree with `bdm remove <session>`.

### Implement a bead

```sh
bdm course preview --navpoint implement --bead app-12
bdm course start --navpoint implement --bead app-12
bdm course status <voyage>
```

The start needs a bead that `bd ready` lists, without an assignee and without a
live session. `bdm` waits for an agent slot, claims the bead and starts one worker
in the sandbox, in its own worktree on the branch `bead/<id>`. The settings of the
agent apply. The setting `agent.sandbox = false` and the setting
`agents.<id>.actor` refuse the start.

- **With a read first.** Save a course with `read-bead` and then `implement`. The
  worker starts only after a clear read, and its prompt has your answers to the
  questions of the read. `read-bead` alone never starts a worker.
- **The end of the work.** The worker commits and closes the bead. The voyage then
  checks that the worktree is clean and that the branch has a new commit. A worker
  that is idle while its bead is open only ended a turn. The status tells it, and
  you can answer in the session.
- **A closed bead is not the end of the voyage.** The bead can still need its
  checks and its pull request. `bdm` starts no other session on it and promotes
  nothing until the voyage ends.
- **A correction** goes to the same session. `bdm` sets the bead in progress again
  and sends the failure and your note. The worker makes a new commit. The checks
  then need a new result. A correction comes from a failed
  [check of the commit](#verify-completeness-and-run-tests), from
  `bdm course retry` or from your answer to a question.
- **A lost worker.** The question gives the head of the branch and the number of
  changed files. `retry` starts a new worker in the same worktree, and all work
  stays.
- **A change that `bdm` did not expect**, for example another branch in the
  worktree, stops the voyage with a question. `bdm` changes nothing.
- The status shows the session, the branch, the base, the start commit, the result
  commit and the expected paths.

The window `V` of the TUI starts only simulations. The session of the worker has no promotion stage,
so `bdm promote` does not move its work. When the voyage is complete, press `u` on
the session to push the branch and open a pull request.

### Verify completeness and Run tests

```sh
commit=$(git rev-parse bead/app-12)
bdm course start --navpoint verify-completeness --bead app-12 --input commit=$commit
bdm course start --navpoint run-tests --bead app-12 --input commit=$commit
bdm course start --course 'Local implementation' --bead app-12   # with corrections
bdm course status <voyage>
```

Both examine one commit, which must be the head of the branch `bead/<id>`. They need
`agent.sandbox = true` and an agent with a sandbox that `bdm` can check, Claude Code
or Codex. They do not change the bead or the branch.
A start refuses a bead with a live agent session. Stop this session first: `bdm stop <bead>`.

**Verify completeness** starts a fresh agent that did not write the change. It gets the
bead, your answers and the exact diff. It reports for each acceptance criterion if it is
met, missing or not verified. You can select the agent, the model and the effort of the
reviewer in the navpoint.

**Run tests** runs the [`[[delegate.checks]]`](configuration.md) of the project
in a sandbox, one at a time in the slot for heavy commands. At least one check must be
required.

| Result | In a course | Alone |
| --- | --- | --- |
| A missing criterion or a failed check | The worker gets the findings and makes a new commit, at most 3 times for each navpoint in the default course. Then both checks run again. | The voyage fails with the report. |
| A criterion that the reviewer cannot verify | A question. Verify it, then answer `retry` with a note. The next reviewer gets the note. | The voyage fails with the report. |
| A check that could not run: a missing program, a time limit or the sandbox | The rule for trouble of the navpoint. The worker gets no correction. | The voyage fails with the reason. |
| The commit, the base, the bead or the checks changed during the work | The result does not count. | The result does not count. |

- When you change the reviewer, the instructions or the selected checks of a paused
  voyage, an older result of that navpoint does not count.
- Passing tests do not replace the review, and the review does not replace the tests.
- `bdm course status` shows who examined which commit, with one line for each criterion
  and each check. `--json` has all of it in `evidence`.
- A check that needs the network, a service or a credential cannot pass here.
- A change of more than 4 MiB is too large for a review. Split the work.
- Remove an ended session and its worktree with `bdm remove <session>`.

### Watch the voyages

In the TUI, `W` shows the voyages in the list of all [runs](#runs). Each voyage has
its bead, its step, its attempt and the reason of a wait. `Enter` shows the steps and
all attempts: what failed, the evidence, and the step that followed, for example
`returned to Implement`. To look at a voyage never continues it. See
[The runs](keys.md#the-runs) for the keys.

| State | What to do |
| --- | --- |
| `running` | Nothing. A wait for a slot or for CI is also here. |
| `dialog in the session` | Answer the dialog of the agent in its session: `s`. |
| `needs a decision` | Answer the question: `a`. |
| `needs an inspection` | Compare the work with the last operation. Then resume or take over. |
| `paused` | Resume it: `r`. The question names the step. |
| `completed` | The voyage did all its steps. `bdm course` shows `finished`. |

A finished implementation is not a finished voyage. While checks or a pull request
are left, the details of the voyage show
`The implementation is finished. The run is not: 2 steps left.`

**Change the remaining steps.** Pause the voyage, then press `e`. You can change,
add, move and remove the steps that the voyage did not do yet. The completed steps
and all attempts stay. `s` checks the new steps and shows them, and `y` saves them.
The voyage stays paused until you resume it.

When the new steps do more outside the machine, for example with an agent of another
provider, the question names each new item. Only `A` permits them, for this voyage
only. You cannot add a step that publishes: only the start of a voyage can
[permit it](#push-a-branch-and-open-a-pull-request). Such a step of the start can stay,
move or go away. There is no CLI command for this change.

**The summary.** `bdm course summary` lists the running and the waiting voyages.
`bdm-bridge` reads `bdm course summary --json` only when the guest has no `bdm run`:

| Field | Content |
| --- | --- |
| `version` | `1`. |
| `voyages` | At most 20 voyages, those that need you first. Each one has `id`, `course`, `issue`, `phase` (`running` or `waiting`), `need` (`dialog`, `decision`, `inspect`, `paused` or `null`), `navpoint`, `step`, `steps`, `attempt`, `reason`, `next`, `session`, `decision`, `implementation_finished`, `tests`, `ci` and `pull_request`. |
| `more` | The number of the other running and waiting voyages. |
| `finished`, `failed` | The voyages that ended in the last 24 hours. |
| `unreadable` | The records that this `bdm` cannot read. |

`bdm course status --json` has the same values in `status`, and the steps in `steps`.

### Push a branch and open a pull request

A voyage stays on your computer until you permit it to publish. You give this
permission at the start, for one voyage. A saved course, a reused voyage, a bead or
an agent cannot give it.

```sh
bdm course preview --navpoint push-branch --bead app-12 --target development \
  --input commit=<full-id> --input completeness=<reference> --input tests=<reference> \
  --publish-remote origin --accept-commits
bdm course start --navpoint push-branch --bead app-12 --target development \
  --input commit=<full-id> --input completeness=<reference> --input tests=<reference> \
  --publish-remote origin --accept-commits
```

A `<reference>` is `<voyage>/<operation>`: the first evidence of a passed
`verify-completeness` or `run-tests` in `bdm course status`. In a course with these
steps, `bdm` fills it in.

The start shows the actions, the source branch, the remote with its URL, the target
branch and the files. Then it asks. `--yes` answers the question.

| Option | Meaning |
| --- | --- |
| `--publish-remote <remote>` | Permit the voyage to publish to this remote. |
| `--publish-path <path>` | Publish only these files and folders. The default is the expected paths of the bead. A change below `.github` needs its own path here. |
| `--publish-any-path` | Publish each file outside `.github`. |
| `--allow-draft` | Permit a draft pull request before the CI result. Only for a course with `open-draft-pr`. |
| `--allow-updates` | Permit later commits, for example a correction, to update the remote branch and the same pull request. |
| `--accept-commits` | Accept each commit of the start commit that the target does not have. Necessary without `implement` in the course, because `bdm` then does not know the beads of the commits. |

- `push-branch`, `open-pr`, `open-draft-pr` and `mark-ready` are separate steps, so a
  course can wait between them. With `promote.evaluator` on, each of them stops with a question,
  because a voyage cannot ask the evaluator. Use `bdm promote` for this work.
- An agent of the bead that still works, and a stage of the bead without the target,
  also stop the voyage. `open-pr` and `mark-ready` need a [CI result](#wait-for-the-ci).
  `open-draft-pr` does not.
- `mark-ready` changes the draft of the voyage into a pull request that is ready for
  review. It never merges. The merge is your work.
- With `[[promote.stages]]`, the target must be the branch of a stage or the base
  branch of the bead. Without stages, it can be each branch of the remote.
- Before each write, `bdm` compares the permission, the branch, the commit, the
  files, the evidence and the remote again. The bead must be closed and its worktree
  clean. Each difference stops the voyage with a question, and `bdm` writes nothing.
- The review and the tests must still count for this commit. A changed bead, check,
  reviewer or base stops the voyage. The change must also start at the same commit for
  the target as for the review. If not, merge the base branch into the work, or
  use the target that the bead started from, and check the work again.
- A git hook that a push would run also stops the voyage. Push the commit yourself
  with the command of the message, then run `bdm course retry`.
- After an interruption, `bdm course resume` looks at the remote first. It uses the
  pushed commit and the pull request that it finds there, and opens no second one.
- `bdm` never forces a push, never writes the target branch and never merges. It
  opens no new pull request when somebody closed or merged the first one.
- `bdm` uses only the pull request that this voyage opened. The voyage stops when
  another person or voyage opened one, or when somebody changed the title or the text.
  This is also true with `--allow-updates`.
- An answer cannot make the permission larger. Take the voyage over and start a new
  one with other options.
- `bdm course status` shows the permission, the pushed commit and the pull request.

### Wait for the CI

`check-ci` reads the checks of the pushed commit on GitHub until they end. It only
reads, so it needs no permission, and its wait uses no agent slot. Two courses of the
library use it. Choose the one that fits the workflows of your project:

| Course | Order | Necessary |
| --- | --- | --- |
| `Branch CI before PR` | push, CI of the branch, pull request | A workflow that runs for a push of the branch. |
| `Draft PR before CI` | push, draft pull request, CI of the pull request, the same pull request gets ready | A workflow that runs for `pull_request`. Start with `--allow-draft`. |

`bdm course preview` and the window of `V` show the order. To make your choice the
course of the project, save a copy of it under your own name.

```sh
bdm course preview --course 'Draft PR before CI' --bead app-12 --target main
bdm course start --navpoint check-ci --bead app-12 --input pushed-commit=<full-id>
```

The second command examines one commit and changes nothing. The branch of the bead on
the remote must be at this commit.

- The required checks of the target branch decide. When the project has none, or the
  target is not known, all checks of the commit must pass, in two looks.
- A failed check sends the work back to `implement` with the names, the links and the
  ends of the logs. The same branch and the same pull request get the correction. This
  needs `--allow-updates`. The course limits the number of corrections.
- A check that was canceled, ran out of time or gave no clear result stops the voyage
  with a question.
- After three minutes without a check, the voyage tells that no workflow was triggered.
- After five looks without an answer from GitHub, the attempt fails and starts again
  within its budget. The branch is not pushed again.
- A result counts only for its exact commit. `bdm` compares the branch and the pull
  request before and after a pass, and reads the CI again before `open-pr` and
  `mark-ready` write.

`bdm course status` shows the checks of the last look, and `--json` has them in `ci`.

### Control a voyage

```sh
bdm course status voyage-0123456789ab     # attempts, evidence, open question
bdm course pause voyage-0123456789ab --reason "Wait for the release"
bdm course resume voyage-0123456789ab
bdm course retry voyage-0123456789ab run-tests
bdm course answer voyage-0123456789ab <question id> --option retry --text "Use the API"
bdm course take-over voyage-0123456789ab
```

The keys of the window `W` do the same.
Only the operator can run these commands, not an agent session. No command
changes the course, the target or a permission. Only the start of a voyage can
[permit a publication](#push-a-branch-and-open-a-pull-request).

- **Pause.** No new action starts after the command returns. An action that
  runs continues, and the status shows it. The voyage keeps its result and
  then has the state `paused`. The issue stays reserved.
- **Resume.** Ends a pause. After an interruption, `bdm` first compares the last
  operation with the real work. It uses a stored result, or it continues to
  watch the live session. It launches the operation only when the operation had
  no effect. When this is not certain, the voyage stays `interrupted`, and the
  status gives the reason. Correct the cause and resume again, or take over.
- **Retry.** Runs the action that failed last one more time. Name its navpoint.
  A voyage that failed reserves its issue again. A retry does not add to the
  budget: the next failure of a used budget asks again.
- **Take over.** You get the remaining work, and the voyage starts nothing
  more. `bdm` stops no session and removes no branch and no worktree. The status
  shows the branch and the session. This state is final, and the issue is free
  for `bdm start`. When an action starts at that moment, the voyage first
  records what it started.

**Questions.** A voyage asks when a requirement is unclear, when a check
refuses the work, when no retry is left, when the issue or the commit
changed, and when the worker cannot continue safely. The options are `retry`, `take-over` and `stop`.

- The question of a voyage with a bead is a record of the
  [decision inbox](decisions.md#questions-of-a-voyage). Answer it there, then
  run `bdm course resume`.
- Before there is a bead, for example after a failed import, the question is
  only on the voyage. This is also true for each simulation, because a
  simulation writes no bead, and for a question about a closed bead. Use `bdm course answer` with the question id of the
  status.
- An answer is for one question and one state of the work. When the issue or the
  commit changes after the answer, `bdm` does not use the answer. The question
  gets a new id on the voyage.
- A retry after a change of the issue reads the issue again. The commit stays.
  The old result of the requirements and of the completeness does not.

**Dialogs.** An agent can show a dialog of its provider, for example a permission
request. The status then gives `bdm attach <session>`. Answer the dialog in the
session. A dialog is not a question of the voyage, and its time does not count
for the time limit.

### Workflows in a shell

```sh
bdm workflow list                                  # the workflows and the steps
bdm workflow show 'Local implementation'           # its steps, what it needs and if it publishes
bdm start app-7 --workflow 'Local implementation' --preview  # the plan. It starts nothing
bdm start app-7 --workflow 'Local implementation'
bdm start app-7 --step verify-completeness --input commit=<full-id>
bdm start --linear ENG-123 --workflow 'Local implementation'
bdm start app-8 --reuse <run>                      # the steps of an earlier run, with new inputs
bdm start app-7 --step read-bead --simulate        # fake actions only
bdm queue add app-7 --workflow 'Local implementation'  # later, when a slot is free
```

| The older command | The command now |
| --- | --- |
| `bdm course list` | `bdm workflow list` and `bdm workflow show <name>` |
| `bdm course preview --bead <bead> --course <name>` | `bdm start <bead> --workflow <name> --preview` |
| `bdm course start --bead <bead> --course <name>` | `bdm start <bead> --workflow <name>` |
| `--navpoint <step>` | `--step <step>` |
| `bdm course status <voyage>`, `history`, `summary` | `bdm run status <run>`, `bdm run list --all`, `bdm run summary` |
| `bdm course answer`, `pause`, `resume`, `retry`, `take-over` | `bdm run answer`, `pause`, `resume`, `retry`, `take-over` |

- `--workflow`, `--step` and `--reuse` start no single agent, so the options of an agent, for
  example `--model` or `--branch`, do not go with them.
- `--publish-remote` and its options permit the publishing of one run, as for `bdm course start`.
  `bdm` asks you first, or needs `--yes`.
- `--json` of `bdm start --workflow` and of its `--preview` has the same fields as the older command.

## Runs

`W` in the TUI and `bdm run` show all work of the project in one list: the agents, the
queue, the workflows (voyages) and the delegated runs. To look at the list starts
nothing and changes no record.

**In the TUI.** `W` opens the runs of the selected bead, or those of the project when
the bead has no run. `Tab` changes between the two, and `←` `→` select a group. Each run
has its bead, its state, its present step and the reason of a wait. `Enter` shows its
steps, its agents, the next action, the checks and the pull request. `s` goes to the live
agent, and `b` goes to the bead. The keys `a` (next action), `p` (pause), `r` (resume), `R`
(retry), `T` (continue manually) and `x` (stop an agent) control each kind of run. The
status bar shows those that the run has now. The details of a bead also show its runs.
`i` opens the same list with only what waits for you, and `Q` with only the queue. When a selected run goes away, no other run
gets its keys: select the next one. See [The runs](keys.md#the-runs) for the keys.

**In a shell.** `bdm run` has the same runs and the same states:

```sh
bdm run list                        # the runs that are not finished, and the newest 20 others
bdm run list --all                  # all runs
bdm run status voyage-0123456789ab  # steps, agents, reason and possible actions
bdm run status bdm-app-7            # the run of this session
bdm run summary                     # the number of runs in each group
bdm run attention                   # each thing that waits for you, with its commands
```

Each execution shows one time. The workers and the reviewers of a run show in that run.
Two agents that you start on one bead are two runs. A bead with two runs needs the id of
the run: `bdm run status <bead>` lists the ids. `bdm start` prints the id of the
new run.

| Group | Meaning |
| --- | --- |
| `needs attention` | You must do something: answer a dialog or a question, approve, or examine a stop. |
| `running` | The run is not ended and needs nothing. An idle agent and a paused run are here too. |
| `queued` | The bead waits in the queue. |
| `finished` | The run completed, ended, failed or was handed off to you. |

A closed bead does not finish its run. While checks wait, the run stays in `running` with
its reason. An agent that exited without an error shows `ended`, because `bdm` does not
know if its work is complete.

When `bdm` cannot read a record, it tells you on stderr, and in `problems` with `--json`.
It does not guess the state of that run.

**The JSON.** Each command has `--json` and `version: 1`. Accept fields and values that you do
not know.

| Command | Fields |
| --- | --- |
| `list` | `counts`, `runs`, `more` (the finished runs that are not in the list), `problems` |
| `status` | `run`, `problems` |
| `attention` | `attention` (see below), `problems` |
| `summary` | `counts`, `runs` (at most 20 short runs that are not finished), `more`, `recent` (the ends of the last 24 hours), `problems` (a number) |

`counts` has `needs_attention`, `running`, `queued` and `finished`. A run has these fields:

| Field | Content |
| --- | --- |
| `id` | The id. It stays the same for the same work, from the queue to the end. |
| `source` | `session`, `queue`, `voyage` or `delegated` |
| `simulation` | `true` for a run without a real effect |
| `title` | The name of the workflow or of the one action |
| `scope` | `project`, `beads` (`id`, `title`, `status`), `epic`, `issue`, `pull_request`, `branch` |
| `group` | `needs-attention`, `running`, `queued` or `finished` |
| `state` | `queued`, `starting`, `running`, `idle`, `waiting`, `paused`, `interrupted`, `finished` or `unknown` |
| `outcome` | `completed`, `ended`, `failed`, `handed-off` or `null` |
| `reason`, `next` | Why the run waits or ended, and what comes next. The text is untrusted. |
| `requests` | What you must do: `need` (`dialog`, `decision`, `approval`, `escalation`, `inspect`), `text`, `session`, `decision`, `bead`, and when known `agent`, `attempt` and `question` |
| `queue` | `position`, `is_paused` and `waits_for`, or `null` |
| `steps` | `id`, `name`, `state` (`done`, `current`, `again`, `ahead`), `attempts` |
| `current` | The present step: `id`, `name`, `number`, `attempt` |
| `progress` | `done`, `total` (or `null`) and `unit` (`steps` or `beads`) |
| `agents` | `role`, `session`, `is_present`, `agent`, `bead`, `status`, `started_at`. With `is_present: false`, the session is gone and another one can have its name. |
| `actions` | `kind`, `command` (argv), `confirm` (`none`, `question`, `choice` or `preview`) and `effect`. When the action has one: `attempt`, `step`, `session`, `question`, `decision`. The command checks again if it can run. |
| `unavailable` | Actions that are not possible now: `kind`, `reason` and a safe action in `next`. Not there when empty |
| `parent` | The run that started this run, or `null` |
| `work` | Only for an implement run and a deliver run: each bead with `bead`, `state` (`running`, `verified`, `failed`, `escalated`, `manual`, or `null` when the run did not start it), `attempts`, `branch`, `commit` and `reason` |
| `combined` | Only when a deliver run has a proposal: `run`, `branch`, `base`, `head`, `beads` (on the branch now) and `total`. An implement run shows the one of its newest deliver run. It permits no publish and no merge |
| `pull_request` | The address of the pull request of the run, or `null` |
| `started_at`, `updated_at`, `ended_at` | The times in UTC. A finished run can have `ended_at: null`: no open `bdm` recorded the end yet. |

An item of `attention` has `id`, `need`, `text`, `run` (`null`: no run asked), `step`, `session`,
`attempt`, `decision`, `bead`, `actions` and `unavailable`. Each request is there one time.

**Act on a run.** `bdm run` has one command for each action, for each kind of run:

```sh
bdm run answer <run>                     # show the open question and its options
bdm run answer <run> --option <option>   # answer it (--text: a note, or a free text answer)
bdm run approve <run>                    # read the plan and permit it
bdm run pause <run>                      # start nothing new
bdm run resume <run>                     # continue
bdm run retry <run>                      # run the failed step one more time
bdm run recover <run>                    # show what is left after a stop
bdm run take-over <run>                  # continue manually
bdm run remove <run>                     # remove a queued run, or an agent that exited
```

`<run>` is a run id, the name of a session, or a bead with only one run. `resume`, `retry`,
`take-over` and `remove` ask you first when the action needs it. Without a terminal, they need
`--yes`. `--yes` permits nothing that you cannot do: each command does the checks of the older command
of this action. When the run does not have the action now, the command tells why and changes nothing.
To type to one agent or to stop it, use `bdm attach` and `bdm stop`.

**The actions in the JSON.** Use the command of an action as it is. It names the run, and with `--attempt` also
the attempt that you saw. When the run has another attempt now, or the agent started again, the
command changes nothing and tells you to look again.

- `pause` starts nothing new, and the agents continue. `stop` ends one agent, and its run does not end.
- `take-over` is "Continue manually": the run starts nothing more, and all its work stays.
- `answer` records your answer. It types nothing into a session. Only you answer a dialog, in its
  session: `bdm attach`.

`bdm-bridge` reads `bdm run summary --json`. A short run of the summary has `id`, `source`, `simulation`, `title`, `beads` (at most 5 ids),
`more_beads`, `group`, `state`, `outcome`, `needs`, `waiting_sessions`, `reason`, `next`,
`current`, `progress`, `started_at` and `updated_at`.

## Delegated runs

The manual workflow of this guide is the default: you start each agent,
and you check each result. A delegated run is an opt-in workflow for one
goal. You give an epic or some beads to a project agent, the coordinator,
for one run:

- A plan run: the coordinator proposes beads with their dependencies and
  its open questions. `bdm` writes a bead only after you accept the
  proposal. A plan run starts no other agent.
- An implement run: the coordinator starts agents on the beads, each in
  its own git worktree, and checks each result and the tests. `bdm` claims
  each bead before the start, and starts only a bead that is ready and
  free. The run stays in the limits that you approved: the number of
  agents at the same time, and the number of attempts for each bead.
- A deliver run: the coordinator makes one proposal from the verified beads
  of an implement run that ended. The proposal is a local branch with all
  their commits, a review and the results of your checks. The run pushes
  it and opens a pull request only when you authorize this at the start.
  You merge the proposal.

`O` opens the start window with `Work` at `Coordinate`, for the selected epic
or bead, or for the picked beads. `Enter` shows the whole plan, and `y` starts
the run. During a run, `O` shows the details of the run: you can pause
it (`p`), take over a bead or the run or reject a proposal (`T`), and accept a proposal
(`a`). The
commands are `bdm delegate plan`, `bdm delegate implement`, `bdm delegate
deliver` and `bdm delegate status` (see [Commands](#commands)).

After a crash or a reboot, `O`, then `c`, or `bdm delegate recover` shows what is left of
the run and what you can do. `bdm` starts no coordinator and no worker again by
itself. See [Recover a run](delegation.md#recover-a-run).

The other keys and commands do not change, and a project without settings
has no run. In a plan run and an implement run, `bdm` makes no push, no pull
request and no merge. `bdm` never merges the proposal of a deliver run.
The end of a run stops no agent and removes no worktree. With
`delegate.enabled = false` in `.bdm.toml`, a project starts no run. See
[delegation.md](delegation.md).

## The queue

The queue is the list of the beads to start next. You and the project sessions
share one queue for each project, so that not too many agents run at the same
time. While the TUI is open, `bdm` starts the next approved bead when an
[agent slot](#agent-slots) is free. The bead then leaves the queue.

```text
$ bdm queue list
POS  BEAD  AGENT    ADDED BY        PROMOTE  WAITS FOR                 TITLE
1    x-1   default  the operator    main     -                         Add the parser
2    x-2   codex    bdm-root-myapp  none     approval of the operator  Correct the lexer
3    x-3   default  the operator    none     blocked by x-1            Add the errors
```

- `bdm` keeps the queue in its data directory, not in the repository. The queue
  stays after a restart, and after the end of the session that added a bead.
- `bdm queue add` refuses a bead that does not exist, is closed, is in the queue
  or has a live agent. A blocked bead can be in the queue. `WAITS FOR` shows its
  open blockers.
- The entry of a project session waits for your approval:
  `bdm queue approve <bead>...`. Your own entry is approved at once.
- You can change the agent of an entry at the approval: in the form of
  the TUI, or with `--agent <id>`. Without this option, the entry keeps its agent.
  The entry also keeps its position.
- You confirm the [promotion](#the-promotion-of-a-bead) stage at the add or at
  the approval: `bdm` asks on a terminal, and the form of the TUI has a field. An
  agent cannot confirm a stage.
  Without your confirmation, the entry has the stage `none`, and `bdm` gives a
  warning. To change the stage or the agent of an approved entry, remove it and
  add it again.
- The TUI shows the row `≡ Queue` below `◷ Activity` in `⌂ Project root`, with
  the number of beads and the number that wait for your approval. Select the row
  to see the queue in the right panel: the used agent slots, the beads in their
  order and why each one waits. The tree stays on the screen.
- Press `Enter` on the row, or `Q` on any row, to open the queue in the [runs](#runs) and to
  change it. The keys do the same as the commands below. `Esc`
  goes back to the row that you selected before. `+` adds the picked beads, else
  the bead that you selected last. See
  [keys.md](keys.md#the-queue).
- The Queue row shows how many beads wait for your approval. The status bar counts them
  with all that needs you, for example `i 2 need you`.
- `bdm queue add <bead> --workflow <name>` adds a workflow instead of one agent, and
  `--step <name>` adds one step alone. The options for the publishing are those of
  `bdm course start`.
- A workflow that publishes does not start by itself, also when you approved it. `WAITS FOR`
  shows the remote and the target. `bdm queue start <bead>`, or `a` in the TUI, shows its plan now, asks you for
  the permission and starts it.
- Each entry has the id of its run, which `bdm run list` and `bdm queue list --json` show. The
  commands of the queue take the bead or this id. The run keeps the id after its start.
- `bdm queue pause <bead>` pauses one entry, and the others continue. `bdm queue resume <bead>`
  continues it.
- `bdm queue pause` stops the starts of the queue. An agent that runs continues.
- A bead that cannot start keeps its place, and `WAITS FOR` shows the reason. It
  does not stop the beads after it. `bdm` tries a failed start at most 3 times.
  Then remove the bead and add it again.
- The agent gets the same first prompt as with `bdm start`. The queue does
  nothing after the work.
- Only one TUI of a project starts beads. When you close it, another open TUI of
  the project continues.

| Command | Who can run it |
| --- | --- |
| `list` | You and each agent |
| `add` | You and the project sessions, but not a helper session or the agent of a bead |
| `remove` | You. A project session can remove a bead that it added |
| `approve`, `start`, `move`, `pause`, `resume` | Only you |

`bdm` finds an agent from its tmux pane, also when the agent removes or changes
`BDM_SESSION`. When `bdm` cannot find out who runs a command, for example when
tmux does not work or `bdm` cannot read its session records, it changes nothing.

## Agent slots

Too many agents at the same time can overload the machine. `bdm` has a
recommended number of agents for the whole machine, 2 by default. To change it,
see [`[queue]`](configuration.md#the-agent-slots).

```sh
bdm slots          # the used slots, the free memory, the load and the advice
bdm slots --json
```

- The number is a guide. Your own start above it gives a warning and continues.
  Only the queue waits for a free slot. It also waits when the free memory is too
  small.
- All agents of all projects count: beads, reviews, helper sessions and the
  workers of a delegated run. Your project sessions do not count.
- A slot is free when the agent exits, or when its terminal has no output for 3
  minutes. This also applies to an agent that waits at a dialog. An agent that is
  idle for a moment keeps its slot. When Claude Code reports work in the
  background, the slot is free after 1 hour without output.
- A finished agent with work that is not merged uses no slot, but it still uses
  memory.
- A delegated run goes before the queue. The queue uses the slots that remain.
- A project session asks `bdm slots` before a start, and adds the bead to the
  queue when the machine is full.
- On macOS, `bdm` does not check the memory.

## The usage limits

`bdm capacity` shows the usage limits of Claude Code and Codex: the used and the
remaining part of each window, its reset time and the age of the value. In the TUI,
press `%`:

```sh
bdm capacity
bdm capacity --json
```

- The limits are for the full account of each login. Other projects and other
  machines use them too.
- Below the limits, you see how many agent sessions work in this project and on this
  machine. This is a count, not a part of the limits.
- `STALE`, `AGE NOT KNOWN`, `RESET` and `MISSING` tell that a value is not fresh or
  not known. This never means that capacity is free. `LIMIT REACHED` tells that
  nothing is left.
- `bdm` asks Codex for new values. Claude Code gives its values while its sessions in
  `bdm` work.
- The command only reads. Each agent can run it.

[capacity.md](capacity.md) explains each value and the JSON form.

## The recommendation of a profile

With lists of [profiles](configuration.md#the-profiles) for your types of task,
`bdm` can recommend a profile for a task:

```sh
bdm recommend --type implementation --complexity routine
```

- `bdm` gives the first profile of your list with sufficient capacity, and the reason
  for each profile before it. A usage limit that is not known never counts as free.
- When no profile qualifies, the answer is a hold with the reasons and the next known
  reset. Then you wait, or you choose by hand.
- With `routing.mode = "recommend"`, the start window (`t`) shows the same answer for
  the fields `Task` and `Complexity`. `a` selects the recommended profile.
- A recommendation never starts an agent and never changes a setting.

[routing.md](routing.md) has the configuration, the rules and the JSON form.

## Heavy commands

Builds and tests of several agents at the same time can overload the machine.
`bdm heavy` runs such a command in one slot that all projects of the machine
share:

```sh
bdm heavy -- cargo test --workspace
```

- The command waits until the slot is free and until the machine has sufficient
  free memory. It waits at most 90 seconds. Then `bdm` stops with the exit code
  75 and does not run the command: try again later.
- Else the exit code is that of the command.
- The slot is free again when the command and its children end, also after a
  crash.
- The prompt of each bead agent and review agent tells the agent to use the
  command. The checks of a [deliver run](delegation.md#the-checks) use the slot
  too.
- The slot is not a hard limit. A command without `bdm heavy` still runs.
- Without settings, `bdm` checks no memory. Set the values for your machine:
  see [`[heavy]`](configuration.md#the-slot-for-heavy-commands). On macOS, `bdm`
  has only the slot and no memory check.
- `bdm heavy` gives the command no input from the terminal, so do not run a
  command that asks a question. A pipe works.

## The resources of the machine

`bdm resources` shows how much memory, swap, CPU and disk the machine has now,
and the past OOM kills. You and each agent can run it, in each directory and
also without a beads workspace:

```sh
bdm resources
bdm resources --json
```

- `memory headroom` is the estimate of the memory that new processes can use. In
  an OrbStack machine, it respects the memory limit of the machine. `free` does
  not: it shows the memory that all machines share.
- `NOW` is the state at the sample time. `PAST` has the events since the start
  of the machine: an OOM kill there does not mean that the memory is low now.
- `SCOPE` tells what a value measures. A value that the system does not give is
  `unavailable`, and the end of the output has the reason. On macOS, this
  applies to the memory, the swap and the load.

[resources.md](resources.md) explains each value and the JSON form.

## The number of beads

`bdm beads` shows how many beads of each status the project has. It needs a
beads workspace, but no tmux. It only reads, and it starts no agent:

```sh
bdm beads
bdm beads --json
```

The numbers use the same rules as the bead markers of the tree. They include the
beads that a filter hides. A row with a live agent shows the marker of the agent and
not that of the bead, but the bead still counts here with its status:

| Text | JSON | Tree | Meaning |
| --- | --- | --- | --- |
| `ready` | `ready` | `○` | The status is `open`, and the bead is not blocked. |
| `in progress` | `in_progress` | `◐` | The status is `in_progress`, and the bead is not blocked. |
| `blocked` | `blocked` | `⊘` | The bead is not closed, and it has the status `blocked` or a `blocks` dependency on a bead that is not closed. Its status can also be `open`, `in_progress` or `deferred`. |
| `open` | `open` | | All beads with the status `open`: the ready ones and the blocked ones among them. |
| `deferred` | `deferred` | `◌` | The status is `deferred`, and the bead is not blocked. |
| `closed` | `closed` | `✓` | The status is `closed`. |

- Each bead is in at most one of the rows, but `open` repeats beads of `ready` and
  `blocked`. Do not add it. A bead with a status that `bdm` does not know is in no
  row.
- `bd stats` gives other numbers. Its `in_progress` includes the blocked beads. Its
  `ready` is a subtraction, `open` minus all blocked beads, also those in progress.
  Thus it is too small when a bead in progress is blocked.
- `bd ready` can list fewer beads than `ready`. For example, it does not list a bead
  with a defer date in the future, or a child of a blocked epic. The tree shows both
  as `○`.
- The JSON has only numbers. `version` is `1`. A new field does not change it. When
  `bdm` removes a field or changes its meaning, the version increases.
- The exit code is 1 when there is no workspace or `bd` fails. Then there are no
  counts.

## The usage report

`bdm` can count which of its features you use, to help you decide which ones to
keep. This is off by default. To turn it on, set `usage.enabled = true` in the
[global configuration](configuration.md#the-usage-counts) and restart the TUI.
Then `bdm usage` shows the counts, in each directory and also without a beads
workspace:

```sh
bdm usage             # the last 30 days, with today
bdm usage --days 90   # another period, 1 to 366 days
bdm usage --unused    # only the measured features without a use
bdm usage reset       # remove all counts, after a question (--yes: no question)
```

```text
Usage from 2026-12-01 to 2026-12-30 (30 days)
Collection: on
Measured: 12 of 30 days, 2026-12-17 to 2026-12-30
Not measured: 18 days, 2026-12-01 to 2026-12-16, 2026-12-25 to 2026-12-26

FEATURE                                 USED ON       USES  LAST USED   NOTE
Close beads                             0 of 12 days  0     -
Search the conversation history         0 of 12 days  0     -           [1]
Show the queue                          0 of 3 days   0     -
Claim beads                             1 of 12 days  10    2026-12-30
Start an agent on a bead                9 of 12 days  14    2026-12-30  [2]
```

The features with the fewest active days come first, then those with the fewest
uses.

### How to read it

- `USED ON` has the active days and the measured days. Ten uses on one day can
  be one test or one large task. Three uses on three days show that you came back.
- `0 of 12 days` is a measured zero: `bdm` measured on 12 days, and you did not use
  the feature. `0 of 3 days` is a weaker sign: only the `bdm` of these 3 days had
  the feature.
- A day is measured when `bdm` ran for you at a terminal with the collection on.
  The other days are not zeros, and nothing is known about them.
- A `NOTE` gives a condition, for example an installed `gh`. `bdm` does not record
  it, so a zero can also mean that the feature was not available.
- The end of the report has the things without a counter, for example the age of a
  bead in the tree. `bdm` cannot see if you read them, so their use is unknown.
- A rare feature can still be important, for example the recovery of a run. The
  report only informs you. `bdm` never hides or removes a feature because of it.

### What counts

- Only your own actions count: the TUI and the commands that you run at a terminal.
  An agent, a hook, the automatic starts of the queue and a status probe of
  `bdm-bridge` do not count.
- A key, a click, a menu and a command for the same action are one feature. For
  example, the start window and `bdm start <bead>` are both "Start an agent on a
  bead".
- An action counts one time when it takes effect, also for some beads. A cancelled
  or refused action does not count.
- `S` in the TUI and `bdm start --next` count as the start of the next ready bead,
  and not as "Start an agent on a bead".
- A start with a profile counts also as "Start an agent with a profile", and a run that
  selects a profile for each bead also as "Let a run select a profile for each bead".
- An attach in the TUI counts when you detach. `bdm attach` counts after 1 second.
- A script that you start at a terminal counts, because `bdm` cannot tell it from
  you.
- A command with a pipe or a redirection does not count, for example
  `bdm ls | less`.
- The text that you type, for example a search or a prompt, never counts and is
  never in the data.
- `bdm usage` does not count, and it does not make a day a measured day.
- The TUI saves in the background, so its last uses can come some seconds later.

### Stop, clear and privacy

- To stop, set `usage.enabled = false` and restart the TUI. The data stays, and
  `bdm usage` still shows it.
- To clear the data, run `bdm usage reset`. The setting does not change. With the
  collection on, the next command measures today again. A TUI that is open does
  this in 5 minutes or less, also with uses that it did not save before the reset.
  To have no data, stop the collection and close the TUI first.
- Only you can reset. In an agent session, the command gives an error.
- The counts are in `<data>/usage/` on this machine, for all projects.
  [configuration.md](configuration.md#the-usage-counts) tells what the file has. `bdm`
  sends it nowhere. Each program that runs as you can read it.
- When the file is damaged, the report gives an error. With the collection on, the
  next save keeps a copy as `usage.json.damaged` and continues with the backup. The
  backup has the counts before the last measured day, so a power loss costs at most
  the counts of one day. Without a backup, the measurement starts again.

## The Activity panel

Select `◷ Activity` in `⌂ Project root`.
The right panel shows the work of the current local day (`Today`).
The tree filter has no effect on the list.

Press `v` to go from `Today` to `Yesterday`, then to `7 days` and back
to `Today`. The 7 days include today and the 6 days before today.
Press `[` to go back one day or 7 days. Press `]` to go forward by
the same number of days. You cannot go past today.

Each group shows the newest item first. The times are local.

| Group | Items in the selected period |
| --- | --- |
| `✓ Closed` | Beads that closed in this period and are still closed. |
| `○ Created` | New beads, also when they are in `Closed`. |
| `~ Changed` | Beads with a change, except those in `Created` or `Closed`. |
| `⇡ PRs merged` | Pull requests with a merge in this period. |
| `↑ PRs opened` | New pull requests that are in the current list of open pull requests. |
| `● Agent sessions` | Sessions that started, resumed, ended or had activity in this period. Each session has one row at the last of these times. |

A bead has only the time of its last change (`updated_at`).
For example, you changed a bead yesterday. If you change it again
today, `Changed` no longer shows that bead for yesterday.

In `7 days`, the panel has one line for each day, also for a day
without work. For example, `Fri 12-04  ✓2 ○3 ⇡1` shows 2 closed
beads, 3 new beads and 1 merged pull request on December 4.
The groups below these lines show the work of all 7 days.

The setting `ui.pull_requests` applies to both pull request groups.
Use `M` to change between your pull requests (`mine`) and those of all
authors (`all`). With `off`, the panel has no pull request groups or
merge counts. `bdm` makes no call to `gh` for these lists.

`bdm` loads at most 200 merged pull requests, from the start of the
selected period until now. When the list reaches this limit, the merge
counts have the mark `+`, for example `PRs merged · 12+ (list limit 200)`.
The period can then have more merged pull requests than the panel shows.

Press `Enter` on `◷ Activity` or click in the panel to give it the focus.
Use `j` and `k` or the down and up arrows to move the highlight.
You can also click an item.

- Press `Enter` to select the item in the tree. For a closed bead,
  `bdm` shows the closed beads. If a filter hides the bead, `bdm` shows
  a message and the focus stays in the panel.
- If a pull request has no row, `bdm` selects its bead. If it also has
  no bead, the panel keeps the focus and `bdm` shows a message.
- Press `Alt-Tab` to go back from the item in the tree to the panel. See
  [keys.md](keys.md#the-last-pane).
- Press `Esc` or the exit key (`Ctrl-q`) to go back to `◷ Activity`.

## The decision inbox

An agent or a coordinator can ask the operator a question with
`bdm decisions ask`. `bdm` keeps the question as a decision record in
Beads. The beads that wait for the answer are not ready in `bd ready`.

- Press `i` to see what waits for you, then `a` on a question. Choose an option with
  `1`-`9`, answer in free text with `a`, defer with `d`, reject with `x`, or take over the
  work with `t`. `i` again shows all questions, also those with an answer and those of a
  closed bead.
- The answer closes only the decision record. The work bead keeps its
  status and gets one comment with the answer.
- The asker takes the answer with `bdm decisions deliver <id>`. `bdm`
  sends nothing to a session.
- The list also has the agent sessions that show a dialog. Only you
  answer a dialog, in the session. `a` opens the session.
- When a record waits, the Activity panel shows the counts in its first
  row.

Without a question, you have no additional step.
[decisions.md](decisions.md) gives the record format, all commands, the
exit codes, and the rules for when an agent must ask.

## The Deployments panel

The Deployments panel shows the deployments of a project on Vercel: the
production deployments, the deployments of each custom environment and the
preview deployments, also while their build is in progress. `bdm` shows
only the Vercel project that the project root links.

### When the row shows

`bdm` shows the row `▲ Deployments` below `≡ Queue` in `⌂ Project root`
only when the project root has the file `.vercel/project.json`. The Vercel
CLI writes this file when it links a directory to a Vercel project, for
example with `vercel link`. Without the file, `bdm` shows no row and does
not run `vercel`.

`bdm` decides at its start if the row shows. After a new link, start `bdm`
again. A file that is not valid gives no row, and `bdm` writes a warning
to its log. The setting `ui.deployments = "off"` removes the row and the
calls of `vercel` (see [configuration.md](configuration.md)). A `.bdm.toml`
of a repository cannot change `off` to `auto`.

The file is valid when it has the ids `projectId` and `orgId`. Each id can
have only ASCII letters, digits, `_` and `-`, and 128 characters at most.
`bdm` uses the `projectName` of the file only when it has only ASCII
letters, digits, `.`, `_` and `-`, and 100 characters at most.

### The Vercel CLI

`bdm` gets the deployments from the Vercel CLI. It runs these commands with
your Vercel login, one at a time. `bdm` does not read the token of the
Vercel CLI, does not call the Vercel API, and does not call `gh` for this
panel.

- `vercel list --json --limit 50` gives the newest deployments of all
  environments.
- `vercel environments list --json` gives the names of the custom
  environments of the project.
- `vercel list --json --limit 10 --environment <name>` gives the last
  deployments of the production environment or of one custom environment.

`bdm` uses the name of a custom environment only when it has only ASCII
letters, digits, `_` and `-`, starts with a letter or a digit, and has 64
characters at most.

`bdm` does not run the Vercel CLI in the project root, because a
repository controls the files of the project root. For each call, `bdm`
makes a private directory in the directory `vercel` of its data
directory. The private directory has only a new file
`.vercel/project.json` with the two ids and the project name. Only you
can read and write the private directory. `bdm` removes it after the
call. Thus a `vercel.json` or another file of the repository is not in
the working directory of the Vercel CLI.

The private directory is not in the temporary directory of the system,
because a sandboxed agent can write there. With the default settings,
the sandbox does not let an agent write the directory `vercel` of the
data directory. Keep the data directory of `bdm` out of the write paths
of the sandbox (see
[the limits of the sandbox](sandbox.md#limits)). If `bdm` stops during a
call, the private directory of the call stays. A later call removes each
private directory that is older than one hour.

`bdm` reads the file `.vercel/project.json` of the project root again
before each call. If the file is missing or not valid then, the panel
shows an error, and `bdm` does not run `vercel`. If the data directory of
`bdm` is in the project root, the panel also shows an error. Then set the
variable `BDM_DATA_DIR` to a directory outside the project.

- Install the Vercel CLI (`vercel`) on the `PATH`, and log in with
  `vercel login`.
- The Vercel CLI must have `vercel list --json`. Version 69.8.0 has it.
  Version 48.12.1 does not have it.
- When the Vercel CLI is missing or too old, the row shows
  `not available`, and the panel shows the reason. Install or update the
  Vercel CLI, then press `R`.

### The row and the sections

The row shows one summary of the deployments at its right side:

```text
◷ Activity
≡ Queue             3 beads · 1 to approve
▲ Deployments                 ◌ 2 building
```

| Summary | Meaning |
| --- | --- |
| `◌ 2 building` | 2 deployments are in progress. |
| `✕ failed` | The newest production deployment failed. |
| `✓ 2h` | The current production deployment is 2 hours old. |
| `loading…` | `bdm` has no list, and the load did not end. |
| `error` | `bdm` has no list, and a load failed. |
| `not available` | The Vercel CLI is missing or too old. |

A row without a summary tells that `bdm` found no current production
deployment. A narrow tree panel can also hide the summary.

Select the row to see the deployments in the right panel:

```text
▸ Production · 10
  ✓ #61 Fix the footer link                         current 12-30 08:04 1d
▾ dev · 4
  ◌ #64 Add the price page                        building             59s
  ✕ Update the build script                                12-31 09:12 35m
  ✓ #62 Check the token                   current          12-30 17:40 16h
  ✓ Merge the release                                      12-29 11:05  2d
▾ Preview · 2
  ✓ bead/bdtest-a91 #57 Fix typo in footer                 12-31 09:34 13m
  ◌ feat/login #65 Check the token                building             59s
```

A section without deployments does not show. The sections are in this
order:

| Section | Deployments |
| --- | --- |
| `Production` | The newest deployments of the production environment. |
| The name of a custom environment, for example `dev` | The newest deployments of this environment. Each custom environment with a deployment has its own section. |
| `Preview` | The newest deployment of each branch in the preview environment. |

`Production` and the section of a custom environment show at most 10
deployments, the newest first. `current` marks the current deployment. In
the section of a custom environment, this is the newest ready deployment.
When the current deployment is older than the newest 10, it is the last row
after the newest 9.

A section is closed (`▸`) or open (`▾`). The number in the heading is the
number of deployments of the open section.

- A closed `Production` and a closed custom environment show the current
  deployment and each newer deployment. Without a current deployment, they
  show only the newest deployment.
- A closed `Preview` shows only the deployments in progress.
- At the start of `bdm`, `Preview` is open and the other sections are
  closed. `bdm` does not keep your changes for the next start.

Each deployment has one line: the state, the number of the pull request,
the first line of the commit message, the local date and time of the
creation, and the age. The branch shows in `Preview`. In another section, it
shows only when the section has more than one branch. The title of the panel
shows the project name and the number of deployments in progress.

- `✓` marks a ready deployment, and `✕` a failed deployment. The line of a
  failed deployment is red. `⊘` marks a cancelled deployment.
- `?` marks a state that `bdm` does not know, and the line shows the name
  of the state, for example `BLOCKED`.
- A narrow panel hides the date first, then the mark `current`, then the
  state word.

### A build in progress

A deployment is in progress while its state is queued, initializing or
building. Such a deployment shows `◌` in the section of its environment,
with the word `queued`, `initializing` or `building`. It has no date, and
its age is the time since the start of the build. Before the start of the
build, it is the time since the creation of the deployment.

The row `▲ Deployments` shows the number of deployments in progress, for
example `◌ 2 building`. Thus you see a build also when another row is
selected.

`bdm` loads the 50 newest deployments of the project at its start. While a
deployment is in progress, or while the panel is on the screen, `bdm` loads
them again 10 seconds after each result. At other times, it loads them again
60 seconds after each result.

Many preview deployments can push the last production deployment out of the
50 newest deployments. Thus `bdm` also loads the 10 newest deployments of
the production environment and of each custom environment:

- at its start
- when the 50 newest deployments show a new deployment or a change in this
  environment
- 5 minutes after the last result, because a promotion or a rollback on
  Vercel makes no new deployment

`R` loads all lists and the names of the custom environments again.

When a load of a list fails, the panel keeps the last list and shows the
error above the sections. The title of the panel shows `stale`, and the
status bar shows the error one time. When the load of the names of the
custom environments fails, `bdm` only writes a warning to its log. The panel
then shows the custom environments that it knows from the deployments.

### The focus

Press `Enter` on `▲ Deployments` or click in the panel to give it the
focus. Use `j` and `k` or the down and up arrows to move the highlight
between the headings and the deployments. You can also click a heading or a
deployment. The highlight stays on its item when the list loads again.

The highlighted deployment has a second line with its URL, the first 7
characters of the commit and the build time.

- Press `l` or the right arrow to open the section of the highlighted item,
  and `h` or the left arrow to close it. `Space` opens or closes it. On a
  heading, `Enter` does the same. You can also click the arrow of the
  heading.

- On a deployment, press `Enter` to select its bead in the tree. `bdm`
  finds the bead from the branch of the deployment, as for a pull request.
  An agent session with that branch gives the bead, else the branch name
  (`bead/<id>` or `bead/<id>-<n>`) gives it. For a closed bead, `bdm`
  shows the closed beads. If a filter hides the bead, `bdm` shows a
  message and the focus stays in the panel.
- If the deployment has no bead, `Enter` selects the row of its pull
  request in the section `Pull requests`. If it also has no pull request
  row, `bdm` shows a message and the focus stays in the panel.
- Press `Y` to copy the URL of the deployment to the clipboard. `y` copies
  the same URL, but in `Preview` it copies the URL of the branch. The URL of
  the branch always shows the newest deployment of the branch. When Vercel
  gives no URL of the branch, `y` copies the URL of the deployment.
- Press `Alt-Tab` to go back from the tree to the panel. The next focus
  starts at the same deployment. See [keys.md](keys.md#the-last-pane).
- Press `Esc` or the exit key (`Ctrl-q`) to go back to `▲ Deployments`.

[keys.md](keys.md#the-deployments-panel) lists all keys of the panel.

### Limits

- The panel shows only the Vercel project that the project root links.
  `bdm` does not read a repository link (`.vercel/repo.json`), and it does
  not find a Vercel project in a subdirectory.
- The panel uses the 50 newest deployments of the project, and the 10
  newest deployments of the production environment and of each custom
  environment. `Preview` uses only the 50 newest deployments of the project.
- After a promotion or a rollback on Vercel, the mark `current` can be out
  of date for about 5 minutes. Press `R` to load the lists again.
- The panel shows no build logs.
- The panel has no action on a deployment, for example a redeploy or a
  cancel.

See ARCHITECTURE 8.24 and 9.16.

## Worktrees

- A git worktree for each new bead agent session, with its own branch
  `bead/<id>`. Thus two agents do not change the same files. The `w` key and
  `bdm start --no-worktree` start an agent in the project root. The setting
  `agent.worktree = false` stops the worktrees. The worktree directory has
  the name of the agent session, for example `bdm-<id>`. The field `Branch`
  of the start window (`t`), or `bdm start --branch`, gives another branch,
  for example `bug/abc-123`. Then the session and the worktree directory get
  the name `bdm-bug-abc-123`, and the prompt permits commits on
  `bug/abc-123`. The prefix `bdm-` marks the sessions of `bdm` in tmux. A
  branch has the form `<prefix>/<name>`, with one `/`, because the sandbox
  lets the agent write the directory of the branch, for example all `bug/*`
  branches. A space in the branch becomes `-`. `bdm start` refuses
  `--branch` together with `--no-worktree`. `D` can delete a chosen branch.
  When the project is not in a git repository, the agent runs in the project
  root and `bdm` shows a warning. A project session never has a worktree. The worktrees are in
  `.bdm/worktrees/` below the git top level, and git ignores this directory.
  The setting `agent.worktree_dir` selects another directory, for example a
  directory next to the project. A symbolic link in the repository cannot
  move a relative worktree directory outside the repository or into `.git`:
  `bdm` then refuses the start. The setting `agent.worktree_copy` copies
  files that git does not track, for example `.env`, into each new worktree
  (see [configuration.md](configuration.md)). Stop and resume keep the worktree. The `D`
  key and `bdm remove` remove the worktree and the record of an exited
  agent after a confirmation, with `git worktree remove` without `--force`.
  git keeps a worktree with changes or untracked files, and `bdm` shows the
  message of git. The empty files that the sandbox of Claude Code can leave
  do not stop the removal (see
  [the limits of the sandbox](sandbox.md#limits)). The branch stays,
  unless you ask `bdm` to delete it with `git branch -d` (never `-D`). When git refuses the branch of a squash
  merge, `bdm` deletes the branch only when the head of a merged pull
  request has the branch head (see below). The terminals in the worktree
  stop after the removal. `bdm` never removes a worktree on its own. For an
  exited agent without a worktree, for example a project session, `D` and
  `bdm remove` remove only the record, and the files do not change.
- The git state of each worktree, also after the agent exits. The Agent view
  shows it after the branch, for example
  `bead/x.1 · 3 changed · 2 not in main · bdm-x_1`. `changed` counts the
  changed files and the untracked files. The empty files that the sandbox
  of Claude Code makes on Linux while a command runs do not count (see
  [the limits of the sandbox](sandbox.md#limits)). `not in main` counts the
  commits of the branch that are not merged into the base branch. A clean
  and merged worktree shows no count. The tree shows `±` on the bead, and
  `bdm ls` shows the columns CHANGED and UNMERGED. The base branch is the
  base branch of [the promotion](#the-promotion-of-a-bead) at the start of the
  session, else the setting `agent.base_branch`, else the branch of the main worktree. `bdm` checks the
  worktrees every 5 seconds, and when an agent becomes idle or exits. A
  missing worktree shows `git state unknown`. The changes in the work tree
  of a git submodule do not count. A squash merge or a rebase merge, for
  example on GitHub, makes new commits. So a commit also counts as merged
  when the base branch has a commit with the same change, or when it is in
  the head of one of the last 100 pull requests that were merged into the
  base branch (`gh pr list --state merged`: in the TUI at most one call
  each minute for each base branch, in `bdm ls` and `bdm pr` one call for each run).
  A commit after the merge counts again. Without `gh`, and with
  `ui.pull_requests = "off"`, the commits of a squash merge stay in the
  count. `git branch -d` refuses the branch after a squash merge. Then the
  removal (`D`, `bdm remove --delete-branch`) deletes the branch with
  `git update-ref -d` when the head of a merged pull request has the branch
  head. Without `gh`, the branch stays. See ARCHITECTURE 8.9.

## Pull requests and review agents

- A pull request of a session branch (`u`, or `bdm pr`). The agent does not
  push: `bdm` pushes the branch on the host with your git and `gh` login.
  The sandbox and the prompt of the agent stay the same, so the agent gets
  no access to the git host and no token. `u` opens a menu of base
  branches: first the base branch, then the local branches, then the
  branches of `origin`. `bdm` refuses a branch without commits that are not
  in the base branch. For changes that are not committed, the TUI asks for
  a confirmation and `bdm pr` writes a warning: the pull request does not
  contain them. `bdm` runs `git push -u origin <branch>` in the project
  root. When the branch has an open pull request, the push updates it and
  `bdm` makes no second pull request. Else `gh pr create` opens a pull
  request with the title of the bead. The body has the bead id, the
  description of the bead and the commit subjects. `bdm` shows the URL and
  adds the comment `PR: <url>` to the bead with `bd comments add`. The tree
  shows a blinking `↑` on the bead from `u` until the list of pull requests
  loads again, then a green `↑` while the pull request has all the work of
  the worktree. See ARCHITECTURE 8.15.
- The section `Pull requests` below `⌂ Project root` lists the open pull
  requests of the repository: by default your pull requests (`gh pr list
  --author @me`), and with `M` the pull requests of all authors. Each row
  shows the checks (`✓` passing, `✕` failing, `◌` pending, `–` when all
  checks were skipped and none passed, `·` without checks), the number, the
  title, `draft` or the review decision, and the age of the last change.
  A pull request of a session branch (`bead/<id>` or `bead/<id>-<n>`) also
  has a row below its bead. A closed bead with an open pull request stays
  in the tree. Select a row to see the branches, the author, the checks
  and the URL in the right panel. `h` `l` and space on the section hide or
  show its rows. `bdm` loads the list at the start, every 60 seconds, after
  `u` and on `R`. Without `gh`, and in a repository without a GitHub
  remote, there is no list. Set `ui.pull_requests = "off"` to remove the
  list and its calls of `gh` from the TUI. `bdm prs` still lists your pull
  requests (see below). Without a list, the section does not show,
  but a pull request with review agents still shows its rows (see below).
  See ARCHITECTURE 8.16.
- The list for agents and scripts: `bdm prs` writes the open pull requests
  with their beads and agent sessions, the newest change first. An agent,
  for example the agent of a project session, runs `bdm prs --json` and
  does not call `gh`. `bdm prs` runs `gh pr list` at each run, with your
  `gh` login, and lists at most 50 pull requests. It lists your pull
  requests, and with `--all` or `ui.pull_requests = "all"` the pull
  requests of all authors. `ui.pull_requests = "off"` does not stop the
  command. The table has the columns `#`, CHECKS, REVIEW, BEAD, AGENTS and
  TITLE. Each JSON object has the keys `number`, `title`, `url`, `head`,
  `head_oid`, `base`, `author`, `draft`, `cross_repository`,
  `review_decision` (`approved`, `changes_requested`, `review_required` or
  `null`), `checks` (`passing`, `failing`, `pending`, `none_passed` when
  all checks were skipped, or `null` without checks),
  `created_at`, `updated_at`, `bead_id` (or `null`), `session` (the agent
  session whose worktree has the head branch, or `null`) and
  `review_sessions` (`session`, `agent` and `status` of each review
  agent). The bead and the review agents have the links of the TUI. Only
  `bdm prs` gives the session of the head branch. A pull request from a
  fork has no bead and no session. Without `gh`, and in a repository
  without a GitHub remote, `bdm prs` writes a message and exits with the
  status 1. The command changes no bead and no pull request. As for
  `bdm ls`, bdm updates the session records, for example the end time of
  an agent that exited. See ARCHITECTURE 8.16.
- The changed files and the diff: the right panel of a pull request row
  ends with the section `Files`, with the added and removed lines of each
  file. `d` shows the diff in the right panel. On a bead or an agent with
  a worktree, `d` shows the diff of the commits of the session branch
  against the base branch (`git diff <base>...HEAD`). Changes that are not
  committed are not in it. The diff shows a hidden character as an escape,
  for example `\u{202e}`. In the diff view, `j` `k` scroll one line,
  `PgUp` `PgDn` and `Ctrl-u` `Ctrl-d` scroll more, `g` `G` go to the start
  or the end, `]` `[` go to the next or previous file, and `d` or `Esc`
  closes the view. The view also closes when you select another row.
  `bdm` colors each file with [delta](https://github.com/dandavison/delta)
  when it is on the `PATH`, with your delta settings. Without delta, the
  view uses plain colors: green for added lines and red for removed lines.
  The setting `ui.diff_filter` selects another program, and `[]` turns the
  program off. `bdm` keeps the diff of a head commit, and `R` loads it
  again. See ARCHITECTURE 8.19.
- Review agents on a pull request: the start window (`t`) on a pull request
  row starts an agent that reviews the pull request. The window selects the
  agent, the model, the effort and the prompt. Each review agent runs in its
  own new worktree with the head commit of the pull request checked out, without a
  branch. `bdm` fetches `refs/pull/<n>/head` from `origin` when the
  repository does not have the commit. The agent writes its findings to a
  comment on the bead of the pull request, or to its terminal when the pull
  request has no bead. It does not change the files, commit, push or write
  to the pull request.
  The review agents of a pull request have a mark on its row, and the
  agent keys (`⏎`, `x`, `r`, `D`, `[` `]`) work on them. `n` `N` also go
  to a waiting review agent. When the pull request closes, or `M` removes
  it from the list, its rows stay as `#<n> not in the list` until `D`
  removes its last review agent. The setting
  `agents.<id>.review_prompt` replaces the review prompt. See ARCHITECTURE
  8.17.
- Review agents from the command line: `bdm review <number>` starts the
  same review agent without the TUI, for example from the agent of a
  project session. `bdm` reads the pull request with `gh pr view`, also
  when `ui.pull_requests = "off"`, and for a pull request of each author.
  The pull request must be open: a closed or merged pull request, and a
  number without a pull request, give an error, and `bdm` starts nothing.
  A live review agent on the pull request does not stop the start. The
  bead of the pull request comes from the head branch, as in the section.
  The TUI shows the new agent on the row of the pull request. See
  [Commands](#commands).
- Review agents on a branch without a pull request: `bdm review --branch
  <branch>` starts a review agent on the head commit of a local branch, for
  example a bead branch before `bdm pr`. Each name that git accepts as a
  branch name is valid, for example `main`, `fix-login` or `feature/a/b`.
  `bdm` reads the commit of the local branch, else of `origin/<branch>`.
  It does not run `git fetch` and does not run `gh`. The agent reviews the change against the base branch:
  `--base <branch>`, else the base branch that the session of the branch
  keeps, else `agent.base_branch`, else the branch of the main
  worktree. The agent runs in its own new worktree without a branch, with
  the sandbox of a review agent. The branch name gives the bead, as for a
  pull request, and the agent writes its findings to a comment on the bead,
  or to its terminal without a bead. The setting
  `agents.<id>.branch_review_prompt` replaces the prompt. The session name
  is `bdm-review-<branch>` with `-` for each `/`, for example
  `bdm-review-bead-x-1`. The TUI shows the agent in the section
  `⌂ Project root`, and the Agent view shows `review of <branch> at
  <commit>`. `bdm pr` and `u` refuse the agent, because its worktree has no
  branch. See ARCHITECTURE 8.17.

## Terminals

- Terminals in the project root and in the worktrees (`T`), for example
  to run the web server of a worktree. A menu shows the project root and
  each worktree from `git worktree list`, with its branch. `Enter` starts a
  shell in the tmux server of `bdm`. The terminal has a row in the tree:
  below the bead of its worktree, or in the section `⌂ Project root`. The
  row shows the program that runs in it, for example `$ node`, or the
  custom name that `E` gives it. Select the row to see the live output in
  the right panel. `Enter` gives the keyboard to the terminal, `f`
  attaches full screen, and `x` stops it.
  You can start more than one terminal in a directory. A terminal stays
  when you leave it or quit `bdm`, until its shell exits. `D` stops the
  terminals of the worktree that it removes. In the menu, `w` opens the
  directory in a window outside `bdm` instead: a new window in your tmux
  when `bdm` runs inside tmux, else the program of the setting
  `ui.terminal_command`. See ARCHITECTURE 8.14.
- The start window (`t`) also starts a terminal: select `Terminal` in the
  field `Start`. The field `Directory` then shows the project root and the
  worktrees of the agents of the selected row.

## The conversation history

`bdm` can show the past prompts and the visible replies of Claude Code,
Codex and OpenCode in this project: `B` in the TUI, and `bdm history` in a shell. You
can search them, open the exchange of a match, and send an excerpt to an
idle agent as quoted context, after a preview and a confirmation.

The conversation history is off by default. To turn it on, set
`enabled = true` in the section `[history]` of the global configuration
file. `bdm` reads only the conversations of the current project, changes no
file of an agent CLI, and keeps no index. See [history.md](history.md) for
the commands, the keys, the limits of each provider and the privacy rules.

## The beads backend

- When the `bd` events journal is on, `bdm` loads only the changed beads
  after a change. See [configuration.md](configuration.md#the-events-journal-and-the-bd-serve-backend).
- An optional backend that sends HTTP requests to `bd serve` instead of
  running the `bd` CLI.

## Commands

```bash
bdm                             # Open the TUI for the beads workspace of the current directory
bdm start <bead-id>             # Start a Claude Code agent on a bead in a new git worktree, without the TUI
bdm start <bead-id> --no-worktree  # Start the agent in the project root (--worktree: always a worktree)
bdm start <bead-id> --branch bug/abc-123  # Start the agent in a new worktree on this branch, also with --next (not with --no-worktree)
bdm start <bead-id> --no-prompt  # Start the agent without its first prompt, also with --next: you type the prompt
bdm start <bead-id> --another   # Start one more agent on a bead that has a live agent
bdm start <bead-id> --agent codex  # Start a different agent: claude, codex or opencode (setting agent.default)
bdm start <bead-id> --model <model>  # Start the agent with a model, also with --next and --project (setting agents.<id>.model)
bdm start <bead-id> --effort high  # Start the agent with an effort level, also with --next and --project (setting agents.<id>.effort)
bdm start <bead-id> --profile <name>  # Start the agent with the agent, the model and the effort of a profile, also with --next and --project (setting routing.profiles)
bdm start <bead-id> --no-sandbox   # Start the agent without the sandbox (setting agent.sandbox)
bdm start <bead-id> --preview   # Show the agent, the plan and where the work stops. It starts and changes nothing (also with --next, --json)
bdm start --next                # Start an agent on the next ready bead
bdm start <bead-id> --workflow <name>  # Run a workflow on a bead (--step <name>: one step; --linear <key>: on a Linear issue; --reuse <run>; --simulate; --preview)
bdm workflow list               # List the workflows and the steps (--json)
bdm workflow show <name>        # Show the steps of one workflow, what it needs and how to start it (--json)
bdm run <action> <run>          # Act on a run: answer, approve, pause, resume, retry, recover, take-over or remove
bdm start --project             # Start a project session: the project root, no bead
bdm start --project --prompt-file task.md  # Start a project session with the text of a file as its first prompt (- reads stdin, at most 8192 bytes)
bdm start --project --unlock    # Start a project session that can change the project files (only the operator)
bdm resume <session> --unlock   # Stop a project session when it runs, and resume it without the lock of the project files (only the operator)
bdm pull-root                   # Ask the operator for git pull --ff-only in the project root, and wait (an agent runs it; exit 2: no answer)
bdm start <bead-id> --json      # Print the new session as one JSON object with the fields of bdm ls --json, also with --next and --project
bdm review <number>             # Start a review agent on an open pull request in a new worktree, without the TUI
bdm review <number> --agent codex --json  # Review with another agent (also --model, --effort, --size), and print the new session as one JSON object
bdm review --branch bead/x-1    # Start a review agent on a branch without a pull request, in a new worktree at its head commit
bdm review --branch bead/x-1 --base release  # Review the branch against another base branch (default: the base branch of the session, else agent.base_branch, else the branch of the main worktree)
bdm ls                          # List the agent sessions, their owners, their branches, the git state of their worktrees and their status
bdm attach <bead-id|session>    # Attach to the tmux session of an agent
bdm wait <bead-id|session>      # Wait until an agent is idle, shows a dialog or exited
bdm wait <bead-id|session> --timeout 600 --json  # Wait at most 600 seconds (default 1800), and print one JSON object
bdm result <bead-id|session>    # Print the result file of a helper session
bdm send <bead-id|session> --file answer.md  # Send the text of a file to an idle agent as a prompt (- reads stdin, at most 1 MiB)
bdm send <bead-id|session> --file answer.md --wait --json  # Send, then wait as bdm wait does (--timeout too)
bdm stop <bead-id|session>      # Stop an agent
bdm resume <bead-id|session>    # Resume an agent that exited
bdm remove <bead-id|session>    # Remove an exited agent: its record and its worktree (alias rm)
bdm remove <bead-id|session> --delete-branch --yes  # Also delete its branch, without a question
bdm pr <bead-id|session>        # Push the branch of an agent and open a pull request with gh
bdm pr <bead-id|session> --base release  # Open the pull request to another base branch
bdm set <bead-id>               # Show how far the finished work of a bead goes
bdm set <bead-id> --promote main --feature-branch feature/login  # Change it (--finish-at is the same as --promote; --promote inherit and --no-feature-branch remove the values)
bdm set <bead-id> --path crates/login --path docs  # Set the folders that the work of a bead changes (--no-paths removes them)
bdm paths <bead-id|session>     # Show the expected paths of an agent and its changes outside them (--accept asks you to accept the changes)
bdm promote <bead-id|session>   # Check the finished work of an agent and move it one stage (asks you before it releases a hold)
bdm promote <bead-id|session> --json  # The same without a question, with the result as one JSON object
bdm prs                         # List your open pull requests with their checks, review, bead and agents (at most 50)
bdm prs --all --json            # List the open pull requests of all authors as JSON, for an agent
bdm decisions                   # List the decision records that wait for the operator, and the sessions that show a dialog
bdm decisions show <id>         # Show one decision record with its options and its answer
bdm decisions ask --kind trade_off --title <text> --option a=<text> --option b=<text> --recommend a --rationale <text>  # Ask the operator a question (an agent runs it)
bdm decisions answer <id> --option <option-id>  # Answer a decision record (also --text, --reason; only the operator)
bdm decisions defer <id>        # Answer later (resume ends the deferral; reject and take-over are answers)
bdm decisions deliver <id>      # Take the answer one time (the asker runs it; exit 5: no answer yet)
bdm run list                    # List all work: agents, queue, workflows, delegated runs (--json)
bdm run attention               # Show each thing that waits for you, with its commands (--json)
bdm queue list                  # List the beads to start next, and why each one waits (--json)
bdm queue add <bead-id>         # Add a bead at the end of the queue (--agent <id>, --workflow <name>)
bdm queue move <bead-id> 1      # Move a bead to a position, 1 is the next one (only the operator)
bdm queue remove <bead-id>      # Remove a bead from the queue (alias rm; an agent: only a bead that it added)
bdm queue approve <bead-id>...  # Approve the entries of agents (--agent <id>; only the operator)
bdm queue start <bead-id>       # Permit and start a workflow that publishes (only the operator)
bdm queue pause [<bead-id>]     # Pause the queue or one entry (bdm queue resume continues it; only the operator)
bdm slots                       # Show if the machine has room for one more agent (--json)
bdm capacity                    # Show the usage limits of Claude Code and Codex, and the agents that work (--json, --cached)
bdm recommend --type <type> --complexity routine  # Recommend a profile for a task (or --complexity complex; --profile <name>, --json, --cached)
bdm heavy -- <command>          # Run a build or a test in the one slot of the machine (exit 75: it did not run, try again later)
bdm resources                   # Show the memory, swap, CPU and disk of the machine and the past OOM kills (--json)
bdm beads                       # Show the number of beads of each status: ready, in progress, blocked, open, deferred, closed (--json)
bdm usage                       # Show which features you use, the least used first (--days <n>, --unused)
bdm usage reset                 # Remove the usage counts after a question (--yes; only the operator)
bdm history status              # Show the setting of the conversation history and the provider directories
bdm history list                # List the past conversations of the project (also --provider, --bead, --session, --since, --until, --json)
bdm history search <words>      # Search the past prompts and replies of the project
bdm history show <conversation> --at 7  # Show one conversation, or the exchange with one entry
bdm history share <conversation> --entries 7-8 --to <session>  # Send an excerpt to an idle agent, after a preview and a question
bdm doctor                      # Check bd, tmux, the sandbox, the CLI of each agent definition and gh
bdm delegate plan --epic <epic-id>  # Opt-in: start a plan run, a project agent proposes beads below the epic
bdm delegate implement --epic <epic-id>  # Opt-in: start an implement run on the beads of the epic (also --bead <bead-id>, --exclude <bead-id>, --preview, --max-workers, --max-attempts, --route-workers)
bdm delegate deliver            # Opt-in: start a deliver run, one reviewed proposal from the verified beads of the newest implement run (also --bead, --base, --publish-remote with --publish-target)
bdm delegate status             # Show the delegated run: its beads, their agents and what holds each other bead (--json)
bdm delegate proposal           # Plan run: show the proposal and what an accept writes
bdm delegate apply              # Plan run: accept the proposal, write its beads and dependencies
bdm delegate pause [<run>]      # Pause the run (bdm delegate resume continues it; also resume, apply and handoff take the id of a run)
bdm delegate takeover <bead-id> # Take a bead of the run over
bdm delegate release <bead-id>  # Do not hold other beads for the work of this manual or verified bead
bdm delegate summary            # Deliver run: write and print the summary of the proposal
bdm delegate reject             # Deliver run: refuse the proposal and end the run
bdm delegate recover            # Show what is left of the run after a crash or a reboot, and what you can do (--json)
bdm delegate replace-coordinator  # Give the run a new coordinator when the earlier one is gone
bdm delegate restart <bead-id>  # Start a worker again in the worktree of the worker that is gone
bdm delegate adopt <bead-id>    # Record the session of an interrupted start as the worker of its bead
bdm delegate settle <bead-id>   # Give an interrupted step or an abandoned claim a clear state
bdm delegate handoff            # End the run and print its report
```

`bdm delegate` is the opt-in workflow of a delegated run. Its other
commands are for the coordinator of a run, and you can use them too:
`propose`, `dispatch`, `verify`, `retry` and `escalate`, and in a deliver run
also `integrate`, `review`, `findings`, `fix`, `check` and `publish`. The
recovery commands do not support a deliver run for now. See
[delegation.md](delegation.md).

When a bead has more than one live agent, give the session name. `bdm ls`
shows the session names. For a project session, always give the session
name, for example `bdm attach bdm-root-myapp`.

`bdm review` reads the pull request with `gh pr view <number>`, then starts
a review agent on its head commit, as `w` in the TUI. The exit status is 1
when `gh` is not installed, when the repository has no remote on a GitHub
host, when the pull request is closed or merged, and when no pull request
has the number. Then `bdm` makes no worktree and no session. When a start
fails later, `bdm` removes the worktree that it made. Without
`--json`, the output gives the session, the worktree and the head commit:

```text
$ bdm review 7
Started agent session bdm-pr7-myapp on the pull request #7 with claude (200x50).
Worktree: /home/u/myapp/.bdm/worktrees/bdm-pr7-myapp (detached at 3f2c1ab)
Attach with: bdm attach bdm-pr7-myapp
```

`bdm review --branch <branch>` needs no `gh`. The branch name and the
base branch name follow the rules of `git check-ref-format --branch`, with
100 bytes or fewer. Thus `main` and `feature/a/b` are valid, and `-x`,
`a..b` and a name with a space are not. The exit status is 1 when a name
is not valid, when the branch does not exist as a local branch or as a
branch of `origin`, and when the branch is the base branch. Then `bdm`
makes no worktree and no session. You give the number or `--branch`, not
both, and `--base` only with `--branch`. The output has the lines of
`bdm review <number>`, and `bdm ls` shows the agent as
`review <branch>`:

```text
$ bdm review --branch bead/x-1
Started agent session bdm-review-bead-x-1 on the branch bead/x-1 with claude (200x50).
Worktree: /home/u/myapp/.bdm/worktrees/bdm-review-bead-x-1 (detached at 9d81e0c)
Attach with: bdm attach bdm-review-bead-x-1
```

`bdm wait` checks the status of the agent one time each second, without
the TUI. `Waiting` and `Exited` end the wait at once, also when the agent
has this status before the wait. `Idle` ends the wait after the status
`Running`, or after 5 seconds of `Idle` at each check. The pane of Codex
and OpenCode can show the idle text before the first turn starts, so a
short `Idle` does not end the wait. A Codex session that did not submit its
start prompt yet has the status `Starting`, and the wait continues.

The exit status is 0 when the wait ends, 2 at the time limit, and 1 for an
error, for example a session that does not exist. The output is one line,
for example `The agent session bdm-root-myapp-2 is idle.` With `--json`,
the output is one JSON object with the fields `session`, `status`,
`exit_code`, `timed_out` and `result_file`. `status` is `idle`, `waiting`
or `exited`, else the last status at the time limit. `result_file` is the
path of the result file of the session when the file exists, else `null`.

```text
$ bdm wait bdm-root-myapp-2 --timeout 600 --json
{
  "session": "bdm-root-myapp-2",
  "status": "idle",
  "exit_code": null,
  "timed_out": false,
  "result_file": null
}
```

`bdm result` prints the result file of a helper session
(`<data>/sessions/<name>/result/result.md`) to stdout. The session can be
live or exited. A new project session does not take the name of a helper
session, so the result file stays until `bdm remove`. The text comes from an
agent, so `bdm` removes the escape sequences, the control characters other
than the line break and the tab, and the characters that a terminal does not
show, for example direction marks and zero-width characters. The exit status
is 1 when the file does not exist, is a symbolic link, is not a regular file,
has more than one hard link, or is larger than 1 MiB.

`bdm send` gives a follow-up prompt to an agent session with the status
`Idle`. It reads the status first. Each other status, for example `Starting`
before Codex submits its start prompt, gives exit status 1
and a message with the status, and the agent gets no key. When the agent
shows a dialog (`Waiting`), only the operator answers it: attach to the
session, or use the live focus of the TUI. Then `bdm` pastes the text into
the pane and presses `Enter`. The text comes from a file, or from stdin with
`--file -`, never from an argument. It must not be empty, must not be
larger than 1 MiB, and must not have a control character other than a line
break or a tab. A helper session cannot run `bdm send`. With `--wait`, the
command then waits as `bdm wait` does, with the same output and exit
status.

```bash
printf 'Fix the second finding, then run the tests.\n' > answer.md
bdm send bdm-root-myapp-2 --file answer.md --wait --json
```

Before the paste, `bdm` also reads the pane. When it finds a dialog that
the status does not show yet, for example a menu that you opened with a
slash command, the send fails with the status waiting.

One send to a session runs at a time. A second `bdm send` waits for the
first one, at most 20 seconds. It then usually fails with the status
running, because the agent works on the first prompt. After a send, the next
send to the same session waits until 5 seconds passed, so that `bdm` sees
the new status of the agent.

The checks and the paste are different steps. When the agent opens a
dialog between them, the text and `Enter` go to the dialog. This also
occurs with a dialog that `bdm` does not know.
