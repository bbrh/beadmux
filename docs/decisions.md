# Questions

Some work needs the judgment of the operator. An agent or a coordinator
then asks a question. `bdm` keeps each question as a decision record in
Beads. The operator answers in the TUI (`i`) or with `bdm decisions`.

The questions are optional. Without a question, the operator has no additional
step: the status bar shows no number, and all keys work as before.

- [Terms](#terms)
- [When to ask and when to decide](#when-to-ask-and-when-to-decide)
- [The decision record](#the-decision-record)
- [Commands of the asker](#commands-of-the-asker)
- [Commands of the operator](#commands-of-the-operator)
- [Exit codes and JSON](#exit-codes-and-json)
- [The delivery of an answer](#the-delivery-of-an-answer)
- [The questions in the TUI](#the-questions-in-the-tui)
- [Questions of a workflow run](#questions-of-a-workflow-run)
- [Dialogs of a provider](#dialogs-of-a-provider)
- [Records that bdm did not write](#records-that-bdm-did-not-write)
- [Limits](#limits)

## Terms

| Term | Meaning |
| --- | --- |
| Decision record | One bead that holds one question and its answer. |
| Asker | The agent or the coordinator that asks the question. |
| Target | The bead that the question is about. |
| Blocked bead | A bead that waits for the answer. |
| Receiver | The session or the run that takes the answer. |
| Dialog | A question that the CLI of an agent shows in its session, for example a permission request. A dialog is not a decision record. |

## When to ask and when to decide

These rules apply to a coordinator and to each agent.

Ask the operator in these five cases. Each case is one kind of question
(`--kind`).

| Kind | Ask when | Example |
| --- | --- | --- |
| `intent` | The request has two or more valid meanings, and the meanings give different results. | "Remove the old login" can mean the page or the API. |
| `trade_off` | The options have consequences that only the operator can weigh: cost, security, data, a public interface. | A cache that is fast, or a database read that is always correct. |
| `scope_change` | The work needs a change outside the scope of the bead: more work, a different goal, a removed acceptance criterion. | The fix needs a new API call that the bead does not name. |
| `risky_action` | An action is hard to undo, or has an effect outside the worktree. | Delete data, rewrite pushed history, publish a release, change permissions, use a paid service. |
| `budget` | A budget or a retry limit is used up, and the work is not complete. | The third attempt to fix a test failed. |

Decide without a question in these cases:

- An implementation choice inside the scope of the bead: a name, a data
  structure, a library that the project already uses.
- A choice that the project rules, the bead text or an earlier answer
  already decide.
- A choice that is easy to undo and has no effect outside the worktree.
- The order of independent tasks.
- A fix for a failed test or a failed check, when the fix is inside the
  scope.

When you decide, write the decision and its reason in the bead or in the
result. Do not make a decision record for it.

Obey these rules for each question:

1. Ask one question in one record.
2. Give two or more options, and give the consequence of each option.
3. Recommend one option, and give the reason.
4. Name each bead that must wait (`--blocks`).
5. Name the work that can continue (`--proceed`), and continue with that
   work.
6. Give the evidence: files, commands and results.
7. Do not ask again for the same target and kind. `ask` gives you the record
   that exists.
8. Do not wait in a loop without a limit. Run `deliver` when you come back
   to the work.
9. Withdraw a question that no longer applies.

A coordinator must not answer a decision record. A coordinator must not
answer a dialog of a provider. See
[Dialogs of a provider](#dialogs-of-a-provider).

## The decision record

A decision record is one bead:

- The type is `decision`. The labels are `bdm-decision` and `human`, so
  `bd human list` shows the record.
- The title is the question. The description is the full question as
  text, so `bd show` is sufficient to read it.
- The priority is the priority of the target, else 2.
- The record has no parent. The record is not a child of the work.
- Each blocked bead gets a `blocks` dependency on the record. `bd ready`
  then hides the blocked bead until the record is closed. Other beads
  stay ready.

The states come from the status of the bead:

| State | bd status | Meaning |
| --- | --- | --- |
| `open` | open | The record waits for the operator. |
| `deferred` | deferred | The operator answers later. The record still blocks its beads. |
| `answered` | closed, with an answer | The operator answered. The blocked beads are ready again. |
| `closed` | closed, without an answer | The asker withdrew the question, or a newer question replaced it, or it was a duplicate. |

The metadata key `bdm_decision` holds the data as JSON. `bd` stores the
value of `--set-metadata` as a JSON string, so a reader must accept an
object and a string. A reader must ignore fields that it does not know.

| Field | Content |
| --- | --- |
| `v` | The version of the format: 1. |
| `kind` | `intent`, `trade_off`, `scope_change`, `risky_action` or `budget`. |
| `key` | The key of the question. One asker has one live question for one target and one key. The default is the kind. |
| `target` | The id of the target bead. Optional. |
| `run`, `session` | Opaque references to the run and the session that asked. Optional. `bdm` compares them and does not read them. |
| `scope_token` | An opaque token of the scope of the asker. Optional. |
| `context` | Why the question matters. |
| `options` | The options: `id`, `label`, `consequence`. |
| `recommended`, `rationale` | The recommended option and the reason. |
| `blocked` | The ids of the blocked beads. |
| `proceed` | The work that can continue without the answer. |
| `evidence` | Files, commands and results. |
| `scope` | A fingerprint of the target at the question: title, description, acceptance criteria, design, type and parent. |
| `supersedes` | The id of the record that this record replaces. |
| `deferred` | The deferral: `by`, `at`, `reason`. |
| `answer` | The answer: `resolution` (`option`, `text`, `rejected`, `taken_over`), `option`, `text`, `reason`, `by`, `at`, `scope`. |
| `delivery` | The delivery: `outcome` (`delivered` or `stale`), `to`, `at`, `reason`. |
| `closure` | The close without an answer: `outcome` (`withdrawn`, `superseded`, `duplicate`), `by`, `at`, `reason`, `superseded_by`. |

A tool that reads `bd ready` must skip the decision records, because an
open record is ready work for `bd`. Use `bd ready --exclude-label
bdm-decision`. `bdm start --next` and the key `S` skip the records.

### Why bdm does not use `bd human respond`

`bd human respond` adds a comment and closes the bead that has the `human`
label. On an implementation bead, a response then closes the work by
accident. Thus `bdm` puts the `human` label only on a decision record, and
never on a work bead. An answer closes only the decision record. `bdm`
refuses each command on a bead that is not a decision record.

## Commands of the asker

An agent or a coordinator runs these commands. Each command accepts
`--json`.

```bash
bdm decisions ask --kind trade_off \
  --title "Use the cache or the database?" \
  --context "The cache is fast. The database is always correct." \
  --target x-12 --blocks x-12 \
  --option "cache=Use the cache::A stale value is possible" \
  --option "db=Use the database" \
  --recommend db --rationale "A wrong value costs more than a slow value." \
  --proceed "The tests of the reader." --evidence "src/read.rs:40"
bdm decisions list                    # the records that wait, and the last answers
bdm decisions show <id>               # one record with its options and its answer
bdm decisions deliver <id>            # take the answer, one time
bdm decisions withdraw <id> --reason "The bead changed."
```

`ask`:

- `--option` is `<id>=<text>` or `<id>=<text>::<consequence>`. An option
  id has the characters `a-z`, `0-9`, `_` and `-`.
- `--context-file <file>` reads the context from a file of 64 KiB or less.
- `--session` is the session reference. The default is the agent session
  that runs the command (`BDM_SESSION`). `--run` is the run reference.
  When a [coordinated run](delegation.md) asks, its run record also gets a
  reference to the decision record.
- `--scope <token>` stores a token of your scope. `deliver --scope`
  compares it.
- `--key <key>` separates two questions of the same kind for one target.
- `--supersedes <id>` closes an older record that this question replaces.
- The command is safe to repeat. When a live record has the same target,
  key, session and run, the result is that record, and the JSON has
  `"created": false`. A different session or run gets a new record,
  because it cannot take the answer of the first record.
- `ask` refuses a target that is closed and a target that is a decision
  record.

`list` shows the open and the deferred records, the answers that wait for
their receiver, and the answers of the last 7 days. `--state` selects
`open`, `deferred`, `answered`, `closed` or `all`. `--target`, `--run` and
`--session` select the records of one bead, one run or one session.

## Commands of the operator

```bash
bdm decisions answer <id> --option db --reason "Correct data first."
bdm decisions answer <id> --text "Use the database, and add a cache later."
bdm decisions defer <id> --reason "After the release."
bdm decisions resume <id>             # end the deferral
bdm decisions reject <id> --reason "Not in this release."
bdm decisions take-over <id>          # tell the asker that you do the work
```

- Each change is one `bd update` with a guard on the status. The first
  answer stays. A second answer changes nothing and gives the exit code 3.
- The answer closes only the decision record. The target bead gets one
  comment with the answer, and keeps its status.
- `reject` and `take-over` are answers. The asker gets them with
  `deliver`. `take-over` stops no session and changes no bead of the work.
- A deferred record accepts an answer without `resume`.
- These commands do not run in an agent session: they exit with 1. `bdm` finds an
  agent from its tmux pane, and then from `BDM_SESSION`. Without a tmux that works,
  `bdm` cannot do this, and the commands also exit with 1. This guard prevents a mistake of an agent. It is not
  a security limit.

## Exit codes and JSON

| Code | Meaning |
| --- | --- |
| 0 | The command did its work. |
| 1 | A different error: a bad argument, a bead that is not a decision record, a `bd` failure, an operator command in an agent session. Also when a different actor changed the record at the same time: nothing changed, so run the command again. |
| 3 | Nothing changed, and the state is final. The record has an answer already, or a receiver took the answer already, or the record is closed without an answer. |
| 4 | The answer is stale, or the answer is for a different receiver. |
| 5 | The record has no answer yet. |

With `--json`, stdout gets one JSON value. For the codes 3, 4 and 5, the
value is `{"id", "error", "message"}`. The `error` names are
`already_answered`, `already_delivered`, `closed`, `stale`,
`wrong_receiver` and `not_answered`. `list --json` gives
`{"decisions": [...], "waiting_sessions": [...]}`. A missing value is
`null`.

The text of a record is not trusted. `bdm` removes the control characters
and the characters that a terminal does not show from the text that it
stores and from the text that it shows. Examples are a direction mark
(U+202E), a zero-width space (U+200B) and the tag characters. In the JSON
output, such a character of a stored value is a `\u` escape, for example
`\u202e`. The JSON value does not change, so a program that reads the JSON
gets the character.

## The delivery of an answer

`bdm` sends nothing to a session, and `bdm` has no timer. The asker takes
the answer with `bdm decisions deliver <id>`. With the exit code 5, the
asker continues with other work and runs the command again later.

`deliver` does these checks in this sequence:

1. The caller is the receiver. A record with a session reference gives its
   answer only to that session. A record with a run reference gives its
   answer only to that run. A caller that gives the session of the record
   can omit the run. A newer session with the same name is not the
   receiver. Else the code is 4, and nothing changes. This check comes
   first, so a wrong caller does not wait for an answer.
2. The record has an answer (else 5), and no receiver took it (else 3).
   A record that is closed without an answer gives the code 4.
3. The scope token is the same, when the question and the call give a
   token.
4. `bd` knows the target, the target is not closed, and the fingerprint of
   the target is the same as at the answer.

When check 3 or 4 fails, the answer is stale. `bdm` records the stale
result in the record, and each later `deliver` gives the code 4 with the
same reason. A stale answer must not be applied. Ask a new question with
`--supersedes <id>` when the question still applies.

When all checks pass, `bdm` claims the delivery with one `bd update` that
has a guard on the empty assignee. Only one caller gets the code 0. Each
later call gets the code 3.

All state is in the bead. After a restart of `bdm`, of the asker or of the
computer, `show` gives the same question, answer and delivery.

## The questions in the TUI

Press `i` to see what waits for you in all [runs](guide.md#runs): the open questions, the
agent sessions that show a dialog, the approvals and the stops. `a` on a question opens the
window on its record. `i` again opens the window with all records, also those with an answer and
those about a closed bead. The window shows the same records as `bdm decisions list`. The lower
part shows the selected record: the context, the options, the
recommendation, the blocked work and the evidence. When a decision record
is selected in the tree, `i` opens the window on that record.

| Key | Action |
| --- | --- |
| `j` `k` or `↓` `↑`, `g` `G` | Select a row |
| `1`-`9` | Choose the option with this number. Type an optional reason, then `Enter` |
| `a` | Answer in free text |
| `d` | Defer the record, with an optional reason |
| `u` | End the deferral |
| `x` | Reject the proposal. The reason is necessary |
| `t` | Take over the work, with an optional reason |
| `Enter` | Go to the target bead of the record |
| `s` | Go to the session that asked |
| `PgUp` `PgDn` or `Ctrl-u` `Ctrl-d` | Scroll the lower part |
| `Tab` | Show all records, or only the current records |
| `R` | Load the records again |
| `Esc`, `q` or `i` | Go back to the runs, or close the window. In the input line, `Esc` goes back to the list |

The window loads the records again when a decision record changes in
Beads. A row can show one of these problems:

- `bd` does not know the target.
- The target is closed.
- The target changed after the question.
- A newer session has the name of the asker.

When one or more questions wait, the status bar counts them in the number of
what needs you, for example `i 2 need you`. A deferred question does not count.
The window of the questions shows it.

## Questions of a workflow run

The [run of a workflow](guide.md#control-the-run-of-a-workflow) with a bead asks its
questions here. The record has the bead as its target and as its blocked bead. The
context names the run, the step, the attempt and the failure. The evidence has the references of the attempt.

| Answer | Effect |
| --- | --- |
| Option `retry`, or a free text | One more attempt. The next attempt gets the text. |
| Option `take-over`, or take over (`t`) | The operator has the remaining work. |
| Option `stop`, or a rejection (`x`) | The run ends as failed. The work stays. |

- `bdm run answer <run>` also answers the record. Then run `bdm run resume <run>`: the run does
  not look for the answer by itself.
- You can correct the bead before you answer. A change after the answer makes
  the answer stale, and the run asks for a new answer with
  `bdm run answer`.
- A record that a person closed with `bd` gives no answer to a run, because
  `bdm` does not know who closed it.
- A takeover or a retry closes the open record.
- A question of a simulation, and one about a bead that the worker closed, has no record. It is
  only on the run: `bdm run answer` answers it, and the run then continues at once.

## Dialogs of a provider

The CLI of an agent can show a dialog, for example a permission request.
The session then has the status `Waiting`.

- The window and `bdm decisions list` show such a session as a link.
  `Enter` selects the session in the TUI. The CLI gives the command
  `bdm attach <session>`.
- `bdm decisions list` shows the sessions together with the open records:
  without `--state`, with `--state open` and with `--state all`. The list
  has records only with `--state deferred`, `--state answered` or
  `--state closed`, and with `--target`, `--run` or `--session`. With
  `--json`, `waiting_sessions` is then `null`.
- Only the operator answers a dialog, in the session.
- No inbox command sends a key to a session. An answer key on a session
  row does nothing.
- No answer of a decision record and no time limit confirms a dialog.
  `bdm` has no timer for decisions.
- An answer of a decision record gives an agent no new permission. The
  permission rules of the agent and of the sandbox do not change.

## Records that bdm did not write

- A bead with the type `decision` and the label `bdm-decision`, but
  without data, is a decision record. The lists show its description.
  The operator can answer it in free text.
- When a person closes a record with `bd close` or `bd human respond`,
  the record shows as answered. `show` gives the last comment as the
  response. `deliver` gives this answer to the receiver.
- A bead with the type `decision` and without the label `bdm-decision` is
  not a decision record. `bdm` does not change it.
- When `bdm` cannot read the data of a record, `bdm` does not change the
  record. The lists show the problem. Close the record with `bd`.
- When a record has a status that `bdm` does not know, `bdm` does not
  change the record. Change the status with `bd`.

## Limits

- The asker must take the answer. `bdm` does not tell a session that an
  answer is ready.
- The records are in one beads workspace. The inbox does not show the
  records of other projects.
- The decision commands run the `bd` CLI, also with
  `beads.backend = "http"`.
- The references `run` and `session` are opaque text. `bdm` does not
  check that a run exists. But a deliver run reads the records with its run
  id: an open record holds its proposal. See
  [delegation.md](delegation.md#the-approval-points).
- `bdm` has no history view of the decisions. Use
  `bdm decisions list --state all` or `bd list --label bdm-decision --all`.
