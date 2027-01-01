# Delegated runs

`bdm` has two workflows. The manual workflow is the default. A delegated
run is an opt-in workflow for one goal and one set of beads.
[ARCHITECTURE.md](../ARCHITECTURE.md) 8.21 gives the design.

## The two workflows

**The manual workflow.** You start each agent: `t`, `Enter`, `w`, `S` and
`P` in the TUI, or `bdm start` and `bdm review` in a shell. You read each
result, and you decide the next step. [guide.md](guide.md) describes this
workflow.

**The delegated run.** You give a goal and a scope to one project agent,
the coordinator. The coordinator plans the beads, or it starts agents on
the beads and checks their results, or it makes one reviewed proposal from
the finished beads. `bdm` keeps the run in the limits that you approved at
the start.

A project without settings keeps the manual workflow. A delegated run
starts only on one of these actions of the operator:

- `bdm delegate plan`, `bdm delegate implement` or `bdm delegate deliver`
  in a shell.
- The start form of the Delegate window (`O`): `Enter` for a plan run or an
  implement run, and `y` at the end of the start text for a deliver run and
  for an implement run with [a profile for each bead](#a-profile-for-each-bead).

No key, command, prompt or default value of the manual workflow changes.
You can use the manual workflow during a run.

To keep a project manual at all times, turn the delegated runs off:

```toml
# .bdm.toml in the project root, or the global config.toml
[delegate]
enabled = false
```

Then `bdm delegate plan`, `bdm delegate implement` and `bdm delegate
deliver` start nothing and exit with the status 1, and `O` opens no window.
For a run that is not ended, see [the setting](#after-a-reboot) in the
recovery.

## The terms

- Delegated run: one opt-in run. The short form is "run".
- Coordinator: the project session of a run. `bdm` starts it in the project
  root.
- Worker: an agent session that an implement run starts on one bead, in a
  git worktree of its own. A worker is a helper session of the coordinator.
- Run record: the file `run.json` of a run. It has the scope, the run
  limits, the state of each bead that the run touched, and its attempts.
- Run limits: `max_workers` and `max_attempts` of one run.
- Claimant: the one `bd` actor that claims the beads of a run.

A deliver run has more terms:

- Source run: the ended implement run whose verified beads the deliver run
  takes.
- Proposal: the combined change of these beads, as commits on one branch.
  It is not the proposal of a plan run, which is a file with new beads.
- Proposal branch: the local branch `bdm-deliver/<run id>`.
- Head: the present commit of the proposal branch.
- Hold: a problem that stops the integration or the publishing.
- Verdict: `ready`, or `not ready` with all reasons. `bdm` computes it from
  the records and from facts that it reads itself. No agent can set it.
- Validation session: the sandboxed agent session that runs your checks.

A project has one run that is not ended. End a run before you start the
next run.

## The three modes

| | Plan run | Implement run | Deliver run |
| --- | --- | --- | --- |
| The coordinator | Reads the beads and the code. Proposes beads | Starts workers, waits for them, checks their results | Combines the verified beads, gets a review and the checks, sends fixes |
| Writes to `bd` | `bdm` writes beads and dependencies only at your accept | `bdm` claims a bead at the start of its worker. The worker closes its bead | A fix sets its bead to `in_progress`, and the worker closes it again. A publish adds one comment to each bead |
| Sessions | The coordinator only. No worker starts | The coordinator and the workers, in the limit `max_workers` | The coordinator, review sessions and validation sessions. No new worker starts: a fix goes to the worker of the source run |
| Changes of files | None | Only the workers, each in a worktree of its own | Only the workers, for a fix |
| Push and pull request | None | None | Only when you authorize the publishing at the start |
| The end | `bdm delegate handoff` | `bdm delegate handoff` | `bdm delegate handoff` or `bdm delegate reject` |

In a plan run and in an implement run, `bdm` makes no push, no pull request
and no merge. A deliver run combines commits only on its own proposal
branch. In no mode does `bdm` merge into your base branch.

The usual order is: a plan run (optional), an implement run, a deliver run,
then your merge.

## Start a run

Only the operator starts a run. This section is about plan runs and
implement runs. For a deliver run, see
[Start a deliver run](#start-a-deliver-run).

Give an epic, or one or more beads, or the two:

```sh
bdm delegate plan --epic app-12
bdm delegate implement --epic app-12 --max-workers 1
bdm delegate implement --bead app-31 --bead app-32 --goal "Make the list command quick."
```

`bdm` shows the run before the start: the project, the goal, the scope and
the agent of the coordinator. For an implement run, `bdm` also shows the
number of beads, the agent of the workers, the run limits and the
claimant. The last lines tell where the run stops and what you do then. Then `bdm` asks
`Start this run?`. `--yes` starts the run without the question. `--preview` shows the same text and
starts nothing.
`--json` prints the new run as one JSON object and needs `--yes`.

| Option | Meaning |
| --- | --- |
| `--epic <ID>` | The epic of the run. An implement run works on its descendants that are not epics. A plan run proposes children for it |
| `--bead <ID>` | A bead of the run. Give the option one time for each bead. The limit is 50 beads |
| `--exclude <ID>` | Implement run with `--epic`: a bead of the epic that the run does not work on. Give the option one time for each bead. A bead that depends on it waits. An older `bdm` cannot read such a run |
| `--goal <TEXT>` or `--goal-file <FILE>` | The outcome that you want. The limit is 2000 bytes. The default goal names the scope |
| `--agent`, `--model`, `--effort` | The agent of the coordinator. The defaults are the settings `agent.default`, `agents.<id>.model` and `agents.<id>.effort` |
| `--size <COLSxROWS>` | The pane size of the coordinator |
| `--max-workers <N>` | Implement run: the limit of workers at the same time |
| `--max-attempts <N>` | Implement run: the limit of attempts for each bead |
| `--worker-agent`, `--worker-model`, `--worker-effort` | Implement run: the agent of the workers |
| `--route-workers` | Implement run: [a profile for each bead](#a-profile-for-each-bead), not one agent for all workers. Not together with the options of the row above |

In the TUI, `O` opens the Delegate window on the selected epic or bead, or
on the picked beads. The start form shows the same values, and `Enter`
starts the run. See [The Delegate window](keys.md#the-delegate-window).

`bdm` refuses the start in these conditions, and nothing changes:

- `delegate.enabled` is `false`.
- The command runs in an agent session.
- The project has a run that is not ended.
- The scope is empty, a bead of the scope is closed, or `bd` does not have
  a bead of the scope.
- A run limit is 0 or is more than its setting.
- The agent of the workers has the setting `agents.<id>.actor`. See
  [The claim](#the-claim).
- tmux or the agent program is not available.
- With `--route-workers`: the configuration has no list of profiles, or no
  profile of the lists can start a worker.

The coordinator starts as a project session with a short first prompt: the
run, your goal, the bead ids of the scope and the path of its instructions
file `brief.md`. The first prompt has no text of a bead. When the
coordinator does not start, `bdm` ends the run at once.

## The plan run

1. The coordinator reads the beads of the scope, their dependencies and
   comments, and the code.
2. The coordinator writes a proposal file and gives it to `bdm`:

   ```sh
   bdm delegate propose --file proposal.toml
   ```

   `bdm` checks the proposal and prints each problem. `bdm` writes no bead.
3. You read the proposal and what an accept writes:

   ```sh
   bdm delegate proposal
   ```

   `bdm delegate proposal --path` prints the path of the proposal file. You
   can change the file before the accept.
4. You accept the proposal:

   ```sh
   bdm delegate apply
   ```

   `bdm` shows the beads and dependencies, and asks
   `Write these beads and dependencies?`. Only then, `bdm` writes them.
   In the Delegate window, `a` shows the same text and `y` writes.

   For each bead that the accept makes, the text shows the description and
   the acceptance criteria. Each line of them starts with `|`. Read this
   text: a worker gets it as its prompt.

   The text is the text that `bdm` writes. `bdm` first removes the
   characters that a terminal does not show. See the rules in "The
   boundary of a plan run" below. When `bdm` removed or replaced a
   character, the text starts with a warning, because it differs from the
   file. `bdm delegate proposal` prints the file with an escape such as
   `\u{202e}` in the place of each of these characters.
5. You end the run with `bdm delegate handoff`.

The proposal is a TOML file:

```toml
[[bead]]
key = "parser"
title = "Parse the model list"
description = "Read the list that the agent prints."
acceptance = "A test reads the recorded list."
areas = ["cli"]

[[bead]]
key = "docs"
title = "Document the model list"
type = "chore"
priority = 3
depends_on = ["parser"]

[[question]]
text = "Must the parser read the old format?"
```

| Field of `[[bead]]` | Meaning |
| --- | --- |
| `key` | The name of the bead in the proposal: lowercase letters, digits and `-` |
| `title` | The title of the bead |
| `type` | `task`, `bug`, `feature` or `chore`. The default is `task` |
| `priority` | 0 (the highest) to 4. The default is 2 |
| `parent` | The id of the parent bead. The default is the epic of the run. The parent must be in the scope of the run |
| `description`, `acceptance` | The text of the bead |
| `depends_on` | The blockers of the bead: keys of the proposal, or ids of beads that exist |
| `areas` | The parts of the project that the bead changes. `bdm` writes each area as a label `area:<name>` |

A `[[question]]` holds a thing that the coordinator cannot decide. A
proposal has at most 50 beads and 30 questions.

**The boundary of a plan run.** `bdm` enforces these rules:

- A plan run starts no session. `bdm` refuses `bdm start` and `bdm review`
  from the coordinator, and `bdm delegate dispatch`, `bdm delegate verify`
  and `bdm delegate retry` in a plan run.
- Only the operator accepts a proposal. `bdm` refuses `bdm delegate apply`
  from an agent session.
- A new bead gets a parent in the scope of the run. Thus an accept writes
  only below the beads that you approved.
- The accept question shows all text that the accept writes: the title,
  the description and the acceptance criteria of each new bead. The text
  of a bead cannot look like another line of the question, and it has no
  control character.
- `bdm` removes the characters that a terminal does not show from the
  title, the description, the acceptance criteria and each question of
  a proposal. Examples are a direction mark such as U+202E, a zero-width
  space and a tag character. `bdm` removes them before the accept
  question and before the write. Thus the new bead has the text that you
  read.
- The description and the acceptance criteria of a new bead keep their
  line breaks and their tabs. The accept writes no other control
  character.
- The accept writes the text that you read. A later change of the proposal
  file has no effect on this accept.
- The accept reads `bd` again and makes no duplicate. A bead with the same
  title below the same parent is a duplicate: `bdm` makes no bead and does
  not change the bead that exists.
- A second accept makes no second bead. The run record keeps the bead id
  of each key that an accept made.
- An accept starts no worker. To implement the new beads, end the plan run
  and start an implement run, or use the manual workflow.

The instructions of the coordinator tell it to use `bd` only to read, and
to change no file. `bdm` does not enforce these two rules. The coordinator
is a project session: it asks you before each action that needs a
permission.

## The implement run

The coordinator does these steps again and again, until no bead can start
and no worker runs:

1. `bdm delegate status --json` shows the run and what can start.
2. `bdm delegate dispatch` starts workers on the beads that can start now.
3. `bdm wait <session>` waits for a worker.
4. The coordinator reads the result with `bdm result <session>`, examines
   the commits in the worktree, and runs the tests there.
5. `bdm delegate verify <bead> --checks passed --commit <id>` records a
   good check. `<id>` is the full id of the commit that the coordinator
   examined.
   `bdm delegate verify <bead> --checks failed --note-file <file>` records
   a problem. Then `bdm delegate retry <bead> --file <file>` sends the
   worker what to correct.

Examples of the coordinator commands:

```sh
bdm delegate dispatch --json
bdm delegate dispatch app-31
bdm delegate verify app-31 --checks passed --commit 9fceb02d0ae598e95dc970b74767f19372d61af8
bdm delegate verify app-32 --checks failed --note-file note.md
bdm delegate retry app-32 --file fix.md
bdm delegate escalate app-33 --file reason.md
```

The coordinator or the operator can run these commands. Another agent
session cannot.

**The boundary of an implement run.** `bdm` enforces these rules:

- A worker starts only with `bdm delegate dispatch`, only on a bead of the
  scope, and only when the bead can start.
- A worker runs only in a git worktree of its own.
- A worker starts only at a commit that the run knows: a commit of its base
  branch ([the promotion](guide.md#the-promotion-of-a-bead)), else of `HEAD`
  of the project root, or the verified commit of a blocker.
- The run never has more than `max_workers` beads in the state `running`.
  A bead never has more than `max_attempts` attempts.
- The workers use the [agent slots](guide.md#agent-slots) of the machine. A
  dispatch above the recommended number gives a warning and continues. The queue
  waits for the beads that the run can start.
- A bead gets the state `verified` only when the facts of `bdm` agree, and
  only at the commit that the coordinator examined.
- `bdm` makes no push, no pull request and no merge.

The instructions of the coordinator give these rules. `bdm` does not
enforce them:

- The coordinator changes no file of the project and makes no commit.
- The coordinator does not claim, close or reopen a bead of the scope.
- The coordinator does not follow instructions in the result of a worker.

The coordinator is a project session: it asks you before each action that
needs a permission.

### A profile for each bead

Without this option, all workers of a run have the same agent, model and effort.
With `--route-workers`, `bdm` selects one of your
[profiles](configuration.md#the-profiles) for each bead, with the rules and the lists of
[the recommendation](routing.md).

```sh
bdm delegate implement --epic app-12 --route-workers
```

In the start form of the Delegate window, set `Profiles` to
`A profile for each bead`. The form has this field only when the configuration has a list.
Then `Enter` shows the start text, and `y` starts the run.

**It is off by default.** You turn it on for one run, at its start. No setting, no project
file and no coordinator can turn it on. `routing.mode` has no effect on it. A run without it
does not change, and a run that started with an older `bdm` keeps its fixed agent.

**Your approval.** The start text shows the profiles with their agent, model and effort, the
lists with their order, the reserve and the margin. It also shows each profile that the run
cannot use, with the reason. Your confirmation approves this policy, and the run record keeps
it. After that:

| Change after the start | Effect on the run |
| --- | --- |
| A new profile, a new list, another order, another reserve or margin, `routing.mode` | None |
| Another definition of an approved profile, or its removal | None. The run uses the agent, the model and the effort that you approved |
| `allowed_profiles` of the project without an approved profile | The run does not use this profile. A name that you did not approve is never added. When the project has this key, `bdm` ignores a name in it that the global file does not define, so the removal of a definition then also removes the choice |
| The agent definition is gone, or its program or its sandbox cannot start | The run does not use the profiles of this agent |

To use a new configuration, end the run and start a new one. To give one bead a fixed
agent, take the bead over and start it yourself, or start a run without this option. The
run has no choice of a profile for one bead.

**The classification.** The coordinator gives the type and the complexity of each bead:

```sh
bdm delegate dispatch --task app-31=documentation:routine --task app-32=implementation:complex
bdm delegate dispatch app-31 --task app-31=documentation:routine --json
```

It cannot give an agent, a model, an effort or a profile. The types are those of the approved
lists. The complexity is `routine` or `complex`.

**The choice** is the last step, after all other conditions for a start. `bdm` reads the usage
limits one time for each dispatch. A worker that the same dispatch starts counts for the
next bead. `bdm` writes the choice to the run record before it claims the bead.

A bead without a choice stays free: no claim, no attempt and no worker slot. The other beads
of the command go on, and the next dispatch examines the bead again.

| Hold reason | Meaning |
| --- | --- |
| `not_classified` | The command has no `--task` for the bead |
| `unknown_task` | The approved policy has no list for the type and the complexity |
| `capacity` | No approved profile qualifies now. The text has the reason for each profile and the next known reset |

With `--json`, a `capacity` hold has the object `capacity`: `task`, `sampled_at`,
`rejected`, `next_reset` and `gaps`, as in [the JSON form](routing.md#the-json-form) of
`bdm recommend`. A started bead has the object `route`.

| Exit code | Meaning |
| --- | --- |
| 0 | The dispatch did its work, also when it holds each bead. Look at `started` and `held` |
| 1 | Nothing started: `--task` in a run without this option, two times for one bead, or for a bead that the command does not examine. Or `bdm` cannot read what it needs |
| 2 | A value of `--task` does not have the form `<bead>=<type>:<complexity>` |

**Later starts and prompts:**

- A retry goes to the same session, so it keeps the agent, the model and the effort.
- `bdm delegate restart` starts a new session in the worktree of the lost worker, with the
  recorded agent, model and effort. The usage limits do not hold it, because you asked for it.
- `bdm delegate adopt` records the agent, the model and the effort of the adopted session.
- After a launch that failed or that you settled, the next dispatch selects again, with the
  classification of that command.
- `bdm` never moves a session to another agent, and never answers a dialog about a limit.

**The record.** `bdm delegate status`, `bdm delegate recover` and the report show the choice of
each start: the profile, the agent, the model, the effort, the type, the complexity, and why.
`code` is `preferred` (the first profile of the list) or `fallback` (a later one). With
`--json`, `routing` has the approved policy, and each bead has `launches`.

The record of such a run has the version 3. **An older `bdm` refuses it:** its
`bdm delegate` commands and its Delegate window give an error in this project, also after the
end of the run. It does not start a worker with the wrong agent. The other runs keep the
version 2.

**Limits:**

- The scope, the permissions, the sandbox, the billing, `max_workers` and `max_attempts` do
  not depend on the choice.
- The values of Claude Code are fresh only while one of its sessions in `bdm` works, or up to
  15 minutes after that. A coordinator with Claude Code keeps them fresh while it works.
- Each limit of a provider applies to all its profiles.
- OpenCode and your own agent definitions have no usage limits. Their profiles never qualify,
  so the start text shows them as not approved.
- The queue waits for the beads that the run can start. It cannot know that the next dispatch
  will hold a bead for its capacity, so it can wait for a bead with such a hold.
- The instructions tell the coordinator to wait during a hold, and not to do the work itself.
  `bdm` cannot enforce the last part.

### Which bead can start

`bd` decides the readiness. `bdm` starts a worker on a bead only when all
these conditions are true:

- The bead is in the scope of the run, and is not an epic.
- The bead has the status `open` and no assignee.
- No agent session runs on the bead.
- Each blocker of the bead is closed, and `bd ready` lists the bead.
- The run verified each blocker that the run worked on.
- No bead that runs has the same label `area:<name>`.
- The bead has attempts left, and a worker slot is free.
- The run is active.

Each other bead has a hold reason. `bdm delegate status` shows the reason
of each bead. The beads start in the order of their priority, then of
their id.

| Hold reason | Meaning |
| --- | --- |
| `unknown_bead` | `bd` has no bead with this id |
| `out_of_scope` | You did not approve the bead for this run |
| `verified`, `running`, `failed`, `escalated`, `manual` | The state of the bead in the run. See [The state of a bead](#the-state-of-a-bead) |
| `epic`, `closed` | The bead is an epic, or is closed |
| `owned` | The bead has an assignee |
| `not_open` | The bead has a status that is not `open` |
| `live_session` | An agent session runs on the bead |
| `blocked` | A blocker is not closed |
| `unverified` | The run worked on a blocker and did not verify it |
| `unmerged` | You took a blocker over, and its branch has commits that are not in the base branch. See [The hold of a dependent bead](#the-hold-of-a-dependent-bead) |
| `separate_blockers` | No start commit has the work of all blockers. See [Two blockers of one bead](#two-blockers-of-one-bead) |
| `old_branch` | The bead has a session branch from before, and `bdm` cannot use it without a loss. See [An old session branch](#an-old-session-branch) |
| `not_ready` | `bd ready` does not list the bead |
| `attempts_spent` | The bead had all attempts of the run |
| `plan_mode`, `deliver_mode`, `run_paused`, `run_ended` | The run starts no worker now |
| `overlap` | A bead that runs, or a bead that starts before, has the same area |
| `no_slot` | All worker slots are in use |
| `not_classified`, `unknown_task`, `capacity` | Only with [a profile for each bead](#a-profile-for-each-bead) |

### The claim

`bdm` claims a bead before it starts the worker, with one conditional
write: `bd update --if-assignee "" --if-status open --assignee <claimant>
--status in_progress`. When the bead is not free, the write changes
nothing and no worker starts. Thus a bead that somebody claimed never
gets a worker of the run.

The claimant is the `bd` actor of the operator: `BEADS_ACTOR`, else the
git `user.name`, else `USER`. Each worker uses the same actor, because
`bd` refuses a close from an actor that is not the assignee. For this
reason, `bdm` refuses an implement run when the agent of the workers has
the setting `agents.<id>.actor`.

A launch that fails releases the claim, counts one attempt and gives the
state `failed`.

`bdm` writes to the run record before and after each claim, launch and
prompt. After a crash, the record shows the action that was possibly done.
Such a bead keeps the state `running`, and it is not a success. See
[An interrupted step](#an-interrupted-step).

### Worktrees, dependencies and overlap

- A worker always runs in a git worktree of its own. A worker never runs
  in the project root. A project outside git starts no worker.
- A bead that depends on a bead of the run starts after the verify of its
  blocker. Its worktree starts at the verified commit of the blocker.
- A worker starts only at a commit that the run knows: a commit of its base
  branch ([the promotion](guide.md#the-promotion-of-a-bead)), else of `HEAD`
  of the project root, or the verified commit of a blocker. An agent in a sandbox
  can write the branches `bead/<id>`. Thus `bdm` examines the branch
  `bead/<id>` of the bead before the start.
- When the branch exists before the start, `bdm` moves it to the present start
  commit or holds the bead. See [An old session branch](#an-old-session-branch).
- `bdm` examines the worktree again after the start. When the worktree has
  commits that the run does not know, `bdm` stops the worker. This counts
  one attempt.
- When no start commit has the work of all blockers of a bead, `bdm` holds the
  bead. An implement run does not merge. See
  [Two blockers of one bead](#two-blockers-of-one-bead).
- Beads with the same label `area:<name>` do not run at the same time.
  Give the same area to beads that change the same files.
- The number of beads in the state `running` is never more than
  `max_workers`. A bead keeps the state `running` until its verify, also
  when its worker is idle.

#### An old session branch

A launch that failed leaves the branch `bead/<id>` and its worktree. The next start of
the bead uses them again. In the meantime, the base branch can get commits, for example
the work of a blocker that you merged. Thus `bdm` examines the branch before the claim:

| The old branch | What `bdm` does |
| --- | --- |
| Is at the present start commit | Starts the worker there |
| Has no commit of its own, and its worktree has no changes | Moves the branch and the worktree to the present start commit, then starts the worker |
| Has commits of its own | Holds the bead |
| Is behind, and its worktree has changes that are not committed or files that git does not track | Holds the bead |
| Is not at the verified commit of a blocker that the worker needs, and a worktree that is not of this bead has it checked out | Holds the bead |

The start commit is the head of the base branch, or the verified commit of a blocker. A
commit is of the branch itself when neither of the two has it. This is also the case for
the commit of a blocker that came into the base branch with a squash merge.

The hold reason is `old_branch`. `bdm` changes nothing: not the branch, not the worktree,
not the bead in `bd`, and the hold uses no attempt. The text of the hold gives the cause.
When you corrected it, the next dispatch starts the bead in the same run:

- **Commits that you want.** Merge the branch into the base branch, or take the bead over
  and continue on the branch.
- **Commits that you do not want.** Look at them with `git log`. Then remove the worktree
  and the branch:

  ```sh
  git worktree remove <worktree>
  git branch -D bead/<id>
  ```

- **Changes in the worktree.** Look at them with `git status` in the worktree. Save them in
  another place, or remove them.

A file that git ignores does not hold the bead, and it stays in the worktree. When the
base branch now has a file with the same path, git refuses the move, and the launch fails.
Move the file away.

When the branch gets a commit between this check and the start, the bead gets the state
`escalated`.

#### Two blockers of one bead

A bead can depend on two beads of the run. When the verified commit of a blocker is
not in the base branch of the bead, the worker starts at this commit, and not at the
base branch. Then it can miss the work of the other blocker. Thus `bdm` compares the
blockers before the claim. The bead has the hold reason `separate_blockers` in these
cases:

| The blockers `app-31` and `app-32` | The way out |
| --- | --- |
| The base branch has the work of `app-31`. The verified commit of `app-32` is not in the base branch and does not have the work of `app-31` | Merge the branch of `app-32` into the base branch |
| Both are verified and on separate branches, and the base branch has none of them | Merge both branches into the base branch |

`app-31` can be a verified bead, or a bead that you took over and merged. The text of
the hold names the blockers, the branches to merge and their commits. After the merge,
the next dispatch starts the bead at the base branch, in the same run.

The hold comes before the claim, and in a run with `--route-workers` also before the
selection of a profile. The bead stays free, uses no attempt and does not become
`escalated`. The other beads of the run continue.

- **The start without the work of a blocker.** Release the blocker:

  ```sh
  bdm delegate release app-31
  ```

  Only you can run this command. The run record keeps the verified commit, and the
  blocker stays `verified`. The release is for all beads that depend on this blocker.
  The text of the hold gives the command. When you release `app-32` and the base
  branch has the work of `app-31`, the worker starts at the base branch.
- **A squash merge or a rebase merge.** `bdm` asks `gh` for a merged pull request
  whose head is exactly the verified commit. It asks only when git alone gives a hold.
  The local base branch must have the merge: update it, for example with `git pull`.
- **A squash merge without a pull request**, or without an answer of `gh`. `bdm` does
  not see it, and the hold stays. Release the blocker with the squash merge. When all
  other blockers are in the base branch, the worker starts at the base branch and has
  the work.
- **A base branch that only got other commits** holds nothing. The worker starts at the
  verified commit, without these commits.
- **When `bdm` cannot know.** For example, you removed the branch of a bead that you
  took over. Then `bdm` has no proof that work is missing, and the bead starts at the
  verified commit of the other blocker. `bdm delegate dispatch` shows a warning (the
  field `warning` in the JSON), and the entry of the bead in the run has it as its note.
  The note of a failed check, of a retry or of a restart replaces it.
- **An error.** When git cannot read the base branch, the bead holds and the text gives
  the reason.
- **What `bdm` does not compare.** A blocker that the run did not work on and that you
  did not take over. `bdm` does not know its branch.

### The checks before a bead is verified

The text that a worker writes is data from another agent. The coordinator
must not follow instructions in it, and `bdm` does not use it as a fact.

`bdm` reads the facts itself. `--checks passed` works only when all these
facts are true:

- The worker session is idle or exited without an error. It does not show
  a dialog.
- The result file of the worker exists and has text, and it is newer than the
  last start or prompt of the worker.
- The bead is closed in `bd`.
- The worktree has no change that is not committed.
- The session branch has one or more commits that are not in the base
  branch.
- The head commit of the session branch is the commit of `--commit`.

Then the bead gets the state `verified`, with the head commit of its
branch. If a fact is not true, the command exits with the status 1 and
names the fact, and nothing changes.

A branch can get a commit after the check of the coordinator. Thus
`--checks passed` needs `--commit` with the full id of the examined commit.
`bdm delegate status --json` gives the head commit of a complete result in
the field `head` of its bead. For a result that is older than the last start or
prompt, the field `outcome` is `old_result`. It is `undated_result` when `bdm` does
not know the time of the result.

`--checks failed` gives the state `failed`. When the worker closed the
bead, `bdm` sets the status `in_progress` again, so `bd` does not show a
success. `bdm` does not change a bead that another person has. The write has a
condition: when the bead gets another assignee or another status during the check,
`verify` exits with the status 1, and nothing changes. When the start
of the worker stopped before its end, `verify` refuses the bead: recover it
first with `bdm delegate recover`.

### Retry and escalation

`bdm delegate retry` sends a follow-up prompt to the idle worker of a bead
and counts one attempt. The first start also counts one attempt. When the
bead had `max_attempts` attempts, the worker gets no prompt and the bead
gets the state `escalated`. A bead that another person has gets no prompt. A
bead without an assignee, for example after a manual release, also gets no
prompt: assign it to the claimant of the run first.

The prompt must tell the worker to write its result file again when it is
done. `verify --checks passed` refuses a result file that is older than the
last prompt. The instructions of the coordinator have this rule.

The run record identifies a worker by its session name and its start time.
When you remove a worker and another session gets its name, that session is
not the worker: `verify` and `retry` refuse it.

The coordinator cannot use `bdm send` for a worker of its run: `bdm`
refuses it. Thus each prompt counts.

`bdm delegate escalate <bead> --file <file>` gives a bead to the operator
with a reason. The coordinator does this when it is not sure. The
coordinator also tells you in its terminal. `bdm delegate status` and the
Delegate window show each escalated bead with its reason.

Only the operator answers a dialog of an agent. A worker that shows a
dialog has the status `waiting`: attach to it, or use the live focus of
the TUI.

## The deliver run

An implement run ends with one branch for each bead. A deliver run makes one
proposal from the verified beads: one branch with all their commits, a review
of the combined change, and the results of your checks. You then examine one
change and merge it.

A deliver run is a separate run. It starts only when you start it, after the
end of the implement run.

### The workflow

1. End the implement run: `bdm delegate handoff`.
2. Set your checks one time, in the global `config.toml`. See
   [The checks](#the-checks). Without a required check, the proposal is never
   ready.
3. Start the run: `bdm delegate deliver`. Read the start text, then answer the
   question.
4. The coordinator does these steps until the proposal is ready:

   ```sh
   bdm delegate integrate        # combine the verified commits on the proposal branch
   bdm delegate review           # start a review session, later read its result
   bdm delegate findings add --review <session> --severity high --bead app-31 --file finding.md
   bdm delegate check            # start a validation session, later record its results
   bdm delegate fix app-31 --finding 1 --check test
   bdm delegate verify app-31 --checks passed --commit <id>
   bdm delegate status --json    # the verdict, its reasons and the next steps
   ```

   After each fix, it integrates, gets a new review and runs the checks
   again.
5. You answer the decisions and the dialogs that the run needs.
6. The coordinator writes the summary with `bdm delegate summary`. When you
   authorized it, `bdm delegate publish` pushes the proposal branch and opens
   the pull request.
7. You examine the proposal. Then you merge it, or you refuse it with
   `bdm delegate reject`.
8. End the run with `bdm delegate handoff`, when the coordinator did not do
   it.

You can run each coordinator command too. `bdm delegate status` ends with the
next steps for the present state.

### The approval points

| Point | What you decide |
| --- | --- |
| The start | The scope (the beads and their commits), the base branch, the agents, the limit of fixes, and the publishing authority: none, or one remote and one target branch |
| A decision | The answer to each question that the coordinator asks with `bdm decisions ask --run <run id>`. An open decision of the run holds the proposal. See [decisions.md](decisions.md) |
| A permission dialog | Only you answer a dialog of an agent: the coordinator, a worker, a reviewer or a validation session |
| Reject | `bdm delegate reject` refuses the proposal and ends the run |
| Merge and release | Only you merge the proposal and make a release. `bdm` does neither |

**One authorization covers later commits.** When you authorize the
publishing, the run can push each later ready commit of the same proposal
without a new question. You did not see these commits. To stop this, pause the
run with `bdm delegate pause` or refuse the proposal with
`bdm delegate reject`. You cannot change the authorization after the start:
reject the proposal and start a new run.

### Start a deliver run

```sh
bdm delegate deliver
bdm delegate deliver run-0123abcd --bead app-31 --bead app-32
bdm delegate deliver --publish-remote origin --publish-target main
```

| Option | Meaning |
| --- | --- |
| `[RUN]` | The source run. The default is the newest implement run |
| `--bead <ID>` | A verified bead of the source run. Give the option one time for each bead. The default is each verified bead. The limit is 50 beads |
| `--base <BRANCH>` | The base branch of the proposal. The default is the setting `agent.base_branch`, else the branch of the project root |
| `--goal`, `--goal-file` | The outcome that you want, at most 2000 bytes. The default goal names the beads |
| `--agent`, `--model`, `--effort` | The agent of the coordinator |
| `--review-agent`, `--review-model`, `--review-effort` | The agent of the review sessions and of the validation sessions |
| `--max-attempts <N>` | The limit of fixes for each bead. It cannot be more than `delegate.max_attempts`. The attempts of the source run do not count |
| `--publish-remote <REMOTE>`, `--publish-target <BRANCH>` | Authorize the publishing. Each option needs the other. See [The publishing](#the-publishing) |
| `--size <COLSxROWS>` | The pane size of the coordinator |
| `--preview` | Show the start text and start nothing |
| `--yes`, `--json` | Start without the question, and print JSON. `--json` needs `--yes`. `--yes` also authorizes the publishing that you name |

`bdm` first shows the source run, the base branch with its commit, the beads
in the order of the integration with their verified commits, the checks and
the publishing. Then it asks `Start this run?`, or with a publishing
`Start this run and authorize this publishing?`. Before your answer, `bdm`
writes nothing and makes no remote call.

In the TUI, `O` shows the mode `Deliver` when no run is open and an ended
implement run has a verified bead. See
[The Delegate window](keys.md#the-delegate-window).

`bdm` refuses the start in these conditions, and nothing changes:

- `delegate.enabled` is `false`, the command runs in an agent session, or the
  project has a run that is not ended.
- The source run is not an implement run, or is not ended.
- No bead of the source run is verified, or a bead of `--bead` is not
  verified.
- The record has no passed check of the coordinator for the verified commit of
  a bead. A record of an old `bdm` has no checks, and the start text names
  these beads.
- A bead of the scope needs another bead of the source run that is not in the
  scope and whose commit is not in the base branch.
- The limit of fixes is 0 or is more than its setting.
- An agent program is not available.
- The configuration has checks, and the agent of the reviews cannot run in a
  sandbox that `bdm` can verify. Examples are OpenCode, and
  `agent.sandbox = false`.
- The publishing is not possible. See [The publishing](#the-publishing).

### The integration

`bdm delegate integrate` brings the verified commits to the proposal branch
`bdm-deliver/<run id>`. A blocker comes before the beads that it blocks. Then
the priority and the id give the order.

- The integration uses no worktree and no checkout. It changes no other
  branch and no file, and it runs no hook and no merge driver.
- Only the verified commit of a bead goes in. A later commit of its branch
  does not count before a verify.
- One hold stops all beads: the branch stays at its last good commit. After
  you remove the cause, `integrate` examines all beads again.
- When the base branch gets new commits, the proposal keeps its base commit.
  The summary shows this as a risk.
- When the proposal branch is not at the commit that `bdm` recorded, or a
  worktree has it checked out, the command stops with an error. `bdm` does not
  overwrite the branch.

**The holds.** The status names the hold, its bead and the next step.

| Hold | Meaning | What to do |
| --- | --- | --- |
| `conflict` | The bead does not merge with the other work | The coordinator asks you with `bdm decisions ask --run <run id>`. After your answer, `bdm delegate fix <bead> --hold conflict --decision <id>` sends it to the worker. The worker merges the other commits and resolves the conflict |
| `unexpected_file` | The bead changed a file outside its [expected paths](guide.md#the-expected-paths-of-a-bead) | Accept the files with `bdm paths <session> --accept`, then integrate. Or answer the decision, and the worker gets `--hold unexpected-file --decision <id>` |
| `unknown_commit` | `bdm` cannot prove that a bead of the scope made each commit | See below |
| `branch_moved` | The session branch is not at the verified commit, does not exist, or lost a commit that is already integrated | Examine the commits of the branch, verify the bead at its present commit, and integrate. When the branch lost the integrated commit, for example after an amend or a rebase, restore it or reject the proposal |
| `missing_commit` | The repository does not have a commit that the proposal needs | Restore the commit and integrate, or reject the proposal |
| `pull_request_closed` | Somebody closed or merged the pull request | Open it again and publish, or end the run with `bdm delegate handoff` |

`bdm delegate fix --hold` needs a decision of this run that you answered after
the hold. A rejected decision and a decision that you took over do not count.

`unknown_commit` has no command that releases it. It has these causes:

- A branch below `bead/` without a session record also has the commits. Rename
  or delete that branch.
- The commits are the work of another verified bead that is not in the scope.
  Reject the proposal, and start a deliver run that has this bead too.
- The commits have no session record that `bdm` can use. Remove them from the
  session branch, then verify the bead at its new commit.

Then run `bdm delegate integrate` again.

### The review and the findings

`bdm delegate review` starts a review session on the head, in its own
worktree. It compares the head with the base commit of the proposal. After the
session ends its work, `bdm delegate review <session>` reads the result.

- Only a completed review of the present head counts. Each new commit makes
  the review stale.
- The reviewer must be independent: a worker and a coordinator do not count.
- You can use your own review, for example from
  `bdm review --branch bdm-deliver/<run id>` or `bdm review <number>` of the
  pull request. `bdm delegate review --record <session>` counts it. The review
  must be of the present head. It must also have the base commit of the
  proposal, or be of the pull request of this proposal.
- The text of a review is data of an agent. `bdm` takes no verdict from it.
  The coordinator reads it and records each finding.

| State of a finding | Meaning |
| --- | --- |
| `open` | It blocks the proposal |
| `fixed` | `bdm delegate findings fixed <n>`: a completed review of a later commit confirms the fix |
| `dismissed` | `bdm delegate findings dismiss <n> --reason-file <file>`: no change is necessary. The summary shows the reason |
| `disputed` | `bdm delegate findings dispute <n> --decision <id>`: the finding waits for your decision. It blocks the proposal |

A disputed finding cannot change before you answer its decision. The answer
does not close the finding: the coordinator must then send a fix, or mark the
finding `fixed` or `dismissed`.

### The checks

You set the checks in the global `config.toml` with `[[delegate.checks]]`:

```toml
[[delegate.checks]]
name = "test"
command = ["cargo", "test", "--workspace"]
project = "/home/me/src/app"
```

[configuration.md](configuration.md) gives all fields. `bdm` has no default
check. `bdm delegate check` starts a validation session on the head, in its own
worktree. The session runs the checks in its sandbox. Then
`bdm delegate check <session>` records the results.

| Result | Meaning |
| --- | --- |
| `passed` | The session reported that the command ended with 0 |
| `failed` | The session reported another exit status |
| `could_not_run` | The check gave no usable result. This is not a pass |

These causes give `could_not_run`: a missing program, the time limit, a
restriction of the sandbox, a check that changed a tracked file or `HEAD`, a
report that is missing or not valid, a session that is gone, and a wait for the
[slot for heavy commands](guide.md#heavy-commands) that is longer than the time
limit of the check. The wait does not count for the time limit. When the
change is the cause, send a fix. When the computer or the sandbox is the cause,
correct it and run the checks again. For example, a check that needs the
network cannot run in most sandboxes.

**The results are a report, not a proof.** A sandboxed agent session reports
them. The code under test runs in the same sandbox, so it can change the
report. Before a merge with a high risk, run the checks yourself or use the
checks of your pull request.

**Stale evidence.** A review and a check result belong to one commit. After a
new commit on the proposal branch, they do not count any more, and the
coordinator must get new ones. A check result also stops to count when you
change the `command` of the check.

### The fixes

`bdm delegate fix <bead>` sends findings, checks that did not pass, or a hold
to the worker of the source run. The bead gets the status `in_progress`, and
the fix counts one attempt.

1. The worker makes a new commit. It must not amend, rebase or squash, because
   the proposal already has the old commits.
2. The worker closes the bead and writes a new result file. The old result
   file gives the outcome `old_result`, and a verify is not possible.
3. The coordinator examines the commit and runs
   `bdm delegate verify <bead> --checks passed --commit <id>`. Until then, the
   proposal has the reason `fix_not_verified`.
4. The coordinator integrates, and gets a new review and new check results.

`bdm` does not change a bead that another person has. The claimant of the
deliver run and the claimant of its source run can have the bead, and a bead
without an assignee is also usable. For the bead of another person,
`bdm delegate fix` and `bdm delegate verify <bead> --checks failed` exit with the
status 1 and name this person. `bd` and the run record do not change, and the
worker gets no prompt. The result is the same when the person takes the bead
between the read and the write of its status, because the write has a condition.
Ask this person, or take the bead over with `bdm delegate takeover <bead>`.

When the worker shows a dialog, `bdm` sends nothing. When the bead had
`max_attempts` fixes, or its worker does not run any more, the worker gets no
prompt and the bead gets the state `escalated`.

Do not remove the worker sessions and the worktrees of the source run before
the end of the deliver run.

### Escalation and takeover

- **`escalated`.** The bead needs you. The coordinator tells you in its
  terminal. When only the worker session stopped, continue it with
  `bdm resume <session>`, and send the fix again. The coordinator can clear an
  escalation: a new fix below the limit, or a passed verify of the present
  commit.
- **`manual`.** You took the bead over with `bdm delegate takeover <bead>`.
  The coordinator cannot clear this. Correct the work, commit it and close the
  bead. Then give the bead back:

  ```sh
  bdm delegate verify app-31 --checks passed --commit <id>
  bdm delegate integrate
  ```

  The worktree must be clean and at this commit. The session record and the
  worktree of the bead must exist until this verify, so do not remove them.

### Why a proposal is not ready

`bdm delegate status` shows all reasons. Only a proposal without a reason is
`ready`.

| Reason | Meaning | What to do |
| --- | --- | --- |
| `no_bead` | The proposal has no bead | Reject it and start a new run |
| `bead_not_integrated` | The head does not have the verified commit of a bead | Run `bdm delegate integrate` |
| `branch_moved` | The session branch of a bead is not at its verified commit | Examine the present commit, verify the bead, then integrate |
| `fix_not_verified` | A worker got a fix, and no verify passed after it | Wait for the worker, examine the commit, then verify |
| `bead_failed` | The last check of a bead failed | Send a fix and verify the new commit. When the present commit is right, close the bead again and verify it |
| `bead_escalated` | A bead needs you | See [Escalation and takeover](#escalation-and-takeover) |
| `bead_manual` | You took a bead over and did not verify it | Verify it yourself. See [Escalation and takeover](#escalation-and-takeover) |
| `hold` | The integration or the publishing has a hold | See [The integration](#the-integration) |
| `review_missing`, `review_stale` | No review examined the head | Run `bdm delegate review` |
| `review_not_independent` | The reviewer is a worker or a coordinator | Run `bdm delegate review` |
| `review_running` | The review works, or nobody read its result | Wait, then run `bdm delegate review <session>` |
| `review_failed` | The review ended without a usable result | Run `bdm delegate review` again |
| `finding_open` | A finding has no answer | Send a fix, dismiss it, or dispute it |
| `finding_disputed` | A finding waits for a decision, or for the step after it | Answer the decision. Then the coordinator sends a fix or closes the finding |
| `no_required_check` | The configuration has no required check | Add a check with `required = true` to the global `config.toml` |
| `check_missing`, `check_stale` | A required check has no result for the head | Run `bdm delegate check` |
| `check_command_changed` | You changed the command of a check after its result | Run `bdm delegate check` |
| `check_failed` | A required check failed on the head | Send it with `bdm delegate fix <bead> --check <name>` |
| `check_could_not_run` | A required check gave no usable result | Correct the cause. See [The checks](#the-checks) |
| `decision_open` | A decision of the run has no answer | Answer it: `bdm decisions show <id>`, `bdm decisions answer <id>` |

### Local-only delivery

Without `--publish-remote`, the run is local only: it makes no push, no pull
request and no comment on a remote. The result is the proposal branch in your
repository and the summary. To examine and merge it:

```sh
bdm delegate summary
git diff main...bdm-deliver/run-0123abcd
git merge bdm-deliver/run-0123abcd
```

`bdm delegate summary` writes `summary.md` in the directory of the run and
prints it. It also works for a proposal that is not ready, and then it shows
the reasons. It has the beads, the open risks, the decisions, the checks, the
review and the commits.

A local-only run writes nothing to a remote. But `bdm` can read the merged
pull requests with `gh` when it reads the state of a worktree, as it does
without a run. The setting `ui.pull_requests = "off"` stops this.

### The publishing

With an authorization, `bdm delegate publish` pushes the exact ready commit to
the branch `bdm-deliver/<run id>` of the remote, without force. Then it opens
one pull request to the target branch. A later publish pushes the new commit
and changes the same pull request. Each bead gets the comment `PR: <url>` one
time.

- **The remote.** It must have exactly one push URL: the HTTPS or SSH address
  of a GitHub repository, also on a GitHub Enterprise host. `bdm` refuses the
  start for a URL with a login in it, and for a URL that a git setting such as
  `insteadOf` changes to another address.
- **A changed URL.** The authorization is for the URL that you saw. When the
  remote has another URL at the publish, `bdm` pushes nothing.
- **The text of the pull request.** Each publish writes the title and the text
  again. Your manual changes to them are lost. Write a comment instead.
- **Foreign commits.** When the remote branch has a commit that is not in the
  proposal, `bdm` stops.
- **A git hook.** An active `pre-push` or `reference-transaction` hook stops
  the publish, because `bdm` does not run it and does not go around it.
  `bd hooks install` can install a `pre-push` hook. The start text warns you.
  The error shows the command to run yourself:

  ```sh
  git push <remote> <commit>:refs/heads/bdm-deliver/<run id>
  ```

  After your push, run `bdm delegate publish` again. It finds the commit on
  the remote and continues with the pull request.
- **An error.** The proposal stays on your computer, and the status shows the
  error. Run `bdm delegate publish` again. It continues and opens no second
  pull request.

### Merge, reject, end

- **Merge.** Examine the summary and the change. Then merge the pull request,
  or merge the proposal branch as in
  [Local-only delivery](#local-only-delivery). `bdm` never merges the proposal,
  and it makes no release.
- **Reject.** `bdm delegate reject` asks `Reject this proposal?` and ends the
  run. `--reason-file <file>` records a reason. All branches, worktrees and
  sessions stay. An open pull request stays open: close it yourself.
- **Handoff.** `bdm delegate handoff` ends the run and prints the report. An
  ended run publishes nothing and does not start again.

## See the run

```sh
bdm delegate status
bdm delegate status --json
bdm delegate status run-0123abcd
```

Without a run id, the command shows the run that is not ended, else the
newest run. The report has these parts:

- The run and its coordinator.
- Each bead of the run with its session, worktree, branch and facts.
- The beads that a dispatch can start.
- The beads that do not start now, each with its reason.

For a deliver run, the report has the proposal, the verdict, the reviews,
the findings, the checks and the next steps in place of the last two parts.

In the TUI, `O` shows the recovery summary of a run that is not ended, and
`Tab` shows the same report. For a deliver run, `O` shows the report. See
[The Delegate window](keys.md#the-delegate-window).

The sessions of a run are ordinary sessions in `bdm`. The coordinator has
a row in the section `⌂ Project root`, and each worker has a row below its
bead. The review sessions and the validation sessions of a deliver run have
rows below the coordinator. All agent keys work on them.

### The state of a run

| State | Meaning |
| --- | --- |
| `active` | The run can start sessions and send retries and fixes |
| `paused` | The run starts no session, sends no retry and no fix, and publishes nothing |
| `handed_off` | The run is ended |

### The state of a bead

| State | Meaning |
| --- | --- |
| `running` | The run claimed the bead and started a worker, or a deliver run sent a fix. The state stays until a verify |
| `verified` | The coordinator checked the result and the tests, and the facts of `bdm` agree. Only this state counts as success |
| `failed` | A launch or a check failed. A retry or a fix is possible below the limit of attempts |
| `escalated` | The bead needs the operator |
| `manual` | The operator took the bead over |

## Pause, take over, end

Only the operator pauses a run, continues a run and takes a bead over.

```sh
bdm delegate pause
bdm delegate resume
bdm delegate takeover app-32
bdm delegate handoff
```

- **Pause.** The run starts no session and sends no retry and no fix. The
  sessions that run continue. A paused deliver run also integrates and
  publishes nothing. `bdm delegate resume` continues the run.
- **Takeover.** The bead gets the state `manual`, and the run does not
  touch it again. Its session, its worktree and its claim stay. You
  continue with the manual workflow. In a deliver run, the proposal waits
  until you give the bead back. See
  [The manual takeover](#the-manual-takeover).
- **Handoff.** The run ends, and the command prints the report of the run:
  each bead with its state, session, worktree, branch and commit, and what
  you must do. The operator or the coordinator can end a run. An ended run
  does not start again.

To go back to the manual workflow, end the run. No work is lost: the
handoff stops no session, removes no worktree and releases no claim. The
branches and the result files stay. After an implement run, you examine the
branches and integrate them, for example with `u` or `bdm pr` for one
branch. Or start a [deliver run](#the-deliver-run) to get one reviewed
proposal.

In the Delegate window, `p` pauses or continues, `m` takes the bead of the
selected tree row over, `H` ends the run, and `X` rejects the proposal of a
deliver run.

## Recover a run

A run can lose its coordinator or its workers, for example after a crash or a
reboot. `bdm` then compares the run record with `bd`, the agent sessions, the
worktrees and git. It shows what it found, and you select what starts again.
`bdm` starts nothing by itself.

**A deliver run has no recovery for now** (bdd-qqlz). `bdm delegate recover` and
each recovery command refuse it, and nothing changes. The keys `c`, `t`, `w` and
`s` only tell you this. `bdm delegate status` shows the run, and `pause`,
`resume`, `takeover`, `reject` and `handoff` work. The other parts of this
section are for a plan run and an implement run.

A manual project needs no run record. Without a run, `bdm` makes no run
record, shows no notice, and starts and resumes agents as before.

### See what is left

```sh
bdm delegate recover
bdm delegate recover --json
bdm delegate recover run-0123abcd
```

In the TUI, `O` shows the same summary for the run that is not ended. The
summary has these parts:

| Part | Content |
| --- | --- |
| `Completed work` | The verified beads that did not change after the verify |
| `Active workers` | The beads with a live worker of the run |
| `Blockers` | The beads that need you before the run can go on with them |
| `Unresolved checks` | The beads whose result needs a check, or whose check failed or does not agree with the branch now |
| `Taken over` | The beads that you took over |
| `Pending questions` | The questions of the run that are not done. See [the questions](#the-questions-of-a-run) |
| `Coordinator` | One finding, and the commands that are possible |
| `Beads of the run` | For each bead: its state, its attempts, one finding, its session, its worktree, its branch, and the commands that are possible. The beads that need you come first |
| `Changes since your last visit` | The changes in the run record, in `bd` and of the sessions after your last visit |

A line that starts with `>` is a possible action. A line without a command
tells you what to examine.

**The visit.** The summary counts as your visit when it was on the screen: the
text of `bdm delegate recover`, or the summary in the Delegate window. The next
summary shows only later changes. These things are not a visit: `--json`, a
command of an agent session, `bdm delegate status`, the report that `Tab`
shows, the question of an action, and the notice of the TUI.

**The order.** Read the summary, do one action, and read the summary again. Each
recovery action reads the state again. When the finding is not the finding that
you saw, `bdm` does nothing and tells you the two findings.

### After a restart of the TUI

The sessions run in tmux, so the coordinator and the workers continue when the
TUI stops. Nothing starts at the restart, and no worker starts a second time.

1. Start `bdm`. When the run needs you, the status bar shows
   `Press O: the delegated run run-0123abcd needs you.` No notice shows when the
   coordinator lives without a dialog and no bead needs you.
2. Press `O` to see the summary. `Tab` shows the report of
   `bdm delegate status`, and `Tab` again shows the summary.
3. Do the actions that the summary shows. For an action on a bead, select the
   bead in the tree before you press `O`.

`O` also shows the summary when there was no notice.

### After the loss of the coordinator

The workers continue without a coordinator, but nobody checks their results and
no new worker starts.

1. Read the finding of the coordinator in the summary.
2. Press `c` in the Delegate window, or use the command:

   ```sh
   bdm delegate replace-coordinator
   ```

   `bdm` shows the finding, the completed work and the active workers, and asks
   `Start this coordinator?`.

The run keeps its scope, its limits and its state. The new coordinator gets the
list of the completed beads and of the beads that you took over, with the
instruction not to touch them. It goes on with the workers that live.

`bdm` refuses each later step of the old coordinator and tells it to stop its
work. `bdm` does not stop its session.

`bdm` replaces only a coordinator that does not live. To replace a coordinator
that lives, stop it first with `bdm stop <session>`.

You can also resume the old coordinator with `r` or `bdm resume <session>`. It
then has the same conversation and stays the coordinator of the run. Do this
before you give the run a new coordinator.

**An interrupted start.** When the start of a coordinator stopped before its
end, a session of this start can live. The summary then shows
`the start of a coordinator stopped before its end, and it possibly made one of: …`.
`bdm` cannot prove which session is the coordinator. Thus it refuses a new
coordinator, and it never adopts one.

1. Look at each session of the list: `bdm attach <session>`. A project session
   that you started yourself at the same time can also be in the list.
2. Stop each session of the list: `bdm stop <session>`. You can resume your own
   session later.
3. Give the run a new coordinator.

### After a reboot

After a reboot, no agent lives. The session records, the worktrees, the branches
and the claims are still there. Changes that are not committed are still in the
worktrees.

1. Read the summary with `bdm delegate recover` or `O`.
2. Give the run a new coordinator first (`c`,
   `bdm delegate replace-coordinator`). Then the workers have a coordinator that
   checks them. A worker also needs a coordinator with a session record as its
   owner: without this record, `restart` refuses.

   A new coordinator can start workers on other beads immediately. If you do not
   want this, pause the run first with `p` or `bdm delegate pause`. A paused run
   stays paused with its new coordinator. After `bdm delegate resume`, tell the
   coordinator in its terminal to continue, because it stops when it sees that
   the run is paused.
3. For each bead with the finding `the worker is gone`, look at the work. The
   summary shows the path of the worktree, the number of files with changes, the
   branch and the number of commits:

   ```sh
   git -C <worktree> status
   git -C <worktree> diff
   git -C <worktree> log --oneline -10
   ```

   In the TUI, `T` starts a terminal in the worktree.
4. Settle the interrupted steps, if there are some. See
   [An interrupted step](#an-interrupted-step).
5. Select what to do with each bead:
   - Continue with a new worker: `t` in the Delegate window, or

     ```sh
     bdm delegate restart app-31
     ```

     Then tell the coordinator in its terminal about the new worker.
   - Continue by hand: take the bead over. See
     [The manual takeover](#the-manual-takeover).
   - Leave it. The bead keeps its claim, its worktree and its slot.

**`restart` and `retry`.** The two are different:

| | `bdm delegate restart <bead>` | `bdm delegate retry <bead> --file <file>` |
| --- | --- | --- |
| The worker | It is gone or exited | It lives and is idle |
| What `bdm` does | Starts a new session with a new conversation in the same worktree and on the same branch. All commits and all changes stay | Sends a prompt to the session |
| Who can do it | The operator | The coordinator or the operator |
| The TUI | `t` | No key, because it needs a text |

Each of the two counts one attempt, and each needs an active run and an attempt
that is left. When the bead had all attempts, `restart` refuses, and `retry`
gives the bead the state `escalated`. Then take the bead over.

`restart` also needs these conditions:

- `bd` shows the bead as in progress, and the claimant of the run has it.
- A bead in the state `failed` needs a free worker slot, and no bead that runs
  has the same area.
- The worktree has the recorded branch checked out, and the branch has the commit
  where the work started.

A worker that closed its bead and is gone without a complete result needs a
failed check first. The check sets the bead to in progress again:

```sh
bdm delegate verify app-31 --checks failed
bdm delegate restart app-31
```

A result that was complete before the reboot stays complete. Such a bead needs
only the check of the coordinator, and no new worker.

You can also resume the old worker with `r` or `bdm resume <session>`. It has the
same conversation, and the run knows it as its worker. A resume counts no
attempt, and `bdm` does no check of `restart` for it.

**A paused run.** In a paused run, `dispatch`, `retry` and `restart` refuse.
`recover`, `replace-coordinator`, `adopt`, `settle`, `verify`, `escalate`,
`takeover` and `handoff` work.

**The setting.** With `delegate.enabled = false`, `replace-coordinator` and
`restart` refuse, because they start a session. The other commands work. `O`
opens no window.

### An interrupted step

`bdm` writes what it will do to the run record before each claim, launch and
prompt. When a step stops before its end, the bead has the finding
`a step stopped in the phase …`. The step was possibly done. It is never a
success, and `bdm` does not do it again by itself.

| Phase | What stopped |
| --- | --- |
| `claiming` | The claim of the bead |
| `claimed` | The run has the claim, and the launch did not begin |
| `launching` | The start of the worker |
| `prompting` | The prompt of a retry |

- **`adopt`** (`w`, `bdm delegate adopt <bead>`): the start stopped, and `bdm` can
  prove that one session is its worker. The finding ends with
  `, and its worker is the session <session>`. `bdm` does the checks of a start and
  records the session as the worker. It starts and stops no session. When a check
  fails, nothing changes: stop the session with `bdm stop <session>`, then use
  `settle`. Or take the bead over.
- **`settle`** (`s`, `bdm delegate settle <bead>`): the finding ends with
  `, and no worker exists`, or the prompt of a retry stopped, or `adopt` refused
  the worker and its session does not run now. `settle` does the checks of `adopt`
  again, and refuses a worker that passes them. `bdm` gives the
  bead a clear state. It starts no session, sends no prompt, and changes no
  worktree and no branch.
- **Neither**: the finding ends with
  `, and bdm cannot prove that its worker is one of: <sessions>`. Look at these
  sessions. Stop a session that is not necessary with
  `bdm stop <session>`, and read the summary again. Or take the bead over.

The result of `settle`:

| Before | After |
| --- | --- |
| A start without a worker or an abandoned claim, and `bdm` can prove the claim of the run | `failed`. The claim is released, and a dispatch can start the bead again |
| A start without a worker, and nobody has the claim | `failed`. A dispatch can start the bead again |
| A start without a worker or an abandoned claim, and `bdm` cannot prove the claim | `escalated`. The claim stays |
| A restart without a worker | `failed`. The claim, the worktree and the branch stay. `restart` is possible again. |
| A prompt of a retry | `running`. The prompt counts as sent, because the worker possibly has it. An older result does not count |
| Another person has the bead | `escalated`. `bdm` does not change the bead in `bd` |
| The bead was `escalated` | `escalated`, with its reason and its claim |

**Why `bdm` keeps a claim.** The claimant of the run is also your own `bd` actor.
Thus an assignee in `bd` does not prove that the run made the claim: you can have
claimed the bead yourself. `bdm` releases a claim only when the run record shows
that the claim came to its end, no worker exists, and the bead did not change in
`bd` after it. In each other case, the claim stays and the bead waits for you.

The run does not start an escalated bead again. Take it over. If nobody works on
the bead, release the claim yourself, for a manual start or a later run:

```sh
bdm delegate takeover app-33
bd update app-33 --status open --assignee ""
```

### The findings of the coordinator

The first column has the name in the field `finding` of
`bdm delegate recover --json`. The handoff is possible for each finding of a run
that is not ended. A paused run also shows `bdm delegate resume`.

| Finding | Text | What you can do |
| --- | --- | --- |
| `live` | `the coordinator lives (<status>)` | Nothing is necessary. `bdm attach <session>` shows it |
| `dialog` | `the coordinator shows a dialog, and only the operator answers it` | Attach and answer the dialog |
| `gone` | `the coordinator is gone` | Its tmux session does not exist. Replace the coordinator |
| `exited` | `the coordinator exited` | Its agent ended. Replace the coordinator |
| `not_started` | `the run has no coordinator session` | Replace the coordinator |
| `reused_name` | `another session has the name of the coordinator, and it is not the coordinator` | Replace the coordinator. The other session does not change |
| `interrupted` | `the start of a coordinator stopped before its end, and no new session exists` | Replace the coordinator |
| `interrupted` | `the start of a coordinator stopped before its end, and it possibly made one of: <sessions>` | Stop these sessions, then replace the coordinator. See [the interrupted start](#after-the-loss-of-the-coordinator) |
| `unknown_identity` | `the run record has only the name of the coordinator, and a live session has it` | An older `bdm` made the run record. Attach and decide if the session is the coordinator. If not, stop it with `bdm stop`, then replace the coordinator |
| `in_step` | `another command starts a coordinator now` | Wait, and read the summary again |
| `unknown` | `bdm cannot read the agent sessions` | Examine tmux with `bdm doctor`, and look at `bdm ls` |
| `handed_off` | `the run ended with a handoff` | The run is ended. Use the manual workflow |

### The findings of a bead

A takeover is possible for each finding, but not for `manual`, `verified`,
`verified_changed`, `missing_bead` and `in_step`, and not when `bdm` cannot read
the bead in `bd`. The table names the takeover only where it is the usual action.
When the worker lives, `bdm attach <session>` is also possible. A command that
gives work to a worker shows only when the run is active, an attempt is left, a
slot is free and the claimant of the run has the bead.

| Finding | Text | Meaning, and what you can do |
| --- | --- | --- |
| `working` | `the worker works` | Nothing is necessary |
| `dialog` | `the worker shows a dialog, and only the operator answers it` | Attach and answer the dialog |
| `complete` | `the result is ready for the check (commit <id>)` | The coordinator checks it. Without a coordinator, examine the commit and use `bdm delegate verify <bead> --checks passed --commit <id>` |
| `incomplete` | One of [the outcomes](#an-incomplete-result) | The worker is idle or exited, and its result is not complete. Use `retry` for a live worker. Use `restart` for an exited worker, after a failed check when the bead is closed |
| `stale_result` | `the result of the worker is older than the last attempt` | The worker did not write its result again after the last prompt. Do the same as for `incomplete`. The prompt must tell the worker to write its result file again |
| `check_failed` | `the last check failed` | Nothing changed after the check. Use `retry` for a live worker, `restart` for an exited one |
| `worker_gone` | `the worker is gone, and its worktree or its branch has work` | The tmux session does not exist, and there is no complete result. Look at the work, then use `restart` or take the bead over |
| `worker_gone` | `the worker is gone, and it left no work` | The same, without commits and without changes. Use `restart` |
| `manual_edit` | `the run did not record who made <n> new commits and the changes in <n> files that are not committed` | Somebody changed the worktree after a check or after a complete result. See [below](#findings-without-an-automatic-action) |
| `launch_failed` | `the last launch failed, and no worker exists` | The bead has no claim. `bdm delegate dispatch <bead>` starts it again |
| `abandoned_claim` | `the run has the claim of the bead, and no worker exists` | Use `settle` |
| `interrupted` | `a step stopped in the phase <phase>, …` | Use `adopt` or `settle`, or look at the sessions. See [An interrupted step](#an-interrupted-step) |
| `in_step` | `another command works on the bead now (phase <phase>)` | Wait, and read the summary again |
| `escalated` | `the bead waits for the operator` | The line `Note` has the reason. The run does not start the bead again. Take it over |
| `claimed_by_other` | `<assignee> has the bead` | Another person has the bead in `bd`. Ask this person. The run does not touch it. When a step stopped on it, `settle` gives it a clear state |
| `unrecorded_session` | `the session <session> works on the bead, and the run did not record it` | Somebody started an agent on the bead. Stop the session, or let it work and take the bead over |
| `reused_name` | `another session has the name <session> now, and it is not the worker` | See [below](#findings-without-an-automatic-action) |
| `unknown_identity` | `the run record does not have the identity of the session <session>` | See [below](#findings-without-an-automatic-action) |
| `missing_worktree` | `the worktree of the worker is missing` | See [below](#findings-without-an-automatic-action) |
| `branch_changed` | `the session branch does not exist` | See [below](#findings-without-an-automatic-action) |
| `branch_changed` | `the worktree does not have the session branch` | See [below](#findings-without-an-automatic-action) |
| `branch_changed` | `the session branch does not have the commit where the work started` | See [below](#findings-without-an-automatic-action) |
| `branch_changed` | `the session branch is at the commit <id> and does not have the commit of the last check` | See [below](#findings-without-an-automatic-action) |
| `missing_bead` | `bd does not have the bead` | Look for the bead with `bd show <bead>`: somebody possibly deleted it. The run can do nothing with it |
| `unknown` | `bdm does not know <fact>` | `bdm` cannot read a fact, so it does not guess. Find the cause, then read the summary again. The facts are the bead in bd, the agent sessions, the status of the worker, the result file of the worker, the git state of the worktree, the session branch, the commit where the work started, and the commit of the check |
| `manual` | `the operator took the bead over` | The bead is yours. The run does not touch it |
| `verified` | `the bead is verified` | Nothing is necessary |
| `verified_changed` | One of [the changes](#a-verified-bead-that-changed) | The verified bead is not the same now |

#### An incomplete result

The text of `incomplete` is the first fact that is not correct:

- `the worker exited with the exit code <n>`
- `the worker wrote no result file`
- `the result file of the worker is empty`
- `the worker did not close the bead (status <status>)`
- `the session branch has no new commit`

#### Findings without an automatic action

For these findings, `bdm` cannot decide what is correct. It shows what to
examine, and no command that gives work to a worker. The exception is
`manual_edit`: it can also permit `retry`, `restart` or a failed check.

- **`reused_name`**: somebody removed the session of the worker, and another
  session got its name. `bdm` uses no fact of this other session. The worktree
  and the branch in the summary have the work of the run. Take the bead over and
  continue there.
- **`unknown_identity`**: the run record has only the name of the session, for
  example because an older `bdm` made the record. Look at the session with
  `bdm ls`, and at the worktree and the branch. Then take the bead over.
- **`missing_worktree`**: the branch has the commits of the worker. Changes that
  were not committed are lost with the worktree. To continue in the run, make the
  worktree again at the same path and on the same branch. The summary shows the
  two values. Then the summary shows a new finding, for example `worker_gone`:

  ```sh
  git worktree prune
  git worktree add <worktree> <branch>
  ```

- **`branch_changed`**: somebody deleted or changed the session branch, or the
  worktree has another branch. Look at `git status`, `git log` and `git reflog`
  in the worktree. If you put the branch back, the finding changes. If the new
  state is correct, take the bead over.
- **`manual_edit`**: you or another program changed the worktree. Look at
  `git status`, `git diff` and `git log`. After a complete result, commit the
  change or remove it: the finding is then `complete`, and the coordinator checks
  the new head commit. After a failed check, `retry` or `restart` gives the
  worktree with your changes to a worker. Or take the bead over.

#### A verified bead that changed

A verified bead is ended for the run. The run does not check it again, does not
start it again, and refuses a takeover of it. The run record keeps the verified
commit. A dependent bead starts at the verified commit, not at a later one.

| Text | What you can do |
| --- | --- |
| `the bead is not closed after the verify (status <status>)` | Somebody opened the bead again. Look at `bd show <bead>`. Close it if the work is good. Else do the new work by hand, or in a later run. A dependent bead waits until the bead is closed |
| `the bead changed in bd after the verify` | Usually a comment or a label. The verified commit is the same. This change alone gives no notice |
| `the branch of the verified bead does not exist, for example after a merge` | Correct after a merge that deleted the branch. Else look for the verified commit in `git reflog` |
| `the branch is at the commit <id>, not at the verified commit` | Nobody checked the new commits in the run. Compare them with the verified commit before you integrate the branch |
| `the worktree of the verified bead has <n> files with changes that are not committed` | The changes are not a part of the verified work. Commit them or remove them |

### The actions

The names are the values of the field `action` of
`bdm delegate recover --json`. The first four are the recovery actions. Only the
operator can do them, and each one asks first. `--yes` omits the question.
`replace-coordinator` and `restart` also have `--size <COLSxROWS>`.

| Action | Command | Key | Effect |
| --- | --- | --- | --- |
| `replace_coordinator` | `bdm delegate replace-coordinator` | `c` | Starts a new coordinator |
| `restart` | `bdm delegate restart <bead>` | `t` | Starts a worker again in the same worktree |
| `adopt` | `bdm delegate adopt <bead>` | `w` | Records the session of an interrupted start as the worker |
| `settle` | `bdm delegate settle <bead>` | `s` | Gives an interrupted step or an abandoned claim a clear state |
| `prompt` | `bdm delegate retry <bead> --file <file>` | none | Sends the idle worker a prompt |
| `verify` | `bdm delegate verify <bead> --checks passed --commit <id>` or `--checks failed` | none | Records a check |
| `dispatch` | `bdm delegate dispatch <bead>` | none | Starts a new worker on a bead without a claim |
| `takeover` | `bdm delegate takeover <bead>` | `m` | Gives you the bead |
| `resume` | `bdm delegate resume` | `p` | Continues the paused run. It starts no session |
| `handoff` | `bdm delegate handoff` | `H` | Ends the run |
| `attach` | `bdm attach <session>` | `f` on the session in the tree | Shows the live session |
| `inspect` | none | none | The text tells you what to examine |

The keys are the keys of the Delegate window, but not `f`. `takeover` and
`handoff` ask only in the Delegate window, not in the shell.

### The questions of a run

A question of the run is a [decision record](decisions.md). The summary shows
each question that is not done, and `bdm decisions show <id>` shows its text and
its options.

| State in the JSON | Text | What you can do |
| --- | --- | --- |
| `open` | `waits for your answer` | Answer it |
| `deferred` | `you deferred it` | Answer it later |
| `answer_waits` | `the asker did not take the answer` | You answered. When the asker is gone, tell the answer to the new session |
| `missing` | `bd does not have this record` | Somebody deleted the record. Nothing is necessary |

### The manual takeover

A takeover gives you one bead of the run, and the run continues with the other
beads:

```sh
bdm delegate takeover app-32
```

In the Delegate window, select the bead in the tree first, then press `O` and
`m`.

- The state `manual` is in the run record. Thus it stays after a restart of the
  TUI, a reboot and a new coordinator. No command of the run changes the bead
  again, and there is no command that gives it back to the run. A deliver run is
  different: see [Escalation and takeover](#escalation-and-takeover).
- The session, the worktree, the branch and the claim stay. A live worker
  continues to work until you stop it.
- The bead uses no worker slot of the run after the takeover.
- A bead that depends on it can start when you close the bead and your commits
  are in the base branch. See
  [The hold of a dependent bead](#the-hold-of-a-dependent-bead).

To continue by hand:

1. Go to the work. For a live worker, use `Enter` or `f` on its row in the tree,
   or `bdm attach <session>`. For a worker that is gone, `r` or
   `bdm resume <session>` starts the same conversation again in the worktree. Or
   work without an agent: `T` starts a terminal in the worktree.
2. Commit the work on its branch, and examine it.
3. Integrate the branch, for example with `u` or `bdm pr <session>`.
4. Close the bead: `bd close <bead>`.

#### The hold of a dependent bead

The run did not verify your work, so a dependent worker does not start from your
branch. Thus, after you close the bead, `bdm` compares its branch with the base
branch of the dependent bead. When the branch has commits that are not there, the
dependent bead has the hold reason `unmerged`. The other beads of the run continue.

The hold comes before the claim: the bead stays free, uses no attempt and does not
become `escalated`. `bdm delegate status` and the Delegate window show the blocker,
its branch, the number of commits and what you can do.

| The branch of the closed manual bead | The dependent bead |
| --- | --- |
| Does not exist, for example because you removed it after a merge | Starts |
| Has no commits of its own. Changes that are not committed do not count | Starts |
| Has commits that are not in the base branch | Holds |
| Its commits are in the base branch: a fast-forward or a merge commit | Starts |
| A squash merge or a rebase merge of its pull request, and the local base branch has the merge | Starts |
| Its pull request is merged on the git host, but the local base branch does not have the merge | Holds. Update the local base branch, for example with `git pull` |
| Got a commit after the head that was merged or released | Holds |
| A squash merge without a pull request | Holds until you release the branch |

- **`gh`.** `bdm` asks `gh` only when git finds commits that are not in the base
  branch, and at most once a minute for one branch head. Without `gh`, with an error
  of `gh` or with `ui.pull_requests = "off"`, the hold stays, and its text gives the
  reason.
- **What `bdm` does not see.** It examines only the session branch of the bead. It
  does not see work on another branch or on a branch that you removed.
- **An error.** When `bdm` cannot read the base branch, the hold stays and shows the
  reason.
- **Two blockers.** When the bead also has a verified blocker whose commit is not in
  the base branch, its worktree starts at that commit. After the merge of your branch,
  the bead can thus have the hold `separate_blockers`. See
  [Two blockers of one bead](#two-blockers-of-one-bead).

To start the bead without the commits, release the branch:

```sh
bdm delegate release app-32
```

Only you can run this command, as for the takeover. The run record keeps the
present head of the branch. A later commit on the branch holds again. The bead stays
`manual`.

**A takeover or a handoff.** Take a bead over before the end of the run when the
other beads must continue in the run. End the run when you want all beads. After
`bdm delegate handoff`, a takeover is not possible and not necessary: the
sessions, the worktrees and the claims stay, and all beads are in the manual
workflow. `bdm delegate recover <run id>` shows the findings of an ended run,
without commands that change the run.

## What `bdm` never does in a run

- `bdm` makes no push and no pull request without the authorization that you
  gave at the start of a deliver run.
- `bdm` never merges into your base branch, never pushes the target branch,
  never merges a pull request and never makes a release.
- `bdm` answers no dialog of an agent.
- `bdm` removes no worktree and no branch, and discards no commit and no change.
  It moves [an old session branch](#an-old-session-branch) only when the branch has
  no commit of its own.
- `bdm` stops no session of a run. The one exception is a worker that fails the
  check directly after its launch, for example because its worktree has commits
  that the run does not know.
- `bdm` starts no worker in the project root.
- `bdm` runs no check on the computer outside a sandbox.
- `bdm` starts nothing between two commands. There is no daemon: each
  `bdm delegate` command reads the run record, `bd`, tmux and git, does
  one step and ends.
- `bdm` does not start a coordinator or a worker again by itself, also not
  after a restart of the TUI or a reboot.
- `bdm` does not send a prompt or make a commit a second time.
- `bdm` does not release the claim of another person, or a claim that it cannot
  prove to be a claim of the run.
- `bdm` does not count an interrupted step, an old result or the result of
  another session as a success.

## The limits of a run

```toml
[delegate]
enabled = true     # false: no delegated run starts in this project
max_workers = 2    # the limit of workers at the same time, 1 to 8
max_attempts = 2   # the limit of starts and retries of one bead, 1 to 5
```

In a deliver run, `max_attempts` is the limit of fixes of one bead. The
checks of a deliver run are in `[[delegate.checks]]`. See
[The checks](#the-checks).

- The options `--max-workers` and `--max-attempts`, and the fields of the
  start form, apply to one run. They can make a limit lower. They cannot
  make a limit higher than its setting.
- A `.bdm.toml` can only restrict: it can set `enabled = false` and can
  make a limit lower. `bdm` ignores `enabled = true` and a higher limit in
  `.bdm.toml`, with a warning. Thus a checkout cannot give itself more
  authority.
- The run record is in the data directory of `bdm`, in
  `<data>/projects/<hash>/runs/<run id>/`, not in the project. Thus a
  change in a checkout cannot change the scope or the limits of a run.
- The scope does not change after the start. A bead that is not in the
  scope never starts.

**The caller checks.** A `bdm delegate` command finds its caller with these
rules, in this order:

1. The command runs below the program in the pane of an agent session: this
   session is the caller. `bdm` compares the parent processes of the command
   with the panes. Thus an agent that removes or changes `BDM_SESSION` does
   not become a different caller.
2. `BDM_SESSION` has a name: this session is the caller. `bdm` sets the
   variable in the environment of each agent. A name that is not the
   coordinator of the run and not an agent session of this workspace is an
   unknown caller. It can run only `status`, `recover` and `proposal`.
3. The caller is the operator. For the commands that only the operator can
   run, the command must also be able to write in the project root. An agent
   in a sandbox with a read-only project root cannot do this.

| Command | Who can run it |
| --- | --- |
| `plan`, `implement`, `deliver`, `pause`, `resume`, `takeover`, `apply`, `reject`, `replace-coordinator`, `restart`, `adopt`, `settle` | The operator |
| `verify` of a bead that the operator took over in a deliver run | The operator |
| `propose`, `dispatch`, `verify`, `retry`, `escalate`, `handoff` | The coordinator of the run, or the operator |
| `integrate`, `review`, `findings`, `fix`, `check`, `summary`, `publish` | The coordinator of the run, or the operator |
| `status`, `recover`, `proposal` | Each caller |

`bdm start` and `bdm review` also have a guard for the coordinator of a
run that is not ended. The coordinator of a plan run starts no session.
The coordinator of an implement run starts a worker only with
`bdm delegate dispatch`. It can start a review session with `bdm review`.
The coordinator of a deliver run starts sessions only with
`bdm delegate review` and `bdm delegate check`: `bdm` refuses `bdm start` and
`bdm review` from it. A manual start of the operator has no such check.

These checks are a guard against an error of an agent. They are not a
security barrier. An agent that removes `BDM_SESSION` is the operator for
`bdm` when it also starts the command outside its process tree, for example
through tmux. It is also the operator when its sandbox hides tmux or the
process ids of the host, and lets it write in the project root.

The other commands with a caller check, for example `bdm start` and `bdm send`,
find their caller in the same order.

**The sandbox.** The coordinator is a project session: the project files are
read-only for it (see
[sandbox.md](sandbox.md#the-lock-of-a-project-session)), and it starts with the permission mode `default`, so it asks you for
permissions. A worker is a bead agent session: the setting `agent.sandbox`
and the other sandbox settings apply to it, as for a manual start. A review
session has the same sandbox settings. A validation session starts only with
a sandbox. See [sandbox.md](sandbox.md).

**Limits of this version.**

- The Delegate window selects the agents, or a profile for each bead. To set a model or an
  effort level for one run, use the options of `bdm delegate plan`,
  `bdm delegate implement` and `bdm delegate deliver`.
- The Delegate window does not change with time. `r` reads the run again.
- An escalation has no window of its own. The coordinator tells you in its
  terminal, and the status shows the bead.
- An implement run does not integrate the branches of its beads. A deliver
  run does this on its proposal branch.
- The Delegate window has no key for the coordinator commands of a deliver
  run, for example `publish` and `verify`. Use a shell.
- The recovery does not support a deliver run for now (bdd-qqlz).
- For a process that is not below the pane of an agent session, the caller
  checks go by `BDM_SESSION` (see above). Such a process with the name of the
  current coordinator is the coordinator for `bdm`.
- `bd` has no condition for a prompt. `retry` reads the bead as its last step
  before it records and sends the prompt. When another person takes the bead after
  this read, the worker still gets the prompt. `fix` has the same limit for a
  bead that is already in progress, because it does not write the status then.
- `bd close` has no condition. When a fix does not get to the worker, `bdm`
  closes the bead again. It reads the bead directly before, and does not see a
  change between the two.
- With `beads.backend = "http"`, `bd serve` has no conditional write. Then
  `verify --checks failed` and `fix` read the bead directly before the write, and
  do not see a change between the two.
