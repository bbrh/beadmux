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
  implement run, and `y` at the end of the start text for a deliver run.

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
claimant. Then `bdm` asks `Start this run?`. `--yes` starts the run without the question.
`--json` prints the new run as one JSON object and needs `--yes`.

| Option | Meaning |
| --- | --- |
| `--epic <ID>` | The epic of the run. An implement run works on its descendants that are not epics. A plan run proposes children for it |
| `--bead <ID>` | A bead of the run. Give the option one time for each bead. The limit is 50 beads |
| `--goal <TEXT>` or `--goal-file <FILE>` | The outcome that you want. The limit is 2000 bytes. The default goal names the scope |
| `--agent`, `--model`, `--effort` | The agent of the coordinator. The defaults are the settings `agent.default`, `agents.<id>.model` and `agents.<id>.effort` |
| `--size <COLSxROWS>` | The pane size of the coordinator |
| `--max-workers <N>` | Implement run: the limit of workers at the same time |
| `--max-attempts <N>` | Implement run: the limit of attempts for each bead |
| `--worker-agent`, `--worker-model`, `--worker-effort` | Implement run: the agent of the workers |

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
   boundary of a plan run" below.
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
| `not_ready` | `bd ready` does not list the bead |
| `attempts_spent` | The bead had all attempts of the run |
| `plan_mode`, `deliver_mode`, `run_paused`, `run_ended` | The run starts no worker now |
| `overlap` | A bead that runs, or a bead that starts before, has the same area |
| `no_slot` | All worker slots are in use |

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
Such a bead keeps the state `running`, and it is not a success.
`bdm delegate recover` shows the bead and the commands that are possible.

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
- When the branch has commits that the run does not know, `bdm` holds the
  bead and gives it the state `escalated`. `bdm` does not change the
  branch. Take the bead over, or integrate or remove the branch.
- `bdm` examines the worktree again after the start. When the worktree has
  commits that the run does not know, `bdm` stops the worker. This counts
  one attempt.
- When two blockers of a bead are on separate branches, `bdm` holds the
  bead. An implement run does not merge. Integrate the branches first, or
  take the bead over.
- Beads with the same label `area:<name>` do not run at the same time.
  Give the same area to beads that change the same files.
- The number of beads in the state `running` is never more than
  `max_workers`. A bead keeps the state `running` until its verify, also
  when its worker is idle.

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
the field `head` of its bead.

`--checks failed` gives the state `failed`. When the worker closed the
bead, `bdm` sets the status `in_progress` again, so `bd` does not show a
success. `bdm` does not change a bead that another person has. When the start
of the worker stopped before its end, `verify` refuses the bead: recover it
first with `bdm delegate recover`.

### Retry and escalation

`bdm delegate retry` sends a follow-up prompt to the idle worker of a bead
and counts one attempt. The first start also counts one attempt. When the
bead had `max_attempts` attempts, the worker gets no prompt and the bead
gets the state `escalated`. A bead that another person has gets no prompt.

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
report that is missing or not valid, and a session that is gone. When the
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
  continue with the manual workflow, for example in the live focus of the
  worker. In a deliver run, the proposal waits until you give the bead back.
  See [Escalation and takeover](#escalation-and-takeover).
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

## What `bdm` never does in a run

- `bdm` makes no push and no pull request without the authorization that you
  gave at the start of a deliver run.
- `bdm` never merges into your base branch, never pushes the target branch,
  never merges a pull request and never makes a release.
- `bdm` answers no dialog of an agent.
- `bdm` stops no session and removes no worktree.
- `bdm` starts no worker in the project root.
- `bdm` runs no check on the computer outside a sandbox.
- `bdm` starts nothing between two commands. There is no daemon: each
  `bdm delegate` command reads the run record, `bd`, tmux and git, does
  one step and ends.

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
   unknown caller. It can run only `status` and `proposal`.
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

The other commands, for example `bdm start` and `bdm send`, do not look at
the parent processes.

**The sandbox.** The coordinator is a project session: the project files are
read-only for it (see
[sandbox.md](sandbox.md#the-lock-of-a-project-session)), and it starts with the permission mode `default`, so it asks you for
permissions. A worker is a bead agent session: the setting `agent.sandbox`
and the other sandbox settings apply to it, as for a manual start. A review
session has the same sandbox settings. A validation session starts only with
a sandbox. See [sandbox.md](sandbox.md).

**Limits of this version.**

- The Delegate window selects the agents only. To set a model or an
  effort level for one run, use the options of `bdm delegate plan`,
  `bdm delegate implement` and `bdm delegate deliver`.
- The Delegate window does not change with time. `r` reads the run again.
- An escalation has no window of its own. The coordinator tells you in its
  terminal, and the status shows the bead.
- An implement run does not integrate the branches of its beads. A deliver
  run does this on its proposal branch.
- The Delegate window has no key for the coordinator commands of a deliver
  run, for example `publish` and `verify`. Use a shell.
