# The usage limits of the providers

`bdm capacity` shows how much of the usage limits of Claude Code and Codex is
used, how much is left, and when each window resets. It also shows how many agent
sessions work now. `bdm capacity --json` gives the same values to a program. In
the TUI, the key `%` opens the same view.

The command is a read-only source of information. It starts no agent, claims no
bead, sends no prompt, and changes no setting, no limit and no billing. An agent
session can run it, also in the sandbox.

```sh
bdm capacity            # ask Codex for new values when the last ones are old
bdm capacity --cached   # only the stored values
bdm capacity --json     # the JSON form, also with --cached
```

## The scopes

| Values | Scope |
| --- | --- |
| `providers` | The full account of the login of the agent program. All projects, machines and other programs with this login use the same limits. |
| `workers.project` | The agent sessions of this project on this machine. |
| `workers.machine` | The agent sessions of all projects on this machine. |

The sessions are a count from `bdm slots`, not a part of the limits. `bdm` does not
know how much of a limit one session uses.

## New values

- **Codex.** Without `--cached`, the command asks `codex app-server` when the last
  question is older than 1 minute. This takes about 7 seconds, and at most 20
  seconds. All `bdm` processes together ask at most one time in 1 minute. When
  Codex gives no answer, the last values stay, with the reason in `problem`.
- **Claude Code.** Nothing asks it. Its sessions in `bdm` give the values while
  they work. Without such a session, the values become stale.
- **In the sandbox of an agent**, the command never asks Codex. It gives the stored
  values at once, also without `--cached`. The count of the sessions is then not
  known. A session that started before this command was there needs one stop and
  resume to get the read access.
- **The TUI** asks Codex only while the window is open: one time in 1 minute. It
  reads the stored values every 5 seconds. The title shows `asking Codex…`, and the
  stored values stay on the screen.
- A program that reads the values often uses `--cached`.

## What a missing value means

A value that is not known is `null`. It never means zero, no limit or free
capacity. `unavailable` has the path of the field, a fixed `code` and a fixed
`reason`. No text of a provider is in the output, except the id and the name of a
limit. There is no email, no account id and no credit.

The state of each window tells how good its values are. Only `current` is fresh:

| `state` | Text | Meaning |
| --- | --- | --- |
| `current` | `current` | The value is at most 15 minutes old. |
| `stale` | `STALE` | The last value, but it is older. The use can be higher now. |
| `undated` | `AGE NOT KNOWN` | The value has no time and can be old. Claude Code gives such a value at the start of a session. |
| `reset` | `RESET` | The window reset after the last value. The use since then is not known: `used_percent` and `remaining_percent` are `null`. |
| `missing` | `MISSING` | Claude Code did not give this window. |

Codex lists only the windows that its answer has. For example, some logins have only
a weekly window. A 5-hour window that is not in the list is no error, and it does not
mean free capacity.

The text shows `LIMIT REACHED` when nothing is left. In the JSON, look at these
fields. One of them is sufficient:

- `sample.ordinary_usage_allowed` is `false`;
- `exhausted` of a limit is `true`.

They come from the last sample. What the provider said (`ordinary_usage_allowed` and
`reported_reached`) stays until a new sample, also when a reset time passed. `false`
in `exhausted` does not mean that capacity is available: look at the
state of each window.

## The JSON form

- `version` is `1`. A new field does not change it, so ignore a field that you do
  not know. When `bdm` removes a field or changes its meaning, the version
  increases.
- A time is UTC, for example `2026-12-30T10:20:30Z`. A percentage is 0 to 100 and can
  have decimals. A spend limit can be above 100.
- A new `code` or `state` can come later. Handle one that you do not know as not
  known.

| Field | Meaning |
| --- | --- |
| `sampled_at` | The time of this output. The ages and the states are for this time. |
| `providers[]` | Always two entries: `claude` and `codex`. They do not depend on each other. |
| `workers` | The agent sessions that work now, or `null`. |
| `unavailable[]` | `metric`, `code` and `reason` of an unknown value outside `providers`: only `workers`. |

Each provider has these fields:

| Field | Meaning |
| --- | --- |
| `provider` | `claude` or `codex`. |
| `checked_at` | The time of the last read, also when it failed. |
| `problem` | `code` and `reason`: why the last read gave no values. `null`: no problem. An older sample can still be there. |
| `sample` | The last good sample, or `null`. |
| `sample.observed_at`, `sample.age_seconds` | The time and the age of the sample. `null` when each value has an unknown age. |
| `sample.ordinary_usage_allowed` | Codex only: `false` when the provider permits no more use of the plan. |
| `sample.limits[]` | The limits. |
| `unavailable[]` | `metric`, `code` and `reason` of each unknown value of this provider. |

Each limit has these fields:

| Field | Meaning |
| --- | --- |
| `id`, `name` | The id and the name of the limit. Models with the same provider and the same `id` share the limit: do not add them. |
| `reported_reached` | `true`: the provider said that the limit is reached. |
| `exhausted` | `true`: `reported_reached`, or a window with 100 percent of use that did not reset. |
| `windows[]` | The windows. All of them apply at the same time. |

Each window has these fields:

| Field | Meaning |
| --- | --- |
| `kind` | `five_hour`, `seven_day`, `spend`, or for another length of Codex `primary` or `secondary`. |
| `state` | See above. |
| `used_percent` | The used part. |
| `remaining_percent` | 100 less `used_percent`, and not below 0. It is as old as `used_percent`. |
| `duration_minutes` | The length of the window. |
| `resets_at` | The time of the reset. For the state `reset`, it is in the past. |
| `observed_at`, `age_seconds` | The time and the age of this value. It can be older than the sample. |

`workers.project` and `workers.machine` have these fields:

| Field | Meaning |
| --- | --- |
| `used` | The sessions that use an agent slot, with `starting`. The same number as in `bdm slots`: see [Agent slots](guide.md#agent-slots). Your project sessions do not count. |
| `starting` | The starts that are not complete. Their agent is not known yet. |
| `by_agent` | The other sessions, by the id of the agent definition, for example `{"claude": 2}`. An agent without a session is not in it. |

The text shows the same values. It rounds the used part up and the remaining part
down to one decimal.

### The codes

| `code` | Meaning |
| --- | --- |
| `no_data` | No agent gave its limits yet. |
| `window_missing`, `window_reset`, `unknown_age` | See the states `missing`, `reset` and `undated`. |
| `not_given` | The provider did not give the value. |
| `not_logged_in`, `unsupported_login` | The login of the agent program is missing, or it has no usage limits, for example an API key. |
| `tool_not_installed`, `timed_out`, `tool_error`, `malformed` | The agent program is missing, did not answer in time, failed, or gave an answer that `bdm` cannot read. |
| `no_source` | The agent definition has no source of the limits. |
| `cache_unreadable` | `bdm` cannot read its stored values. |
| `no_project`, `no_tmux`, `no_access`, `count_failed` | Only for `workers`: no beads workspace is here, tmux does not work, `bdm` cannot write its data directory (for example in the sandbox), or another error of the count. |

## The exit codes

The exit code is 0 also when values are not known, and without a project, tmux or a
login. It is 1 when `bdm` cannot find its directories, or when the global
configuration is not valid. Then stdout is empty, and stderr has the reason.

## Limits

- `bdm` cannot see a change of the login of Claude Code. Old values can stay until
  their reset.
- Claude Code gives no limit of one model.
- [agents.md](agents.md#the-usage-limits) tells how `bdm` gets the values and which
  versions were checked.
