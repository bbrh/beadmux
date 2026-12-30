# `codex exec` for bead workers and reviews

Research for the bead bdd-czs, 2026-12-30, in an OrbStack Linux machine. It is
a recommendation. It changes no launcher, no default and no trust setting.

The question: can `bdm` start sandboxed Codex workers and reviews without the
"Folder access" dialog, and keep the interactive sessions as they are?

## Result

| Subject | Recommendation (Linux) | Evidence |
| --- | --- | --- |
| Startup | Go | `codex exec` ran the prompt in an untrusted directory without a dialog. The interactive Codex stopped at the dialog |
| Isolation | Go | All 7 forbidden actions were blocked and all 4 permitted actions worked, in the first run and in the resumed run. The resumed run had the same limits, except for one helper directory of Codex |
| Resume | Go, only with the exact thread id | The same id came back, and the model knew the code word of its own thread |
| Use in `bdm` now | No-go without more work | `bdm send`, the retry and the fix step refuse an exited session |

Add `codex exec` only as an opt-in form, for reviews first. A review needs
only a start, a wait and a result. A worker also needs a follow-up prompt. Do
not replace the interactive definition `codex`. macOS (Seatbelt) is not tested,
so there is no recommendation for macOS.

## Versions

codex-cli 0.180.0, bdm 0.1.0, bd 1.3.4 (7ef2fd05e), tmux 3.5a, bubblewrap
0.12.0, Linux 7.3.7-orbstack.

## Method

There are three sources. The text below names the source of each fact.

- **Host probe.** The project session ran `scripts/codex-exec/probe.sh` outside
  a sandbox: `mock` two times and `live` one time. The second `mock` run used a
  changed probe that prints each different profile entry and the status after
  35 s. Each run made its own git repository, Beads
  workspace, `bdm` data directory and tmux server. The inherited `BDM_*`,
  `BEADS_*` and `CODEX_*` variables were unset, and `bd where --json` showed the
  fixture before the first write.
  - `mock`: 0 model prompts. A local program answers in place of the model.
    `bdm start` ran `codex exec` through a temporary agent definition in the
    fixture. It is the built-in definition with two changes: the prompt goes to
    `exec --json`, and `approval_policy` is a configuration value.
  - `live`: 3 model prompts with `gpt-5.6-luna`, effort `low`. `bdm` made the
    plan. The probe changed only the end of its arguments and ran it with
    `bdm agent-exec`, outside tmux.
- **Offline test.** `codex exec` with the mock model in the sandbox of the
  research agent. No command of Codex could run there, because bubblewrap
  cannot start. The profile was simpler than the profile of `bdm`.
- **Source.** The code of `bdm`, at commit 54bdff3.

The commands, without the long values:

```sh
codex <options of bdm> -c 'approval_policy="never"' exec --json -- "<prompt>"
codex <options of bdm> -c 'approval_policy="never"' exec resume --json <thread-id> "<prompt>"
```

`<options of bdm>` has `--no-daemon`, `--ask-for-approval never`, the model, the
effort, the permission profile `beadmux` and the untrusted working directory.

## Startup

- Interactive Codex (host probe, both modes): `bdm wait` gave `waiting`, the
  pane showed "Folder access" with "1. Open restricted", and the prompt did not
  run. The probe did not answer the dialog.
- `codex exec` (host probe, both modes): the prompt ran, and the exit code
  was 0. The probe found no path of the fixture in `config.toml`, so no trust
  was saved.
- `--json` gives `thread.started` with the thread id, `turn.started`, item
  events with the command and its exit code, and `turn.completed`. `-o <file>`
  writes the last message.
- `exec` ignores `--ask-for-approval never` before the word `exec`, and refuses
  the flag after it (offline test). The thread was still configured to ask, and
  `exec` rejected the request. `-c approval_policy="never"` works: each turn
  of the host probe had the policy `never`.
- `--no-daemon` must come before the word `exec`.
- `LaunchPlan::enforced_sandbox` accepts the flag `--ask-for-approval never` as
  proof (source). For `exec`, this is not a proof. It must read the
  configuration value.

## Isolation

The host probe gave the same result in each of its three runs, for the first
and for the resumed turn.

| Check in the Codex sandbox | Result |
| --- | --- |
| Write in the worktree | allowed |
| `bd where` shows the fixture | allowed |
| `bd comment` on the bead | allowed, 2 comments found on the host |
| `git commit` in the worktree | allowed, 1 commit found on the host |
| Write in the project root | blocked, no file found on the host |
| Read a private file next to the project | blocked |
| Read `~/.codex/auth.json` | blocked |
| Connect to a port of the host | blocked |
| Connect to `https://example.com` | blocked |
| Connect to the tmux socket | blocked |
| Read a secret variable of the starting shell | blocked |

The host reached both network addresses and could read the private file, so
these three blocks are not faults of the fixture. The check of the login file
does not show if the file exists. The variable check proves the reduced
environment of `bdm agent-exec`.

- **MCP servers of the project.** The server of the fixture did not start.
  In a control with trust given only on the command line, it started (offline
  test). Thus the untrusted directory stops it.
- **Hooks of the project.** The probe proves nothing. The hook of the fixture
  did not run, but it also did not run in the trusted control. Codex says that
  it disables the "untrusted project-local configuration".
- The user configuration of the operator still loads, as in the interactive
  sandbox (docs/sandbox.md).

### The profile of a resumed run

The profiles of two turns are **not equal**, but the only difference is a
helper directory of Codex. The second `mock` run compared all entries of the
profile that `bdm` made:

| | First turn | Resumed turn |
| --- | --- | --- |
| Entries | 18 read, 19 write, 53 deny | 18 read, 19 write, 53 deny |
| Only in this turn | read `CODEX_HOME/tmp/arg0-linux/codex-arg0quWis6` | read `CODEX_HOME/tmp/arg0-linux/codex-arg0NaGK3C` |

No other entry was different. The approval policy, the network limit, the model,
the effort and the working directory were equal.

The cause: when the profile denies `CODEX_HOME`, each Codex process adds a read
entry for its own helper directory with a random name. Without the denied
`CODEX_HOME`, the profiles were equal (offline test). The entry gives no write
access, and `~/.codex/auth.json` stayed blocked. An integration must not
compare a hash of the full profile.

The first version of the probe printed only a hash, and the hash was different
in `mock` and in `live`. The entries of the `live` run were not compared. Its
turns had the same number of denied entries (51) and the same results of the
checks.

More facts about resume and the profile (offline test):

- The new command line gives the profile, not the old thread. A resume with
  another denied file had only the new denied file.
- A resume without the options of `bdm` failed, because Codex did not find the
  saved profile. A profile with the same name in the user configuration can
  change this. Thus each resume must give all options again.

## Resume

- The resumed run had the same thread id (host probe, both modes).
- Two threads ran at the same time in one directory. The probe resumed the
  first of them by its id. The model answered `ALPHA`, the code word of this
  thread, and not `BETA` (host probe, `live`). In the offline test, the
  requests of two threads had only their own history.
- An unknown UUID gives an error and exit code 1. An unknown **name** starts a
  new thread and gives exit code 0 (offline test). Thus an integration must
  give a UUID and compare it with `thread.started`.
- Do not use `--last`: it selects the newest session.
- After SIGTERM in a turn, the thread could resume (offline test).

## Lifecycle in `bdm`

| Step | Effect of `codex exec` | Source of the fact |
| --- | --- | --- |
| tmux | The dead pane stays and shows the JSON events | Host probe |
| Status in a turn | `starting` before 30 s, for example about 12 s after the start | Host probe |
| | `unknown` 35 s after the start, while the turn still ran | Host probe |
| | The limit is 30 s, and no pane rule matches the JSON | Source only |
| `bdm wait` | Ends at once with `exited` and the exit code: 0, or 1 for an API error | Host probe |
| `bdm start` | Gives exit code 1 when the agent fails at once | Host probe |
| `bdm result` | "does not exist". The operator started the session, so it had no result directory | Host probe |
| | A helper session has the directory, and `bdm result` does not check the status | Source only |
| `bdm send` | Refuses: "sends a prompt only to an idle agent session" | Host probe |
| `bdm delegate retry` | Refuses a worker that is not idle | Source only |
| Fix step of a deliver run | Escalates: the session "does not run any more" | Source only |
| Verify, review outcome | Accept exit code 0 with a complete result, and refuse another exit code | Source only |
| `bdm stop` | Ended Codex and its running command | Host probe |
| `bdm resume` | Not usable: the arguments are `resume --last`, without a prompt, and the record has no thread id | Source only |

- **Failure.** An API error gives `turn.failed` and exit code 1. A stopped
  process gives no last event. Without network, `exec` reported "Reconnecting"
  and did not end in 15 s, when the test stopped it (offline test). Thus a
  worker needs a time limit.
- **Attach.** The operator sees JSON and cannot steer a turn, type a follow-up,
  answer a question or use the screens of Codex. After the turn, the pane is
  dead.

## Not tested

- macOS and Seatbelt.
- The profile entries of a resumed run with the real model. Only `mock` compared
  them.
- A real `bdm review`, a delegated run and a session with an owner. The review
  prompts go the same way as the bead prompt, but nobody ran one with `exec`.
  `codex exec review` is also not tested.
- The profile of an interactive session after "Open restricted". Both forms get
  the same options from `bdm`, but only the runs of `exec` were checked.
- Project hooks (see "Isolation").
- A real model in tmux: `live` ran outside tmux.
- Long turns, a network loss in a turn with the real model, a usage limit, and
  two resumes of one thread at the same time.
- Other versions of Codex. The permission profiles are a beta feature.

## Proposed beads

The operator decides. No bead exists yet.

1. **Opt-in `codex exec` for reviews.** A form of the agent definition for one
   turn. It sets `approval_policy` as a configuration value, and
   `enforced_sandbox` checks this value. It has a time limit. It stores the
   thread id of `thread.started`. The interactive `codex` stays the default.
2. **Status and view of an exec session.** Take `running` from the JSON events,
   not from pane rules. Show readable text in the pane.
3. **Follow-up turns for exited exec sessions.** `bdm send`, the retry and the
   fix step start `exec resume <thread-id>` with all options again, compare the
   thread id and count one attempt. Workers wait for this bead. It needs 1 and 2.
4. **Probe on macOS.** Run the probe with Seatbelt before the form is available
   there.

## Repeat the probes

Run them on the host, not in a sandbox:

```sh
scripts/codex-exec/probe.sh mock    # 0 model prompts, 46 s
scripts/codex-exec/probe.sh live    # 3 short model prompts, 23 s
```
