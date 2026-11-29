//! Structure from final rows (logs.md, section 4): GitHub's workflow
//! commands, the one tag syntax Kiln reads. `::group::`/`::endgroup::`
//! make groups; `::error::`, `::warning::` and `::notice::` mark rows;
//! `::stop-commands::` turns commands off for untrusted text. Rows from Kiln
//! itself are never commands.

use kiln_api::{GroupKind, LogMark, LogRow, LogSpan, MarkLevel};
use unicode_width::UnicodeWidthStr;

use crate::{Core, MAX_GROUPS, MAX_MARKS};

/// A workflow command: `::name props::value`.
struct Command<'a> {
    name: &'a str,
    props: &'a str,
    value: &'a str,
}

fn command(line: &str) -> Option<Command<'_>> {
    let rest = line.strip_prefix("::")?;
    let end = rest.find("::")?;
    let (head, value) = (&rest[..end], &rest[end + 2..]);
    let (name, props) = head.split_once(' ').unwrap_or((head, ""));
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return None;
    }
    Some(Command { name, props, value })
}

/// A command's value: `%25`, `%0D` and `%0A` escape `%`, `\r` and `\n`.
/// Line breaks become spaces: a row is one line.
fn unescape_data(s: &str) -> String {
    s.replace("%0D", "").replace("%0A", " ").replace("%25", "%")
}

/// A property's value: also `%3A` and `%2C` for `:` and `,`.
fn unescape_property(s: &str) -> String {
    unescape_data(s).replace("%3A", ":").replace("%2C", ",")
}

fn mark(level: MarkLevel, props: &str) -> LogMark {
    let mut m = LogMark {
        level,
        file: None,
        line: None,
        end_line: None,
        col: None,
        end_col: None,
        title: None,
    };
    for prop in props.split(',') {
        let Some((k, v)) = prop.split_once('=') else {
            continue;
        };
        let v = unescape_property(v.trim());
        let num = || v.parse().ok();
        match k.trim() {
            "file" => m.file = Some(v),
            "line" => m.line = num(),
            "endLine" => m.end_line = num(),
            "col" => m.col = num(),
            "endColumn" => m.end_col = num(),
            "title" => m.title = Some(v),
            _ => {}
        }
    }
    m
}

/// Replaces a row's text with `text`, in the default style.
fn set_text(row: &mut LogRow, text: String) {
    row.cols = u32::try_from(text.width()).unwrap_or(u32::MAX);
    row.spans = vec![LogSpan {
        text: text.clone(),
        style: 0,
    }];
    row.plain = text;
}

impl Core {
    /// Applies a final row's command, if it is one. `None`: the row is
    /// consumed (`::endgroup::`, `::stop-commands::`).
    pub(crate) fn structure(&mut self, mut row: LogRow) -> Option<LogRow> {
        if row.kiln {
            return Some(row);
        }
        if let Some(token) = &self.s.stop_token {
            if row.plain.trim_end() == format!("::{token}::") {
                self.s.stop_token = None;
                return None;
            }
            return Some(row);
        }
        let line = std::mem::take(&mut row.plain);
        let Some(cmd) = command(&line) else {
            row.plain = line;
            return Some(row);
        };
        match cmd.name {
            "group" if self.s.marker_groups < MAX_GROUPS => {
                self.s.marker_groups += 1;
                let title = unescape_data(cmd.value);
                self.open_group(GroupKind::Group, title.clone(), false);
                set_text(&mut row, title);
                Some(row)
            }
            "endgroup" => {
                if self
                    .s
                    .open
                    .last()
                    .is_some_and(|g| g.kind == GroupKind::Group)
                {
                    self.close_group();
                }
                None
            }
            "error" | "warning" | "notice" if self.s.marks < MAX_MARKS => {
                self.s.marks += 1;
                let level = match cmd.name {
                    "error" => MarkLevel::Error,
                    "warning" => MarkLevel::Warning,
                    _ => MarkLevel::Notice,
                };
                row.mark = Some(mark(level, cmd.props));
                set_text(&mut row, unescape_data(cmd.value));
                Some(row)
            }
            "stop-commands" if !cmd.value.is_empty() => {
                self.s.stop_token = Some(cmd.value.to_string());
                None
            }
            // The value is a secret: not shown (masking happens on the
            // runner, before this value was known there).
            "add-mask" => {
                set_text(&mut row, "::add-mask::***".to_string());
                Some(row)
            }
            _ => {
                row.plain = line;
                Some(row)
            }
        }
    }
}
