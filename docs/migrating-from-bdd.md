# Rename from bdd

The working name of beadmux was `bdd`. The binary is now `bdm`, and each
runtime name changed from `bdd` to `bdm`: the config and data directory,
`.bdd.toml`, `.bdd/`, the `BDD_*` variables, the tmux socket, the session
names (`bdd-<id>` is now `bdm-<id>`) and the tmux options. `bdm` does not
read the old names. To move from `bdd` to `bdm`, do these steps:

1. In each project, finish all agent sessions of `bdd` (`bdd ls`). Commit
   or merge the work of each worktree. Then remove each session with
   `bdd remove <session>` (add `--delete-branch` for a merged branch).
2. Stop the tmux server of `bdd`: `tmux -L bdd kill-server`.
3. Move the config and data directory:

   ```sh
   # macOS
   mv ~/Library/Application\ Support/bdd ~/Library/Application\ Support/bdm
   # Linux
   mv ~/.config/bdd ~/.config/bdm
   mv ~/.local/share/bdd ~/.local/share/bdm
   ```

   `bdm` writes `logs/bdm.log`. You can delete the old `logs/bdd.log`.
4. In each project, rename `.bdd.toml` to `.bdm.toml`, if the project has
   one. Then remove the `.bdd` directory (`rm -r .bdd`). After step 1, it
   holds no worktree.
5. Install `bdm` and remove `bdd`:

   ```sh
   cargo install --path crates/beadmux --locked
   cargo uninstall bdd
   ```

To keep a worktree in step 1, do not remove its session. Move the worktree
instead, and give it the new session name (`bdm-` and the rest of the old
name):

```sh
mkdir -p .bdm/worktrees
cp .bdd/.gitignore .bdm/.gitignore
git worktree move .bdd/worktrees/bdd-<x> .bdm/worktrees/bdm-<x>
```

`bdm` uses the worktree again for the next agent on the bead. `bdm ls`
shows the old session `bdd-<x>` as exited. `bdm remove bdd-<x>` removes
only its record, because git does not know its old path.
