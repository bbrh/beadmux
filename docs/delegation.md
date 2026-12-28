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
the beads and checks their results. `bdm` keeps the run in the limits that
you approved at the start.

A project without settings keeps the manual workflow. A delegated run
starts only on one of these actions of the operator:

- `bdm delegate plan` or `bdm delegate implement` in a shell.
- `Enter` in the start form of the Delegate window (`O`).

No key, command, prompt or default value of the manual workflow changes.
You can use the manual workflow during a run.

To keep a project manual at all times, turn the delegated runs off:

```toml
# .bdm.toml in the project root, or the global config.toml
[delegate]
enabled = false
```

Then `bdm delegate plan` and `bdm delegate implement` start nothing and
exit with the status 1, and `O` opens no window.

## The terms

- Delegated run: one opt-in run. The short form is "run".
- Coordinator: the project session of a run. `bdm` starts it in the project
  root.
- Worker: an agent session that an implement run starts on one bead, in a
  git worktree of its own. A worker is a helper session of the coordinator.
- Run record: the file `run.json` of a run. It has the scope, the run
  limits and the state of each bead that the run touched.
- Run limits: `max_workers` and `max_attempts` of one run.
- Claimant: the one `bd` actor that claims the beads of a run.

A project has one run that is not ended. End a run before you start the
next run.

## The two modes

| | Plan run | Implement run |
| --- | --- | --- |
| The coordinator | Reads the beads and the code. Proposes beads | Starts workers, waits for them, checks their results |
| Writes to `bd` | `bdm` writes beads and dependencies only at your accept | `bdm` claims a bead at the start of its worker. The worker closes its bead |
| Sessions | The coordinator only. No worker starts | The coordinator and the workers, in the limit `max_workers` |
| Changes of files | None | Only the workers, each in a worktree of its own |
| The end | `bdm delegate handoff` | `bdm delegate handoff` |

In the two modes, `bdm` makes no push, no pull request and no merge.

## Start a run

Only the operator starts a run. Give an epic, or one or more beads, or the
two:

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
| `plan_mode`, `run_paused`, `run_ended` | The run starts no worker now |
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
  bead. `bdm` does not merge. Integrate the branches first, or take the
  bead over.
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
- The result file of the worker exists and has text.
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
success.

### Retry and escalation

`bdm delegate retry` sends a follow-up prompt to the idle worker of a bead
and counts one attempt. The first start also counts one attempt. When the
bead had `max_attempts` attempts, the worker gets no prompt and the bead
gets the state `escalated`.

The coordinator cannot use `bdm send` for a worker of its run: `bdm`
refuses it. Thus each prompt counts.

`bdm delegate escalate <bead> --file <file>` gives a bead to the operator
with a reason. The coordinator does this when it is not sure. The
coordinator also tells you in its terminal. `bdm delegate status` and the
Delegate window show each escalated bead with its reason.

Only the operator answers a dialog of an agent. A worker that shows a
dialog has the status `waiting`: attach to it, or use the live focus of
the TUI.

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

In the TUI, `O` shows the same report.

The sessions of a run are ordinary sessions in `bdm`. The coordinator has
a row in the section `⌂ Project root`, and each worker has a row below its
bead. All agent keys work on them.

### The state of a run

| State | Meaning |
| --- | --- |
| `active` | The run can start workers and send retries |
| `paused` | The run starts no worker and sends no retry |
| `handed_off` | The run is ended |

### The state of a bead

| State | Meaning |
| --- | --- |
| `running` | The run claimed the bead and started a worker. The state stays until a verify |
| `verified` | The coordinator checked the result and the tests, and the facts of `bdm` agree. Only this state counts as success |
| `failed` | A launch or a check failed. A retry is possible below the limit of attempts |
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

- **Pause.** The run starts no worker and sends no retry. The workers that
  run continue. `bdm delegate resume` continues the run.
- **Takeover.** The bead gets the state `manual`, and the run does not
  touch it again. Its session, its worktree and its claim stay. You
  continue with the manual workflow, for example in the live focus of the
  worker.
- **Handoff.** The run ends, and the command prints the report of the run:
  each bead with its state, session, worktree, branch and commit, and what
  you must do. The operator or the coordinator can end a run. An ended run
  does not start again.

To go back to the manual workflow, end the run. No work is lost: the
handoff stops no session, removes no worktree and releases no claim. The
branches and the result files stay. You examine the branches and integrate
them, for example with `u` or `bdm pr` for one branch.

In the Delegate window, `p` pauses or continues, `m` takes the bead of the
selected tree row over, and `H` ends the run.

## What `bdm` never does in a run

- `bdm` makes no push, no pull request and no merge.
- `bdm` answers no dialog of an agent.
- `bdm` stops no session and removes no worktree.
- `bdm` starts no worker in the project root.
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

**The caller checks.** `bdm` sets `BDM_SESSION` in the environment of each
agent. A `bdm delegate` command reads this variable to know its caller:

| Command | Who can run it |
| --- | --- |
| `plan`, `implement`, `pause`, `resume`, `takeover`, `apply` | The operator |
| `propose`, `dispatch`, `verify`, `retry`, `escalate`, `handoff` | The coordinator of the run, or the operator |
| `status`, `proposal` | Each caller |

`bdm start` and `bdm review` also have a guard for the coordinator of a
run that is not ended. The coordinator of a plan run starts no session.
The coordinator of an implement run starts a worker only with
`bdm delegate dispatch`. It can start a review session with `bdm review`.
A manual start of the operator has no such check.

These checks are a guard against an error of an agent. They are not a
security barrier: a program that removes `BDM_SESSION` from its
environment is the operator for `bdm`.

**The sandbox.** The coordinator is a project session: the project files are
read-only for it (see
[sandbox.md](sandbox.md#the-lock-of-a-project-session)), and it starts with the permission mode `default`, so it asks you for
permissions. A worker is a bead agent session: the setting `agent.sandbox`
and the other sandbox settings apply to it, as for a manual start. See
[sandbox.md](sandbox.md).

**Limits of this version.**

- The Delegate window selects the agents only. To set a model or an
  effort level for one run, use the options of `bdm delegate plan` and
  `bdm delegate implement`.
- The Delegate window does not change with time. `r` reads the run again.
- An escalation has no window of its own. The coordinator tells you in its
  terminal, and the status shows the bead.
- `bdm` does not integrate the branches of a run.
