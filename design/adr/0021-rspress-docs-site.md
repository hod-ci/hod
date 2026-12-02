# 0021. The docs site is built with Rspress, from this repository

**Status:** Accepted · **Date:** 2026-11-30

## Context
Hod's user docs are loose Markdown files in `docs/`, next to the internal design docs, and there is no site. The plan is [design/docs-site.md](../docs-site.md). The research found:

- **Practice in 2026:**
  - the docs live in the repository;
  - reference is generated from the code and checked in CI;
  - examples are tested;
  - every page is readable by agents (`llms.txt`, a Markdown copy of each page).
- **Tools:**
  - **Docusaurus:** the safe default, with the best versioning.
  - **Starlight:** the lightest pages, but versioning and `llms.txt` come from plugins.
  - **Rspress 2:** versioning, local search and agent output all built in, maintained by the Rstack team.
  - **Blume:** the most agent features and generated OpenAPI pages, but one maintainer and a breaking 2.0 within months of launch.
  - **Hugo + Docsy:** the CNCF default, but weak on agent output.
- **Where projects keep their docs:**
  - CI and infrastructure projects shaped like Hod keep the code in one repository: Woodpecker, Concourse, Nomad, Dagger.
  - About half keep the docs there too (Woodpecker, Dagger, Grafana).
  - The others moved docs out for separate docs teams, docs-only contributors or translations. Hod has none of these.

## Decision
- **Rspress 2** builds the site.
- **The site lives in this repository, in `docs/`.** The internal docs move to a top-level `design/` (`design/adr/` for these records).
- **Generated reference is committed and checked:** the CLI and runner references from clap, the REST API from `api/openapi.json` (shown with Scalar), and a JSON Schema for pipeline files. That one is written by hand, since the protos describe the compiled IR and not the YAML's shorthands, and tests check it against the compiler's key lists.
- **The prose is CC-BY-4.0, and code samples are Apache-2.0.**
- **CI builds and checks the site.** It is served at `docs.hod.sh` by a Cloudflare Worker with static assets, deployed by hand with wrangler until Hod's own pipeline deploys it ([docs-site.md](../docs-site.md), "Hosting").

## Consequences
- A docs change and the code it describes land in one commit, and the existing up-to-date checks cover the generated pages.
- The docs add a second Node project next to `ui/`, with the same pnpm supply-chain settings and its own CI job.
- Rspress has no OpenAPI plugin. The API page embeds Scalar, so API operations aren't separate pages in the site's search. Agents read `openapi.json` directly.
- Moving the internal docs rewrites about 460 references once.
- Rspress has a smaller community than Docusaurus or Starlight. The content is plain Markdown and MDX, so moving to another tool is a small job if that ever matters.
