# bdd: rules for contributors and agents

Read [README.md](README.md) and [ARCHITECTURE.md](ARCHITECTURE.md) first. They
are the specification.

## Crates

| Crate | Content | Depends on |
| --- | --- | --- |
| `crates/bdd-beads` | Bead model, `bd` CLI client, tree, workspace watch. | none |
| `crates/bdd-tmux` | Async wrapper over the tmux CLI. | none |
| `crates/bdd-core` | Config, paths, agent definitions, launch plan, hooks, status detection, session store, runtime. | `bdd-tmux` (and `bdd-beads` from wave 2) |
| `crates/bdd` | The binary: CLI and TUI. | all |

Only `crates/bdd` can depend on `ratatui` or `crossterm`.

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
  (`-L bdd-test-<pid>-<n>`) and kill that server at the end of the test.
- Tests that need the real `bd` run only when `BDD_CONTRACT_TESTS=1`.
- Keep comments short. Add a comment only for a reason that the code cannot
  show.
- Write docs and comments in ASD-STE100 Simplified Technical English: short
  sentences, active voice, one term for one thing.

## Dependencies

All dependency versions are in `[workspace.dependencies]` in the root
`Cargo.toml`. A crate refers to them with `{ workspace = true }`. The
toolchain is Rust 1.90, so `notify-types` is pinned to 2.0.0 in `Cargo.lock`.
