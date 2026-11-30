# Logs: rows, the terminal model and the viewer

How Kiln turns what a job prints into something people and agents can read: the terminal model on the server, the rows it produces, the API that serves them, and the log viewer in the web UI.

Built in UI phase 2 (2026-11-29); the viewer (section 8) in UI phase 4 (2026-11-30); the choices in section 11 were taken 2026-11-29. What exists today is the log hub from walking-skeleton phase 8: runners send raw bytes in chunks, the server keeps them in `log_chunks` and then one blob per attempt, and `GET …/log` and `…/log/stream` serve the bytes by offset ([rest-api.md](rest-api.md), section 5). This design keeps all of that and adds rows on top. It answers the "Logs" questions in [ui.md](ui.md), section 3.

Background: how Buildkite, GitHub Actions and GitLab render logs and where they fail (sources at the end), and [ai-agents.md](../research/ai-agents.md) on why agents need addressable rows.

---

## Summary

1. **The server interprets the terminal output, once.** A terminal model in the log hub, in Rust, turns raw bytes into **rows** as chunks arrive. Browsers, the API, agents and search all see the same rows.
2. **A log is not a screen.** The model is a growing list of rows with a small **live area** at the bottom, where `\r` and cursor movement can still rewrite text. Rows above it are final.
3. **A row gets its line number when it becomes final, and keeps it forever.** `#L142` means the same line in the UI, the API, the CLI and a triage citation. Rows are stored, never recomputed.
4. **Raw bytes stay.** `kiln logs` in a terminal and "download raw" get exactly what the program printed.
5. **The same pass builds the rest:** a summary for the minimap, a search index, and an index from row numbers to storage positions.
6. **The viewer is simple because the server did the hard part.** React for the frame, and a small hand-written log body that reuses about 100 row elements and sets their text with `textContent`. Never `innerHTML`.
7. **Everything has a cap.** Logs are untrusted input; hostile output can't use unbounded memory, crash the log hub, or run code in a viewer's browser.

---

## 1. What programs print

Logs are terminal output. What a CI log has to handle, roughly in order of how often it shows up:

| Case | Examples | Handling |
|---|---|---|
| Colours and styles | SGR: 16, 256 and 24-bit colour; bold, dim, italic, underline, inverse, strikethrough | Kept as styles on spans (section 3) |
| Carriage return | Progress bars in `npm`, `pip`, `curl`, `wget` redraw one line hundreds of times | The final state of the line is kept (section 2) |
| Cursor movement and erasing | `docker buildx`, `cargo`, `pnpm` and spinners redraw their last few lines with `ESC[nA`, `ESC[2K` | Applied inside the live area (section 2) |
| Hyperlinks | OSC 8 links; plain URLs in text | OSC 8 kept for `http` and `https` only; plain URLs linked by the viewer |
| Group markers and marks | GitHub's `::group::`/`::endgroup::` and `::error::`, `::warning::`, `::notice::`; GitLab's `section_start`/`section_end`, Buildkite's `---`, `+++`, `~~~` | GitHub's recognised on final rows (section 4); GitLab's and Buildkite's not |
| Broken text | Invalid UTF-8, binary dumped to stdout, NUL and other control bytes | Invalid bytes become U+FFFD (as the stream does today); control characters show as visible symbols (`␀`, `␛`) |
| Wide characters | Emoji, CJK, combining marks, tabs | Column widths from `unicode-width`; tabs to the next multiple of 8 |
| Huge single lines | A 10 MB minified bundle or JSON document on one line | Cut for display at 64 KiB, marked as cut; the whole line stays in the raw log |
| Spoofing | Bidirectional overrides and invisible characters that make a line read as something else | Shown as visible markers, as editors do for Trojan Source |
| Full-screen apps | `vim`, `htop`, `less` switch to the alternate screen | Not rendered; one row says the program used the full screen |
| Terminal queries, mouse modes, titles, bells | Programs asking the terminal its size or cursor position | Ignored: no one is at a CI job's keyboard |
| Inline images | Buildkite supports images through escape sequences | Later |

## 2. The terminal model

### A growing list with a live area

A real terminal is a fixed grid (say 120×40) that programs can write anywhere on. A CI log is almost always append-only: text, a newline, more text. Rewriting happens only near the bottom: a progress bar redraws its line, `docker buildx` redraws its last few lines. So the model is a list of rows with a small editable area at the end:

```
 row 1838  Compiling serde v1.0.219            ┐
 row 1839  Compiling tokio v1.48.0             │ final: numbered, never change
 row 1840  Compiling kiln-engine v0.1.0        ┘
 ───────────────────────────────────────────────
 (live)    Building [=======>      ] 412/731   ┐ live area (last 50 rows):
 (live)    ⠙ Checking kiln-server              ┘ the cursor can still move here
```

- **The live area is the last 50 rows.** Cursor movement is clamped to it: moving up from its top row stays on its top row. That bounds memory and makes everything above it final.
- **A row becomes final** when it leaves the live area (50 newer rows exist below it), when its step ends, or when the log ends. Then it gets its line number.
- **Clearing the screen** (`ESC[2J`) clears the live area, never final rows.
- **Each step starts a fresh live area.** The previous step's rows are final when it ends, so a step can't rewrite another's output.

Live viewers see the live area as provisional rows that may still change (section 5).

### Parsing: the `vte` crate

[`vte`](https://crates.io/crates/vte) is Alacritty's parser for terminal escape sequences, a state machine after Paul Williams' DEC parser. It splits bytes into printable characters, control bytes (`\r`, `\n`, backspace, tab) and escape sequences (CSI, OSC, ESC), and keeps its state between calls, so a sequence cut in two by a chunk boundary still parses. Full emulators (`alacritty_terminal`, `vt100`) model a fixed screen and scrollback, which is the wrong shape for a log, so Kiln uses only the parser and writes the model itself.

### Applying the input

| Input | Effect |
|---|---|
| A printable character | Written at the cursor in the current style and link, then the cursor moves right by its width (1, or 2 for wide characters) |
| `\r` | Cursor to column 0; what follows overwrites the line |
| `\n` | Cursor down one row (a new row at the bottom if it was on the last), column 0. Logs are written with `onlcr`-style newlines, so `\n` also returns to column 0 |
| Backspace | Cursor left one column |
| Tab | Cursor to the next multiple of 8 |
| `ESC[…m` (SGR) | Changes the current style |
| `ESC[nA`, `B`, `C`, `D`, `E`, `F`, `G`, `H`, `d` | Cursor movement, clamped to the live area and to the row's length limit |
| `ESC[K` (0, 1, 2) | Erases to the end, to the start, or the whole row |
| `ESC[J` (0, 1, 2) | Erases inside the live area |
| OSC 8 | Starts or ends a link. A link spans rows until it ends or the step ends. URLs other than `http` and `https` are dropped, and control characters are stripped from them |
| `ESC[?1049h` / `l` | Enters or leaves the alternate screen: what's drawn there is dropped, and one row records it |
| Anything else | Ignored, and counted (section 7) |

### Stable line numbers

- Line numbers count final rows of the job's log from 1, across the setup and all steps. A step's rows are a range, so `step#L12` and the job-wide number are both easy to compute.
- **Rows are computed once and stored.** A finished log is never reprocessed, because a better model could produce different rows and break every link and citation into it. Each log records the model version that built it.
- **Overwritten text isn't kept as rows.** A progress bar redrawn 300 times is one row. The row records how many times it was rewritten, and the raw log keeps every version.

### Timestamps

Each row carries the time its first byte arrived. Today a chunk carries one time (its `JobEvent.time_ms`), and a runner flushes about every 500 ms or 64 KiB, so rows in one chunk share a time. That's precise enough to find a step stuck for minutes, but not to time individual lines. If finer times are needed, the runner can stamp each newline as it reads the output and send the offsets with the chunk; that's a runner protocol change, left for later.

## 3. Rows

A final row is:

| Field | Meaning |
|---|---|
| `n` | Line number in the job's log, from 1 |
| `ts` | Unix milliseconds of its first byte |
| `part` | `setup`, a step index, or a service name; services have logs of their own with their own numbers |
| `group` | The innermost group it belongs to (section 4), if any |
| `flags` | `kiln` (a message from Kiln itself), `cut` (longer than 64 KiB), `rewritten` (with a count). Later: `masked` (contains a masked secret) and `stderr` (section 9), which need the runner to say so |
| `mark` | `error`, `warning` or `notice`, with the file, line, column and title, when the program tagged the row (section 4) |
| `cols` | Its width in terminal columns, for exact wrapped heights (section 8) |
| `spans` | The text as runs of one style each |
| `plain` | The text with no styles, for search, copy and agents |

A span is `{text, style}`, where the style holds foreground and background (a palette index 0–255 or a 24-bit colour), bold, dim, italic, underline, inverse, strikethrough and a link. Palette indexes stay indexes: the viewer maps the 16 basic colours to its theme, so they can follow dark and light mode and keep a minimum contrast against the background (VS Code's terminal does the same).

Styles repeat a lot, so stored and sent rows refer to a per-log style table rather than repeating each style.

## 4. Structure

### Groups

- **Steps are the top level.** The setup and each step are groups, from the runner's `StepStarted`/`StepFinished` events, not from text.
- **Groups inside a step** come from GitHub's `::group::name` / `::endgroup::`, the one tag syntax Kiln reads (section 11, decision 6). Markers are recognised on final rows' plain text. A `::group::` row becomes the group's header row, showing its name; the `::endgroup::` row isn't a row at all.
- Groups nest. A group that never ends is closed by its step's end.
- A step's group appears with its first final row: a running step whose output is all still in the live area has none yet.
- Not read: GitLab's `section_start`/`section_end` markers (they could come later; they hide in a terminal behind `\r` and an erase, so the model would have to catch them before the erase) and Buildkite's `---`, `+++` and `~~~`, which a `git diff` in the log (`--- a/file`, `+++ b/file`) would turn into groups.

### Kiln's own messages

What Kiln itself says (cache hit or miss, image pulled, step skipped and why, timed out, retrying) is flagged `kiln` and shown differently from program output. The engine reports each of these messages apart from program output, and the runner sends it as a chunk of its own with `kiln: true` on its `LogChunk`, so a program can't fake one by printing `kiln: …`. The executors' few messages of their own (a step's timeout, image pulls) still arrive as program output. Fully structured messages, which agents could read without parsing English, can come later.

### Marks: errors and warnings are tagged, never guessed

A row is an error, a warning or a notice only when the program that printed it said so, with GitHub's workflow commands:

```
::error file=src/a.rs,line=3,col=7,title=E0308::mismatched types
::warning::deprecated flag --foo
::notice::cache restored
```

The command row becomes a row showing the message, with `mark` set to its level, file, line, column and title. Many tools print this format already (`ruff --output-format=github`, ESLint and Biome's GitHub reporters, golangci-lint), so they need nothing new. `::stop-commands::TOKEN` turns commands off until `::TOKEN::`, as on GitHub, for printing untrusted text that might contain them.

Kiln doesn't guess. LLM triage tools find error lines with keyword lists (`error`, `fatal`, `panic`, …) plus a diff against recent successful runs (LogSage; SAP HANA's study), and both report false positives that a careful filter then removes. Guessed lines can come later with triage, stored as hints next to the rows, never as marks. A failed job with no marks opens at the end of its failed step, where most failures show (Buildkite's MCP server recommends its tail tool for that reason).

Marks are presentation only: they never change a job's result.

### Attempts, services and post steps

Each attempt has its own log, as today. Each service has its own log. Post steps are steps. The viewer switches between attempts in one click and can show two attempts side by side.

## 5. API

The byte endpoints stay as they are. Rows are added next to them:

| Endpoint | Returns |
|---|---|
| `GET …/jobs/{job}/rows?from=&to=` | Final rows by line number, at most 5,000, with the styles they use; the live area too when they reach the end of a running log. `?tail=N` reads the last `N`, for opening at the end |
| `GET …/jobs/{job}/rows/stream` | Server-Sent Events: `rows` events with newly final rows (`id`: the last one's number), `live` events with the current live area (replacing the previous one; empty once the log ends), `end` when the attempt ends. Resumed by line number with `Last-Event-ID`, or `?after=` |
| `GET …/jobs/{job}/rows/search?q=&regex=&case=&from=&limit=` | Matching line numbers with the matched ranges in characters, across the whole log, including folded groups; not the live area. Plain text ignoring case by default. At most `limit` hits and 500,000 rows scanned per request; `next` says where to go on |
| `GET …/jobs/{job}/rows/overview?buckets=` | The summary the minimap draws: per bucket (up to 2,000), its rows, errors, warnings, the step, and the time range; and the first error |
| `GET …/jobs/{job}/groups` | The group tree with each group's line range, steps titled with their names, for the step list and folding |

All of them take `?attempt=`, and the same exist for services. All are experimental (`x-kiln-stability`). `plain` and the spans are both in every row; `?fields=plain` leaves out the spans and styles for agents and scripts. Live rows are numbered 0. Details in [rest-api.md](rest-api.md), section 5.

## 6. Storage

- **While an attempt runs,** chunks wait in `log_chunks` as today. Rows are built in the same transaction that stores a batch's bytes, so bytes and rows commit together and a restarted server doesn't rebuild them. Four tables hold them, keyed by attempt and log (the job's, or a service's):
  - `log_models`: the model's saved state (cursor, current style, the style table, the live area, the parser's unfinished escape sequence) and how many bytes it has read.
  - `log_segments`: final rows, one segment per batch, as compressed JSON lines, with their line range, time range and error and warning counts.
  - `log_groups` and `log_marks`: the group tree with line ranges, and the marked rows. Both are small and capped (section 7).
- **When the attempt ends,** segments are merged into ones of about 4,096 rows, written one after another into one blob per log (`logs/{job}/{attempt}.rows`), and the segment table keeps each one's place in the blob. That index is what lets the viewer jump to row 1,500,000 without reading the rest, which was the open question about reading compressed logs in the middle.
- **The overview** comes from the segments' counts and the marks. **Search** is a scan of the `plain` text segment by segment (fast enough for most logs), with an n-gram index added if large logs need it.
- The raw blob stays, for "download raw" and `kiln logs`.
- **Logs from before rows existed** get their rows built once from the raw blob the first time they are read, with step boundaries and times from the `steps` table, and are stored like any other.

## 7. Limits

Logs come from untrusted programs. Every structure has a cap, and hitting one is recorded on the row or log rather than failing:

| Limit | Value | When reached |
|---|---|---|
| Row length | 64 KiB | The row is cut and flagged `cut`; the raw log has the rest |
| Live area | 50 rows, and 256 Ki cells in all | The oldest live row becomes final |
| Escape sequence length (OSC, CSI parameters) | `vte`'s own bounds, plus 4 KiB for OSC 8 URLs | The sequence is dropped |
| Style table | 4,096 styles per log | Further new styles fall back to the default style |
| Groups | 10,000 per log | Further group markers stay plain text |
| Marks | 10,000 per log | Further workflow commands stay plain text |
| Log size | 100 MiB per attempt, `KILN_LOG_LIMIT` (per org later) | The job is failed with reason `log_limit`, and what came before is kept (GitLab fails the job at its 100 MB default; Buildkite cancels it at 1 GiB) |

Ignored sequences are counted per log, so a program the model handles badly shows up in the numbers rather than as silent garbage.

## 8. The viewer

Built in UI phase 4 (2026-11-30), in `ui/src/log/`: the body (`body.ts`) with exact heights from a Fenwick tree of rows' lines (`fenwick.ts`, `display.ts`), rows fetched in blocks of 500 around what's shown and up to 200,000 kept (`store.ts`), live rows from `rows/stream`, Find on the server, next and previous error, and the minimap. Differences from what follows: timestamps count from the attempt's start, not the step's, and there's no "since the previous row"; the opening error mark is selected, so `e` goes on from it. Not built yet (KIL-163): the errors-only and stderr filters, attempts side by side, download text and copy for an agent, the minimap's time mode and its triage, retry and masked-secret markers, and rows and groups as a list and tree for screen readers.

### Layout

- **React for the frame:** the toolbar, the step and group list, the search box, the attempt switcher and the minimap.
- **The log body is its own small component.** It keeps a pool of about 100 row elements. Scrolling and streaming never create or remove elements: they set each row's spans with `textContent` and move the rows. No HTML parsing, no React work per row, nothing new for the garbage collector. VS Code's editor and xterm.js's DOM renderer work this way.
- **Long lines wrap by default,** as every major CI viewer does (GitHub, Buildkite, Bitbucket), with a toggle that's remembered. GitHub's write-up says *estimating* the heights of wrapped lines cut lines off in their viewer. Kiln doesn't estimate: the log font is monospace and the model knows every row's width in columns (section 2), so a row's height is `ceil(columns / visible columns)` lines, exact before anything renders, and recomputed when the viewer is resized.

### Opening and following

- A failed job opens at its first error mark, or at the end of its failed step if nothing was marked, with the failed step's group open and the setup folded (as Buildkite folds its system groups).
- Any other job opens at the end of the log, loading only the last screen (`?tail=`), and scrolling up loads earlier rows.
- While a job runs, the viewer follows the end. When the user scrolls up it stops following and shows "↓ 2,341 new lines". Streamed rows are applied once per animation frame, so a test printing 10,000 lines a second costs one update per frame.

### Finding

- **Ctrl-F is caught and searches the whole log on the server.** The browser's own find only sees the rows on screen, which is the most common complaint about GitHub's viewer. Matching rows in folded groups open their group (as Buildkite does). Regex and case options. Hits also show in the minimap.
- Jump to the next or previous error, or to the first error.
- Filters: errors only, one step, stderr only (section 9).
- Timestamps: off, time of day, time since the step started, or time since the previous row. The last one shows where a step was stuck.

### Links, copy and download

- `#L142` and `#L140-L160` link to rows and ranges, and open folded groups on the way.
- Copy gives `plain` text without line numbers or timestamps. "Copy step" and "copy group" copy one part, and "copy for an agent" copies the failed step's rows with their line numbers.
- "Download raw" serves the raw bytes; "download text" serves the rows' `plain` text.

### The minimap

A strip beside the scrollbar, drawn with Canvas2D from `rows/overview`: step bands, error and warning density, markers (the first error, failed tests, rows cited by triage, retries, masked secrets), search hits and the viewport. Dragging it scrolls. Two modes: by row, and by time, where a step that printed nothing for minutes shows as a gap. A third mode, rows that don't appear in the last green run's log, needs line fingerprints and comes with failure grouping.

### Accessibility

- Rows are a list a screen reader can move through, groups are a tree (arrow keys open and close them), and the viewer announces when a running job ends.
- Errors are marked with an icon as well as colour.
- Font size follows the browser's zoom, and animation follows the reduced-motion setting.

## 9. Safety

- **Log text is never HTML.** Rows travel as JSON and the viewer sets text with `textContent`, so a test printing `<img src=x onerror=…>` prints exactly that. Buildkite's `terminal-to-html`, which produces HTML, says in its README that its output isn't hardened against XSS and should be sanitised; Kiln avoids the question by never producing HTML.
- **Links** are `http` and `https` only, open in a new tab with `rel="noopener noreferrer"`, and show their target on hover.
- **Secrets** are masked on the runner before bytes leave it, as today, so rows, search, copy and downloads never see them.
- **Agents** get log text only as labelled data fields, never in tool descriptions or messages ([ai-agents.md](../research/ai-agents.md), idea 9).
- **stderr:** the runner merges stdout and stderr today, and `LogChunk` doesn't say which a chunk came from. The `stderr` flag and filter need the runner to keep them apart and send the stream with each chunk, which is a runner protocol change. Order between the two can only be kept to a chunk, because they are separate pipes.

## 10. Testing

- **A corpus of real output.** Raw logs recorded from `cargo`, `npm`, `pnpm`, `pip`, `pytest`, `go test`, `docker buildx`, `gradle`, `apt`, `terraform` and `kubectl`, each with a snapshot of the rows it produces. Snapshots show presentation; tests assert the behaviour that matters (line counts, the final state of progress bars, groups).
- **Splitting doesn't matter.** The same bytes cut into chunks at random points produce exactly the same rows (a property test, as the engine's).
- **Fuzzing.** Random and hostile bytes never panic, stay within the limits in section 7, and keep rows valid. A fuzz target joins the existing ones in `fuzz/`.
- **The viewer.** Playwright on a 1M-row log: opening at the end, jumping to a row, searching, following a stream, and frame times while scrolling.

## 11. Decisions

Taken 2026-11-29 as defaults that match what other CI systems do:

1. **Long lines wrap by default,** with a remembered toggle (section 8). GitHub, Buildkite and Bitbucket wrap; Kiln's monospace rows make wrapped heights exact.
2. **The log limit is 100 MiB per attempt,** an org setting. A job past it fails with reason `log_limit` and keeps what came before. GitLab's default is the same 100 MB and fails the job; Buildkite's is 1 GiB and cancels the job. Kiln keeps a running attempt's chunks in Postgres, which argues for the lower default.
3. **The first version has all of section 2:** colours and styles, `\r`, cursor movement and erasing, OSC 8 links and the alternate screen. With `vte` parsing, links and the alternate screen are a few cases each. Inline images come later.
4. **Rewritten text isn't kept as rows.** A progress bar redrawn 300 times is one row flagged `rewritten`; the raw log keeps every version. (Buildkite's MCP server keeps lines that were printed and then cleared; an agent that needs them can read the raw log.)
5. **Rows are built in the log hub,** not on the runner: one place and one version of the model, and runners stay simple.
6. **Errors and warnings are tagged, never guessed** (section 4): GitHub's workflow commands are the one tag syntax, for marks and groups alike, because tools already print it. A Kiln escape sequence of its own, invisible in a terminal, waits for a need that GitHub's commands can't meet.
7. **Kiln's own messages are a flag on the runner's chunk,** not text a program could print.

## Sources

- Buildkite: [managing log output](https://buildkite.com/docs/builds/managing-log-output), [designing log navigation tools in the MCP server](https://buildkite.com/resources/blog/designing-log-navigation-tools-in-the-buildkite-mcp-server/), [terminal-to-html](https://buildkite.com/blog/terminal-open-source-ansi-to-html-renderer), [changelog](https://buildkite.com/resources/changelog/tag/features), [job logs limited to 1 GiB](https://buildkite.com/resources/changelog/405-job-logs-are-limited-to-1-gib/).
- GitHub: [how GitHub Actions renders large-scale logs](https://github.blog/engineering/architecture-optimization/how-github-actions-renders-large-scale-logs), [InfoQ summary](https://www.infoq.com/news/2021/03/large-logs-ux-github), [a browser extension for searching large logs](https://github.com/laurent22/github-actions-logs-extension), [backscroll for streaming logs (2024)](https://github.blog/changelog/2024-04-30-github-actions-ui-improvements/).
- GitLab: [CI/CD job logs](https://docs.gitlab.com/ci/jobs/job_logs), [job log size limit](https://docs.gitlab.com/administration/cicd/job_logs), [the viewer showing only the last 500 KB](https://gitlab.com/gitlab-org/gitlab/-/issues/295654), [runner MR on collapsible sections](https://gitlab.com/gitlab-org/gitlab-runner/-/merge_requests/4272).
- Finding errors: [LogSage](https://arxiv.org/abs/2506.03691) (keywords, tail priority and a diff against recent green runs, for LLM root-cause analysis), [failure management in SAP HANA's CI with LLMs](https://arxiv.org/abs/2602.06709), [GitHub workflow commands](https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-commands), [TeamCity service messages](https://www.jetbrains.com/help/teamcity/service-messages.html).
- Terminals: [OSC 8 hyperlinks](https://gist.github.com/egmontkob/eb114294efbcd5adb1944c9f3cb5feda), [hterm control sequences](https://chromium.googlesource.com/apps/libapps/+show/HEAD/hterm/docs/ControlSequences.md), [`vte`](https://crates.io/crates/vte).
