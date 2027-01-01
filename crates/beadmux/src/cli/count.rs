//! Which use a command counts, and when (ARCHITECTURE 8.34).
//!
//! [`rule`] has an entry for each command, so a new command does not compile
//! without one. Add the command also to [`beadmux_core::usage::COMMANDS`]: a
//! test compares both with the command line.

use std::process::ExitCode;

use beadmux_core::usage::{Feature, Recorder};

use super::decisions::DecisionsCommand;
use super::delegate::DelegateCommand;
use super::history::HistoryCommand;
use super::queue::QueueCommand;
use super::{Command, fail};
use crate::usage;

/// When a command counts. An error never counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rule {
    /// Never. The command also does not mark the day as measured.
    Never,
    /// The exit status 0 gives one use of each feature. An empty list: these
    /// options only show something, and no feature is for it.
    Success(&'static [Feature]),
    /// The end gives one use of the feature, with each exit status.
    End(Feature),
    /// The exit status does not tell the result, for example after a cancelled
    /// question. The command itself calls [`Recorder::record`].
    Reported,
}

fn rule(command: &Command) -> Rule {
    use Rule::{End, Never, Reported, Success};
    match command {
        // A preview writes nothing, also not that somebody used bdm today.
        Command::Start { work, .. } if work.preview => Never,
        Command::Delegate { command } if command.only_previews() => Never,
        Command::Start { .. }
        | Command::Attach { .. }
        | Command::Send { .. }
        | Command::Stop { .. }
        | Command::Resume { .. }
        | Command::Remove { .. }
        | Command::Paths { .. }
        | Command::Promote { .. }
        | Command::Heavy { .. } => Reported,
        Command::Review {
            number: Some(_), ..
        } => Success(&[Feature::ReviewPullRequest]),
        Command::Review { number: None, .. } => Success(&[Feature::ReviewBranch]),
        Command::Ls { .. } => Success(&[Feature::SessionList]),
        Command::Wait { .. } => Success(&[Feature::SessionWait]),
        Command::Result { .. } => Success(&[Feature::SessionResult]),
        Command::Pr { .. } => Success(&[Feature::PullRequestOpen]),
        Command::Prs { .. } => Success(&[Feature::PullRequestList]),
        // Without a change, the command only shows the values.
        Command::Set {
            bead: _,
            promote: None,
            feature_branch: None,
            no_feature_branch: false,
            paths,
            no_paths: false,
        } if paths.is_empty() => Success(&[]),
        Command::Set { .. } => Success(&[Feature::BeadPromotion]),
        Command::Decisions { command } => match command {
            None | Some(DecisionsCommand::List { .. } | DecisionsCommand::Show { .. }) => {
                Success(&[Feature::DecisionsOpen])
            }
            Some(DecisionsCommand::Answer { .. }) => Success(&[Feature::DecisionsAnswer]),
            Some(DecisionsCommand::Defer { .. }) => Success(&[Feature::DecisionsDefer]),
            Some(DecisionsCommand::Resume { .. }) => Success(&[Feature::DecisionsResume]),
            Some(DecisionsCommand::Reject { .. }) => Success(&[Feature::DecisionsReject]),
            Some(DecisionsCommand::TakeOver { .. }) => Success(&[Feature::DecisionsTakeOver]),
            Some(DecisionsCommand::Withdraw { .. }) => Success(&[Feature::DecisionsWithdraw]),
            Some(DecisionsCommand::Ask(_) | DecisionsCommand::Deliver { .. }) => Never,
        },
        Command::History { command } => match command {
            HistoryCommand::Status { .. } => Success(&[Feature::HistoryStatus]),
            HistoryCommand::List { .. } => Success(&[Feature::HistoryOpen]),
            HistoryCommand::Search { .. } => Success(&[Feature::HistorySearch]),
            HistoryCommand::Show { .. } => Success(&[Feature::HistoryShow]),
            HistoryCommand::Share(args) if args.dry_run => Success(&[]),
            HistoryCommand::Share(_) => Success(&[Feature::HistoryShare]),
        },
        Command::Doctor => End(Feature::MachineDoctor),
        Command::Delegate { command } => match command {
            DelegateCommand::Plan(_)
            | DelegateCommand::Implement { .. }
            | DelegateCommand::Deliver(_)
            | DelegateCommand::Status { .. }
            | DelegateCommand::Recover { .. }
            | DelegateCommand::ReplaceCoordinator { .. }
            | DelegateCommand::Restart { .. }
            | DelegateCommand::Adopt { .. }
            | DelegateCommand::Settle { .. }
            | DelegateCommand::Apply { .. }
            | DelegateCommand::Reject { .. }
            | DelegateCommand::Fix { .. } => Reported,
            DelegateCommand::Pause { .. } => Success(&[Feature::DelegatePause]),
            DelegateCommand::Resume { .. } => Success(&[Feature::DelegateResume]),
            DelegateCommand::Takeover { .. } => Success(&[Feature::DelegateTakeover]),
            DelegateCommand::Release { .. } => Success(&[Feature::DelegateRelease]),
            DelegateCommand::Handoff { .. } => Success(&[Feature::DelegateHandoff]),
            DelegateCommand::Proposal { .. } => Success(&[Feature::DelegateProposal]),
            DelegateCommand::Propose { .. }
            | DelegateCommand::Dispatch { .. }
            | DelegateCommand::Verify { .. }
            | DelegateCommand::Retry { .. }
            | DelegateCommand::Escalate { .. }
            | DelegateCommand::Integrate { .. }
            | DelegateCommand::Review { .. }
            | DelegateCommand::Findings { .. }
            | DelegateCommand::Check { .. }
            | DelegateCommand::Summary { .. }
            | DelegateCommand::Publish { .. } => Success(&[Feature::DelegateStep]),
        },
        Command::Queue { command } => match command {
            QueueCommand::List { .. } => Success(&[Feature::QueueList]),
            QueueCommand::Add { .. } => Success(&[Feature::QueueAdd]),
            QueueCommand::Move { .. } => Success(&[Feature::QueueMove]),
            QueueCommand::Remove { .. } => Success(&[Feature::QueueRemove]),
            QueueCommand::Start { .. } => Success(&[Feature::QueueApprove]),
            QueueCommand::Approve { .. }
            | QueueCommand::Pause { .. }
            | QueueCommand::Resume { .. } => Reported,
        },
        Command::Slots { .. } => Success(&[Feature::MachineSlots]),
        Command::Resources { .. } => Success(&[Feature::MachineResources]),
        Command::Beads { .. } => Success(&[Feature::BeadCounts]),
        Command::Capacity { .. } => Success(&[Feature::MachineCapacity]),
        // A hold is an answer, with the exit status 0.
        Command::Recommend { .. } => Success(&[Feature::RoutingRecommend]),
        // A save after a reset would measure the day again. The
        // command of an action of `bdm run` counts itself.
        Command::Course { .. }
        | Command::Workflow { .. }
        | Command::Run { .. }
        | Command::Usage(_)
        | Command::PullRoot { .. }
        | Command::Hook { .. }
        | Command::StatusLine { .. }
        | Command::AgentExec { .. }
        | Command::RunChecks => Never,
    }
}

/// The count of one run of a command.
pub(super) struct Count {
    rule: Rule,
    recorder: Recorder,
}

impl Count {
    /// `None`: the TUI. It counts its uses itself.
    pub(super) fn new(command: Option<&Command>) -> Self {
        let rule = command.map_or(Rule::Never, rule);
        let recorder = match rule {
            Rule::Never => Recorder::default(),
            _ => usage::command_recorder(),
        };
        Self { rule, recorder }
    }

    /// The recorder for [`Rule::Reported`].
    pub(super) fn recorder(&self) -> &Recorder {
        &self.recorder
    }

    /// Prints the error of `result`, counts the use and saves it. Call it at
    /// the end of the process: all output is complete, and the save changes
    /// neither the output nor the exit status.
    pub(super) fn end(self, result: anyhow::Result<ExitCode>) -> ExitCode {
        let features = match (&self.rule, &result) {
            (Rule::Success(features), Ok(code)) if *code == ExitCode::SUCCESS => features,
            (Rule::End(feature), Ok(_)) => std::slice::from_ref(feature),
            _ => &[],
        };
        for feature in features {
            self.recorder.record(*feature);
        }
        let code = result.unwrap_or_else(|error| fail(&error));
        if self.rule != Rule::Never {
            usage::save(&self.recorder);
        }
        code
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use beadmux_core::Paths;
    use beadmux_core::config::UsageConfig;
    use beadmux_core::usage::{COMMANDS, Policy, UsageStore};
    use chrono::NaiveDate;
    use clap::{CommandFactory as _, Parser as _};

    use super::super::Cli;
    use super::*;

    /// Arguments for the commands that need more than their required
    /// arguments. Each line is one call.
    const SAMPLES: &[(&str, &[&str])] = &[
        ("start", &["x"]),
        ("review", &["1"]),
        ("review", &["--branch", "x"]),
        ("set", &["--no-paths"]),
        ("heavy", &["--", "x"]),
        ("decisions answer", &["--option", "x"]),
        ("history share", &["--at", "1", "--to", "x"]),
        ("delegate plan", &["--epic", "x"]),
        ("delegate implement", &["--epic", "x"]),
        ("delegate verify", &["--commit", "x"]),
        ("delegate fix", &["--finding", "1"]),
    ];

    /// The code of the commands with [`Rule::Reported`].
    const SOURCES: &[(&[&str], &str)] = &[
        (
            &["start", "attach", "stop", "resume", "remove"],
            include_str!("agent.rs"),
        ),
        (&["send"], include_str!("send.rs")),
        (&["paths"], include_str!("paths.rs")),
        (&["promote"], include_str!("promote.rs")),
        (&["heavy"], include_str!("heavy.rs")),
        (&["delegate"], include_str!("delegate.rs")),
        (&["queue"], include_str!("queue.rs")),
    ];

    /// `command` and all its subcommands, with their paths. The path of `bdm`
    /// is empty.
    fn walk(command: &clap::Command, path: &str, all: &mut Vec<(String, clap::Command)>) {
        all.push((path.to_owned(), command.clone()));
        for sub in command.get_subcommands() {
            walk(sub, format!("{path} {}", sub.get_name()).trim(), all);
        }
    }

    fn commands() -> Vec<(String, clap::Command)> {
        let mut all = Vec::new();
        walk(&Cli::command(), "", &mut all);
        all
    }

    fn policy(path: &str) -> Policy {
        let entry = COMMANDS.iter().find(|entry| entry.command == path);
        entry
            .unwrap_or_else(|| panic!("no entry for `{path}`"))
            .policy
    }

    fn parse(path: &str, args: &[String]) -> Command {
        let words = ["bdm"].into_iter().chain(path.split_whitespace());
        let words = words.map(str::to_owned).chain(args.iter().cloned());
        let cli = Cli::try_parse_from(words)
            .unwrap_or_else(|error| panic!("give arguments for `{path}` in SAMPLES: {error}"));
        cli.command.expect("a command")
    }

    /// The commands of the sample calls of `command`.
    fn samples(path: &str, command: &clap::Command) -> Vec<Command> {
        let mut required = Vec::new();
        for arg in command.get_arguments().filter(|arg| arg.is_required_set()) {
            if arg.is_last_set() {
                continue;
            }
            if let Some(long) = arg.get_long() {
                required.push(format!("--{long}"));
            }
            let values = arg.get_possible_values();
            let value = values.first().map_or("1", |value| value.get_name());
            required.push(value.to_owned());
        }
        let extra: Vec<_> = SAMPLES.iter().filter(|(name, _)| *name == path).collect();
        if extra.is_empty() {
            return vec![parse(path, &required)];
        }
        let call = |(_, args): &&(&str, &[&str])| {
            let args = args.iter().map(|arg| (*arg).to_owned());
            parse(
                path,
                &required.iter().cloned().chain(args).collect::<Vec<_>>(),
            )
        };
        extra.iter().map(call).collect()
    }

    /// The commands of `cli` without a policy, and the policies without a
    /// command.
    fn audit(cli: &clap::Command) -> (Vec<String>, Vec<String>) {
        let mut all = Vec::new();
        walk(cli, "", &mut all);
        let names: BTreeSet<String> = all.into_iter().map(|(path, _)| path).collect();
        let known: BTreeSet<String> = COMMANDS.iter().map(|c| c.command.to_owned()).collect();
        let only = |a: &BTreeSet<String>, b| a.difference(b).cloned().collect();
        (only(&names, &known), only(&known, &names))
    }

    #[test]
    fn each_command_has_a_policy_and_each_policy_has_a_command() {
        let (new, old) = audit(&Cli::command());
        assert!(
            new.is_empty(),
            "these commands have no policy: {new:?}. Add each one to COMMANDS in \
             beadmux-core/src/usage/catalog.rs, with its features or with the reason why it \
             never counts"
        );
        assert!(old.is_empty(), "COMMANDS has unknown commands: {old:?}");
    }

    #[test]
    fn the_audit_finds_a_new_command_and_an_old_policy() {
        let new = |name: &'static str| clap::Command::new(name);
        let cli = Cli::command()
            .subcommand(new("new-command").hide(true))
            .mut_subcommand("queue", |queue| queue.subcommand(new("new-step")));
        let expected = ["new-command", "queue new-step"].map(str::to_owned);
        assert_eq!(audit(&cli), (expected.to_vec(), Vec::new()));

        let (new, old) = audit(&clap::Command::new("bdm"));
        assert!(new.is_empty());
        assert_eq!(old.len(), COMMANDS.len() - 1);
    }

    #[test]
    fn each_command_counts_the_features_of_its_policy() {
        for (path, command) in commands() {
            let policy = policy(&path);
            if path.is_empty() {
                // `tui::run` counts it.
                assert_eq!(policy, Policy::Counts(&[Feature::ScreenOpen]));
                continue;
            }
            if command.is_subcommand_required_set() {
                assert!(matches!(policy, Policy::NotCounted(_)), "{path}");
                continue;
            }
            let rules: Vec<Rule> = samples(&path, &command).iter().map(rule).collect();
            let Policy::Counts(expected) = policy else {
                assert!(rules.iter().all(|r| *r == Rule::Never), "{path}: {rules:?}");
                continue;
            };
            let mut found = BTreeSet::new();
            for rule in rules {
                match rule {
                    Rule::Never => panic!("`{path}` has features, but it never counts"),
                    Rule::Success(features) => found.extend(features),
                    Rule::End(feature) => {
                        found.insert(feature);
                    }
                    Rule::Reported => found.extend(reported(&path, expected)),
                }
            }
            let expected: BTreeSet<Feature> = expected.iter().copied().collect();
            assert_eq!(found, expected, "the features of `{path}`");
        }
    }

    /// The features of `expected` that the code of the command `path` names.
    fn reported(path: &str, expected: &[Feature]) -> Vec<Feature> {
        let first = path.split(' ').next().unwrap_or_default();
        let source = SOURCES.iter().find(|(names, _)| names.contains(&first));
        let (_, source) = source.unwrap_or_else(|| panic!("give the code of `{path}` in SOURCES"));
        let code = source.split("#[cfg(test)]").next().unwrap_or_default();
        let named = |feature: &Feature| {
            let name = format!("Feature::{feature:?}");
            let ends = |rest: &str| !rest.starts_with(|c: char| c.is_alphanumeric());
            code.split(&name).skip(1).any(ends)
        };
        expected.iter().copied().filter(named).collect()
    }

    #[test]
    fn a_call_that_only_shows_or_sends_nothing_has_no_feature() {
        for args in ["bdm set x", "bdm history share x --at 1 --dry-run"] {
            let cli = Cli::parse_from(args.split(' '));
            let rule = rule(&cli.command.expect("a command"));
            assert_eq!(rule, Rule::Success(&[]), "{args}");
        }
    }

    /// The uses in the file after a run with `rule` and `result`. `None`: there
    /// is no file.
    fn uses(rule: Rule, result: anyhow::Result<ExitCode>) -> Option<u64> {
        let dir = tempfile::tempdir().expect("temporary directory");
        let paths = Paths::new(dir.path().join("config"), dir.path().join("data"));
        let recorder = Recorder::new(&paths, &UsageConfig { enabled: true });
        let code = result.as_ref().map_or(ExitCode::FAILURE, |code| *code);
        assert_eq!(Count { rule, recorder }.end(result), code);
        let data = UsageStore::new(&paths).load().expect("usage data")?;
        let period = NaiveDate::MIN..=NaiveDate::MAX;
        let uses = Feature::ALL
            .iter()
            .map(|f| data.feature_use(*f, &period).uses);
        Some(uses.sum())
    }

    #[test]
    fn the_result_decides_if_a_command_counts() {
        let error = || Err(anyhow::anyhow!("the test error"));
        let (ok, failed) = (ExitCode::SUCCESS, ExitCode::from(2));
        let success = Rule::Success(&[Feature::SessionWait]);
        assert_eq!(uses(success, Ok(ok)), Some(1));
        assert_eq!(uses(success, Ok(failed)), Some(0));
        assert_eq!(uses(success, error()), Some(0));
        let end = Rule::End(Feature::MachineDoctor);
        assert_eq!(uses(end, Ok(ok)), Some(1));
        assert_eq!(uses(end, Ok(failed)), Some(1));
        assert_eq!(uses(end, error()), Some(0));
        assert_eq!(uses(Rule::Reported, Ok(ok)), Some(0));
        assert_eq!(uses(Rule::Never, Ok(ok)), None);
    }
}
