# Keys and mouse

Press `?` in `bdm` to see and search these keys.

| Key | Action |
| --- | --- |
| `j` `k` or `↓` `↑` | Move the selection |
| `g` `G` or `Home` `End` | Go to the title row `⌂ Project root` or to the last bead |
| `Alt-0` | Go to the title row `⌂ Project root`. Also during the focus on an agent or a terminal: the focus ends first. See [The number keys](#the-number-keys) |
| `Alt-1` to `Alt-9` | Go to a root bead: first the root beads in progress, from the top, then the closed root beads when `a` shows them. Also during the focus on an agent |
| `J` `K` or `Shift-↓` `Shift-↑` | Move the selection 13 rows down or up |
| `h` `l` or `←` `→` | Collapse or expand a bead. On the section `Pull requests`, hide or show its rows (also space) |
| `H` `L` or `Shift-←` `Shift-→` | Collapse or expand all beads |
| `/` | Filter the tree by id and title |
| `a` | Show or hide closed beads |
| `s` | Select the next sort mode of the beads: `default`, `priority`, `updated`, `created`, then `default` again. `bdm` keeps the sort mode for the next start of the workspace. A change of the setting `beads.sort` replaces the kept sort mode. See [The sort modes](#the-sort-modes) |
| `M` | Show your pull requests or those of all authors in the section `Pull requests` and in the Activity panel |
| `n` `N` | Go to the next or previous agent that waits for input |
| `Alt-Tab` | Go to the agent, the terminal, the [Activity panel](#the-activity-panel), the [Queue panel](#the-queue) or the [Deployments panel](#the-deployments-panel) that you used before the current one. A second `Alt-Tab` goes back. When one of them has the focus, the focus goes with the selection. When there is nothing to go back to, the focused program gets the key. See [The last pane](#the-last-pane) |
| `Tab` | Change the right panel between Details and Agent. On the title row `⌂ Project root`, the right panel shows only the project summary. On a project session row, Details is the project summary |
| `PgUp` `PgDn`, `Ctrl-u` `Ctrl-d` | Scroll the right panel: `PgUp` `PgDn` 3 lines, `Ctrl-u` `Ctrl-d` a half page. When Claude Code uses the alternate screen (Claude Code setting `"tui": "fullscreen"`), the keys go to the agent, and Claude Code scrolls its own output: `PgUp` `PgDn` send one wheel step, and `Ctrl-u` `Ctrl-d` send `PgUp` `PgDn` (a half screen). `/scroll-speed` in Claude Code sets the lines of one wheel step. `Esc` goes back to the live end |
| `d` | Show the diff in the right panel: of the selected pull request (`gh pr diff`), or of the branch of the selected agent with a worktree (`git diff <base>...HEAD`). In the diff view: `j` `k` scroll one line, `g` `G` go to the start or the end, `]` `[` go to the next or previous file, `d` or `Esc` closes the view. The view also closes when the selection changes |
| `Enter` on `◷ Activity` | Give the focus to the [Activity panel](#the-activity-panel) |
| `Enter` on `≡ Queue` | Open the queue in [the runs](#the-queue) |
| `Enter` on `▲ Deployments` | Give the focus to the [Deployments panel](#the-deployments-panel). The row shows only in a project with a link to a Vercel project |
| `Ctrl-z` | Change the full-screen mode on or off (setting `ui.full_screen_key`). The active panel fills the screen, and `bdm` hides the other panel. The same key shows the two panels again. Also during the focus on an agent or a terminal: the agent does not get the key. Only on a screen of 100 columns or more. See [The full-screen mode](#the-full-screen-mode) |
| `<` `>` | Make the tree panel narrower or wider, in steps of 5% of the screen width. Only on a screen of 100 columns or more. `bdm` keeps the last width for the next start of the workspace. A change of the setting `ui.tree_width` replaces the kept width |
| `t` | Open [the start window](#the-start-window) of the selected bead, of the project section or of the selected pull request. On a bead, the field `Work` also selects a workflow, one step or a coordinated run, `When` selects now or the queue, and `Advanced` shows the other fields of an agent. The fields of an agent are `Start` (the agent, or `Terminal`), `Task` and `Complexity` (the type and the complexity of the task for a [recommendation](routing.md#the-start-window): `a` selects the recommended profile; only with `routing.mode = "recommend"`), `Profile` (a [profile](configuration.md#the-profiles) that sets the agent, the model and the effort together, or `None`: the default agent with its settings; only when the project can use a profile), `Model` (a model from the list of the agent CLI, or `Default`: the agent uses its own setting; type to filter the list), `Effort` (the effort level of the agent, or `Default`: the agent uses its own setting; only for an agent and a model with effort levels), `Directory` (a new worktree or the project root for an agent, the project root or a worktree of the row for a terminal), `Branch` (the branch of the new worktree, for example `bug/abc-123`; the session and the worktree directory get the name `bdm-bug-abc-123`), `Finish at` (`none`: local work, or the stage of the bead that you confirm; also shows the expected paths and the plan with its holds; only when a stage, a feature branch or expected paths apply), `Prompt` (the bead prompt, or `Empty`: you type the first prompt) and `Files` (only for a project session: `Locked`, or `Unlocked` for an agent that can change the project files). `Tab` and `↑` `↓` select a field, `←` `→` change the value (also `h` `l` `j` `k` and space outside the fields `Model` and `Branch`), `Enter` starts, `Esc` closes the window (also `q` outside the fields `Model` and `Branch`). The window opens with the default values: the agent of the setting `agent.default`, the model of the setting `agents.<id>.model` and the effort of the setting `agents.<id>.effort` (else `Default`), a new git worktree (setting `agent.worktree`) and the prompt. Thus `t`, then `Enter`, starts an agent on the bead. On a pull request row, the window starts a review agent in a new detached worktree (ARCHITECTURE 8.17). On a row with a live agent, `bdm` asks before it starts a second agent. `Enter` on the row `+ Start in the project root` also opens the window. An empty field `Branch` gives the default branch `bead/<id>`. A branch has the form `<prefix>/<name>`, with one `/`. A start shows an error, and does not claim the bead, when the CLI of the agent is missing, when the model of the setting is not valid, when the agent does not have the effort level of the setting, or when the sandbox refuses the start. A profile that the agent does not have keeps the window open, with an error. While some beads are picked, the window starts one agent on each picked bead. See [The picked beads](#the-picked-beads) |
| `w` | Start an agent on the selected bead in the project root, without a worktree |
| `S` | Start an agent on the first ready bead that is not an epic, has no assignee and has no live agent |
| `P` | Start a project session: an agent in the project root, without a bead. The section `⌂ Project root` above the beads shows it. On a row of this section, the agent keys work as on a bead |
| `V` | Open the workflow editor: build, preview, save and reuse a workflow for the selected bead or a Linear issue, or select one step. `r` only simulates, and `t` opens the start window for real work. The key itself starts nothing. See [The workflow editor](#the-workflow-editor) |
| `W` | Show the runs of the selected bead or the project: their progress, their questions and their controls. The key itself starts nothing. See [The runs](#the-runs) |
| `O` | Show the details of the coordinated run that is not ended. Without such a run, open the start window with `Work` at `Coordinate`, for the selected epic or bead, or for the picked beads. This is an opt-in start: `t`, then `Enter`, does not change. See [The Delegate window](#the-delegate-window) |
| `T` | Start a terminal in the project root or in a worktree. `j` `k` select the directory, `Enter` starts the terminal and gives it the keyboard, `w` opens the directory in a window outside `bdm`, `Esc` closes the menu |
| `[` `]` | Select the previous or next agent session of the bead |
| `Enter` | Focus the selected agent or terminal: the keys go to it in the right panel. Only `Ctrl-q`, `Ctrl-z`, `Alt-Tab` and `Alt-0` to `Alt-9` stay in `bdm`. An `Alt` digit without a root bead also goes to the agent or the terminal |
| `Ctrl-q` | End the focus: the keys go to bdm again (setting `ui.focus_exit_key`) |
| `f` | Attach full screen to the selected agent or terminal (detach: `Ctrl-b d`). The terminal goes to `tmux attach`. For one panel of `bdm` on the full screen, use `Ctrl-z` |
| `x` | Stop the selected agent or terminal |
| `r` | Resume the selected agent after it exited. A project session is locked again |
| `U` | Unlock the project files for the selected project session. After `y`, `bdm` stops the agent when it runs, and resumes the same conversation. The agent can then change all files in the project root until the next resume |
| `F` | Show the request of an agent for `git pull --ff-only` in the project root. `y` runs the pull one time, `n` refuses it, `Esc` keeps the request. The title row `⌂ Project root` shows `F: pull?` while a request waits |
| `E` | Rename the selected agent or terminal. The dialog shows the custom name in a text field, and the default label below it. `Enter` saves the name, `Ctrl-r` or an empty name resets it to the default label, `Esc` closes the dialog. The custom name replaces the pane title or the program name in the tree, in the Agent view and in the project summary. It stays when `bdm` restarts |
| `D` | Remove the worktree and the record of the selected agent after it exited. The terminals in the worktree stop. In the dialog, `y` keeps the branch and `b` also deletes it with `git branch -d`, or as the branch of a merged pull request. git keeps a worktree with changes or untracked files, and `bdm` keeps a branch that is not merged. For an agent without a worktree, for example a project session, `y` in the dialog removes only the record |
| `u` | Push the branch of the selected agent and open a pull request. `j` `k` select the base branch, `Enter` pushes and opens the pull request, `Esc` closes the menu. The status bar shows `u pull request` for a branch with commits that are not in the base branch |
| `p` | Show the expected paths of the selected agent and its changes outside them. `y` accepts the shown changes, `j` `k` scroll, `Esc` closes the window. See [The expected paths of a bead](guide.md#the-expected-paths-of-a-bead) |
| Space | Pick the bead of the selected row, or remove it from the picked beads. Then the selection goes to the next bead. While some beads are picked, `c` `m` `C` `o` `y` and `t` apply to all picked beads. See [The picked beads](#the-picked-beads) |
| `c` | Claim the bead (`bd update --claim`), or the picked beads that are not closed |
| `m` | Change the status of the bead, or of the picked beads that are not closed: open, in progress, blocked or deferred |
| `C` | Close the bead, or the picked beads that are not closed. The reason is optional: an empty reason gives `Closed`. `bd` 1.3 refuses a bead with open children or an open blocker |
| `o` | Reopen a closed bead, or the picked beads that are closed |
| `+` | Create a bead. In the form, `Tab` and `↑` `↓` select a field, `←` `→` change the type, the priority, the parent or `Finish at`, `Space` on the field `Paths` opens a folder tree (`j` `k` move, `←` `→` close and open, `Space` selects, `Enter` goes back), and `Enter` creates the bead. In a text field of the left column, `Ctrl-j` or `Shift-Enter` starts a new line, and `Ctrl-g` opens the text in the editor. Type the labels with a comma between two labels |
| `e` | Edit the bead in the same form. `Enter` saves the changes |
| `y` | Copy the id of the selected bead to the clipboard. With picked beads, copy the ids of all picked beads on one line |
| `Esc` | Close a dialog. In the tree, one press does the first of these steps that applies: go back to the live end of the agent output, remove all beads from the picked beads, clear the filter |
| `Y` | Copy the path of the directory of the selected agent or terminal to the clipboard. On a row without an agent or a terminal, copy the path of the project root |
| `i` | Show what waits for you: the questions, the agent sessions that show a dialog, the approvals and the stops. These are [the runs](#the-runs) with the filter `Needs attention`. On a decision record, the key opens its question. See [The questions](#the-questions) |
| `Q` | Show the queue: the work that `bdm` starts next. These are [the runs](#the-runs) with the filter `Queued`. A second `Q` or `Esc` goes back. See [The queue](#the-queue) |
| `%` | Show the usage limits of Claude Code and Codex, and the number of agent sessions that work. While the window is open, `bdm` asks Codex for new values one time in 1 minute. `j` `k`, `PgUp` `PgDn`, `Ctrl-u` `Ctrl-d`, `g` and `G` scroll, `Esc`, `Enter`, `q` or `%` closes the window. See [capacity.md](capacity.md) |
| `B` | Open the browser of the conversation history: the past prompts and the visible replies of the agents in this project. In the list: `j` `k` move, `Enter` opens a conversation, `/` searches, `p` `b` `d` filter by provider, bead and period, `r` reads again, `Esc` closes. In a conversation: `j` `k` select an entry, `]` `[` go to the next or previous exchange, `g` shows the generated text, space and `x` mark entries, `s` opens the share window, `Esc` goes back. The history is off by default (setting `history.enabled`): then the key shows how to turn it on. See [The conversation history](history.md) |
| `?` | Show the next action on the selected work and the keys of each day. `Tab` shows all keys in groups, and `Tab` again shows fewer. Type a key or a word to search in all keys, also an old name such as `voyage` or `inbox`: the rows that do not match become gray. A search of one character finds only that key, so `s` and `S` are different. The keys that do nothing on the selected row are gray also without a search. `↑` `↓` `PgUp` `PgDn` scroll, `Ctrl-u` clears the search, `Esc` or `?` closes the help |
| `q` | Quit after a confirmation (`y` or `Enter`). The agents continue to run |
| `Ctrl-c` | Quit at once, without a confirmation |

## The Activity panel

Select `◷ Activity` in `⌂ Project root`. The keys `v`, `[` and `]`
also work before you give the panel the focus. See
[The Activity panel](guide.md#the-activity-panel) for the groups and counts.

| Key | Action |
| --- | --- |
| `v` | Go to the next view in the order `Today`, `Yesterday`, `7 days`, `Today`. Start at the most recent period of that view |
| `[` `]` | Go back or forward one day, or 7 days in the `7 days` view. Stop at today |
| `Enter` on the tree row | Give the focus to the panel |
| `j` `k` or `↓` `↑` in the panel | Go to the next or previous item. Skip the day counts and group titles |
| `PgUp` `PgDn` in the panel | Move the highlight up or down 3 items |
| `Ctrl-u` `Ctrl-d` in the panel | Move the highlight up or down half a page |
| `Enter` on an item | Select the bead, pull request or agent session in the tree. For a pull request without a row, select its bead if it has one |
| `Alt-Tab` after `Enter` on an item | Go back from the tree to the panel. See [The last pane](#the-last-pane) |
| `Esc` or the exit key (`ui.focus_exit_key`, default `Ctrl-q`) | End the focus. Keep `◷ Activity` selected |

## The questions

The window has the decision records: the questions of agents for the operator, also
those with an answer and those about a closed bead. `i` in [the runs](#the-runs) opens
it on the question of the selected run, or with all records. `i` on a decision record in the
tree opens it on this record. [decisions.md](decisions.md) gives the rules.

| Key | Action |
| --- | --- |
| `j` `k` or `↓` `↑`, `g` `G` | Select a record |
| `1`-`9` | Choose the option with this number. Type an optional reason, then `Enter` |
| `a` | Answer in free text |
| `d` | Defer the record, with an optional reason |
| `u` | End the deferral |
| `x` | Reject the proposal. The reason is necessary |
| `t` | Take over the work, with an optional reason |
| `Enter` | Go to the target bead of the record |
| `s` | Go to the session that asked |
| `PgUp` `PgDn` or `Ctrl-u` `Ctrl-d` | Scroll the lower part |
| `Tab` | Show all records, or only the current records |
| `R` | Load the records again |
| `Esc`, `q` or `i` | Go back to the runs, or close the window. In the input line, `Esc` goes back to the list |

An answer changes only the record. It types nothing into a session, starts nothing and
permits no publishing. When the selected record goes away, no other record gets the keys.

## The queue

`Q` on any row, and `Enter` on `≡ Queue` or a click on its panel, open
[the runs](#the-runs) with the filter `Queued`. The list has the work in the order of the
queue, with the place, the reason of the wait, the agent, who added it and the stage of
`Finish at`. Above the list are the used [agent slots](guide.md#agent-slots) and the pause of the
queue. [guide.md](guide.md#the-queue) gives the rules. When you select `≡ Queue` in
`⌂ Project root`, the right panel shows the same list, only to read.

Each key does the same as its command, with the same rules for the caller. The keys of
[the runs](#the-runs) work too.

| Key | Action | Command |
| --- | --- | --- |
| `+` | Add the picked beads. Without picked beads, add the bead that you selected last in the tree. The key opens [the start window](#the-start-window) with `When` at `Queue`. After it, the queue shows again | `bdm queue add` |
| `a` | Approve the entry of an agent. First the form selects the agent and `Finish at`, and `Enter` shows the plan. A workflow has no form. Only `y` at the end of the plan permits it | `bdm queue approve` |
| `a` on approved work that publishes | Show its plan now. `y` starts the work and permits this publishing | `bdm queue start` |
| `J` `K` or `Shift-↓` `Shift-↑` | Move the work one place down or up | `bdm queue move` |
| `x` | Remove the work from the queue after a confirmation (`y`) | `bdm queue remove` |
| `p`, `r` | Pause the selected work, or continue it. The other work continues | `bdm queue pause <bead>`, `bdm queue resume <bead>` |
| `P` | Pause the queue, or continue it | `bdm queue pause`, `bdm queue resume` |
| `Q` or `Esc` | Go back to the row that you selected before | |

In the form of an approval, `Tab` and `↑` `↓` select a field, and `←` `→` or space
change its value. `Enter` shows the plan. `Esc` or `q` closes the form without
a change. Long text continues in the next row. When the form is higher than the
screen, it shows the active field, and `PgUp` `PgDn` show the other rows.

- The field `Finish at` starts at `none`, as in the start window. Below it, the
  form shows the route of the stage, the base branch and the expected paths.
- In the form of an approval, the field `Agent` starts at the agent of the
  entry. The approval writes the agent that you select. The active field at the
  start is `Finish at`.

A change by a command or by another `bdm` shows in the panel after about one
second. The Queue row shows the number of beads that wait for your approval.

While something needs you, the right side of the status bar shows the number, for
example `i 2 need you`. It counts the runs and the questions, so it also has the
dialogs of the agents and the approvals. `i` shows them. On a screen of less than
70 columns, it shows only `i 2`. In a window, the number shows only when all keys
of the window have space.

## The Deployments panel

Select `▲ Deployments` in `⌂ Project root`. The row shows only when the
project root has a link to a Vercel project. See
[The Deployments panel](guide.md#the-deployments-panel) for the sections, the
requirements and the limits.

| Key | Action |
| --- | --- |
| `R` | Load the deployments again, with the beads and the pull requests. Also when the row shows `not available` |
| `Enter` on the tree row | Give the focus to the panel |
| `j` `k` or `↓` `↑` in the panel | Go to the next or previous heading or deployment |
| `PgUp` `PgDn` in the panel | Move the highlight up or down 3 headings or deployments |
| `Ctrl-u` `Ctrl-d` in the panel | Move the highlight up or down half a page |
| `l` or `→` in the panel | Open the section of the highlighted heading or deployment |
| `h` or `←` in the panel | Close the section of the highlighted heading or deployment |
| `Space` in the panel | Open or close the section of the highlighted heading or deployment |
| `Enter` on a heading | Open or close the section |
| `Enter` on a deployment | Select the bead of the branch of the deployment in the tree. Without a bead, select the row of the pull request of the deployment if it has one |
| `y` on a deployment | Copy the URL of the deployment to the clipboard. In `Preview`, copy the URL of the branch if the deployment has one |
| `Y` on a deployment | Copy the URL of the deployment to the clipboard |
| `Alt-Tab` after `Enter` on a deployment | Go back from the tree to the panel. The next focus starts at the same deployment. See [The last pane](#the-last-pane) |
| `Esc` or the exit key (`ui.focus_exit_key`, default `Ctrl-q`) | End the focus. Keep `▲ Deployments` selected |

The keys of the rows `in the panel`, `on a heading` and `on a deployment`
need the focus.
`R` works also without the focus.

## The picked beads

To apply one bead action to some beads, or to start an agent on each of
them, pick the beads, then press the key of the action.

Space on a bead row picks the bead. A second space on the row removes the
bead from the picked beads. After each space, the selection goes to the
next bead, so some presses of space pick the beads of some rows in
sequence. Space on a row that is not a bead row changes nothing. On the
section `Pull requests`, space hides or shows the rows of the section.

A picked bead has the marker `▌` at the left of its row. The status bar
shows the number of picked beads at all times, for example `▌ 3 picked`. A
picked bead stays picked when you hide it: with a query, with `A` or `a`, or
with a collapse of its parent. An action applies to all picked beads, also
to those that you hide in this way.

A picked bead does not stay picked when it leaves the list for a different
reason. For example, an agent closes the bead and the tree does not show
closed beads, or the agent of the bead ends while `A` shows only the beads
with an agent. The status bar then shows the number of these beads:
`The list does not show 2 picked beads now. They are not picked.` A bead
that changes while you hide it stays picked. A bead that leaves the
workspace leaves the picked beads.

A dialog that you open for the picked beads follows them while it is open.
This applies to the status menu, the close reason input and the start window,
also for the queue and for a coordinated run:

- A bead that does not stay picked also leaves the dialog. The numbers and
  the scope in the dialog change at once, and the other values that you
  entered stay. A picked bead that closes but stays in the list is skipped by
  the status menu and the close reason input.
- The dialog never applies to the selected bead in place of the picked
  beads. When no bead is left, the dialog stays open, and the key that
  confirms it changes nothing and shows a message, for example
  `Changed 0 beads. No bead is picked.`
- A bead that you hide stays in the dialog.

A dialog that you open without picked beads keeps its bead.

While some beads are picked, these keys apply to the picked beads and not
to the selected bead:

| Key | Action |
| --- | --- |
| `y` | Copy the ids of all picked beads on one line, with one space between them, in the order of the tree. The line is correct input for `bd close` or `bd show` |
| `c` | Claim all picked beads that are not closed |
| `m` | Open the status menu. The status applies to all picked beads that are not closed |
| `C` | Open the input of the close reason. The one reason applies to all picked beads that are not closed |
| `o` | Reopen all picked beads that are closed |
| `t` | Open the start window. `Enter` starts one agent on each picked bead that has no live agent |
| `Esc` | Remove all beads from the picked beads. The next `Esc` clears the filter |

The other keys, for example `e`, `w` and the other agent keys, apply to the
selected row.

`bdm` skips a picked bead to which the action does not apply. The titles of
the status menu and of the close reason input give the number of beads that
change, for example `Close 2 of 3 picked beads`. The message in the status
bar gives the number of changed beads, and the number of skipped beads when
the action skipped some: `Closed 2 beads. Skipped 1 closed bead.` When the
action applies to no picked bead, `bdm` runs no `bd` command, and the beads
stay picked.

`bdm` runs one `bd` command for one action on the picked beads. After a
success of `c`, `m`, `C` or `o`, no bead is picked. But when a dialog for the
picked beads is open at that time, they stay picked. `y` keeps the picked
beads. When `bd` fails for some of the beads, the other beads have the
change. Then `bdm` loads the beads again, shows the error of `bd` with the
ids of the beads that failed, and keeps the picked beads. One exception:
`bd close` 1.3 changes no bead when it does not know one of the ids.

`t` opens the start window for the picked beads, also when the selected
row is not a bead. The title gives the number of beads, for example
`Start on 2 of 3 picked beads`. `Enter` starts one agent on each bead. All
agents get the values of the window: the agent, the model, the effort, the
directory and the prompt. For a workflow or one step, use one bead. `Coordinate` gives
one run for all picked beads, and `When` at `Queue` adds each bead to the queue. The
window has no choice `Terminal` and no field
`Branch`: each new worktree gets the default branch `bead/<id>` of its
bead. `bdm` skips a picked bead that has a live agent or an agent that is
starting. For a second agent on a bead, remove the picked beads with `Esc`,
then press `t` on the row of the bead. `Enter` also removes all beads from
the picked beads. The message in the status bar gives the number of beads,
and the number of skipped beads when the start skipped some:
`Starting Claude Code on 2 beads… Skipped 1 bead with a live agent.` When
each picked bead has a live agent, no window opens, and the beads stay
picked. When the start fails for some beads, one dialog shows the ids of
these beads and the errors.

A pick with the mouse and a pick of a range of rows are not available.

## The sort modes

The tree shows the beads in three groups: the beads in progress, the other
open beads, and the closed beads. A sort mode gives the order of the beads
in each group. Each sort mode keeps the three groups. `s` selects the next
sort mode:

| Sort mode | Order in each group |
| --- | --- |
| `default` | The beads in progress: the newest agent start first, then by priority. The other open beads: by priority, then by status (open, blocked, deferred). The closed beads: the oldest change first |
| `priority` | By priority |
| `updated` | The newest change first |
| `created` | The newest bead first |

The id decides the rest. The order applies to the root beads and to the
children of each bead. The selection stays on its bead. The status bar
shows the name of the new sort mode. The title of the tree panel shows a
sort mode that is not `default`, for example `· by priority`.

`bdm` keeps the sort mode for the next start of the workspace. Without a
kept sort mode, the setting `beads.sort` gives the sort mode at the start.
A change of the setting replaces the kept sort mode.

## The start window

`t` opens the window for the selected bead, or for the picked beads. `t`, then `Enter`,
starts one agent with the defaults of the settings. No other choice is necessary, and no
question follows.

| Field | Value |
| --- | --- |
| `Work` | `One agent`; `Workflow`: a workflow of `bdm` or a saved one; `One step`, for example one check; `Coordinate`: one run with a coordinator |
| `Start` | `One agent`: the agent, or `Terminal` |
| `Steps of` | The workflow or the step. `e` opens [the workflow editor](#the-workflow-editor) with it |
| `Target`, `Commit` and other values | The values that the selected steps need |
| `Run as` | `Real work` or `Simulation`. A simulation changes no bead, starts no agent and uses no network |
| `Push to` | Only for a workflow that publishes: the remote that you permit |
| `When` | `Now`, or `Queue`: the work starts when an agent slot is free. A simulation and a coordinated run cannot wait |
| `Advanced` | `Shown` gives the other fields. `Hidden` gives their values in one line |

The window also shows the steps, and with `Finish at` where the work stops. A missing
check, an agent that is not available, a closed bead or a setting that is off shows in red
before you start, and `Enter` starts nothing.

| Key | Action |
| --- | --- |
| `Tab` `↓` or `Shift-Tab` `↑` | Go to the next or previous field |
| `←` `→` | Change the value. In a field that is not a text field, `h` `l` `j` `k` and space do the same |
| `PgUp` `PgDn` | Show the other rows when the window is higher than the screen |
| `Enter` | `One agent`: start it, or add it to the queue. Other work: show the plan. This starts nothing |
| `Esc` | Close the window, or go back to the workflow editor. In a field that is not a text field, `q` does the same |

**The plan.** A workflow, one step and a coordinated run show the whole plan first. The
title and the question tell what follows: `REAL WORK`, `REAL WORK in the queue` or
`SIMULATION`.

| Key | Action |
| --- | --- |
| `j` `k` or `↓` `↑`, `PgUp` `PgDn`, `g` `G` or `Home` `End` | Scroll the text |
| `y` | Start exactly this plan, and permit the publishing that the text shows. The key works only when the end of the text is visible |
| `n`, `q` or `Esc` | Go back to the window. Nothing starts |

`Enter` is not a yes. `bdm` makes the plan again after your `y`. When the plan is not the
same, nothing starts. When the bead or the picked beads change, the plan goes away.

**The queue.** With `When` at `Queue`, an agent starts with the settings of that time. Only
the agent and the stage of the bead are in the entry. With picked beads, `Finish at` is one
choice for all of them: `none`, or the stage that the window shows for each bead. `bdm`
does not add a bead that has an agent or an entry, and it shows the reason. For a workflow
that publishes, `y` only adds the entry. You permit the publishing with
`bdm queue start <bead>`.

### A coordinated run

`Workflow` selects `Plan beads`, `Implement beads` or `Deliver beads`. The scope is the
picked beads, else the selected bead. An epic in the scope is the epic of the run. A bead
that does not stay picked leaves the scope, and when no picked bead is left, no run starts.

| Field | Value |
| --- | --- |
| `Exclude` | Implement an epic: the beads that the run does not touch, with a comma between two ids |
| `Source run` | Deliver: the ended implement run, the newest one first |
| `Publishing` | Deliver: `Off`, or the remote that the run can publish to. For a remote that `bdm` cannot use, the window shows the reason |
| `Target branch` | Only with a publishing: the target branch of the pull request |

`Advanced` has these fields:

| Field | Value |
| --- | --- |
| `Goal` | The outcome that you want. Empty: the goal that the window shows |
| `Base branch` | Deliver: the base branch of the proposal |
| `Coordinator`, `Workers`, `Reviews` | The agents. The model and the effort come from the settings. To set them for one run, use `bdm delegate` |
| `Profiles` | Implement, when the configuration has a list of profiles: one agent for all workers, or [a profile for each bead](delegation.md#a-profile-for-each-bead) |
| `Max workers`, `Max attempts` | The run limits. They cannot be more than `delegate.max_workers` and `delegate.max_attempts` |

A deliver run needs an ended implement run with a verified bead. Without picked beads, its
scope is all verified beads of the source run. After a change of the mode, and each time the
window opens, `Publishing` is `Off` and `Profiles` has its default. The publishing also covers
later commits that you did not see: see
[The approval points](delegation.md#the-approval-points). After the start, the Delegate
window shows the run.

## The workflow editor

A workflow is a list of steps for one issue, with a rule for each failure. The
files of `bdm` and the older commands have [the old names](guide.md#the-old-names).

`V` opens the editor on the selected bead. The editor keeps this issue, also
when another process changes the beads. `i` selects another issue: type a
bead id, a Linear key such as `ENG-123`, or the address of a Linear issue.
To open, edit or save a workflow starts nothing. The editor shows a preview of a
plan, and it can simulate the plan. For real work, `t` opens
[the start window](#the-start-window) with the steps and the values of the editor.
`Esc` in that window goes back to the editor, and no change is lost. See
[Workflows](guide.md#workflows) for the rules. The keys `t` and `w`
start an agent directly, as before.

The first list shows the workflows of `bdm`, the saved workflows, the recent
workflows, the step library and the steps that ran alone on this issue.
The selected row shows why it is not ready.

| Key | Action |
| --- | --- |
| `j` `k`, `g` `G` | Move the selection |
| `Tab` | Go to the next section |
| `Enter` | Open the workflow or the step in the editor |
| `p` | Show the preview of the row. If a value is missing, the editor opens and the status bar shows the reason |
| `r` | Show the question before a simulation of the row. A missing value does the same as for `p` |
| `t` | Open the start window for real work with the row |
| `i` | Select another issue |
| Space | Mark a step that ran alone |
| `s` | Propose a new workflow from two or more marked steps, in the order of their runs. You can edit it before you save it. It gets no retry, value, permission or result |
| `Esc` | Close the window |

The editor always has a copy. A change of a recent workflow or of a workflow of
`bdm` does not change the original, and no run that exists changes. The editor shows the
steps, the recovery of each step, the start values, what may leave the machine in
a real run, and each problem:

| Key | Action |
| --- | --- |
| `Enter` or `e` | Edit the selected step or start value |
| `a` | Add a step from the library after the selected one |
| `c` | Repeat the selected step. The copy has its own id and settings |
| `x` | Remove the selected step |
| `J` `K` or `Shift-↓` `Shift-↑` | Move the step down or up |
| `n` | Change the name |
| `s` | Save the workflow. For a saved workflow, this replaces its entry |
| `S` | Save a copy with another name |
| `i` | Select another issue |
| `p` | Show the preview |
| `r` | Show the question before a simulation |
| `t` | Open the start window for real work with these steps |
| `PgUp` `PgDn` | Scroll |
| `Esc` | Go back. The window asks before it drops a change |

One step alone has only `Enter`, `p`, `t`, `r`, `i` and the scroll keys.

A return goes to a step, not to a position. When a move or a remove
changes what a return runs again, the window shows the route before and
after the change. Only `y` makes the change.

In the form of a step, `Tab` and `↑` `↓` select a field, and `←` `→`
change a choice. Space marks a check. `Ctrl-j` or `Shift-Enter` adds a line
to the instructions. `Enter` keeps the values, and `Esc` drops them.

**Preview and simulation.** The two windows show the issue, the branch and the
complete plan. The preview is only to read: no key of it starts work, and `r` goes
to the question before the simulation. In the question, only `y` starts the
simulation, `Enter` does not, and `p` goes back to the preview. A workflow that
writes to a remote service has a preview and no simulation. When the bead changes,
closes or goes away, or when an agent starts on it, both windows close and nothing
starts.

## The runs

`W` opens the runs of the selected bead. Without a run on the bead, or without a
selected bead, it opens the runs of the project. A run is one execution of work: an
agent, a queue entry, a workflow or a coordinated run. To open the list and to move in it
changes nothing. [The guide](guide.md#runs) tells the groups and the states.

| Key | Action |
| --- | --- |
| `j` `k`, `g` `G` | Move the selection, or the text of one run |
| `←` `→` or `h` `l` | Change the filter: All, Needs attention, Running, Queued, Finished |
| `Tab` | Change between the runs of the bead and those of the project |
| `Enter` | Show the steps, the attempts, the agents, the checks and the pull request of the run |
| `s` | Go to the agent of the run and its live pane |
| `b` | Go to the bead of the run in the tree |
| `i` | Show the question of the run, or all questions |
| `a` | Do the next action: open a dialog in its session, answer a question, read the plan of an approval. When the run has several requests or several possible actions, a menu shows them |
| `p`, `r` | Pause the run, or resume it. An action that runs continues. For an agent that ended, `r` resumes its session |
| `R` | Run the step that failed last one more time |
| `T` | Continue manually: you take the remaining work and the run ends. For a coordinated run, a menu has the whole run, one bead, and the rejection of a proposal. No session stops |
| `x` | Stop one agent. The run does not end. In the queue, remove the work |
| `D` | Remove the record and the worktree of an agent that ended. The branch stays |
| `c` | Show the report and the repairs of a coordinated run. See [The Delegate window](#the-delegate-window) |
| `e` | Change the remaining steps of a paused workflow |
| `f` | Give the agent the whole screen (`tmux attach`) |
| `J` `K`, `P`, `+` | Change the queue. See [The queue](#the-queue) |
| `Q` | Select the filter `Queued`. It has the whole queue, also the entries that wait for your approval. `bdm run summary` counts those in `needs_attention`, so its `queued` can be smaller |
| `t` | Open [the start window](#the-start-window) |
| `y` | Copy the address of the pull request, else the evidence of the last attempt |
| `Esc` | Go back to the list, or close it |

The status bar and the details show only the keys that the run has now. Another key tells
why its action is not possible. An action with a consequence asks first, and only `y`
confirms it. For a workflow, the pause, the answer and the takeover ask for an optional text, and
`Enter` sends them. When the run changes during the question, the question closes and `bdm` sends
nothing. When a selected run goes away, no other run gets its keys.

A dialog of an agent CLI gets its answer only in the session: `a` opens the
session of this agent, and `bdm` types nothing. An answer on a decision record does not resume
a run: press `r` after it. A question that is only on the run, for example about a closed bead, has
no record: after its answer, the run continues at once.

In the editor of the remaining steps, the keys are those of the
[workflow editor](#the-workflow-editor), without `i`, `n`, `S`, `p` and `r`. `s` shows the change. `y` saves it. When the change does more outside the
machine, only `A` saves it.

## The Delegate window

A project has one coordinated run that is not ended. When the project has such a run,
`O` opens its details in [the runs](#the-runs). There, `p` pauses it, `T` takes over the run or
one bead, `a` shows the plan of a proposal, and `c` opens the Delegate window with the report
and the repairs. Without such a run, `O` opens
[the start window](#the-start-window) with `Work` at `Coordinate`. See
[Coordinated runs](delegation.md) for the three modes and their limits.

The start needs tmux. With `delegate.enabled = false`, `O` opens no window and
the status bar tells you why.

### The run view

For a plan run or an implement run that is not ended, the run view shows the
recovery summary of `bdm delegate recover`: the completed work, the active
workers, the blockers, the unresolved checks, the pending questions and the
changes since your last visit. A bead that needs you comes first. When the
window shows the summary, it counts as your visit.

`Tab` shows the report of `bdm delegate status` in place of the summary. An
ended run and a deliver run have only the report. The report has the run, its
coordinator and the beads of the run with their sessions. It also has the
beads that a dispatch can start, and the beads that do not start now with the
reason. For a deliver run, it has the proposal, the verdict and the next
steps. The view does not change with time. Press `r` to read the run again.

| Key | Action |
| --- | --- |
| `j` `k` or `↓` `↑` | Scroll one line |
| `PgUp` `PgDn` | Scroll 10 lines |
| `g` `G` or `Home` `End` | Go to the first or last line |
| `r` | Read the run again |
| `Tab` | Show the report, or the summary again |
| `c` | Give the run a new coordinator when the earlier one is gone (`bdm delegate replace-coordinator`) |
| `t` | Implement run: start a worker again on the bead of the window, in the worktree of the worker that is gone (`bdm delegate restart`) |
| `w` | Implement run: record the session of a start that stopped before its end as the worker of the bead (`bdm delegate adopt`) |
| `s` | Implement run: give a stopped step or an abandoned claim of the bead a clear state (`bdm delegate settle`) |
| `[` `]` | Go to another bead that has a repair |
| `Esc` or `q` | Go back to the details of the run. The run continues |

The keys `c`, `t`, `w` and `s` do the recovery actions. Below the summary, the
window shows the actions that are possible now. Each key first reads the state
again. When the action is not possible, the status bar tells you why. Else the
window shows what the action does and asks: `y` or `Enter` confirms, `n` or
`Esc` cancels. When the state changes during the question, nothing happens: the
status bar shows the error, and the summary loads again. The bead of the window is the
bead that you selected in the tree. Without it, the window takes the first bead with a repair.
[Recover a run](delegation.md#recover-a-run) gives the full procedure and the
meaning of each finding.

A deliver run has no recovery for now. The window shows its report, and the keys
`c`, `t`, `w` and `s` only tell you this.

The window has no key to publish, verify, integrate, review, check or fix.
Use the [commands](delegation.md#the-workflow) in a shell. To give a reason
for a reject, use `bdm delegate reject --reason-file <file>`.

### A run that needs you

When you start `bdm` and the open run needs you, the status bar counts it in
`i 1 needs you`. `i` or `O` shows the run. `bdm` opens no window and starts
nothing by itself. It does not count a run that needs nothing from you or an
ended run.

## The number keys

`Alt-0` to `Alt-9` work as `Cmd` and a digit in a browser. Only root
beads get a number. Child beads and open beads get no number.

Hold `Alt` to see the numbers in the tree (setting `ui.number_hints`,
default `auto`). Each number replaces the expand arrow of its row, or `⌂`
of the title row. Only a terminal with the kitty keyboard protocol tells
`bdm` that `Alt` is held: kitty, Ghostty, WezTerm and foot. In other
terminals the keys work, but the numbers do not show. Set
`ui.number_hints = "always"` to see the numbers all the time.

With `auto`, keys that you type with AltGr, for example `[` on a German
layout, do nothing in the tree view. The terminal does not tell `bdm` the
character. Set `ui.number_hints` to `always` or `never` to use these keys.

On macOS, `Option` must send `Alt`:

| Terminal | Setting |
| --- | --- |
| iTerm2 | Profiles > Keys > Left Option key: Esc+ |
| Ghostty | `macos-option-as-alt = true` |
| kitty | `macos_option_as_alt yes` |
| WezTerm | `send_composed_key_when_left_alt_is_pressed = false` |
| macOS Terminal | Settings > Profiles > Keyboard > Use Option as Meta key |

To use `Cmd` and a digit, map the key in your terminal to `Alt` and the
digit, for example `keybind = cmd+1=esc:1` in Ghostty or
`map cmd+1 send_text all \x1b1` in kitty.

## The last pane

`Alt-Tab` goes to the agent, the terminal, the Activity panel, the Queue
panel or the Deployments panel that you used before the current
one. `Alt-Tab` on a desktop goes to the last window in the same way. A
second `Alt-Tab` goes back. Thus `Alt-Tab` changes between two of them, for
example two agents, an agent and a terminal, or an agent and the
Activity panel.

- An agent, a terminal, the Activity panel, the Queue panel or the Deployments
  panel counts as used in two cases. You select its row with a key that
  does not move the selection by rows. Or you press such a key on its row.
  Examples are `Enter`, `Tab`, `n`, `g` and a click. The rows that `j` `k`,
  the arrows and the wheel only pass do not count. A mouse event that does
  nothing, for example a right click, does not count.
- For an agent or a terminal, `Alt-Tab` selects the row and shows the
  Agent view. It expands the parents of a collapsed bead. For
  the Activity panel, the Queue panel or the Deployments panel, `Alt-Tab`
  selects its row
  and shows it in the right panel.
- When an agent, a terminal, the Activity panel or the
  Deployments panel has the focus, the focus goes with the selection. The
  agent does not get the key.
- `Alt-Tab` skips an agent that exited, a terminal that ended, and a row
  that the filter hides. When there is nothing to go back to, the status
  bar shows a message.
- During the focus on an agent or a terminal, when there is nothing to go
  back to, the focus stays and the focused program gets `Alt-Tab`. Thus a
  program in a terminal can use `Alt-Tab` only while there is nothing to go
  back to.

On macOS, `Option` must send `Alt`, as for the number keys. On Linux, the
desktop often uses `Alt-Tab` to change the window. Then map another key in
your terminal to `Esc` and `Tab`, for example
`keybind = ctrl+tab=text:\x1b\t` in Ghostty or
`map ctrl+tab send_text all \x1b\t` in kitty.

## The full-screen mode

`Ctrl-z` gives the screen to the active panel. `bdm` hides the other panel.
A second `Ctrl-z` shows the two panels again.

- The right panel is the active panel while it has the keys: during the
  focus on an agent or a terminal, in the diff view, and during the focus
  on the Activity panel or the Deployments panel. In
  all other conditions, the tree panel is the active panel.
- In the full-screen mode, the keys work as on a screen of less than 100
  columns. `Tab` shows the other panel on the full screen. In the right
  panel, `Tab` changes the view first, and `Esc` goes back to the tree
  panel. In the Activity panel or in the
  Deployments panel, `Tab` ends the focus and shows the tree panel. `Enter`
  on an agent shows the right panel and gives the focus to the agent. The
  mode stays on until the next `Ctrl-z`.
- The pane of the agent gets the size of the full-screen right panel. Thus
  the agent has more columns for its output.
- During the focus, `Ctrl-z` stays in `bdm`. The agent or the program in
  the terminal does not get the key. Claude Code and a shell use `Ctrl-z`
  to suspend a program. To use `Ctrl-z` there, set another key, for
  example `full_screen_key = "alt-z"` or `"f11"` in the section `[ui]` of
  the configuration file. The key must have Ctrl or Alt, or be a function
  key.
- `<`, `>` and a drag of the separator need the two panels.
- A screen of less than 100 columns shows one panel at all times. The key
  shows a message there.

The full-screen mode is different from `f`. The key `f` gives the terminal
to `tmux attach`, and `bdm` is not on the screen then. In the full-screen
mode, the panel stays in `bdm`, with its status bar and its keys.

## The mouse

`bdm` reads the mouse (setting `ui.mouse`, default `true`):

| Mouse | Action |
| --- | --- |
| Click on a row of the tree | Select the bead, the title row `⌂ Project root`, a project session, the start row, a terminal, `◷ Activity`, `≡ Queue`, `▲ Deployments` or a pull request. A click never starts an agent |
| Click on `▸` `▾` | Collapse or expand the bead, hide or show the rows of the section `Pull requests`, or open or close a section of the Deployments panel |
| Click on the tab `Agent` or `Details` in the right panel title | Change the right panel view, as `Tab` does |
| Click in the Agent view of the right panel | Focus the agent or the terminal, as `Enter` does. The click does not resume an agent that exited |
| Click in the Activity panel | Give the focus to the panel. A click on an item also highlights it |
| Wheel over the Activity panel during the focus | Move the highlight 3 items for each wheel step |
| Click in the Queue panel | Open [the queue](#the-queue) in the runs |
| Click in the Deployments panel | Give the focus to the panel. A click on a heading or a deployment also highlights it |
| Wheel over the Deployments panel during the focus | Move the highlight 3 headings or deployments for each wheel step |
| Drag in a panel | Select text in the panel. A drag past the top or the bottom edge scrolls the Details view or the agent output. The release copies the text to the clipboard |
| Wheel over the tree | Move the selection one row for each wheel step |
| Wheel over the right panel | Scroll the Details view or the agent output 3 lines for each wheel step. When Claude Code uses the alternate screen, each wheel step goes to the agent, and Claude Code scrolls as with the wheel in its own terminal. When the program in the alternate screen does not read the mouse, 3 wheel steps in one direction send one `PgUp` or `PgDn` to the agent |
| Wheel while the help is open | Scroll the help |
| Drag the line between the panels | Make the tree panel narrower or wider. Only on a screen of 100 columns or more. `bdm` keeps the width for the next start, as for `<` and `>` |

During the focus on an agent, the wheel over the right panel scrolls, and a
drag selects text. A click in the tree ends the focus and selects the row
under the mouse. `bdm` ignores the other mouse events during the focus.
While a dialog is open, `bdm` ignores the mouse.

A drag selects text in one panel only. The borders, the separator and the
other panel are never in the selection. A drag out of the panel stops at
the edge of the panel. In the Details view and in the agent output, keep
the mouse above or below the panel to scroll it: the selection stays on
its text and grows with the scroll. The scroll is faster after each
second. The agent output scrolls up to the start of its history and down
to the live end. The tree panel does not scroll. The release copies the
text to the system clipboard, and the status bar shows the number of
lines. The copy has all selected lines, also the lines that scrolled out
of the panel. Each row that `bdm` shows gives one line. Thus a long line
that `bdm` wraps gives more than one line.

To copy, also with `y` and `Y`, `bdm` uses `pbcopy` on macOS, and
`wl-copy`, `xclip` or `xsel` on Linux. When no program works, and in an SSH session, `bdm` sends the text
to the terminal with the OSC 52 sequence. Some terminals accept the OSC 52
sequence only after a change of a setting, for example "Applications in
terminal may access clipboard" in iTerm2. In an outer tmux, the OSC 52
sequence needs `set -g set-clipboard on`.

To select text across the panels or in a dialog, use the selection of the
terminal. Hold the modifier key of your terminal while you drag:

| Terminal | Modifier |
| --- | --- |
| iTerm2 | `Option` |
| macOS Terminal | `Cmd-R` (View > Allow Mouse Reporting) turns the mouse reporting off. Drag to select, then press `Cmd-R` again |
| kitty, WezTerm, Alacritty, Ghostty, GNOME Terminal, Konsole, Windows Terminal, xterm, foot | `Shift` |

The setting `ui.mouse = false` stops the mouse in `bdm`. Then the
terminal keeps its own text selection.

Inside an outer tmux, `bdm` gets the mouse events when its pane is the
active pane. With `set -g mouse on` in the outer tmux, the default tmux key
bindings also send the clicks, the drags and the wheel to `bdm`. The
modifier key of the terminal selects text also through tmux.

## The terminal title

`bdm` sets the terminal title to the project name and `bdm`, for example
`myapp · bdm`. Thus two `bdm` windows of two projects have different
titles. The project name is the directory name of the project root, as in
the session names. `bdm` removes the control characters from the name.

At the exit and before an attach, `bdm` gives back your title. This needs a
terminal with a title stack (the XTWINOPS sequences `CSI 22;0t` and
`CSI 23;0t`). Other terminals keep the title `myapp · bdm` after the exit,
until your shell or another program sets the title again.
