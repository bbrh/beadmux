# The recommendation of a profile

`bdm recommend` tells which of your [profiles](configuration.md#the-profiles) fits
a task now. It uses your lists, the [usage limits](capacity.md) and the agents that
work. When no profile fits, it tells why, and what you can do.

A recommendation of this command starts no agent, claims no bead, and changes no setting, no limit
and no billing. It reserves nothing. You or a coordinator give the type and the
complexity of the task: `bdm` asks no model for this.

```sh
bdm recommend --type implementation --complexity routine
bdm recommend --type implementation --complexity complex --json
bdm recommend --type review --complexity routine --profile quick  # you selected quick
bdm recommend --type review --complexity routine --cached         # do not ask Codex
```

Then start the agent yourself: `bdm start <bead id> --profile <name>`.

## The configuration

Only the global `config.toml` has these settings:

```toml
[routing]
mode = "recommend"          # "off" is the default
reserve_percent = 15        # the default
worker_margin_percent = 2   # the default

[routing.profiles]
architect = { agent = "claude", model = "<model A>", effort = "high" }
developer = { agent = "codex", model = "<model B>", effort = "high" }
quick = { agent = "codex", model = "<model C>", effort = "medium" }

[routing.preferred]
planning = ["architect", "developer"]
implementation = ["developer", "architect"]
documentation = ["quick", "developer"]

[routing.preferred_by_complexity.implementation]
routine = ["quick", "developer"]
complex = ["architect", "developer"]
```

| Key | Meaning |
| --- | --- |
| `mode` | `"off"`: the start window shows no recommendation. `"recommend"`: it does. The command works in the two modes, so you can test your lists first. No mode starts an agent. |
| `reserve_percent` | The part of each window that stays for you, 0 to 99. |
| `worker_margin_percent` | This is added to the reserve for each agent of the same provider that works, 0 to 99. |
| `preferred.<type>` | The profiles for a type of task, the best one first. |
| `preferred_by_complexity.<type>.<complexity>` | A list for one complexity, `routine` or `complex`. It replaces the list of the type. |

- **The types are your names.** `bdm` does nothing special for a type, so a fixed set
  would only limit you. A type has 1 to 64 ASCII letters, digits, `-`, `_` and `.`,
  and does not start with `-`.
- **The complexity** is `routine` (the way to do the work is known) or `complex` (the
  work needs a design, or a mistake is expensive). It does not depend on the type.
- **The margin** is a safety margin, and not a measured use. Nobody can tell how much
  of a limit one agent uses, because the limits are for the full account.
- **A bad value** gives a warning in the TUI, in `bdm doctor` and in this command. It
  never gives a wider choice: a bad `mode` is `"off"`, a bad percentage is 100, so no
  profile qualifies, and a bad list is empty. With a wrong name for a complexity, each
  missing list of this type is empty.
- **A project** can only restrict the choice, with
  [`allowed_profiles`](configuration.md#the-profiles). `bdm` ignores the other keys in a
  `.bdm.toml`, with a warning.

After a change, restart the TUI.

## How `bdm` selects

`bdm` examines the profiles in the order of the list, and gives the first one that
qualifies. A profile that is not in the list is never a candidate. A profile qualifies
when all of these are true:

1. The global file defines it, and the project permits it.
2. The agent has the model and the effort. When `bdm` cannot check this, the profile
   can qualify, and the answer tells it.
3. The provider permits more use, and its login did not fail.
4. In each window of each limit of its provider, the value is fresh (`current`), and
   **more** than the necessary part is left:

```text
necessary = reserve_percent + worker_margin_percent x agents of the provider that work
```

With a reserve of 15 and 2 agents, more than 19 percent must be left. At exactly 19
percent, the profile does not qualify.

- A value that is `stale`, `undated`, `reset` or `missing` is not known. It never
  counts as free. `bdm` rejects the profile and examines the next one.
- When the last read failed, for example after a time limit, `bdm` uses the values of
  the read before it while they are `current` (at most 15 minutes old). The answer
  tells the failure. After that time, the profile does not qualify. When the login is
  missing or has no limits, it does not qualify at once.
- When nothing was left in an old value, `bdm` gives this reason until the reset.
- A window that Codex does not list is no reason for a hold: some logins have only a
  weekly window.
- The agents are the sessions of all projects on this machine, from the count of
  [`bdm slots`](guide.md#agent-slots). A start that is not complete counts for each
  provider. When the count is not known, there is no margin, and the answer tells it.
- The same input always gives the same answer.

**Your selection wins.** With `--profile`, `bdm` gives this profile and never another
one. The answer shows what speaks against it as warnings. The profile does not need to be in a
list, but a name that `bdm start --profile` refuses gives an error.

**A hold** has each rejected profile with its reasons, the next known reset and an
advice. The reset is the first time after which no known limit stops one of the
profiles. It is an observation and no promise: other use can fill the new window, and
new values can end the hold earlier.

## The start window

With `mode = "recommend"` and at least one list, the start window (`t`) has the field
`Task` with your types, below `Advanced`. `None` is selected first. When you select a type, the field
`Complexity` and the answer show below it, with the same text as in the command. While
another field is active, only the first line of the answer shows.

- The answer never changes the fields. Press `a` in the field `Task` or `Complexity`
  to select the recommended profile. Then press `Enter` to start.
- You can always start with other values, also during a hold.
- For more than one picked bead, the other starts count as agents that work.
- While a type is selected, `bdm` asks Codex for new limits one time in 1 minute.
- On a small screen, the border tells how many lines are hidden. The command shows
  all of them.

## Who can run the command

| Caller | Result |
| --- | --- |
| You, a project session, the coordinator of a coordinated run | All of it. |
| A sandboxed agent of a bead or a review | A hold with the code `config_not_readable`. |

The [sandbox](sandbox.md) hides the global configuration, so a sandboxed agent cannot
know your profiles. The command tells this, and not that there are no profiles. When
you give the sandbox read access to the configuration, the command works there with the
stored limits, but the number of agents is not known.

A coordinated run uses these rules only when you start it with
[a profile for each bead](delegation.md#a-profile-for-each-bead). It then keeps the
lists and the numbers that you approved at its start. Else `bdm delegate dispatch`
starts each worker with the agent of the run.

## The JSON form

- `version` is `1`. A new field does not change it, so ignore a field that you do not
  know. When `bdm` removes a field or changes its meaning, the version increases.
- A time is UTC, for example `2026-12-30T10:20:30Z`. All fields are always there. A
  value that is not known or that does not apply is `null`.
- Use `status` and `code`. `reason` is a text for people. A new `code` can come later:
  handle one that you do not know as a hold.

| Field | Meaning |
| --- | --- |
| `sampled_at` | The time of the answer. |
| `task.type`, `task.complexity` | Your input. |
| `mode`, `reserve_percent`, `worker_margin_percent` | The settings. `null` when the configuration is not readable. |
| `list` | `complexity` or `type`: the list with the candidates. `null`: no list, or a pin. |
| `status` | `recommended`, `pinned` (you gave `--profile`) or `hold`. |
| `code`, `reason` | Why. For a hold: `none_qualifies`, `no_list`, `empty_list` or `config_not_readable`. Else `first_qualified` or `pinned`. |
| `choice` | The profile, or `null` for a hold. |
| `rejected[]` | The candidates before the choice, in the order of the list. `bdm` does not examine the ones after it. |
| `next_reset` | Only for a hold: `at` and `profile`. `null`: not known, or a reset does not help. |
| `advice` | Only for a hold: `reason` and `code`. The codes are `wait_or_choose`, `choose` (time does not help) and `ask_operator`. |
| `gaps[]` | `code`, `detail` and `reason` of a thing that is not known and that did not stop the answer: `workers_unknown`, `last_read_failed` or `not_checked`. |

`choice` and each entry of `rejected` have `profile`, `agent`, `model` and `effort`. The
last three are `null` for a rejected name that `bdm` cannot use. `choice` also has:

| Field | Meaning |
| --- | --- |
| `needed_percent` | More than this part is necessary in each window. |
| `workers` | The agents of the provider that work, or `null`. |
| `tightest` | The fresh window with the smallest remaining part: `limit`, `window`, `remaining_percent` and `resets_at`. |
| `warnings[]` | Only for a pin: what speaks against it, in the form of `reasons`. |

Each entry of `rejected` also has `next_reset`, a time or `null`, and `reasons[]` with
these fields:

| Field | Meaning |
| --- | --- |
| `code`, `reason` | See the table below. |
| `detail` | A second code: for `no_sample` and `provider_problem` a [code of `bdm capacity`](capacity.md#the-codes), for `unsupported` the cause. |
| `limit`, `window` | The id of the limit and the name of the window. |
| `remaining_percent`, `needed_percent`, `resets_at` | The numbers of the window. |

| `code` | Meaning |
| --- | --- |
| `unknown_profile`, `not_allowed`, `invalid_profile` | The global file does not define the profile, the project does not permit it, or its definition is not valid. |
| `unsupported` | The agent does not have the combination. In a coordinated run, `detail` can also be `worker_actor` (the agent has the setting `agents.<id>.actor`) or `cannot_start` (the program of the agent or its sandbox). |
| `no_source` | `bdm` reads no limits of this agent, for example of OpenCode or of your own agent definition. |
| `no_sample`, `provider_problem` | There are no limits, or the last read failed and the values are not `current` or the login failed. |
| `use_not_allowed`, `limit_reached` | The provider said that nothing more is possible. |
| `no_limits`, `no_windows` | The provider gave no limits, or a limit without a window. |
| `window_exhausted` | Nothing is left. |
| `below_reserve` | Not more than the necessary part is left. |
| `window_stale`, `window_undated`, `window_reset`, `window_missing` | The use of the window is not known. |

## The exit codes

| Code | Meaning |
| --- | --- |
| 0 | An answer: `recommended`, `pinned` or `hold`. Look at `status`. |
| 1 | An error: no beads workspace, a configuration that is not valid, or a `--profile` that no start can use. stdout is empty. |
| 2 | An argument is missing or wrong. |

A hold is an answer and no failure, as the advice `queue` of `bdm slots`.

## Limits

- **Each limit of a provider applies to each profile of this provider.** No provider
  tells which limit a model uses, and `bdm` does not guess it from a name. Thus a
  model cannot go around a limit that it shares. But a limit of one model can also
  hold the other models: this can hold too much. Then choose by hand.
- An agent without a source of limits never qualifies. Only the built-in ids `claude`
  and `codex` have one. Start a profile of another agent by hand.
- The values of Claude Code are fresh only while one of its sessions in `bdm` works, or
  up to 15 minutes after that. Else its profiles do not qualify.
- `bdm` does not know the use of other machines after the last value, and it does not
  know how much a task needs. A recommended profile can reach its limit during the
  work.
