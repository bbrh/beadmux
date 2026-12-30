//! `bdm usage`: the report about the local usage counts, and their reset
//! (ARCHITECTURE 8.34). It needs no workspace and no log, starts no program,
//! and never counts. The report writes no file.

use std::io::{ErrorKind, IsTerminal as _, Write as _};
use std::ops::RangeInclusive;
use std::path::Path;
use std::process::ExitCode;

use anyhow::{Context as _, bail};
use beadmux_core::decisions::clean_line;
use beadmux_core::usage::{
    Availability, Feature, FeatureUse, KEPT_DAYS, PASSIVE, UsageData, UsageError, UsageStore,
};
use beadmux_core::{Config, ConfigOverrides, CoreError, Paths};
use chrono::{Days, Local, NaiveDate};
use clap::{Args, Subcommand};

use super::agent::{caller, is_yes};
use super::ls::aligned;

/// The most periods without a measurement that the report names.
const SHOWN_GAPS: usize = 5;

#[derive(Debug, Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct UsageArgs {
    /// The number of days in the report. The last one is today.
    #[arg(
        long,
        value_name = "N",
        default_value_t = 30,
        value_parser = clap::value_parser!(u64).range(1..=KEPT_DAYS as u64)
    )]
    days: u64,
    /// Show only the measured features without a use.
    #[arg(long)]
    unused: bool,
    #[command(subcommand)]
    command: Option<UsageCommand>,
}

#[derive(Debug, Subcommand)]
enum UsageCommand {
    /// Remove all counts and all measured days. Only the operator can do this.
    /// It does not change the setting usage.enabled.
    Reset {
        /// Do not ask. Without a terminal, this option is necessary.
        #[arg(long)]
        yes: bool,
    },
}

/// Runs the command.
pub fn run(args: &UsageArgs) -> anyhow::Result<ExitCode> {
    match args.command {
        Some(UsageCommand::Reset { yes }) => reset(yes)?,
        None => print(&report(args)?)?,
    }
    Ok(ExitCode::SUCCESS)
}

/// Writes `text` to stdout. A reader that ends early, for example `head`, is
/// no error.
fn print(text: &str) -> std::io::Result<()> {
    let mut out = std::io::stdout().lock();
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Err(error) if error.kind() == ErrorKind::BrokenPipe => Ok(()),
        result => result,
    }
}

/// The setting `usage.enabled`.
enum Collection {
    On,
    Off,
    /// The configuration has this error. The data is still valid.
    Unknown(String),
}

impl Collection {
    fn of(paths: &Paths) -> Self {
        // Only the global file can set `[usage]`.
        match Config::load(paths, None, &ConfigOverrides::default()) {
            Ok((config, _)) if config.usage.enabled => Self::On,
            Ok(_) => Self::Off,
            Err(error) => Self::Unknown(error.to_string()),
        }
    }
}

fn report(args: &UsageArgs) -> anyhow::Result<String> {
    let paths = Paths::from_env()?;
    let data = match UsageStore::new(&paths).load() {
        Err(error @ UsageError::File(CoreError::Json { .. })) => {
            bail!(
                "the usage file is damaged: {error}. With the collection on, the next save keeps a \
                 copy of it and continues with the counts before its last day, if there is a \
                 backup. `bdm usage reset` removes all"
            );
        }
        data => data?,
    };
    let report = Report {
        data: data.as_ref(),
        collection: Collection::of(&paths),
        config_file: &paths.config_file(),
        today: Local::now().date_naive(),
        days: args.days,
        unused: args.unused,
    };
    Ok(report.text())
}

struct Report<'a> {
    /// `None`: there is no file.
    data: Option<&'a UsageData>,
    collection: Collection,
    config_file: &'a Path,
    today: NaiveDate,
    /// The length of the period. It ends today.
    days: u64,
    unused: bool,
}

impl Report<'_> {
    fn text(&self) -> String {
        let before = Days::new(self.days.saturating_sub(1));
        let first = self.today.checked_sub_days(before);
        let period = first.unwrap_or(NaiveDate::MIN)..=self.today;
        let file = clean_line(&self.config_file.display().to_string());
        let collection = match &self.collection {
            Collection::On => "on".to_owned(),
            Collection::Off => format!("off. To turn it on, set usage.enabled = true in {file}"),
            Collection::Unknown(error) => format!("unknown. {}", clean_line(error)),
        };
        let mut out = format!(
            "Usage from {} to {} ({})\nCollection: {collection}\n",
            period.start(),
            self.today,
            count(self.days, "day")
        );
        let Some(data) = self.data else {
            out.push_str("There is no usage data, so the use of each feature is unknown.\n");
            return out;
        };
        let measured: Vec<NaiveDate> = data
            .measured_days()
            .filter(|day| period.contains(day))
            .collect();
        match (measured.first(), measured.last()) {
            (Some(first), Some(last)) => {
                out.push_str(&format!(
                    "Measured: {} of {}, {}\n",
                    measured.len(),
                    count(self.days, "day"),
                    range(*first, *last)
                ));
                out.push_str(&gaps(&measured, &period));
                out.push_str(&self.features(data, &period, measured.len()));
            }
            _ => out.push_str(&self.no_measured_day(data)),
        }
        out
    }

    fn no_measured_day(&self, data: &UsageData) -> String {
        let mut out =
            "bdm measured no day of this period, so the use of each feature is unknown.\n"
                .to_owned();
        let first = data.measured_days().next();
        if let Some((first, last)) = first.zip(data.measured_days().last()) {
            let days = data.measured_days().count() as u64;
            let (days, range) = (count(days, "measured day"), range(first, last));
            out.push_str(&format!("The data has {days}, {range}.\n"));
            // The period that starts on the last measured day.
            let need = (self.today - last).num_days() + 1;
            if (1..=KEPT_DAYS as i64).contains(&need) {
                out.push_str(&format!("The last one is in `bdm usage --days {need}`.\n"));
            }
        }
        out
    }

    /// The table of the features, and what the numbers do not tell.
    /// `measured` is the number of the measured days in `period`.
    fn features(
        &self,
        data: &UsageData,
        period: &RangeInclusive<NaiveDate>,
        measured: usize,
    ) -> String {
        let all = Feature::ALL
            .iter()
            .map(|f| (*f, data.feature_use(*f, period)));
        // Without a measured day, the zeros of a feature are not a result.
        let (mut known, unknown): (Vec<_>, Vec<_>) = all.partition(|(_, u)| u.measured_days > 0);
        let total = known.len();
        if self.unused {
            known.retain(|(_, u)| u.uses == 0);
        }
        known.sort_by_key(|(f, u)| (u.active_days, u.uses, f.name()));

        let mut conditions = Vec::new();
        let mut rows = vec![self.header()];
        for (feature, usage) in &known {
            let note = match feature.availability() {
                Availability::Always => String::new(),
                Availability::When(condition) => note(&mut conditions, condition),
            };
            rows.push(self.row(*feature, usage, note));
        }
        let mut out = String::from("\n");
        if self.unused {
            out.push_str(&format!(
                "{} of {total} measured features have no use in this period.\n",
                known.len()
            ));
        }
        if !known.is_empty() {
            out.push_str(&aligned(&rows));
        }

        let mut notes = Vec::new();
        let shorter = known.iter().filter(|(_, u)| u.measured_days < measured);
        let shorter = shorter.count();
        if shorter > 0 {
            notes.push(format!(
                "Features with less than {} of measurement: {shorter}. Another version of bdm ran \
                 on the other days.",
                count(measured as u64, "day")
            ));
        }
        for (index, condition) in conditions.iter().enumerate() {
            notes.push(format!("[{}] Only when {condition}.", index + 1));
        }
        if !conditions.is_empty() {
            notes.push(
                "bdm does not record these conditions, so a zero can also mean that the feature \
                 was not available."
                    .to_owned(),
            );
        }
        if !notes.is_empty() {
            out.push_str(&format!("\n{}\n", notes.join("\n")));
        }
        out.push_str(&self.unknown(&unknown));
        out
    }

    fn header(&self) -> Vec<String> {
        let names: &[&str] = if self.unused {
            &["FEATURE", "MEASURED", "NOTE"]
        } else {
            &["FEATURE", "USED ON", "USES", "LAST USED", "NOTE"]
        };
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    fn row(&self, feature: Feature, usage: &FeatureUse, note: String) -> Vec<String> {
        let name = feature.name().to_owned();
        let measured = count(usage.measured_days as u64, "day");
        if self.unused {
            return vec![name, measured, note];
        }
        let last = usage
            .last_used
            .map_or("-".to_owned(), |day| day.to_string());
        let days = format!("{} of {measured}", usage.active_days);
        vec![name, days, usage.uses.to_string(), last, note]
    }

    /// The things without a measurement. `features` has no measured day in the
    /// period.
    fn unknown(&self, features: &[(Feature, FeatureUse)]) -> String {
        if self.unused {
            return match features.len() {
                0 => String::new(),
                n => format!(
                    "\n{} without a measurement in this period: see `bdm usage --days {}`.\n",
                    count(n as u64, "feature"),
                    self.days
                ),
            };
        }
        let mut out = String::new();
        if !features.is_empty() {
            out.push_str(
                "\nNot measured in this period, so the use is unknown. The bdm that ran did not \
                 have these features:\n",
            );
            for (feature, _) in features {
                out.push_str(&format!("- {}\n", feature.name()));
            }
        }
        out.push_str("\nWithout a counter, so the use is unknown:\n");
        for passive in PASSIVE {
            out.push_str(&format!("- {}. {}\n", passive.name, passive.reason));
        }
        out
    }
}

/// The mark of `condition`, for example `[1]`. `known` gets a new condition.
fn note(known: &mut Vec<&'static str>, condition: &'static str) -> String {
    let index = known.iter().position(|c| *c == condition);
    let index = index.unwrap_or_else(|| {
        known.push(condition);
        known.len() - 1
    });
    format!("[{}]", index + 1)
}

/// The days of `period` without a measurement. `measured` is in order.
fn gaps(measured: &[NaiveDate], period: &RangeInclusive<NaiveDate>) -> String {
    let mut gaps: Vec<(NaiveDate, NaiveDate)> = Vec::new();
    let mut days = 0;
    let missing = period.start().iter_days().take_while(|d| d <= period.end());
    for day in missing.filter(|day| measured.binary_search(day).is_err()) {
        days += 1;
        match gaps.last_mut() {
            Some((_, last)) if last.succ_opt() == Some(day) => *last = day,
            _ => gaps.push((day, day)),
        }
    }
    if gaps.is_empty() {
        return String::new();
    }
    let earlier = gaps.len().saturating_sub(SHOWN_GAPS);
    let shown = gaps.iter().skip(earlier).map(|(a, b)| range(*a, *b));
    let mut shown = shown.collect::<Vec<_>>().join(", ");
    if earlier > 0 {
        shown.push_str(&format!(", and {}", count(earlier as u64, "earlier gap")));
    }
    format!(
        "Not measured: {}, {shown}\n\
         On these days, bdm did not run at your terminal, the collection was off, or a reset \
         removed the counts.\n",
        count(days, "day")
    )
}

fn range(first: NaiveDate, last: NaiveDate) -> String {
    if first == last {
        first.to_string()
    } else {
        format!("{first} to {last}")
    }
}

fn count(number: u64, thing: &str) -> String {
    let end = if number == 1 { "" } else { "s" };
    format!("{number} {thing}{end}")
}

fn reset(yes: bool) -> anyhow::Result<()> {
    // A guard against a mistake of an agent, not a security limit.
    if let Some(session) = caller() {
        bail!(
            "only the operator can remove the usage counts. `bdm usage reset` does not run in the \
             agent session {}",
            clean_line(&session)
        );
    }
    let paths = Paths::from_env()?;
    let store = UsageStore::new(&paths);
    if !store.has_data()? {
        println!("There are no usage counts. Nothing changed.");
        return Ok(());
    }
    if !yes && !confirm("Remove all usage counts and measured days of all projects?")? {
        println!("Nothing changed.");
        return Ok(());
    }
    store.reset()?;
    println!("Removed all usage counts and measured days.");
    if matches!(Collection::of(&paths), Collection::On) {
        println!(
            "The collection stays on: the next command at a terminal measures today again. An open \
             bdm screen does this in 5 minutes or less, also with uses from before the reset."
        );
    } else {
        println!(
            "The setting did not change. A bdm screen that is open since the collection was on \
             measures today again until you close it."
        );
    }
    Ok(())
}

/// Asks a yes or no question on the terminal. Without a terminal, gives an
/// error that asks for `--yes`.
fn confirm(question: &str) -> anyhow::Result<bool> {
    let stdin = std::io::stdin();
    if !stdin.is_terminal() {
        bail!(
            "stdin is not a terminal, so bdm cannot ask. Give --yes to remove without a question"
        );
    }
    print(&format!("{question} [y/N] "))?;
    let mut answer = String::new();
    stdin
        .read_line(&mut answer)
        .context("cannot read the answer")?;
    Ok(is_yes(&answer))
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use beadmux_core::config::UsageConfig;
    use beadmux_core::usage::Recorder;
    use chrono::{DateTime, FixedOffset};
    use serde_json::{Value, json};

    use super::*;

    const TODAY: &str = "2026-12-30";
    const ON: UsageConfig = UsageConfig { enabled: true };

    fn day(text: &str) -> NaiveDate {
        text.parse().expect("a day")
    }

    struct World {
        _dir: tempfile::TempDir,
        paths: Paths,
        now: Arc<Mutex<DateTime<FixedOffset>>>,
    }

    impl World {
        fn new() -> Self {
            let dir = tempfile::tempdir().expect("temporary directory");
            let paths = Paths::new(dir.path().join("config"), dir.path().join("data"));
            let now = Arc::new(Mutex::new(DateTime::UNIX_EPOCH.fixed_offset()));
            Self {
                _dir: dir,
                paths,
                now,
            }
        }

        /// A new process at noon of `day`, that counts `features`.
        fn run(&self, day: &str, features: &[Feature]) {
            self.run_at(&format!("{day}T12:00:00+02:00"), features);
        }

        fn run_at(&self, time: &str, features: &[Feature]) {
            *self.now.lock().expect("clock") = time.parse().expect("a time");
            let now = Arc::clone(&self.now);
            let clock = move || *now.lock().expect("clock");
            let recorder = Recorder::with_clock(&self.paths, &ON, clock);
            for feature in features {
                recorder.record(*feature);
            }
            // A child process of another test can hold a copy of a released
            // lock for a short time.
            let begin = Instant::now();
            while !recorder.flush() {
                assert!(begin.elapsed() < Duration::from_secs(60), "no free lock");
            }
        }

        /// Changes the file as another version of `bdm` writes it.
        fn change(&self, change: impl Fn(&str, &mut serde_json::Map<String, Value>)) {
            let file = self.paths.usage_dir().join("usage.json");
            let text = std::fs::read(&file).expect("a usage file");
            let mut data: Value = serde_json::from_slice(&text).expect("JSON");
            for (day, counts) in data["days"].as_object_mut().expect("days") {
                change(day, counts.as_object_mut().expect("counts"));
            }
            std::fs::write(&file, data.to_string()).expect("write");
        }

        fn text(&self, days: u64, unused: bool, collection: Collection) -> String {
            // A new store, as after a restart.
            let data = UsageStore::new(&self.paths).load().expect("usage data");
            Report {
                data: data.as_ref(),
                collection,
                config_file: Path::new("/c/config.toml"),
                today: day(TODAY),
                days,
                unused,
            }
            .text()
        }

        fn report(&self, days: u64) -> String {
            self.text(days, false, Collection::On)
        }
    }

    /// The names of the table, from the first row to the last row.
    fn names(text: &str) -> Vec<&str> {
        let rows = text.lines().skip_while(|line| !line.starts_with("FEATURE"));
        let rows = rows.skip(1).take_while(|line| !line.is_empty());
        rows.map(|row| row.split("  ").next().expect("a name"))
            .collect()
    }

    /// The columns of `feature` in the table.
    fn row(text: &str, feature: Feature) -> Option<Vec<&str>> {
        let start = format!("{}  ", feature.name());
        let line = text.lines().find(|line| line.starts_with(&start))?;
        let cells = line.split("  ").map(str::trim);
        Some(cells.skip(1).filter(|cell| !cell.is_empty()).collect())
    }

    /// Ten uses on one day, three uses on three days, and an unmeasured
    /// feature. Three days are measured.
    fn controlled() -> World {
        let world = World::new();
        world.run("2026-12-20", &[Feature::TreeSort]);
        world.run("2026-12-25", &[Feature::TreeSort]);
        world.run(
            TODAY,
            &[&[Feature::TreeSort][..], &[Feature::BeadClaim; 10]].concat(),
        );
        world.change(|day, counts| {
            counts.remove("machine.slots");
            if day != TODAY {
                counts.remove("queue.list");
            }
        });
        world
    }

    #[test]
    fn the_report_tells_a_zero_from_rare_and_regular_use_and_from_no_measurement() {
        let text = controlled().report(30);
        assert!(
            text.starts_with(
                "Usage from 2026-12-01 to 2026-12-30 (30 days)\n\
                 Collection: on\n\
                 Measured: 3 of 30 days, 2026-12-20 to 2026-12-30\n\
                 Not measured: 27 days, 2026-12-01 to 2026-12-19, 2026-12-21 to 2026-12-24, \
                 2026-12-26 to 2026-12-29\n"
            ),
            "{text}"
        );
        let claim = row(&text, Feature::BeadClaim).expect("a row");
        assert_eq!(claim, ["1 of 3 days", "10", TODAY]);
        let sort = row(&text, Feature::TreeSort).expect("a row");
        assert_eq!(sort, ["3 of 3 days", "3", TODAY]);
        let zero = row(&text, Feature::BeadClose).expect("a row");
        assert_eq!(zero, ["0 of 3 days", "0", "-"]);
        // A feature of a newer bdm.
        let new = row(&text, Feature::QueueList).expect("a row");
        assert_eq!(new, ["0 of 1 day", "0", "-"]);
        assert!(text.contains("\nFeatures with less than 3 days of measurement: 1. "));
        // No row and no zero for an unmeasured feature.
        assert_eq!(row(&text, Feature::MachineSlots), None);
        let unknown = text.split("\nNot measured in this period").nth(1);
        let unknown = unknown.expect("the unmeasured features");
        assert!(unknown.contains("\n- Show the agent slots\n"), "{text}");
        assert_eq!(names(&text).len(), Feature::ALL.len() - 1);
        for passive in PASSIVE {
            let line = format!("\n- {}. {}\n", passive.name, passive.reason);
            assert!(unknown.contains(&line), "{line}");
        }
    }

    #[test]
    fn the_order_is_active_days_then_uses_then_name() {
        let world = controlled();
        world.run(TODAY, &[Feature::BeadPick, Feature::BeadCopyId]);
        let text = world.report(30);
        let names = names(&text);
        let used = names.len() - 4;
        assert!(names[..used].is_sorted(), "{names:?}");
        let last = [
            Feature::BeadCopyId,
            Feature::BeadPick,
            Feature::BeadClaim,
            Feature::TreeSort,
        ];
        assert_eq!(names[used..], last.map(Feature::name));
    }

    #[test]
    fn a_condition_shows_next_to_the_feature() {
        let text = controlled().report(30);
        let condition = |feature: Feature| {
            let row = row(&text, feature).expect("a row");
            let mark = *row.last().expect("a note");
            assert!(mark.starts_with('['), "{row:?}");
            let line = text.lines().find(|line| line.starts_with(mark));
            line.expect("the condition")
                .split_once(' ')
                .expect("text")
                .1
        };
        assert_eq!(
            condition(Feature::AgentStart),
            "Only when tmux is installed."
        );
        assert_eq!(
            condition(Feature::SessionStop),
            "Only when tmux is installed."
        );
        assert_eq!(
            condition(Feature::HistoryOpen),
            "Only when history.enabled is true."
        );
        assert!(text.contains("a zero can also mean that the feature was not available"));
    }

    #[test]
    fn the_period_has_today_and_the_days_before_it() {
        let world = World::new();
        world.run_at("2026-12-23T23:59:59+02:00", &[Feature::BeadClaim]);
        world.run_at("2026-12-24T00:00:00+02:00", &[Feature::BeadClaim]);
        world.run_at("2026-12-30T23:59:59+02:00", &[Feature::BeadClaim]);
        // A clock that was wrong.
        world.run("2026-12-31", &[Feature::BeadClaim]);
        let uses = |days| {
            let text = world.report(days);
            let cells = row(&text, Feature::BeadClaim).expect("a row");
            (cells[0].to_owned(), cells[1].to_owned())
        };
        let expected = |days: &str, uses: &str| (days.to_owned(), uses.to_owned());
        assert_eq!(uses(1), expected("1 of 1 day", "1"));
        assert_eq!(uses(6), expected("1 of 1 day", "1"));
        assert_eq!(uses(7), expected("2 of 2 days", "2"));
        assert_eq!(uses(8), expected("3 of 3 days", "3"));
        assert_eq!(uses(KEPT_DAYS as u64), expected("3 of 3 days", "3"));
        let today = world.report(1);
        assert!(today.starts_with("Usage from 2026-12-30 to 2026-12-30 (1 day)\n"));
        assert!(today.contains("\nMeasured: 1 of 1 day, 2026-12-30\n"));
        assert!(!today.contains("\nNot measured: "), "{today}");
    }

    #[test]
    fn unused_lists_only_measured_zeros() {
        let world = controlled();
        let text = world.text(30, true, Collection::On);
        let names = names(&text);
        assert_eq!(names.len(), Feature::ALL.len() - 3);
        for feature in [Feature::BeadClaim, Feature::TreeSort, Feature::MachineSlots] {
            assert!(!names.contains(&feature.name()), "{text}");
        }
        assert_eq!(row(&text, Feature::BeadClose), Some(vec!["3 days"]));
        assert_eq!(row(&text, Feature::QueueList), Some(vec!["1 day"]));
        let all = Feature::ALL.len();
        let summary = format!("\n{} of {} measured features", all - 3, all - 1);
        assert!(text.contains(&summary), "{text}");
        assert!(text.ends_with(
            "\n1 feature without a measurement in this period: see `bdm usage --days 30`.\n"
        ));

        // Each measured feature has a use.
        world.run(TODAY, Feature::ALL);
        let text = world.text(1, true, Collection::On);
        assert!(text.contains(&format!("\n0 of {all} measured features")));
        assert!(!text.contains("FEATURE"), "{text}");
    }

    #[test]
    fn without_a_measured_day_no_feature_has_a_zero() {
        let world = World::new();
        for unused in [false, true] {
            let text = world.text(30, unused, Collection::Off);
            assert_eq!(
                text,
                "Usage from 2026-12-01 to 2026-12-30 (30 days)\n\
                 Collection: off. To turn it on, set usage.enabled = true in /c/config.toml\n\
                 There is no usage data, so the use of each feature is unknown.\n"
            );
        }
        // The data is older than the period.
        world.run("2026-11-10", &[Feature::BeadClaim]);
        world.run("2026-11-20", &[]);
        for unused in [false, true] {
            let text = world.text(30, unused, Collection::Off);
            assert!(
                text.ends_with(
                    "\nbdm measured no day of this period, so the use of each feature is unknown.\n\
                     The data has 2 measured days, 2026-11-10 to 2026-11-20.\n\
                     The last one is in `bdm usage --days 41`.\n"
                ),
                "{text}"
            );
        }
        let text = world.text(41, false, Collection::Off);
        assert!(
            text.contains("\nMeasured: 1 of 41 days, 2026-11-20\n"),
            "{text}"
        );
        // Too old for each period, and in the future.
        for only in ["2025-12-29", "2027-01-05"] {
            let world = World::new();
            world.run(only, &[]);
            let text = world.report(366);
            assert!(text.ends_with(&format!("\nThe data has 1 measured day, {only}.\n")));
        }
    }

    #[test]
    fn an_error_of_the_configuration_does_not_hide_the_data() {
        let world = controlled();
        let text = world.text(30, false, Collection::Unknown("a bad\nline".to_owned()));
        assert!(text.contains("\nCollection: unknown. a bad"), "{text}");
        assert!(row(&text, Feature::BeadClaim).is_some());
    }

    #[test]
    fn a_long_list_of_gaps_is_short() {
        let period = day("2026-12-01")..=day("2026-12-30");
        let odd = period.start().iter_days().step_by(2).take(15);
        let text = gaps(&odd.collect::<Vec<_>>(), &period);
        assert!(
            text.starts_with(
                "Not measured: 15 days, 2026-12-22, 2026-12-24, 2026-12-26, 2026-12-28, \
                 2026-12-30, and 10 earlier gaps\n"
            ),
            "{text}"
        );
    }

    #[test]
    fn the_table_fits_a_normal_terminal() {
        let world = World::new();
        world.run(TODAY, Feature::ALL);
        world.change(|_, counts| {
            counts.insert("tree.filter".to_owned(), json!(99_999));
        });
        for unused in [false, true] {
            let text = world.text(KEPT_DAYS as u64, unused, Collection::On);
            let table = text.lines().skip_while(|line| !line.starts_with("FEATURE"));
            for line in table.take_while(|line| !line.is_empty()) {
                assert!(line.chars().count() <= 100, "{line}");
            }
        }
    }
}
