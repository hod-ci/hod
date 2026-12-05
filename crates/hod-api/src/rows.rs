//! Log rows (design/logs.md): a job's output as the log hub's terminal
//! model left it, one numbered row per line. The same JSON is stored and
//! served.

use serde::{Deserialize, Serialize};

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

fn is_zero16(n: &u16) -> bool {
    *n == 0
}

/// One line of a log.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct LogRow {
    /// Its line number in the log, from 1; never changes. 0 for a row of the
    /// live area, which may still change.
    pub n: u64,
    /// When its first byte arrived, in Unix milliseconds.
    pub ts: i64,
    /// The step whose output it is, by index in the job; absent for the
    /// setup and for services' logs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<u32>,
    /// The innermost group it belongs to (`groups`), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<u32>,
    /// A message from Hod itself, not from the job's programs.
    #[serde(default, skip_serializing_if = "is_false")]
    pub hod: bool,
    /// The line was longer than a row holds; the raw log has the rest.
    #[serde(default, skip_serializing_if = "is_false")]
    pub cut: bool,
    /// How many times the program redrew it (a progress bar); the raw log
    /// keeps every version.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub rewritten: u32,
    /// The program tagged it as an error, a warning or a notice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark: Option<LogMark>,
    /// Its text as runs of one style each; left out with `fields=plain`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spans: Vec<LogSpan>,
    /// Its text with no styles.
    #[serde(default)]
    pub plain: String,
    /// Its width in terminal columns.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub cols: u32,
}

/// Text in one style.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct LogSpan {
    /// The text.
    pub text: String,
    /// Its style, an index into the log's style table; 0, the default, is
    /// left out.
    #[serde(default, skip_serializing_if = "is_zero16")]
    pub style: u16,
}

/// A terminal colour: an index into the 256-colour palette (the viewer maps
/// 0–15 to its theme), or `#rrggbb`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(untagged)]
pub enum LogColor {
    /// A palette index.
    Index(u8),
    /// A 24-bit colour, `#rrggbb`.
    #[serde(with = "rgb")]
    #[cfg_attr(feature = "openapi", schema(value_type = String))]
    Rgb([u8; 3]),
}

mod rgb {
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub(super) fn serialize<S: Serializer>(c: &[u8; 3], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2]))
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<[u8; 3], D::Error> {
        let s = String::deserialize(d)?;
        let hex = s
            .strip_prefix('#')
            .filter(|h| h.len() == 6 && h.is_ascii())
            .ok_or_else(|| D::Error::custom("expected #rrggbb"))?;
        let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).map_err(D::Error::custom);
        Ok([byte(0)?, byte(2)?, byte(4)?])
    }
}

/// A style of a log's style table. Absent fields are the default.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct LogStyle {
    /// Foreground colour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fg: Option<LogColor>,
    /// Background colour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bg: Option<LogColor>,
    /// Bold.
    #[serde(default, skip_serializing_if = "is_false")]
    pub bold: bool,
    /// Dim.
    #[serde(default, skip_serializing_if = "is_false")]
    pub dim: bool,
    /// Italic.
    #[serde(default, skip_serializing_if = "is_false")]
    pub italic: bool,
    /// Underlined.
    #[serde(default, skip_serializing_if = "is_false")]
    pub underline: bool,
    /// Foreground and background swapped.
    #[serde(default, skip_serializing_if = "is_false")]
    pub inverse: bool,
    /// Struck through.
    #[serde(default, skip_serializing_if = "is_false")]
    pub strike: bool,
    /// A link (OSC 8), `http` or `https` only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
}

/// How serious a mark is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum MarkLevel {
    /// `::error::`
    Error,
    /// `::warning::`
    Warning,
    /// `::notice::`
    Notice,
}

impl MarkLevel {
    /// Its name, as in JSON.
    pub fn as_str(self) -> &'static str {
        match self {
            MarkLevel::Error => "error",
            MarkLevel::Warning => "warning",
            MarkLevel::Notice => "notice",
        }
    }
}

impl std::str::FromStr for MarkLevel {
    type Err = String;

    /// Reads [`MarkLevel::as_str`]'s name.
    fn from_str(s: &str) -> Result<MarkLevel, String> {
        match s {
            "error" => Ok(MarkLevel::Error),
            "warning" => Ok(MarkLevel::Warning),
            "notice" => Ok(MarkLevel::Notice),
            l => Err(format!("log mark level {l:?}")),
        }
    }
}

/// What a program said about a row with a workflow command
/// (`::error file=src/a.rs,line=3::message`). The row's text is the message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct LogMark {
    /// Error, warning or notice.
    pub level: MarkLevel,
    /// The file it is about.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// Its line in the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    /// The last line, for a range.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_line: Option<u32>,
    /// Its column.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub col: Option<u32>,
    /// The last column, for a range.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_col: Option<u32>,
    /// A title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// What made a group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum GroupKind {
    /// The job's setup: image pulls, checkout.
    Setup,
    /// A step.
    Step,
    /// A marker the program printed: `::group::`, GitLab's `section_start`,
    /// Buildkite's `---`, `+++` or `~~~`.
    Group,
}

impl GroupKind {
    /// Its name, as in JSON.
    pub fn as_str(self) -> &'static str {
        match self {
            GroupKind::Setup => "setup",
            GroupKind::Step => "step",
            GroupKind::Group => "group",
        }
    }
}

impl std::str::FromStr for GroupKind {
    type Err = String;

    /// Reads [`GroupKind::as_str`]'s name.
    fn from_str(s: &str) -> Result<GroupKind, String> {
        match s {
            "setup" => Ok(GroupKind::Setup),
            "step" => Ok(GroupKind::Step),
            "group" => Ok(GroupKind::Group),
            k => Err(format!("log group kind {k:?}")),
        }
    }
}

/// A foldable range of rows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct LogGroup {
    /// Its ID within the log, from 1.
    pub id: u32,
    /// The group it is in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<u32>,
    /// What made it.
    pub kind: GroupKind,
    /// The step, for a step's group and groups inside it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<u32>,
    /// Its title: the marker's; a step's name; empty for the setup.
    #[serde(default)]
    pub title: String,
    /// Its first row. A marker's group starts with its header row.
    pub first: u64,
    /// Its last row; absent while it is open. Below `first` if it has no
    /// rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<u64>,
    /// The program asked for it to start folded (GitLab's
    /// `[collapsed=true]`, Buildkite's `---`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub collapsed: bool,
}

/// The SSE event of a log's rows stream carrying newly final rows
/// ([`LogRowsEvent`]).
pub const ROWS_EVENT: &str = "rows";
/// The SSE event of a log's rows stream carrying the live area
/// ([`LogLive`]).
pub const LIVE_EVENT: &str = "live";

/// `GET …/rows`: final rows, and the styles they use.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct LogRows {
    /// The rows asked for, in order.
    pub rows: Vec<LogRow>,
    /// The styles those rows use, by index; absent with `fields=plain`.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub styles: std::collections::BTreeMap<u16, LogStyle>,
    /// The live area, numbered 0, when the rows asked for reach the end of
    /// a running log: the last lines, which may still change.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub live: Vec<LogRow>,
    /// Final rows in the log so far.
    pub total: u64,
    /// The attempt has ended and every row is final: `total` won't grow.
    pub complete: bool,
}

/// `GET …/groups`: a log's group tree.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct LogGroups {
    /// Its groups, by ID; a group's parent comes before it.
    pub groups: Vec<LogGroup>,
    /// The attempt has ended and every group is closed.
    pub complete: bool,
}

/// The data of a [`ROWS_EVENT`]: rows that became final, in order, and
/// the styles they use that the stream hasn't sent before.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct LogRowsEvent {
    /// The rows.
    pub rows: Vec<LogRow>,
    /// New styles, by index.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub styles: std::collections::BTreeMap<u16, LogStyle>,
}

/// The data of a [`LIVE_EVENT`]: the live area as it is now, replacing the
/// one sent before; empty once the log has ended.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct LogLive {
    /// Its rows, numbered 0.
    pub rows: Vec<LogRow>,
    /// Styles they use that the stream hasn't sent before.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub styles: std::collections::BTreeMap<u16, LogStyle>,
}

/// `GET …/rows/search`: rows whose text matches, in order.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct LogSearch {
    /// Matching rows.
    pub hits: Vec<LogHit>,
    /// Where to go on from (`from`), if the search stopped before the last
    /// final row: at `limit` hits, or after scanning its share of rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<u64>,
    /// Final rows in the log when it searched; the live area isn't
    /// searched.
    pub total: u64,
}

/// A row that matches a search.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct LogHit {
    /// The row.
    pub n: u64,
    /// Where it matches in its `plain` text: start and end, in characters
    /// (Unicode scalar values), end excluded.
    pub ranges: Vec<[u32; 2]>,
}

/// `GET …/rows/overview`: a log summarised in buckets of rows, for a
/// minimap.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct LogOverview {
    /// Final rows so far.
    pub total: u64,
    /// The rows in order, in at most the buckets asked for, of about the
    /// same number of rows each.
    pub buckets: Vec<LogBucket>,
    /// The first row marked as an error, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_error: Option<u64>,
}

/// A run of rows in a [`LogOverview`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct LogBucket {
    /// Its first row.
    pub first: u64,
    /// Its last row.
    pub last: u64,
    /// When its rows' first bytes arrived, in Unix milliseconds: about
    /// the earliest and the latest.
    pub first_ts: i64,
    /// See `first_ts`.
    pub last_ts: i64,
    /// Rows marked as errors.
    pub errors: u32,
    /// Rows marked as warnings.
    pub warnings: u32,
    /// The step its first row belongs to; absent for the setup and for
    /// services' logs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<u32>,
}
