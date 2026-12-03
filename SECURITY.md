# Security policy

## Reporting a vulnerability

Please don't open a public issue. Report it privately, in one of two ways:

- **GitHub:** the [Report a vulnerability](https://github.com/hod-ci/hod/security/advisories/new) button on the Security tab.
- **Email:** security@hod.sh, if you don't have a GitHub account.

Tell us the Hod version or commit, how to reproduce the problem, and what an attacker could do with it.

## What happens next

- We acknowledge your report within 3 working days.
- We fix it and publish a GitHub Security Advisory, with a CVE, within 90 days. If a fix needs longer, we agree a date with you.
- We credit you in the advisory, unless you'd rather not be named.

Hod has no bug bounty.

## Supported versions

Until 1.0, only the latest release and `main` get security fixes.

## Scope

In scope:

- `hod-server`, `hod-runner` and the `hod` CLI.
- The first-party components in `components/`.
- The project's sites: hod.sh, docs.hod.sh and registry.hod.sh.

Not in scope:

- A self-hosted Hod server's own setup. Report that to its admin.
- A job running code that its pipeline told it to run. Jobs run the repository's code by design; a way out of a job's limits (its container, secrets it wasn't granted, another job's caches) is in scope.

## Good faith

We won't take legal action over research that follows this policy. Test against a server you run yourself, don't touch other people's data, and give us time to fix the problem before you publish it.
