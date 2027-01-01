# Work with courses

This manual shows a complete issue with a course, from the start to the handoff. The
[guide](guide.md#courses) gives the rules of each action, and [keys.md](keys.md) gives
all keys.

- A **navpoint** is one action, for example `implement` or `run-tests`.
- A **course** is a list of navpoints for one issue, with a rule for each failure.
- A **voyage** is one run of a course, or of one navpoint alone.

The TUI calls a course a workflow, a navpoint a step and a voyage a run.

## Select how to work

| You want | Use |
| --- | --- |
| A small fix, and you look at the result yourself | A direct agent: `t` or `bdm start <bead>` |
| One check of finished work | One navpoint alone |
| An issue with a review, tests and corrections | The course `Local implementation` |
| The same, and a pull request | `Branch CI before PR` or `Draft PR before CI` |
| Many beads of one epic | [A delegated run](delegation.md) |

A voyage reserves its issue. `bdm start` and a second voyage refuse this issue until
the voyage ends. The queue and the other beads do not change.

## Try it without an effect

Copy these lines in a project with a Beads workspace. The bead `demo-1` does not have to
exist. A simulation starts no agent, changes no bead and no branch, and uses no network.

```sh
bdm course preview --bead demo-1 --navpoint read-bead
bdm course start --simulate --bead demo-1 --navpoint read-bead
bdm course history
```

## Before the first course

Do this one time for each project, in a shell of the guest.

1. Add the tests of the project to the global `config.toml`. `run-tests` and the three
   courses with an implementation need at least one check:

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

`bdm course preview` checks a start and changes nothing.

## Who does what

Each agent has its own session. The reviewer never is the worker.

| Navpoint | Who acts | What it can change | Agent slot |
| --- | --- | --- | --- |
| `import-linear` | `bdm`, with `bd` | One new bead | no |
| `read-bead` | A reader agent | Nothing | yes |
| `implement` | A worker agent. The same worker gets each correction | Its worktree, `bead/<id>` and its bead | yes |
| `verify-completeness` | A new reviewer agent for each attempt | Nothing | yes |
| `run-tests` | An agent session that only starts `bdm run-checks`. `bdm` reads the exit codes, not the text of the agent | Nothing | yes |
| `push-branch` | `bdm` | The branch `bead/<id>` on the remote | no |
| `open-pr`, `open-draft-pr`, `mark-ready` | `bdm`, with `gh` | One pull request | no |
| `check-ci` | `bdm`, with `gh` | Nothing | no |

You answer the questions, permit the publishing and merge. No course merges.

## Example 1: a direct agent, then one check

```sh
bdm start app-7                       # an agent does the small fix and closes the bead
bdm wait app-7                        # or watch it in the TUI
bdm stop app-7                        # a check refuses a bead with a live agent
bdm course start --navpoint verify-completeness --bead app-7 \
  --input commit=$(git rev-parse bead/app-7)
bdm course status <voyage>
```

The voyage makes one attempt and then stops, also after a failure. It gives no
correction and starts no other action.

## Example 2: a local course from Linear

```sh
bdm course start --linear ENG-123 --course 'Local implementation'
bdm course status <voyage>
```

1. `bdm` finds or makes one bead for the issue. An agent reads it.
2. When the requirements are not clear, the voyage asks. No worker started yet. Correct
   the bead first, then answer:

   ```sh
   bd update <bead> --acceptance '- The export is CSV'
   bdm decisions answer <record> --option retry --reason 'Only CSV'
   bdm course resume <voyage>
   ```

   A change of the bead after the answer makes the answer invalid.
3. The worker implements the bead. A new agent reviews the commit, and then your checks
   run. When something is missing or a check fails, the same worker gets the report
   and makes a new commit. Both checks then run again for the new commit.
4. The state is `completed`, and the work is on `bead/<id>`. Nothing went to the remote.
   Examine the branch. Then press `u` to open a pull request, or merge it yourself.

Green tests do not replace the review: the review finds a criterion that no test has.

## Example 3: CI on push

Use this course when a workflow runs for a push of the bead branch:

```yaml
on:
  push:
    branches: ["bead/**"]
```

```sh
bdm course start --course 'Branch CI before PR' --bead app-12 --target development \
  --publish-remote origin --publish-path src --allow-updates
```

The order is: push the branch, wait for the CI of the branch, open the pull request. The
pull request goes to `development`.

## Example 4: CI on a draft pull request

Use this course when the workflow runs for `pull_request`:

```sh
bdm course start --course 'Draft PR before CI' --bead app-12 --target main \
  --publish-remote origin --publish-path src --allow-updates --allow-draft
```

The order is: push the branch, open a draft, wait for the CI of the draft, mark the same
pull request ready.

In both courses, a failed job goes back to the worker with the end of its log. The new
commit gets a new review and new tests. Then `bdm` updates the same branch and the same
pull request. Without `--allow-updates`, the voyage stops with a question at the second push.

## The permission to publish

A voyage is local without `--publish-remote`. The start shows this text and then asks:

```text
Publishing  YOU PERMIT IT FOR THIS VOYAGE ONLY
  actions        mark-ready, open-draft-pr, push-branch
  source branch  bead/app-12
  remote         origin  git@github.com:acme/app.git
  target branch  main (only the target of the pull request)
  files          src
  draft before CI           yes
  updates by later commits  yes
  accepted history          only commits of the worker
  bdm never forces a push, never writes the target branch and never merges.
Start this voyage and permit this publishing? [y/N]
```

Compare each line with your plan. Only `y` or `yes` starts the voyage. `--yes` answers the
question before it comes, so use it only after a preview. The plan above these lines
starts with `Finish at`. Its `held` lines tell that a git hook or `promote.evaluator` will stop the
publishing. The
[table of the options](guide.md#push-a-branch-and-open-a-pull-request) gives the other choices.

A saved course, `--reuse`, a bead, an agent and an answer never give this permission. You
cannot make it larger later: take the voyage over and start a new one.

An agent can also show a permission dialog of its provider in its session. This is not a
question of the voyage. Read it in the session and answer it there.

## Save and use a course again

1. Press `V` on a bead. Select a workflow, and change its steps with `a`, `x`, `J`, `K` and
   `Enter`. `p` shows the plan and starts nothing.
2. Press `s` to save it, or `S` to save a copy with a new name.
3. Press `t` to start the real work: the start window shows the plan, and `y` starts it. Or
   start the voyage in a shell. `r` in the editor starts only simulations.

```sh
bdm course list                                        # the saved and the recent courses
bdm course start --course 'My course' --bead app-20
bdm course history                                     # the voyages with their ids
bdm course preview --reuse <voyage> --bead app-21
bdm course start --reuse <voyage> --bead app-21
```

`--reuse` copies only the steps and their settings. The issue, the target and the
permission are always new. The recent courses are the last ones that you started.

## Watch a voyage

| Place | What you see |
| --- | --- |
| `W` in `bdm` | All [runs](guide.md#runs). `Enter` on a voyage shows its steps and its attempts |
| `bdm course summary` | The running and the waiting voyages |
| `bdm course status <voyage>` | The evidence, the CI, the permission and the open question |
| `i` or `bdm decisions` | What waits for you, also the questions of voyages |
| `bdm-bridge` | For the selected project: which runs need you, and why |

In `W`: `p` pauses, `r` resumes, `R` retries, `a` answers, `T` continues manually, `e` changes the
remaining steps of a paused voyage, and `s` goes to the session.

## When you must act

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
| `failed` | Read the reason. `bdm course retry <voyage> <navpoint>` makes one more attempt |
| `completed` with a pull request | Review and merge it |

`bdm course status` prints the exact command for each question. An answer in the inbox does not
start the voyage again: run `bdm course resume <voyage>`.

## After a disconnect or a crash

The driver of a voyage and all agents run in the tmux server of the guest.

| Event | What continues | What you do |
| --- | --- | --- |
| You quit `bdm`, close the terminal or lose SSH | All of it | Connect again and press `W` |
| The network of the guest stops | The local work. A remote action starts again within its budget | Nothing, or `retry` after a question |
| The driver stops | An agent that runs. No new step starts | `bdm course resume <voyage>` |
| The guest or its tmux server stops | Nothing | Start the guest, then `bdm course resume <voyage>`. When the worker is gone, the question offers a replacement in the same worktree |

A resume first looks for the effect of the last action. It uses the bead, the commit,
the push or the pull request that it finds, and makes no second one. A result of an old
commit never counts for a new commit.

## Take over

```sh
bdm course take-over <voyage> --reason 'I complete it'
bdm stop <session>
cd .bdm/worktrees/<session>           # the worktree of the worker
```

The voyage starts nothing more, and this is final. The session, the branch, the worktree
and an open pull request stay. The issue is free, so you can complete the work and then run
one navpoint alone, as in example 1.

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
| `a_simulation_needs_no_bead_and_changes_nothing` | The commands of [Try it without an effect](#try-it-without-an-effect) |
| `a_direct_agent_then_one_check_and_an_edited_course_on_a_second_issue` | Example 1, a changed course and `--reuse`. The queue does not change |
| `a_linear_issue_becomes_checked_local_work` | Example 2, with a crash in the import, a question, and an omission that the tests do not find |
| `a_branch_with_a_failed_ci_job_becomes_one_pull_request` | Example 3, with a crash after the push, a lost reply of GitHub, a failed job and an old result |
| `a_draft_with_a_failed_ci_job_becomes_the_same_ready_pull_request` | Example 4, with a crash after the draft opened and a failed job |
| `a_correction_without_success_ends_in_a_takeover` | A used budget, the question and the takeover |

A script also replaces `bdm run-checks`, because it runs only in a sandbox. Thus the tests
do not show that your checks work there: see the second check by hand.

### Checks by hand

No automated test does these checks. Do them in a test project, because they use real
accounts:

1. Import one issue with a real Linear key.
2. Start `Local implementation` with real Claude Code and with real Codex. Make sure that the
   review and the tests run in the sandbox of your system.
3. Run examples 3 and 4 with a real GitHub repository and its workflows. Make sure that
   there is one pull request.
4. Close the terminal during a voyage, connect again and look at `W`.
5. Restart the guest during `implement`, then resume the voyage.
6. Look at a voyage that needs a decision in `bdm-bridge` on the host.
