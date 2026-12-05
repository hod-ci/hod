//! The log hub's terminal model (design/logs.md, section 2): a job's
//! raw output in, numbered rows out.
//!
//! A log is a growing list of rows with a small live area at the bottom,
//! where `\r` and cursor movement can still rewrite text. A row leaves the
//! live area when 50 newer rows exist, when its step ends or when the log
//! ends; it then gets its line number and never changes again. Escape
//! sequences are parsed by `vte` (Alacritty's parser); this crate applies
//! them.
//!
//! The model is pure: bytes in through [`Model::feed`], rows out through
//! [`Model::take`]. Its whole state saves to bytes ([`Model::save`]) and
//! comes back with [`Model::restore`], so the log hub can store it with each
//! batch and any server can carry on.
//!
//! Every structure has a cap (logs.md, section 7): logs are untrusted.

use std::collections::HashMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use hod_api::{GroupKind, LogGroup, LogRow, LogSpan, LogStyle};
use serde::{Deserialize, Serialize};
use unicode_width::UnicodeWidthStr;

mod perform;
mod screen;
mod sgr;
mod structure;

#[cfg(test)]
mod tests;

/// The model's version, stored with every log: a log is never rebuilt by
/// another version, so links into it stay right.
pub const VERSION: u32 = 1;
/// Rows in the live area; the oldest becomes final past it.
pub const LIVE_ROWS: usize = 50;
/// Cells (columns) in the whole live area; the oldest rows become final
/// past it.
pub const LIVE_CELLS: usize = 256 * 1024;
/// Columns in one row; what is written past it is dropped and the row is
/// flagged `cut`.
pub const MAX_COLS: usize = 64 * 1024;
/// Styles in one log's style table; new styles past it fall back to the
/// default one.
pub const MAX_STYLES: usize = 4096;
/// Groups made by markers in one log; further markers stay plain text.
pub const MAX_GROUPS: u32 = 10_000;
/// Marked rows in one log; further workflow commands stay plain text.
pub const MAX_MARKS: u32 = 10_000;
/// Bytes of an OSC sequence (an OSC 8 link's URL); longer ones are dropped.
const OSC_MAX: usize = 4096 + 64;
/// Bytes of an unfinished escape sequence kept when the model is saved;
/// past it, a sequence cut by a save and restore may print as text.
const PENDING_MAX: usize = 16 * 1024;

/// Whose log it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    /// A job's: the setup, then each step, each a top-level group.
    Job,
    /// A service's: no steps.
    Service,
}

/// A part of a job's log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Part {
    /// The setup: image pulls, checkout.
    Setup,
    /// A step, by its index in the job.
    Step(u32),
}

impl Part {
    fn step(self) -> Option<u32> {
        match self {
            Part::Setup => None,
            Part::Step(i) => Some(i),
        }
    }
}

/// What the model produced since the last [`Model::take`].
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Output {
    /// Rows that became final, in order.
    pub rows: Vec<LogRow>,
    /// Groups that were opened or closed, each as it is now.
    pub groups: Vec<LogGroup>,
    /// Styles added to the style table: its index, and the style.
    pub styles: Vec<(u16, LogStyle)>,
}

/// A saved model that can't be restored.
#[derive(Debug)]
pub struct RestoreError(String);

impl std::fmt::Display for RestoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "restoring a log model: {}", self.0)
    }
}

impl std::error::Error for RestoreError {}

/// One column of a live row: a character with its style. A wide character
/// takes two cells, the second a continuation. Combining marks ride on
/// their base character's cell.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Cell {
    ch: char,
    /// An index into the styles.
    style: u16,
    /// The second cell of a wide character: its `ch` means nothing.
    continuation: bool,
    marks: Option<Box<str>>,
}

impl Cell {
    fn new(ch: char, style: u16) -> Cell {
        Cell {
            ch,
            style,
            continuation: false,
            marks: None,
        }
    }

    fn continuation(style: u16) -> Cell {
        Cell {
            ch: ' ',
            style,
            continuation: true,
            marks: None,
        }
    }

    fn blank() -> Cell {
        Cell::new(' ', 0)
    }

    /// A space in the default style: a continuation is never blank, as
    /// the character it belongs to isn't.
    fn is_blank(&self) -> bool {
        !self.continuation && self.ch == ' ' && self.style == 0 && self.marks.is_none()
    }

    fn is_continuation(&self) -> bool {
        self.continuation
    }
}

/// A row of the live area.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct LiveRow {
    #[serde(with = "cells")]
    cells: Vec<Cell>,
    /// When its first character arrived; 0 until one did.
    ts: i64,
    hod: bool,
    cut: bool,
    rewritten: u32,
    /// A rewrite since the cursor last moved back was counted.
    counted: bool,
}

/// Everything [`Model::save`] keeps.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct State {
    version: u32,
    kind: Kind,
    /// Bytes fed so far.
    fed: u64,
    /// The next final row's number.
    next_n: u64,
    /// When the bytes being fed arrived.
    ts: i64,
    /// The bytes being fed are Hod's own message.
    hod: bool,
    part: Option<Part>,
    live: Vec<LiveRow>,
    /// The cursor: a row of `live` and a column.
    row: usize,
    col: usize,
    /// A saved cursor (`ESC 7`, `CSI s`): rows from the bottom, column.
    saved: Option<(usize, usize)>,
    pen: LogStyle,
    styles: Vec<LogStyle>,
    /// Styles already handed out by [`Model::take`].
    styles_taken: usize,
    /// A full-screen program is drawing (the alternate screen).
    alt: bool,
    /// Open groups, outermost first.
    open: Vec<LogGroup>,
    /// Groups made so far, including steps'.
    groups: u32,
    /// Groups made by markers so far.
    marker_groups: u32,
    marks: u32,
    /// Workflow commands are off until `::<token>::` (`::stop-commands::`).
    stop_token: Option<String>,
    /// Bytes since the parser was last at rest, replayed on restore.
    pending: String,
    /// An unfinished UTF-8 character at the end of the last feed, held back
    /// until the next one finishes it (base64). vte 0.15.0 drops the byte
    /// after a character it finishes from a previous `advance` when more
    /// bytes follow it in the same call (fixed upstream, not released), so
    /// the parser is never left holding part of one.
    #[serde(default)]
    carry: String,
    /// Escape sequences and controls the model doesn't apply.
    ignored: u64,
}

/// Turns raw terminal output into rows.
pub struct Model {
    parser: vte::Parser<OSC_MAX>,
    core: Core,
}

/// The model but its parser, so the parser can drive it.
struct Core {
    s: State,
    /// Style → index in `s.styles`.
    index: HashMap<LogStyle, u16>,
    /// The pen's index, once interned.
    pen_id: Option<u16>,
    rows: Vec<LogRow>,
    groups: Vec<LogGroup>,
}

impl Model {
    /// A model for a new log.
    pub fn new(kind: Kind) -> Model {
        let s = State {
            version: VERSION,
            kind,
            fed: 0,
            next_n: 1,
            ts: 0,
            hod: false,
            part: None,
            live: vec![LiveRow::default()],
            row: 0,
            col: 0,
            saved: None,
            pen: LogStyle::default(),
            styles: vec![LogStyle::default()],
            styles_taken: 0,
            alt: false,
            open: Vec::new(),
            groups: 0,
            marker_groups: 0,
            marks: 0,
            stop_token: None,
            pending: String::new(),
            carry: String::new(),
            ignored: 0,
        };
        Model {
            parser: vte::Parser::new_with_size(),
            core: Core::new(s),
        }
    }

    /// A model saved by [`Model::save`], carrying on where it stopped.
    pub fn restore(saved: &[u8]) -> Result<Model, RestoreError> {
        let s: State = serde_json::from_slice(saved).map_err(|e| RestoreError(e.to_string()))?;
        if s.version != VERSION {
            return Err(RestoreError(format!(
                "saved by model version {}, this is {VERSION}",
                s.version
            )));
        }
        let pending = B64
            .decode(&s.pending)
            .map_err(|e| RestoreError(e.to_string()))?;
        let mut m = Model {
            parser: vte::Parser::new_with_size(),
            core: Core::new(s),
        };
        // Bring the parser back to where it was, without applying anything
        // twice.
        m.parser.advance(&mut perform::Mute, &pending);
        Ok(m)
    }

    /// The model's whole state, for [`Model::restore`]. Output not yet
    /// taken isn't part of it.
    pub fn save(&self) -> Vec<u8> {
        serde_json::to_vec(&self.core.s).expect("the state is plain data")
    }

    /// Feeds bytes that arrived at `ts` (Unix milliseconds). `hod`: they
    /// are a message from Hod itself; such a message starts on a row of
    /// its own.
    pub fn feed(&mut self, bytes: &[u8], ts: i64, hod: bool) {
        let c = &mut self.core;
        c.s.ts = ts;
        if hod != c.s.hod {
            if hod {
                // Below everything the program drew, on a row of its own,
                // so it never lands on (or mixes with) a program's row.
                c.s.row = c.s.live.len() - 1;
                if c.s.col > 0 || !c.s.live[c.s.row].cells.is_empty() {
                    c.newline();
                }
                c.s.col = 0;
            }
            c.s.hod = hod;
        }
        let fed = bytes.len() as u64;
        // An unfinished character from the last feed goes first; one at the
        // end of this feed waits for the next (State::carry).
        let joined;
        let input = if c.s.carry.is_empty() {
            bytes
        } else {
            joined = [B64.decode(&c.s.carry).unwrap_or_default(), bytes.to_vec()].concat();
            &joined[..]
        };
        let (bytes, later) = input.split_at(input.len() - utf8_unfinished(input));
        c.s.carry = if later.is_empty() {
            String::new()
        } else {
            B64.encode(later)
        };
        // Where the parser was last at rest: after a dispatched sequence.
        let mut rest = None;
        let mut i = 0;
        while i < bytes.len() {
            let mut p = perform::Perf {
                c: &mut self.core,
                dispatched: false,
            };
            i += self.parser.advance_until_terminated(&mut p, &bytes[i..]);
            if p.dispatched {
                rest = Some(i);
            }
        }
        let c = &mut self.core;
        c.s.fed += fed;
        let tail = match rest {
            Some(r) => bytes[r..].to_vec(),
            None => {
                let mut p = B64.decode(&c.s.pending).unwrap_or_default();
                p.extend_from_slice(bytes);
                p
            }
        };
        c.s.pending = B64.encode(pending_of(tail));
    }

    /// The job's output moves on to `part`: the live area becomes final,
    /// and the previous part's groups close. Nothing for a service's log.
    /// Once a step has started, output for the setup (Hod's messages
    /// after the steps, say) stays in the current step: the setup is one
    /// group, at the top.
    pub fn part(&mut self, part: Part) {
        let c = &mut self.core;
        if c.s.kind == Kind::Service || c.s.part == Some(part) {
            return;
        }
        if part == Part::Setup && matches!(c.s.part, Some(Part::Step(_))) {
            return;
        }
        c.end_part();
        c.s.part = Some(part);
    }

    /// The log has ended: everything becomes final and every group closes.
    pub fn finish(&mut self) {
        self.core.end_part();
    }

    /// What became final since the last call.
    pub fn take(&mut self) -> Output {
        let c = &mut self.core;
        let styles = c.s.styles[c.s.styles_taken..]
            .iter()
            .enumerate()
            .map(|(i, st)| {
                let id = u16::try_from(c.s.styles_taken + i).expect("styles are capped");
                (id, st.clone())
            })
            .collect();
        c.s.styles_taken = c.s.styles.len();
        // A group opened and closed in one batch is handed out once, closed.
        let mut groups: Vec<LogGroup> = Vec::new();
        for g in c.groups.drain(..) {
            match groups.iter_mut().find(|x| x.id == g.id) {
                Some(x) => *x = g,
                None => groups.push(g),
            }
        }
        Output {
            rows: std::mem::take(&mut c.rows),
            groups,
            styles,
        }
    }

    /// The live area's rows as they are now, numbered 0: they may still
    /// change. Trailing empty rows are left out.
    pub fn live(&self) -> Vec<LogRow> {
        let c = &self.core;
        let mut rows: Vec<LogRow> = c.s.live.iter().map(|r| c.to_row(r)).collect();
        while rows.last().is_some_and(|r| r.plain.is_empty()) {
            rows.pop();
        }
        rows
    }

    /// Bytes fed so far.
    pub fn fed(&self) -> u64 {
        self.core.s.fed
    }

    /// Final rows so far.
    pub fn rows(&self) -> u64 {
        self.core.s.next_n - 1
    }

    /// The style table.
    pub fn styles(&self) -> &[LogStyle] {
        &self.core.s.styles
    }

    /// Escape sequences and controls the model ignored.
    pub fn ignored(&self) -> u64 {
        self.core.s.ignored
    }
}

/// What must be replayed into a fresh parser to bring it back to where it
/// is after `tail`, the bytes since it was last at rest: from the first
/// escape on (it is at rest before one), or else an unfinished UTF-8
/// character at the end.
fn pending_of(mut tail: Vec<u8>) -> Vec<u8> {
    let keep = match tail.iter().position(|&b| b == 0x1b) {
        Some(esc) => tail.len() - esc,
        None => utf8_unfinished(&tail),
    };
    if keep > PENDING_MAX {
        return Vec::new();
    }
    tail.drain(..tail.len() - keep);
    tail
}

/// How many bytes at the end of `b` start a UTF-8 character that isn't
/// finished.
fn utf8_unfinished(b: &[u8]) -> usize {
    for back in 1..=b.len().min(4) {
        let x = b[b.len() - back];
        if x & 0xc0 != 0x80 {
            let need = match x {
                0xf0.. => 4,
                0xe0.. => 3,
                0xc0.. => 2,
                _ => 1,
            };
            return if need > back { back } else { 0 };
        }
    }
    0
}

impl Core {
    fn new(s: State) -> Core {
        let index = s
            .styles
            .iter()
            .enumerate()
            .map(|(i, st)| (st.clone(), u16::try_from(i).expect("styles are capped")))
            .collect();
        Core {
            s,
            index,
            pen_id: None,
            rows: Vec::new(),
            groups: Vec::new(),
        }
    }

    /// The pen's index in the style table, adding it if it's new and there
    /// is room.
    fn pen(&mut self) -> u16 {
        if let Some(id) = self.pen_id {
            return id;
        }
        let id = match self.index.get(&self.s.pen) {
            Some(&id) => id,
            None if self.s.styles.len() < MAX_STYLES => {
                let id = u16::try_from(self.s.styles.len()).expect("styles are capped");
                self.s.styles.push(self.s.pen.clone());
                self.index.insert(self.s.pen.clone(), id);
                id
            }
            None => 0,
        };
        self.pen_id = Some(id);
        id
    }

    /// A live row as a row: its cells as spans, trailing blanks dropped.
    fn to_row(&self, r: &LiveRow) -> LogRow {
        let end = r
            .cells
            .iter()
            .rposition(|c| !c.is_blank() && !c.is_continuation())
            .map_or(0, |i| i + 1);
        let mut spans: Vec<LogSpan> = Vec::new();
        for cell in &r.cells[..end] {
            if cell.is_continuation() {
                continue;
            }
            match spans.last_mut() {
                Some(s) if s.style == cell.style => s.text.push(cell.ch),
                _ => spans.push(LogSpan {
                    text: cell.ch.to_string(),
                    style: cell.style,
                }),
            }
            if let Some(comb) = &cell.marks {
                spans.last_mut().expect("just pushed").text.push_str(comb);
            }
        }
        let plain: String = spans.iter().map(|s| s.text.as_str()).collect();
        let cols = u32::try_from(plain.width()).unwrap_or(u32::MAX);
        LogRow {
            n: 0,
            ts: if r.ts == 0 { self.s.ts } else { r.ts },
            step: self.s.part.and_then(Part::step),
            group: self.s.open.last().map(|g| g.id),
            hod: r.hod,
            cut: r.cut,
            rewritten: r.rewritten,
            mark: None,
            spans,
            plain,
            cols,
        }
    }

    /// Makes the oldest live row final.
    fn finalize_front(&mut self) {
        let r = self.s.live.remove(0);
        if self.s.live.is_empty() {
            self.s.live.push(LiveRow::default());
        }
        self.s.row = self.s.row.saturating_sub(1);
        let row = self.to_row(&r);
        self.emit(row);
    }

    /// Ends the current part: every live row becomes final, the cursor and
    /// pen start over, and open groups close.
    fn end_part(&mut self) {
        // The part's last newline leaves an empty row: not output.
        while self.s.live.len() > 1
            && self
                .s
                .live
                .last()
                .is_some_and(|r| r.cells.iter().all(Cell::is_blank))
        {
            self.s.live.pop();
        }
        let live = std::mem::replace(&mut self.s.live, vec![LiveRow::default()]);
        let only_empty = live.len() == 1 && live[0].cells.iter().all(Cell::is_blank);
        if !only_empty {
            for r in &live {
                let row = self.to_row(r);
                self.emit(row);
            }
        }
        self.s.row = 0;
        self.s.col = 0;
        self.s.saved = None;
        self.s.pen = LogStyle::default();
        self.pen_id = None;
        self.s.alt = false;
        while !self.s.open.is_empty() {
            self.close_group();
        }
    }

    /// Opens a group whose first row is the next one.
    fn open_group(&mut self, kind: GroupKind, title: String, collapsed: bool) {
        self.s.groups += 1;
        let g = LogGroup {
            id: self.s.groups,
            parent: self.s.open.last().map(|g| g.id),
            kind,
            step: self.s.part.and_then(Part::step),
            title,
            first: self.s.next_n,
            last: None,
            collapsed,
        };
        self.groups.push(g.clone());
        self.s.open.push(g);
    }

    /// Closes the innermost open group at the last row so far.
    fn close_group(&mut self) {
        if let Some(mut g) = self.s.open.pop() {
            g.last = Some(self.s.next_n - 1);
            self.groups.push(g);
        }
    }

    /// Numbers a final row and hands it out, opening its part's group
    /// first if this is the part's first row.
    fn emit(&mut self, row: LogRow) {
        if self.s.kind == Kind::Job && self.s.open.is_empty() {
            let part = self.s.part.unwrap_or(Part::Setup);
            self.s.part = Some(part);
            let kind = match part {
                Part::Setup => GroupKind::Setup,
                Part::Step(_) => GroupKind::Step,
            };
            self.open_group(kind, String::new(), false);
        }
        let Some(mut row) = self.structure(row) else {
            // A part whose first row was consumed (`::stop-commands::`)
            // has no rows yet: its group waits for one, so it never ends
            // before it starts.
            if self.s.kind == Kind::Job
                && self.s.open.len() == 1
                && self.s.open[0].first == self.s.next_n
                && self
                    .groups
                    .last()
                    .is_some_and(|g| g.id == self.s.open[0].id)
            {
                self.s.open.pop();
                self.groups.pop();
                self.s.groups -= 1;
            }
            return;
        };
        row.n = self.s.next_n;
        self.s.next_n += 1;
        row.step = self.s.part.and_then(Part::step);
        row.group = self.s.open.last().map(|g| g.id);
        self.rows.push(row);
    }
}

/// Live rows' cells, saved as runs of one style: `[style, text]`, the text
/// with combining marks after their characters. A wide character's second
/// cell comes back from its width.
mod cells {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use unicode_width::UnicodeWidthChar;

    use crate::Cell;

    pub(super) fn serialize<S: Serializer>(cells: &[Cell], s: S) -> Result<S::Ok, S::Error> {
        let mut runs: Vec<(u16, String)> = Vec::new();
        for c in cells.iter().filter(|c| !c.is_continuation()) {
            match runs.last_mut() {
                Some((style, text)) if *style == c.style => text.push(c.ch),
                _ => runs.push((c.style, c.ch.to_string())),
            }
            if let Some(comb) = &c.marks {
                runs.last_mut().expect("just pushed").1.push_str(comb);
            }
        }
        runs.serialize(s)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Cell>, D::Error> {
        let runs: Vec<(u16, String)> = Vec::deserialize(d)?;
        let mut cells: Vec<Cell> = Vec::new();
        for (style, text) in runs {
            for ch in text.chars() {
                match ch.width().unwrap_or(0) {
                    0 => {
                        if let Some(base) = cells.iter_mut().rev().find(|c| !c.is_continuation()) {
                            let mut comb = base.marks.take().map(String::from).unwrap_or_default();
                            comb.push(ch);
                            base.marks = Some(comb.into_boxed_str());
                        }
                    }
                    2 => {
                        cells.push(Cell::new(ch, style));
                        cells.push(Cell::continuation(style));
                    }
                    _ => cells.push(Cell::new(ch, style)),
                }
            }
        }
        Ok(cells)
    }
}
