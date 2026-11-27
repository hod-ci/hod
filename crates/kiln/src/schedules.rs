//! `kiln schedules`: a server's schedules (docs/design/scheduling.md,
//! ADR-0017). Schedules live on the server, not in the pipeline; the
//! project comes from `--project` or the checkout.

use std::process::ExitCode;
use std::time::Duration;

use clap::{Args, Subcommand};
use clap_complete::engine::ArgValueCandidates;
use kiln_api::{CreateSchedule, Fire, FireList, Overlap, Schedule, ScheduleList, UpdateSchedule};
use time::OffsetDateTime;

use crate::Result;
use crate::api::{Api, ServerArgs};
use crate::context;
use crate::output::OutputArg;
use crate::output::{duration, table};
use crate::runner_tokens::parse_duration;

/// `kiln schedules`.
#[derive(Subcommand)]
pub(crate) enum SchedulesCmd {
    /// List schedules: when each fires next and what its last fire did
    List(ListArgs),
    /// Show one schedule
    View(NameArgs),
    /// Create a schedule; every pipeline runs on its project's schedules
    #[command(after_help = "Examples:
  kiln schedules create nightly --cron '0 3 * * *'
  kiln schedules create nightly --cron 'H 3 * * 1-5' --timezone Europe/Berlin
  kiln schedules create release-check --cron @daily --branch release/1.x --only-if-changed

H in a field is one value hashed from the schedule, the same every time:
'H 3 * * *' fires at one fixed minute past 3, so schedules spread out.")]
    Create(CreateArgs),
    /// Change a schedule; flags not given stay as they are
    Edit(EditArgs),
    /// Delete a schedule; its runs stay
    Delete(NameArgs),
    /// Stop a schedule firing until it is resumed
    Pause(NameArgs),
    /// Resume a paused schedule from its next slot; missed slots don't run
    Resume(NameArgs),
    /// Run a schedule now, paused or not
    Run(NameArgs),
    /// A schedule's fires, newest first: skipped and failed slots too
    History(HistoryArgs),
}

/// The project flag.
#[derive(Args)]
pub(crate) struct ProjectArg {
    /// The project [default: this checkout's project]
    #[arg(long, add = ArgValueCandidates::new(crate::complete::projects))]
    project: Option<String>,
}

/// A schedule by name.
#[derive(Args)]
pub(crate) struct NameArgs {
    /// The schedule's name
    #[arg(add = ArgValueCandidates::new(crate::complete::schedules))]
    name: String,
    #[command(flatten)]
    project: ProjectArg,
    #[command(flatten)]
    output: OutputArg,
}

/// `kiln schedules list`.
#[derive(Args)]
pub(crate) struct ListArgs {
    /// Only this project's schedules [default: this checkout's project]
    #[arg(
        long,
        conflicts_with = "all",
        add = ArgValueCandidates::new(crate::complete::projects)
    )]
    project: Option<String>,
    /// The whole org's schedules, not only this checkout's project
    #[arg(long)]
    all: bool,
    #[command(flatten)]
    output: OutputArg,
}

/// `kiln schedules create`.
#[derive(Args)]
pub(crate) struct CreateArgs {
    /// Its name: event.name and KILN_SCHEDULE in its runs
    name: String,
    /// When it fires: five fields (minute hour day-of-month month
    /// day-of-week), H for a hashed value, or @hourly, @daily, @weekly,
    /// @monthly, @yearly
    #[arg(long)]
    cron: String,
    /// The IANA time zone the cron is read in
    #[arg(long, default_value = "UTC")]
    timezone: String,
    /// The branch it runs [default: the repository's default branch]
    #[arg(long)]
    branch: Option<String>,
    /// What a run does while the previous one still runs
    #[arg(long, value_parser = parse_overlap, default_value = "skip")]
    overlap: Overlap,
    /// How late a slot may still fire after the server was down: 1m to 7d
    #[arg(long, value_parser = parse_duration, default_value = "1h")]
    catch_up: Duration,
    /// Skip a slot when the branch hasn't moved since the last run
    #[arg(long)]
    only_if_changed: bool,
    #[command(flatten)]
    project: ProjectArg,
    #[command(flatten)]
    output: OutputArg,
}

/// `kiln schedules edit`.
#[derive(Args)]
pub(crate) struct EditArgs {
    /// The schedule's name
    #[arg(add = ArgValueCandidates::new(crate::complete::schedules))]
    name: String,
    /// When it fires
    #[arg(long)]
    cron: Option<String>,
    /// The IANA time zone
    #[arg(long)]
    timezone: Option<String>,
    /// The branch; "" for the repository's default branch
    #[arg(long)]
    branch: Option<String>,
    /// What a run does while the previous one still runs
    #[arg(long, value_parser = parse_overlap)]
    overlap: Option<Overlap>,
    /// How late a slot may still fire
    #[arg(long, value_parser = parse_duration)]
    catch_up: Option<Duration>,
    /// Skip a slot when the branch hasn't moved
    #[arg(long, value_name = "BOOL")]
    only_if_changed: Option<bool>,
    #[command(flatten)]
    project: ProjectArg,
    #[command(flatten)]
    output: OutputArg,
}

/// `kiln schedules history`.
#[derive(Args)]
pub(crate) struct HistoryArgs {
    /// The schedule's name
    #[arg(add = ArgValueCandidates::new(crate::complete::schedules))]
    name: String,
    /// How many fires to show, newest first
    #[arg(long, default_value_t = 20)]
    limit: u32,
    #[command(flatten)]
    project: ProjectArg,
    #[command(flatten)]
    output: OutputArg,
}

fn parse_overlap(s: &str) -> std::result::Result<Overlap, String> {
    s.parse().map_err(|_| {
        let all: Vec<&str> = Overlap::ALL.iter().map(|o| o.as_str()).collect();
        format!("{s:?}: want one of {}", all.join(", "))
    })
}

/// Runs `kiln schedules`.
pub(crate) fn run(cmd: SchedulesCmd, server: &ServerArgs) -> Result<ExitCode> {
    let api = Api::new(server)?;
    let org = api.org()?;
    let now = OffsetDateTime::now_utc();
    match cmd {
        SchedulesCmd::List(a) => {
            let project = if a.all {
                None
            } else {
                context::project(&api, &org, a.project.as_deref())?
            };
            let mut req = api.get(&format!("/orgs/{org}/schedules"));
            if let Some(p) = &project {
                req = req.query(&[("project", p)]);
            }
            let list: ScheduleList = api.send(req)?;
            a.output
                .print(&list, || show_list(&list.schedules, project.is_none(), now))?;
        }
        SchedulesCmd::View(a) => {
            let path = path(&api, &org, &a.project, Some(&a.name))?;
            let s: Schedule = api.send(api.get(&path))?;
            a.output.print(&s, || show(&s, now))?;
        }
        SchedulesCmd::Create(a) => {
            let path = path(&api, &org, &a.project, None)?;
            let s: Schedule = api.send(api.post(&path).json(&CreateSchedule {
                name: a.name,
                cron: a.cron,
                timezone: a.timezone,
                branch: a.branch.unwrap_or_default(),
                overlap: a.overlap,
                catch_up: a.catch_up.as_secs(),
                only_if_changed: a.only_if_changed,
            }))?;
            warn(&s);
            a.output.print(&s, || show(&s, now))?;
        }
        SchedulesCmd::Edit(a) => {
            let path = path(&api, &org, &a.project, Some(&a.name))?;
            let s: Schedule = api.send(api.patch(&path).json(&UpdateSchedule {
                cron: a.cron,
                timezone: a.timezone,
                branch: a.branch,
                overlap: a.overlap,
                catch_up: a.catch_up.map(|d| d.as_secs()),
                only_if_changed: a.only_if_changed,
            }))?;
            warn(&s);
            a.output.print(&s, || show(&s, now))?;
        }
        SchedulesCmd::Delete(a) => {
            let path = path(&api, &org, &a.project, Some(&a.name))?;
            api.request(api.delete(&path))?;
            eprintln!("deleted schedule {}", a.name);
        }
        SchedulesCmd::Pause(a) => set_paused(&api, &org, a, "pause", now)?,
        SchedulesCmd::Resume(a) => set_paused(&api, &org, a, "resume", now)?,
        SchedulesCmd::Run(a) => {
            let path = path(&api, &org, &a.project, Some(&a.name))?;
            let f: Fire = api.send(api.post(&format!("{path}/run")))?;
            a.output.print(&f, || {
                format!(
                    "schedule {} fires now; its run starts in the background\n  kiln schedules history {} shows it\n",
                    a.name, a.name
                )
            })?;
        }
        SchedulesCmd::History(a) => {
            let path = path(&api, &org, &a.project, Some(&a.name))?;
            let list: FireList = api.send(api.get(&format!("{path}/fires?limit={}", a.limit)))?;
            a.output.print(&list, || show_fires(&list.fires, now))?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn set_paused(api: &Api, org: &str, a: NameArgs, verb: &str, now: OffsetDateTime) -> Result<()> {
    let path = path(api, org, &a.project, Some(&a.name))?;
    let s: Schedule = api.send(api.post(&format!("{path}/{verb}")))?;
    a.output.print(&s, || show(&s, now))
}

/// The API path of the project's schedules, or of one.
fn path(api: &Api, org: &str, project: &ProjectArg, name: Option<&str>) -> Result<String> {
    let project = context::project(api, org, project.project.as_deref())?
        .ok_or_else(|| anyhow::anyhow!("not in a git checkout: pass --project"))?;
    Ok(match name {
        Some(n) => format!("/orgs/{org}/projects/{project}/schedules/{n}"),
        None => format!("/orgs/{org}/projects/{project}/schedules"),
    })
}

/// Prints what the server found that may stop the schedule's runs.
fn warn(s: &Schedule) {
    for w in &s.warnings {
        eprintln!("warning: {w}");
    }
}

/// When a time is, from `now`: `in 3h05m`, `2m00s ago`.
fn when(t: OffsetDateTime, now: OffsetDateTime) -> String {
    // The server's clock and this one's differ a little.
    if (t - now).abs() < time::Duration::SECOND {
        return "just now".into();
    }
    if t >= now {
        format!("in {}", duration(t - now))
    } else {
        format!("{} ago", duration(now - t))
    }
}

/// A fire in a few words: its run, or its status and reason.
fn outcome(f: &Fire) -> String {
    match (&f.run, f.reason.is_empty()) {
        (Some(run), _) => run.clone(),
        (None, true) => f.status.to_string(),
        (None, false) => format!("{}: {}", f.status, f.reason),
    }
}

fn cron(s: &Schedule) -> String {
    if s.timezone == "UTC" {
        s.cron.clone()
    } else {
        format!("{} ({})", s.cron, s.timezone)
    }
}

fn show_list(schedules: &[Schedule], with_project: bool, now: OffsetDateTime) -> String {
    if schedules.is_empty() {
        return "no schedules\n".into();
    }
    let rows: Vec<[String; 5]> = schedules
        .iter()
        .map(|s| {
            [
                if with_project {
                    format!("{}/{}", s.project, s.name)
                } else {
                    s.name.clone()
                },
                cron(s),
                if s.branch.is_empty() {
                    "(default)".into()
                } else {
                    s.branch.clone()
                },
                match (s.paused_at, s.next.first()) {
                    (Some(_), _) => "paused".into(),
                    (None, Some(t)) => when(*t, now),
                    (None, None) => "never".into(),
                },
                s.last_fire.as_ref().map_or_else(
                    || "-".into(),
                    |f| format!("{} ({})", outcome(f), when(f.scheduled_for, now)),
                ),
            ]
        })
        .collect();
    table(["SCHEDULE", "CRON", "BRANCH", "NEXT", "LAST"], &rows)
}

fn show(s: &Schedule, now: OffsetDateTime) -> String {
    let fmt = |t: OffsetDateTime| {
        let u = t.to_offset(time::UtcOffset::UTC);
        format!(
            "{}-{:02}-{:02} {:02}:{:02} UTC ({})",
            u.year(),
            u8::from(u.month()),
            u.day(),
            u.hour(),
            u.minute(),
            when(t, now)
        )
    };
    let mut out = format!("schedule {}/{}\n", s.project, s.name);
    let mut line = |k: &str, v: String| out.push_str(&format!("  {k:<16}{v}\n"));
    line("cron", cron(s));
    line(
        "branch",
        if s.branch.is_empty() {
            "the default branch".into()
        } else {
            s.branch.clone()
        },
    );
    line("overlap", s.overlap.to_string());
    line(
        "catch up",
        crate::output::duration(time::Duration::seconds(
            i64::try_from(s.catch_up).unwrap_or(i64::MAX),
        )),
    );
    line(
        "only if changed",
        if s.only_if_changed { "yes" } else { "no" }.into(),
    );
    match s.paused_at {
        Some(p) => line("paused", fmt(p)),
        None => {
            for (i, t) in s.next.iter().enumerate() {
                line(if i == 0 { "next" } else { "" }, fmt(*t));
            }
        }
    }
    if let Some(f) = &s.last_fire {
        line(
            "last",
            format!("{} ({})", outcome(f), when(f.scheduled_for, now)),
        );
    }
    out
}

fn show_fires(fires: &[Fire], now: OffsetDateTime) -> String {
    if fires.is_empty() {
        return "no fires yet\n".into();
    }
    let rows: Vec<[String; 3]> = fires
        .iter()
        .map(|f| {
            [
                format!(
                    "{}{}",
                    when(f.scheduled_for, now),
                    if f.manual { " (run now)" } else { "" }
                ),
                f.status.to_string(),
                match (&f.run, f.reason.is_empty()) {
                    (Some(run), _) => run.clone(),
                    (None, true) => "-".into(),
                    (None, false) => f.reason.clone(),
                },
            ]
        })
        .collect();
    table(["SLOT", "STATUS", "RUN OR REASON"], &rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiln_api::FireStatus;

    fn at(mins: i64) -> OffsetDateTime {
        OffsetDateTime::UNIX_EPOCH + time::Duration::days(1) + time::Duration::minutes(mins)
    }

    fn schedule(name: &str, paused: bool, last: Option<Fire>) -> Schedule {
        Schedule {
            project: "app".into(),
            name: name.into(),
            cron: "H 3 * * *".into(),
            timezone: "Europe/Berlin".into(),
            branch: String::new(),
            overlap: Overlap::Skip,
            catch_up: 3600,
            only_if_changed: false,
            paused_at: paused.then(|| at(-5)),
            next: if paused {
                vec![]
            } else {
                vec![at(65), at(65 + 1440)]
            },
            last_fire: last,
            created_by: "admin".into(),
            created_at: at(-100),
            warnings: vec![],
        }
    }

    fn fire(mins: i64, status: FireStatus, run: Option<&str>, reason: &str) -> Fire {
        Fire {
            id: "f".into(),
            scheduled_for: at(mins),
            manual: false,
            status,
            reason: reason.into(),
            run: run.map(String::from),
            attempts: 1,
            finished_at: None,
        }
    }

    #[test]
    fn list_table() {
        let now = at(0);
        let list = [
            schedule(
                "nightly",
                false,
                Some(fire(-60, FireStatus::Done, Some("app#3"), "")),
            ),
            schedule("weekly", true, None),
        ];
        insta::assert_snapshot!(show_list(&list, false, now), @"
        SCHEDULE  CRON                       BRANCH     NEXT      LAST
        nightly   H 3 * * * (Europe/Berlin)  (default)  in 1h05m  app#3 (1h00m ago)
        weekly    H 3 * * * (Europe/Berlin)  (default)  paused    -
        ");
        assert_eq!(show_list(&[], true, now), "no schedules\n");
    }

    #[test]
    fn history_table() {
        let now = at(0);
        let mut manual = fire(-1, FireStatus::Pending, None, "");
        manual.manual = true;
        let fires = [
            manual,
            fire(
                -60,
                FireStatus::Skipped,
                None,
                "refs/heads/main is still at abc1234, as for the last run",
            ),
            fire(-1500, FireStatus::Done, Some("app#2"), ""),
        ];
        insta::assert_snapshot!(show_fires(&fires, now), @"
        SLOT                 STATUS   RUN OR REASON
        1m00s ago (run now)  pending  -
        1h00m ago            skipped  refs/heads/main is still at abc1234, as for the last run
        1d ago               done     app#2
        ");
    }
}
