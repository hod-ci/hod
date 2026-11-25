//! `kiln webhooks deliveries`: the forge webhooks a server received, and
//! what came of each.

use std::process::ExitCode;

use clap::{Args, Subcommand};
use kiln_api::{Delivery, DeliveryList};
use time::OffsetDateTime;

use crate::Result;
use crate::api::{Api, ServerArgs};
use crate::output::OutputArg;
use crate::output::{duration, table};

/// `kiln webhooks`.
#[derive(Subcommand)]
pub(crate) enum WebhooksCmd {
    /// List the webhook deliveries the server received, and what each did
    Deliveries(DeliveriesArgs),
}

/// Runs `kiln webhooks`.
pub(crate) fn webhooks(cmd: WebhooksCmd, server: &ServerArgs) -> Result<ExitCode> {
    match cmd {
        WebhooksCmd::Deliveries(args) => deliveries(args, server),
    }
}

/// `kiln webhooks deliveries`.
#[derive(Args)]
pub(crate) struct DeliveriesArgs {
    /// How many deliveries to show, newest first
    #[arg(long, default_value_t = 20)]
    limit: u32,
    #[command(flatten)]
    output: OutputArg,
}

/// Lists recent webhook deliveries and what they did.
pub(crate) fn deliveries(args: DeliveriesArgs, server: &ServerArgs) -> Result<ExitCode> {
    let api = Api::new(server)?;
    let org = api.org()?;
    let list: DeliveryList = api.send(api.get(&format!(
        "/orgs/{org}/webhooks/deliveries?limit={}",
        args.limit
    )))?;
    args.output.print(&list, || {
        show_deliveries(&list.deliveries, OffsetDateTime::now_utc())
    })?;
    Ok(ExitCode::SUCCESS)
}

pub(crate) fn show_deliveries(deliveries: &[Delivery], now: OffsetDateTime) -> String {
    if deliveries.is_empty() {
        return "no webhook deliveries\n".into();
    }
    let rows: Vec<[String; 6]> = deliveries
        .iter()
        .map(|d| {
            let git_ref = d
                .git_ref
                .strip_prefix("refs/heads/")
                .or_else(|| d.git_ref.strip_prefix("refs/tags/"))
                .unwrap_or(&d.git_ref);
            let outcome = match (&d.run, d.reason.is_empty()) {
                (Some(run), _) => run.clone(),
                (None, false) => d.reason.clone(),
                (None, true) => "-".into(),
            };
            [
                format!("{} ago", duration(now - d.received_at)),
                d.event.clone(),
                if git_ref.is_empty() {
                    "-".into()
                } else {
                    git_ref.to_string()
                },
                d.sha[..d.sha.len().min(12)].to_string(),
                d.status.to_string(),
                outcome,
            ]
        })
        .collect();
    table(
        [
            "RECEIVED",
            "EVENT",
            "REF",
            "COMMIT",
            "STATUS",
            "RUN OR REASON",
        ],
        &rows,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deliveries_table() {
        let now = OffsetDateTime::UNIX_EPOCH + time::Duration::days(1);
        let d =
            |event: &str, git_ref: &str, status, run: Option<&str>, reason: &str, ago| Delivery {
                id: "x".into(),
                forge: "forgejo".into(),
                delivery_id: "y".into(),
                event: event.into(),
                git_ref: git_ref.into(),
                sha: if git_ref.is_empty() {
                    String::new()
                } else {
                    "0123456789abcdef".into()
                },
                status,
                reason: reason.into(),
                run: run.map(String::from),
                attempts: 1,
                received_at: now - time::Duration::seconds(ago),
                finished_at: None,
            };
        use kiln_api::DeliveryStatus as S;
        let list = [
            d("push", "refs/heads/main", S::Done, Some("kiln#14"), "", 5),
            d(
                "push",
                "refs/heads/docs",
                S::Ignored,
                None,
                "\"docs\" matches none of on.push.branches [\"main\"]",
                65,
            ),
            d("pull_request", "refs/pull/3/head", S::Pending, None, "", 70),
            d(
                "issues",
                "",
                S::Ignored,
                None,
                "issues events don't start runs",
                3700,
            ),
        ];
        insta::assert_snapshot!(show_deliveries(&list, now), @r#"
        RECEIVED   EVENT         REF               COMMIT        STATUS   RUN OR REASON
        5s ago     push          main              0123456789ab  done     kiln#14
        1m05s ago  push          docs              0123456789ab  ignored  "docs" matches none of on.push.branches ["main"]
        1m10s ago  pull_request  refs/pull/3/head  0123456789ab  pending  -
        1h01m ago  issues        -                               ignored  issues events don't start runs
        "#);
    }
}
