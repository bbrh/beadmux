# Work with workflows

This manual shows complete issues, from the start to the handoff. The
[guide](guide.md#workflows) gives the rules of each step, and [keys.md](keys.md) gives
all keys. In older versions, a workflow was a course, a step a navpoint and the run of a
workflow a voyage: see [the old names](guide.md#the-old-names).

The order is always the same:

1. **Select a bead.**
2. **Start.** `t` in the TUI, or `bdm start`. Select one agent, a workflow or one step.
3. **Follow the run.** `W` in the TUI, or `bdm run`.
4. **Finish.** You look at the work, then merge it. No workflow merges.

## Select how to work

| You want | Use |
| --- | --- |
| A small fix, and you look at the result yourself | One agent: `t` `Enter`, or `bdm start <bead>` |
| One check of finished work | One step alone: `--step` |
| An issue with a review, tests and corrections | The workflow `Local implementation` |
| The same, and a pull request | `Branch CI before PR` or `Draft PR before CI` |
| Many beads of one epic | [A coordinated run](delegation.md) |
| Any of the first four later, when the machine has room | `bdm queue add`, or `When` at `Queue` in the start window |

A workflow reserves its bead. `bdm start` and a second workflow refuse this bead until the
run ends. The queue and the other beads do not change.

## Try it without an effect

Copy these lines in a project with a Beads workspace. The bead `demo-1` does not have to
exist. A simulation starts no agent, changes no bead and no branch, and uses no network.

```sh
bdm start demo-1 --step read-bead --preview
bdm start demo-1 --step read-bead --simulate
bdm run list --all
```

## Before the first workflow

Do this one time for each project, in a shell of the guest.

1. Add the tests of the project to the global `config.toml`. `run-tests` and the three
   workflows with an implementation need at least one check:

   ```toml
   [[delegate.checks]]
   name = "test"
   command = ["cargo", "test", "--locked"]
   ```

2. Keep `agent.sandbox = true`. Use Claude Code or Codex for the agents.
3. For an import from Linear, [set the team and the key](guide.md#import-from-linear-and-read-bead).
4. For a pull request, log in with `gh auth login` in the guest.
5. Write acceptance criteria in the bead, one for each line of a list. The review
   examines each of them.

`bdm start <bead> --workflow <name> --preview` checks a start and changes nothing.

## Who does what

Each agent has its own session. The reviewer never is the worker.

| Step | Who acts | What it can change | Agent slot |
| --- | --- | --- | --- |
| `import-linear` | `bdm`, with `bd` | One new bead | no |
| `read-bead` | A reader agent | Nothing | yes |
| `implement` | A worker agent. The same worker gets each correction | Its worktree, `bead/<id>` and its bead | yes |
| `verify-completeness` | A new reviewer agent for each attempt | Nothing | yes |
| `run-tests` | An agent session that only starts `bdm run-checks`. `bdm` reads the exit codes, not the text of the agent | Nothing | yes |
| `push-branch` | `bdm` | The branch `bead/<id>` on the remote | no |
| `open-pr`, `open-draft-pr`, `mark-ready` | `bdm`, with `gh` | One pull request | no |
| `check-ci` | `bdm`, with `gh` | Nothing | no |

You answer the questions, permit the publishing and merge.

## Example 1: one agent, then one check

```sh
bdm start app-7                       # an agent does the small fix and closes the bead
bdm wait app-7                        # or watch it in the TUI
bdm stop app-7                        # a check refuses a bead with a live agent
bdm start app-7 --step verify-completeness --input commit=$(git rev-parse bead/app-7)
bdm run status <run>
```

The check makes one attempt and then stops, also after a failure. It gives no
correction and starts no other step.

## Example 2: local work from Linear

```sh
bdm start --linear ENG-123 --workflow 'Local implementation'
bdm run status <run>
```

1. `bdm` finds or makes one bead for the issue. An agent reads it.
2. When the requirements are not clear, the run asks. No worker started yet. Correct
   the bead first, then answer:

   ```sh
   bd update <bead> --acceptance '- The export is CSV'
   bdm run answer <run> --option retry --text 'Only CSV'
   bdm run resume <run>
   ```

   A change of the bead after the answer makes the answer invalid.
3. The worker implements the bead. A new agent reviews the commit, and then your checks
   run. When something is missing or a check fails, the same worker gets the report
   and makes a new commit. Both checks then run again for the new commit.
4. The run is `completed`, and the work is on `bead/<id>`. Nothing went to the remote.
   Examine the branch. Then press `u` to open a pull request, or merge it yourself.

Green tests do not replace the review: the review finds a criterion that no test has.

## Example 3: CI on push

Use `Branch CI before PR` when the CI of the project runs for a push of the bead branch:

```yaml
on:
  push:
    branches: ["bead/**"]
```

```sh
bdm start app-12 --workflow 'Branch CI before PR' --target development \
  --publish-remote origin --publish-path src --allow-updates
```

The order is: push the branch, wait for the CI of the branch, open the pull request. The
pull request goes to `development`.

## Example 4: CI on a draft pull request

Use `Draft PR before CI` when the CI of the project runs for `pull_request`:

```sh
bdm start app-12 --workflow 'Draft PR before CI' --target main \
  --publish-remote origin --publish-path src --allow-updates --allow-draft
```

The order is: push the branch, open a draft, wait for the CI of the draft, mark the same
pull request ready.

In both workflows, a failed job goes back to the worker with the end of its log. The new
commit gets a new review and new tests. Then `bdm` updates the same branch and the same
pull request. Without `--allow-updates`, the run stops with a question at the second push.

## The permission to publish

The work is local without `--publish-remote`. The start shows this text and then asks:

```text
Publishing  YOU PERMIT IT FOR THIS RUN ONLY
  actions        mark-ready, open-draft-pr, push-branch
  source branch  bead/app-12
  remote         origin  git@github.com:acme/app.git
  target branch  main (only the target of the pull request)
  files          src
  draft before CI           yes
  updates by later commits  yes
  accepted history          only commits of the worker
  bdm never forces a push, never writes the target branch and never merges.
```

Compare each line with your plan. Only `y` or `yes` starts the run. `--yes` answers the
question before it comes, so use it only after a preview. The plan above these lines
starts with `Finish at`. Its `held` lines tell that a git hook or `promote.evaluator` will stop the
publishing. The
[table of the options](guide.md#push-a-branch-and-open-a-pull-request) gives the other choices.

A saved workflow, `--reuse`, a bead, an agent and an answer never give this permission. You
cannot make it larger later: take the run over and start a new one.

An agent can also show a permission dialog of its provider in its session. This is not a
question of the run. Read it in the session and answer it there.

## Save and use a workflow again

1. Press `V` on a bead. Select a workflow, and change its steps with `a`, `x`, `J`, `K` and
   `Enter`. `p` shows the plan and starts nothing.
2. Press `s` to save it, or `S` to save a copy with a new name.
3. Press `t` to start the real work: the start window shows the plan, and `y` starts it. `r`
   in the editor starts only simulations.

```sh
bdm workflow list                                  # the saved and the recent workflows
bdm start app-20 --workflow 'My workflow'
bdm run list --all                                 # the runs with their ids
bdm start app-21 --reuse <run> --preview
bdm start app-21 --reuse <run>
```

`--reuse` copies only the steps and their settings. The bead, the target and the
permission are always new. The recent workflows are the last ones that you started.

## When you must act

`W`, `i`, `bdm run attention` and `bdm-bridge` show the same runs and the same reasons.
`bdm run status <run>` shows the possible actions with their commands.

| The state or the reason | What to do |
| --- | --- |
| `running`, or a wait for a slot, a worker or the CI | Nothing |
| The worker is idle and its bead is open | `bdm attach <session>`. It possibly asked you something |
| `dialog in the session` | `bdm attach <session>` and answer the dialog |
| `needs a decision`: the requirements are not clear | Correct the bead, answer `retry` with a note, then resume |
| `needs a decision`: no retry is left | Read the last report. Answer `retry` with a note, or take over |
| `needs a decision`: a hold before the publishing | Correct the cause that the text names, then answer `retry` |
| `needs an inspection` | Compare the text with the real work, then resume or take over |
| `paused` | Resume it when you are ready |
| `failed` | Read the reason. `bdm run retry <run>` makes one more attempt |
| `completed` with a pull request | Review and merge it |

`bdm run answer` tells when the run also needs `bdm run resume <run>`. `bdm course status <run>`
shows the evidence of each check, the CI and the permission.

## After a disconnect or a crash

The driver of a run and all agents run in the tmux server of the guest.

| Event | What continues | What you do |
| --- | --- | --- |
| You quit `bdm`, close the terminal or lose SSH | All of it | Connect again and press `W` |
| The network of the guest stops | The local work. A remote action starts again within its budget | Nothing, or `retry` after a question |
| The driver stops | An agent that runs. No new step starts | `bdm run resume <run>` |
| The guest or its tmux server stops | Nothing | Start the guest, then `bdm run resume <run>`. When the worker is gone, the question offers a replacement in the same worktree |

A resume first looks for the effect of the last action. It uses the bead, the commit,
the push or the pull request that it finds, and makes no second one. A result of an old
commit never counts for a new commit.

## Continue manually

```sh
bdm run take-over <run>
bdm stop <session>
cd .bdm/worktrees/<session>           # the worktree of the worker
```

The run starts nothing more, and this is final. The session, the branch, the worktree
and an open pull request stay. The bead is free, so you can complete the work and then run
one step alone, as in example 1.

## Try the examples without an account

The tests of these examples use the real `bd` and git with scratch projects. Linear,
GitHub, ssh and the agents are fake. They need `bd` and git, and no login.

```sh
BDM_CONTRACT_TESTS=1 cargo test -p beadmux --test course_stories --locked
```

With a private tmux server, not the script that replaces tmux by default:

```sh
BDM_CONTRACT_TESTS=1 BDM_STORY_TMUX=1 cargo test -p beadmux --test course_stories --locked
```

| Test | What it shows |
| --- | --- |
| `a_simulation_needs_no_bead_and_changes_nothing` | The commands of [Try it without an effect](#try-it-without-an-effect), in their older form |
| `a_direct_agent_then_one_check_and_an_edited_course_on_a_second_issue` | Example 1, and a changed workflow with a correction on a second bead by `--reuse`. The queue does not change |
| `a_linear_issue_becomes_checked_local_work` | Example 2, with a crash in the import, a question, and an omission that the tests do not find |
| `a_branch_with_a_failed_ci_job_becomes_one_pull_request` | Example 3, with a crash after the push, a lost reply of GitHub, a failed job and an old result |
| `a_draft_with_a_failed_ci_job_becomes_the_same_ready_pull_request` | Example 4, with a crash after the draft opened and a failed job |
| `a_correction_without_success_ends_in_a_takeover` | A used budget, the question and the takeover |
| `runs::a_queued_bead_starts_one_time_after_its_approval` | The queue: an entry of an agent, your approval, a crash during the start, and one worker. Linux only, and about 80 seconds |
| `runs::a_coordinated_epic_continues_with_a_new_coordinator` | An epic with a coordinator that goes away, a new one, and the handoff |
| `runs::the_cli_the_tui_and_the_bridge_show_the_same_runs` | The same runs, states and attention in `bdm run`, `W` and `bdm-bridge`. Linux only |

The `runs::` tests always use the script, also with `BDM_STORY_TMUX=1`. A script also replaces
`bdm run-checks`, because it runs only in a sandbox. Thus the tests do not show that your checks
work there: see the second check by hand.

### Checks by hand

No automated test does these checks. Do them in a test project, because they use real
accounts:

1. Import one issue with a real Linear key.
2. Start `Local implementation` with real Claude Code and with real Codex. Make sure that the
   review and the tests run in the sandbox of your system.
3. Run examples 3 and 4 with a real GitHub repository and its CI. Make sure that
   there is one pull request.
4. Close the terminal during a run, connect again and look at `W`.
5. Restart the guest during `implement`, then resume the run.
6. Look at a run that needs a decision in `bdm-bridge` on the host.
7. Approve a queued bead with real Claude Code, and run one small epic with a coordinator.
