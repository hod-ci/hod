//! `hod runner tokens`: registration tokens for runners.

use std::process::ExitCode;
use std::time::Duration;

use clap::builder::{PossibleValuesParser, TypedValueParser};
use clap::{Args, Subcommand};
use hod_api::{CreateRunnerToken, RunnerToken, RunnerTokenList, RunnerTrust};
use time::OffsetDateTime;

use crate::Result;
use crate::api::{Api, ServerArgs};
use crate::output::OutputArg;
use crate::output::{duration, table};

/// `hod runner tokens`.
#[derive(Args)]
pub(crate) struct RunnerTokensArgs {
    #[command(subcommand)]
    cmd: RunnerTokensCmd,
}

#[derive(Subcommand)]
pub(crate) enum RunnerTokensCmd {
    /// Create a registration token and print its secret, once
    Create {
        /// The pool runners join with it
        #[arg(long, default_value = "default")]
        pool: String,
        /// Which runs its runners take: protected (the default branch and
        /// tags) or unprotected (pull requests, other branches). Keep the
        /// two kinds on separate machines
        #[arg(long, value_parser = trust_parser())]
        trust: RunnerTrust,
        /// It registers one runner only
        #[arg(long)]
        one_time: bool,
        /// How long it works, such as 30m, 12h or 7d [default: forever]
        #[arg(long, value_parser = parse_duration)]
        expires_in: Option<Duration>,
    },
    /// List registration tokens, without their secrets
    List {
        #[command(flatten)]
        output: OutputArg,
    },
    /// Delete a registration token; runners that used it keep running
    Revoke {
        /// The token's ID, from `hod runner tokens list`
        id: String,
    },
}

/// `protected` or `unprotected`, listed in `--help`.
fn trust_parser() -> impl TypedValueParser<Value = RunnerTrust> {
    PossibleValuesParser::new(RunnerTrust::ALL.iter().map(|t| t.as_str()))
        .try_map(|s| s.parse::<RunnerTrust>())
}

/// `30s`, `30m`, `12h` or `7d`.
pub(crate) fn parse_duration(s: &str) -> std::result::Result<Duration, String> {
    let bad = || format!("{s:?}: want a number and a unit, such as 30m, 12h or 7d");
    // The unit is the last character, which may not be one byte.
    let at = s.char_indices().last().map_or(0, |(i, _)| i);
    let (n, unit) = s.split_at(at);
    let n: u64 = n.parse().map_err(|_| bad())?;
    let per = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86400,
        _ => return Err(bad()),
    };
    let secs = n
        .checked_mul(per)
        .ok_or_else(|| format!("{s:?}: that is too long"))?;
    if secs == 0 {
        return Err(bad());
    }
    Ok(Duration::from_secs(secs))
}

/// Creates, lists or deletes registration tokens.
pub(crate) fn runner_tokens(args: RunnerTokensArgs, server: &ServerArgs) -> Result<ExitCode> {
    match args.cmd {
        RunnerTokensCmd::Create {
            pool,
            trust,
            one_time,
            expires_in,
        } => {
            let api = Api::new(server)?;
            let org = api.org()?;
            let t: RunnerToken = api.send(api.post(&format!("/orgs/{org}/runner-tokens")).json(
                &CreateRunnerToken {
                    pool,
                    trust,
                    one_time,
                    expires_in: expires_in.map(|d| d.as_secs()),
                },
            ))?;
            eprintln!(
                "created registration token {} for {} pool {}{}; it is shown only once:",
                t.id,
                t.trust,
                t.pool,
                if t.one_time { " (one runner)" } else { "" }
            );
            println!("{}", t.token.unwrap_or_default());
        }
        RunnerTokensCmd::List { output } => {
            let api = Api::new(server)?;
            let org = api.org()?;
            let list: RunnerTokenList = api.send(api.get(&format!("/orgs/{org}/runner-tokens")))?;
            output.print(&list, || {
                show_tokens(&list.tokens, OffsetDateTime::now_utc())
            })?;
        }
        RunnerTokensCmd::Revoke { id } => {
            let api = Api::new(server)?;
            let org = api.org()?;
            api.request(api.delete(&format!("/orgs/{org}/runner-tokens/{id}")))?;
            eprintln!("deleted registration token {id}");
        }
    }
    Ok(ExitCode::SUCCESS)
}

pub(crate) fn show_tokens(tokens: &[RunnerToken], now: OffsetDateTime) -> String {
    if tokens.is_empty() {
        return "no registration tokens\n".into();
    }
    let rows: Vec<[String; 6]> = tokens
        .iter()
        .map(|t| {
            let state = match (t.expires_at, t.one_time, t.used_at) {
                (Some(e), _, _) if e <= now => "expired".to_string(),
                (_, true, Some(_)) => "used".into(),
                (Some(e), _, _) => format!("expires in {}", duration(e - now)),
                (None, _, _) => "no expiry".into(),
            };
            let kind = match (t.configured, t.one_time) {
                (true, _) => "configured",
                (false, true) => "one-time",
                (false, false) => "reusable",
            };
            [
                t.id.clone(),
                t.pool.clone(),
                t.trust.to_string(),
                kind.into(),
                state,
                match t.used_at {
                    Some(u) => format!("{} ago", duration(now - u)),
                    None => "never".into(),
                },
            ]
        })
        .collect();
    table(["ID", "POOL", "TRUST", "KIND", "STATE", "LAST USED"], &rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Snapshots record today's output, not a promise (design/testing.md,
    // section 2): when a change to it is intended, accept the new snapshot.
    #[test]
    fn runner_tokens_table() {
        let now = OffsetDateTime::UNIX_EPOCH + time::Duration::days(10);
        let t =
            |id: &str, configured, one_time, expires: Option<i64>, used: Option<i64>| RunnerToken {
                id: id.into(),
                pool: "default".into(),
                trust: RunnerTrust::Protected,
                one_time,
                configured,
                expires_at: expires.map(|h| now + time::Duration::hours(h)),
                used_at: used.map(|m| now - time::Duration::minutes(m)),
                created_at: now - time::Duration::days(1),
                token: None,
            };
        let tokens = [
            t("a", true, false, None, Some(5)),
            t("b", false, true, Some(2), None),
            t("c", false, true, Some(2), Some(1)),
            t("d", false, false, Some(-1), None),
        ];
        insta::assert_snapshot!(show_tokens(&tokens, now), @"
        ID  POOL     TRUST      KIND        STATE             LAST USED
        a   default  protected  configured  no expiry         5m00s ago
        b   default  protected  one-time    expires in 2h00m  never
        c   default  protected  one-time    used              1m00s ago
        d   default  protected  reusable    expired           never
        ");
        assert_eq!(show_tokens(&[], now), "no registration tokens\n");
        assert_eq!(parse_duration("12h"), Ok(Duration::from_secs(43200)));
        assert_eq!(parse_duration("7d"), Ok(Duration::from_secs(604800)));
        assert!(parse_duration("0m").is_err() && parse_duration("5").is_err());
        for bad in [
            "",
            "d",
            "5µ",
            "µ",
            "99999999999999999d",
            "18446744073709551616s",
        ] {
            assert!(parse_duration(bad).is_err(), "{bad}");
        }
    }
}
