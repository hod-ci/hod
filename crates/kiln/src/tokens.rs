//! `kiln token`: personal tokens (design/auth.md, section 6). `create`
//! gets one through the browser, as `kiln login` does, and prints it, for
//! scripts and other machines; `list` and `revoke` manage them.

use std::process::ExitCode;

use clap::Subcommand;
use kiln_api::{PersonalToken, PersonalTokenList};
use time::OffsetDateTime;

use crate::Result;
use crate::api::{Api, ServerArgs};
use crate::login::AskArgs;
use crate::output::{OutputArg, duration, table};

#[derive(Subcommand)]
pub(crate) enum TokenCmd {
    /// Get a personal token through the browser and print it, once
    #[command(after_help = "Examples:
  kiln token create --role run --days 7 > token.txt
  kiln token create --name deploy-bot --role read")]
    Create {
        /// What it is for [default: kiln token on <this machine>]
        #[arg(long)]
        name: Option<String>,
        #[command(flatten)]
        ask: AskArgs,
    },
    /// List your personal tokens in the org, without their secrets
    List {
        /// Everyone's tokens in the org (owners only)
        #[arg(long)]
        all: bool,
        #[command(flatten)]
        output: OutputArg,
    },
    /// Revoke a personal token: it stops working at once
    Revoke {
        /// The token's ID, from `kiln token list`
        id: String,
    },
}

/// Creates, lists or revokes personal tokens.
pub(crate) fn run(cmd: TokenCmd, server: &ServerArgs) -> Result<ExitCode> {
    match cmd {
        TokenCmd::Create { name, ask } => {
            let target = server.resolve_without_token()?;
            let made = match name {
                Some(n) => crate::login::browser_token_named(&target, &ask, &n)?,
                None => crate::login::browser_token(&target, &ask, "kiln token on")?,
            };
            eprintln!(
                "created token {} ({}) in org {}, expiring {}; it is shown only once:",
                made.info.id,
                made.info.role.as_str(),
                made.info.org,
                made.info.expires_at.date()
            );
            println!("{}", made.token);
        }
        TokenCmd::List { all, output } => {
            let api = Api::new(server)?;
            let org = api.org()?;
            let q = if all { "?all=true" } else { "" };
            let list: PersonalTokenList = api.send(api.get(&format!("/orgs/{org}/tokens{q}")))?;
            output.print(&list, || show(&list.tokens, all, OffsetDateTime::now_utc()))?;
        }
        TokenCmd::Revoke { id } => {
            let api = Api::new(server)?;
            let org = api.org()?;
            api.request(api.delete(&format!("/orgs/{org}/tokens/{id}")))?;
            eprintln!("revoked token {id}");
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn show(tokens: &[PersonalToken], all: bool, now: OffsetDateTime) -> String {
    if tokens.is_empty() {
        return "no personal tokens\n".into();
    }
    let rows: Vec<[String; 6]> = tokens
        .iter()
        .map(|t| {
            [
                t.id.clone(),
                t.name.clone(),
                if all {
                    t.user_name.clone()
                } else {
                    "you".into()
                },
                t.role.as_str().into(),
                if t.expires_at <= now {
                    "expired".into()
                } else {
                    format!("in {}", duration(t.expires_at - now))
                },
                match t.last_used_at {
                    Some(u) => format!("{} ago", duration(now - u)),
                    None => "never".into(),
                },
            ]
        })
        .collect();
    table(
        ["ID", "NAME", "USER", "ROLE", "EXPIRES", "LAST USED"],
        &rows,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // Snapshots record today's output, not a promise (design/testing.md,
    // section 2).
    #[test]
    fn tokens_table() {
        let now = OffsetDateTime::UNIX_EPOCH + time::Duration::days(100);
        let t = |id: &str, expires_days: i64, used: Option<i64>| PersonalToken {
            id: id.into(),
            org: "acme".into(),
            name: format!("kiln on {id}"),
            role: kiln_api::TokenRole::Run,
            user: "u".into(),
            user_name: "olive".into(),
            created_at: now - time::Duration::days(1),
            expires_at: now + time::Duration::days(expires_days),
            last_used_at: used.map(|m| now - time::Duration::minutes(m)),
        };
        let tokens = [t("a", 29, Some(3)), t("b", -1, None)];
        insta::assert_snapshot!(show(&tokens, true, now), @"
        ID  NAME       USER   ROLE  EXPIRES  LAST USED
        a   kiln on a  olive  run   in 29d   3m00s ago
        b   kiln on b  olive  run   expired  never
        ");
        assert_eq!(show(&[], false, now), "no personal tokens\n");
    }
}
