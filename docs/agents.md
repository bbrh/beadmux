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
  (`read-only`, `workspace-write` or `danger-full-access`). A project session
  of Codex gets `workspace-write`. A sandboxed bead session refuses each
  mode, because the sandbox of `bdm` replaces it.
- Claude Code and Codex have effort levels. The setting
  `agents.<id>.effort` gives the level of each start. The start window and
  `bdm start --effort <level>` select the level of one start. Without a
  level, the agent uses its own setting.
  - Claude Code: `low`, `medium`, `high`, `xhigh` and `max`.
  - Codex: `low`, `medium`, `high`, `xhigh`, `max` and `ultra`. Some Codex
    models do not have `max` or `ultra`. `bdm` does not check the model.
- OpenCode gets the bead prompt with `--prompt`. OpenCode has no flag for a
  system prompt, a permission mode or an effort, so `bdm` gives none.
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
  status change can take up to one second longer.
