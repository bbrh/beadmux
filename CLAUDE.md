# beadmux: rules for contributors and agents

Read [README.md](README.md), [docs/guide.md](docs/guide.md) and
[ARCHITECTURE.md](ARCHITECTURE.md) first. They are the specification.

## Crates

| Crate | Content | Depends on |
| --- | --- | --- |
| `crates/beadmux-beads` | Bead model, `bd` CLI client, tree, workspace watch. | none |
| `crates/beadmux-tmux` | Async wrapper over the tmux CLI. | none |
| `crates/beadmux-core` | Config, paths, agent definitions, launch plan, hooks, status detection, session store, runtime. | `beadmux-tmux` (and `beadmux-beads` from wave 2) |
| `crates/beadmux` | The binary: CLI and TUI. | all |
| `crates/beadmux-bridge` | The binary `bdm-bridge`: selects a project on the host and runs `bdm` in its VM. | none |
| `crates/beadmux-testutil` | Helpers for the tests of the other crates. | none |

Only `crates/beadmux` and `crates/beadmux-bridge` can depend on `ratatui` or `crossterm`.

## Commands

```sh
cargo check --workspace
cargo test -p <crate>
cargo clippy -p <crate> --all-targets -- -D warnings
cargo fmt --all
```

Run cargo in the foreground. Do not detach it.

## Code rules

- `cargo fmt` and `cargo clippy -D warnings` decide the style.
- Do not add dead code or `#[allow(dead_code)]`. Do not leave `todo!()`.
- Do not use `unwrap()` or `expect()` outside tests. Return typed errors
  (`thiserror`) from library crates.
- Run child processes with argv elements. Never build a shell command from
  bead text.
- Tests never start the real `claude` binary.
- Tests never use the default tmux server. Use a private socket
  (`-L bdm-test-<pid>-<n>`) and kill that server at the end of the test.
- Tests that need the real `bd` run only when `BDM_CONTRACT_TESTS=1`.
- A test that takes a file lock again after its release uses
  `beadmux_testutil::until_free` (or `until_free_async`). A child process of
  another test can keep a released lock for a short time.
- Keep comments short. Add a comment only for a reason that the code cannot
  show.
- Write docs and comments in ASD-STE100 Simplified Technical English: short
  sentences, active voice, one term for one thing.

## Dependencies

All dependency versions are in `[workspace.dependencies]` in the root
`Cargo.toml`. A crate refers to them with `{ workspace = true }`. The
toolchain is Rust 1.90, so `notify-types` is pinned to 2.0.0 in `Cargo.lock`.


<!-- BEGIN BEADS INTEGRATION v:1 profile:minimal hash:1105d646 -->
## Beads Issue Tracker

This project uses **bd (beads)** for issue tracking. Run `bd prime` to see full workflow context and commands.

### Quick Reference

```bash
bd ready              # Find available work
bd show <id>          # View issue details
bd update <id> --claim  # Claim work
bd close <id>         # Complete work
```

### Rules

- Use `bd` for ALL task tracking — do NOT use TodoWrite, TaskCreate, or markdown TODO lists
- Run `bd prime` for detailed command reference and session close protocol
- Use `bd remember` for persistent knowledge — do NOT use MEMORY.md files

**Architecture in one line:** issues live in a local Dolt DB; sync uses `refs/dolt/data` on your git remote; `.beads/issues.jsonl` is a passive export. See https://github.com/gastownhall/beads/blob/main/docs/core-concepts/sync-concepts.md for details and anti-patterns.

## Agent Context Profiles

The managed Beads block is task-tracking guidance, not permission to override repository, user, or orchestrator instructions.

- **Conservative (default)**: Use `bd` for task tracking. Do not run git commits, git pushes, or Dolt remote sync unless explicitly asked. At handoff, report changed files, validation, and suggested next commands.
- **Minimal**: Keep tool instruction files as pointers to `bd prime`; use the same conservative git policy unless active instructions say otherwise.
- **Team-maintainer**: Only when the repository explicitly opts in, agents may close beads, run quality gates, commit, and push as part of session close. A current "do not commit" or "do not push" instruction still wins.

## Session Completion

This protocol applies when ending a Beads implementation workflow. It is subordinate to explicit user, repository, and orchestrator instructions.

1. **File issues for remaining work** - Create beads for anything that needs follow-up
2. **Run quality gates** (if code changed) - Tests, linters, builds
3. **Update issue status** - Close finished work, update in-progress items
4. **Handle git/sync by active profile**:
   ```bash
   # Conservative/minimal/default: report status and proposed commands; wait for approval.
   git status

   # Team-maintainer opt-in only, unless current instructions forbid it:
   git pull --rebase
   git push
   git status
   ```
5. **Hand off** - Summarize changes, validation, issue status, and any blocked sync/commit/push step

**Critical rules:**
- Explicit user or orchestrator instructions override this Beads block.
- Do not commit or push without clear authority from the active profile or the current user request.
- If a required sync or push is blocked, stop and report the exact command and error.
<!-- END BEADS INTEGRATION -->
