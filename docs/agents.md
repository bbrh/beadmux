# Supported agents

| Agent | Id | Checked version | Status from | Resume (`r`, `bdm resume`) |
| --- | --- | --- | --- | --- |
| Claude Code | `claude` | 2.1.336 | Hooks, then pane parsing | The same conversation (`claude --resume <id>`) |
| Codex | `codex` | codex-cli 0.170.0 | Pane parsing | The newest Codex session of the working directory (`codex resume --last`) |
| OpenCode | `opencode` | 1.18.3 | Pane parsing | The same conversation (`opencode --session <id>`) |

- The setting `agent.default` selects the agent of `w`, `S`, `P` and
  `bdm start`, and the first choice of the start window (`t`). The default
  is `claude`. `bdm start --agent <id>` and the start window select the
  agent of one start.
- Codex gets the system prompt of `bdm` as `developer_instructions`. The
  setting `agents.codex.permission_mode` is the Codex sandbox mode
  (`read-only`, `workspace-write` or `danger-full-access`). An unlocked
  project session of Codex gets `workspace-write`. A locked one gets
  `danger-full-access` in the outer sandbox of `bdm`, because the sandbox of
  Codex cannot start there (see
  [sandbox.md](sandbox.md#the-lock-of-a-project-session)). A sandboxed bead session refuses each
  mode, because the sandbox of `bdm` replaces it.
- A project session of Claude Code or Codex gets a different system prompt:
  the `bdm` commands that start and control helper sessions, for example
  `bdm review <number> --agent codex --json`. The text also tells the agent
  to start an agent on a bead with `bdm start <bead id>`, and not to change
  the files of the project itself. A helper session in the
  project root does not get this text. A locked session gets a note about the
  lock at the end of the system prompt, also a helper session. The setting
  `agents.<id>.project_system_prompt` replaces the text, and `""` gives no
  text. See [configuration.md](configuration.md).
- A project session of Claude Code gets the plugin `bdm` with the skill
  `/bdm:harvest`, which brings the finished work of the agent sessions to
  the end (see [guide.md](guide.md#the-project-root)). For a session with a
  confirmed stage, the skill runs `bdm promote --json`. It reports the holds,
  also the hold `evaluator` of the [LLM evaluator](guide.md#the-llm-evaluator),
  and never releases one. The launch key
  `plugin_dir_args` of the agent definition gives the plugin directory to
  the agent, with the placeholder `{path}`. The built-in definition of
  Claude Code has `plugin_dir_args = ["--plugin-dir", "{path}"]`. At each
  start and each resume of a project session, `bdm` writes the plugin
  files into `<data>/sessions/<session>/plugin` and gives this directory.
  `bdm` writes nothing below `~/.claude`. The definitions of Codex and
  OpenCode do not have the key, so their sessions get no plugin. A bead
  session, a review session and a helper session get no plugin.
- The setting `agents.<id>.model` gives the model of each start. The start
  window and `bdm start --model <model>` select the model of one start.
  Without a model, the agent uses its own setting. A resume gives the model
  of the start again. `bdm` accepts each name that is not empty and does not
  start with `-`. The agent CLI decides if the name is correct.
- `bdm` has no list of models. The start window asks the installed CLI:
  `claude -p` with a control request, `codex debug models` or
  `opencode models`. These commands send no prompt to a model. Claude Code
  and Codex also give the effort levels of each model.
  - When the command fails, the window shows `no model list` and the reason.
    You can still start the agent with `Default` or with the setting. Open
    the window again for a new try.
  - The command does not run in the project. Thus a provider that only the
    `opencode.json` of the project defines is not in the list. Use
    `agents.opencode.model` or `bdm start --model` for its models.
  - A model from `bdm` replaces a `--model` or `-m` flag in
    `agents.<id>.args`.
- Claude Code and Codex have effort levels. The setting
  `agents.<id>.effort` gives the level of each start. The start window and
  `bdm start --effort <level>` select the level of one start. Without a
  level, the agent uses its own setting.
  - Claude Code: `low`, `medium`, `high`, `xhigh` and `max`.
  - Codex: `low`, `medium`, `high`, `xhigh`, `max` and `ultra`. Some Codex
    models do not have `max` or `ultra`.
  - When you select a model in the start window, the window shows the levels
    of this model. `bdm start` and the setting accept only the levels of the
    two lists above, and `bdm` does not compare them with the model.
- A profile gives the agent, the model and the effort one name:
  `bdm start <id> --profile <name>`, or the field `Profile` of the start window.
  Before the start, `bdm` compares the profile with the model list of the agent
  CLI. See [The profiles](configuration.md#the-profiles).
- OpenCode gets the bead prompt with `--prompt`. OpenCode has no flag for a
  system prompt, a permission mode or an effort, so `bdm` gives none. Thus
  the agent of an OpenCode project session does not get the commands for
  helper sessions.
- Claude Code and Codex have a sandbox in `bdm`. OpenCode has no sandbox,
  so a bead start of OpenCode needs `--no-sandbox` or
  `agent.sandbox = false`. See [sandbox.md](sandbox.md).
- Codex and OpenCode make their own session id after the start, so `bdm`
  cannot give a session id. Two Codex sessions in the same directory, for
  example two project sessions, share `resume --last`: a resume can open the
  conversation of the other session.
- `bdm` finds the OpenCode session id with
  `opencode session list --format json`: the session that OpenCode made in
  the working directory of the agent session during its run. The TUI looks
  for it while the agent runs. A resume looks for it again when the record
  does not have it. `bdm ls --json` shows it as `agent_session_id`. OpenCode
  makes a session only when it gets the first prompt, so a project session
  that got no prompt cannot resume.
- Codex has hooks, but each new hook needs a review in the Codex screen, and
  the review writes to `~/.codex/config.toml`. Thus `bdm` uses no Codex
  hooks. The status of Codex and OpenCode comes from pane parsing only, so a
  status change can take up to one second longer. Before Codex submits the
  start prompt, its pane looks idle. `bdm` then shows `starting`, for at most
  5 minutes.

## The usage limits

`bdm` records how much of the usage limits of Claude Code and Codex is used. It
sends no prompt for this, and it stores no account data. `bdm capacity` and the key
`%` show the values: see [capacity.md](capacity.md).

- **Claude Code** gives its limits to its status line command. Thus each Claude
  Code session of `bdm` gets the command `bdm status-line`. It records the limits
  and then runs your own status line command, so your status line stays. `bdm`
  does not change your settings.
  - Claude Code gives limits only for a Pro, Max or Ultra plan, or behind a
    gateway with a spend limit. With an API key, there are none.
  - Claude Code can give values at the start of a session, before the first
    answer. These can be old, so `bdm` marks them as values of unknown age. It
    uses them only when it has no other value for the window.
  - Without a status line of your own, the line is empty, and Claude Code hides
    some hints, for example `? for shortcuts`.
  - A change of your status line applies after the next resume of a session.
  - A session with a status line in its project settings, or with a wrapper, does
    not get the command.
  - To turn it off, copy `crates/beadmux-core/agents/claude.toml` to
    `<config>/agents/claude.toml` and remove the table `[capacity]`.
- **Codex** gives its limits through `codex app-server`, only for a login with
  ChatGPT. Some logins have only a weekly window. `bdm` uses the program of `agents.codex.command`.
- A value is unknown after the reset of its window, until the agent gives a new
  one. It is not zero.
- Checked with a real login: Claude Code 2.1.358 runs the status line command of
  `bdm` and gives the five-hour and the weekly window. codex-cli 0.180.0 gives
  its limits in the form that `bdm` reads. Not checked: that the command of `bdm`
  runs in place of a status line in your own settings. The documentation says
  so. To check it, run `scripts/capacity-check.py claude` outside the sandbox on
  a machine with such a status line. The start of the script tells what it sends
  and prints.
