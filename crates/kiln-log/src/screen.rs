//! The live area: printing, the cursor and erasing (logs.md, section 2,
//! "Applying the input"). Cursor movement is clamped to the live area, so
//! nothing above it changes.

use kiln_api::LogStyle;
use unicode_width::UnicodeWidthChar;

use crate::{Cell, Core, LIVE_CELLS, LIVE_ROWS, LiveRow, MAX_COLS};

/// Bytes of combining marks one character carries; more are dropped
/// (stacked "zalgo" text).
const MAX_COMBINING: usize = 32;
/// Tab stops.
const TAB: usize = 8;

impl Core {
    fn cur(&mut self) -> &mut LiveRow {
        let row = self.s.row;
        &mut self.s.live[row]
    }

    /// Counts a rewrite of the cursor's row, once per pass of the cursor
    /// back over it.
    fn rewrite(&mut self) {
        let r = self.cur();
        if !r.counted {
            r.rewritten = r.rewritten.saturating_add(1);
            r.counted = true;
        }
    }

    /// The cursor moved back: the next overwrite counts as a rewrite.
    fn moved_back(&mut self) {
        self.cur().counted = false;
    }

    /// Prints a character at the cursor in the pen's style.
    pub(crate) fn print(&mut self, c: char) {
        if self.s.alt {
            return;
        }
        // Text direction overrides can make a line read as something else
        // (Trojan Source): shown, as editors do.
        // DEL and C1 controls arrive as characters (valid UTF-8): shown.
        let c = match c {
            '\u{7f}' => '\u{2421}',
            c if c.is_control() => '\u{fffd}',
            c => c,
        };
        if matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
            for v in format!("<U+{:04X}>", u32::from(c)).chars() {
                self.put(v);
            }
            return;
        }
        self.put(c);
    }

    fn put(&mut self, c: char) {
        let w = c.width().unwrap_or(0);
        let col = self.s.col;
        if w == 0 {
            // A combining mark: onto the character before the cursor.
            let r = self.cur();
            let end = col.min(r.cells.len());
            let Some(base) = r.cells[..end]
                .iter_mut()
                .rev()
                .find(|c| !c.is_continuation())
            else {
                return;
            };
            let comb = base.3.get_or_insert_with(Default::default);
            if comb.len() + c.len_utf8() <= MAX_COMBINING {
                let mut s = comb.to_string();
                s.push(c);
                *comb = s.into_boxed_str();
            }
            return;
        }
        if col + w > MAX_COLS {
            self.cur().cut = true;
            return;
        }
        let pen = self.pen();
        let (ts, kiln) = (self.s.ts, self.s.kiln);
        let r = self.cur();
        if r.ts == 0 {
            r.ts = ts;
        }
        // A row is Kiln's only if Kiln alone wrote it: a program that moves
        // back onto a Kiln row and rewrites it doesn't keep the flag.
        if r.cells.is_empty() {
            r.kiln = kiln;
        } else {
            r.kiln &= kiln;
        }
        if r.cells.len() < col {
            r.cells.resize(col, Cell::blank());
        }
        let overwrites = r.cells[col..(col + w).min(r.cells.len())]
            .iter()
            .any(|c| !c.is_blank());
        // Half of a wide character overwritten: its other half goes blank.
        if r.cells.get(col).is_some_and(Cell::is_continuation) && col > 0 {
            r.cells[col - 1] = Cell::blank();
        }
        if let Some(next) = r.cells.get(col + w)
            && next.is_continuation()
        {
            r.cells[col + w] = Cell::blank();
        }
        let wide = w == 2;
        let cell = Cell(c, pen, if wide { 2 } else { 1 }, None);
        if col < r.cells.len() {
            r.cells[col] = cell;
        } else {
            r.cells.push(cell);
        }
        if wide {
            let cont = Cell('\0', pen, 0, None);
            if col + 1 < r.cells.len() {
                r.cells[col + 1] = cont;
            } else {
                r.cells.push(cont);
            }
        }
        if overwrites {
            self.rewrite();
        }
        self.s.col = col + w;
    }

    /// `\n`: down a row, to column 0, adding a row at the bottom; the
    /// oldest rows become final past the live area's caps.
    pub(crate) fn newline(&mut self) {
        self.s.col = 0;
        if self.s.row + 1 < self.s.live.len() {
            self.s.row += 1;
        } else {
            self.s.live.push(LiveRow::default());
            self.s.row = self.s.live.len() - 1;
        }
        self.trim();
    }

    /// Makes the oldest rows final while the live area is over its caps,
    /// never the cursor's row.
    fn trim(&mut self) {
        while self.s.row > 0
            && (self.s.live.len() > LIVE_ROWS
                || self.s.live.iter().map(|r| r.cells.len()).sum::<usize>() > LIVE_CELLS)
        {
            self.finalize_front();
        }
    }

    /// `\r`.
    pub(crate) fn carriage_return(&mut self) {
        self.s.col = 0;
        self.moved_back();
    }

    /// Cursor up `n` rows, stopping at the live area's top.
    pub(crate) fn up(&mut self, n: usize) {
        self.s.row = self.s.row.saturating_sub(n);
        self.moved_back();
    }

    /// Cursor down `n` rows, stopping at the bottom row.
    pub(crate) fn down(&mut self, n: usize) {
        self.s.row = (self.s.row + n).min(self.s.live.len() - 1);
        self.moved_back();
    }

    /// Cursor to column `col`.
    pub(crate) fn column(&mut self, col: usize) {
        if col < self.s.col {
            self.moved_back();
        }
        self.s.col = col.min(MAX_COLS);
    }

    /// Cursor to row `row` of the screen, counted from the live area's top.
    pub(crate) fn goto_row(&mut self, row: usize) {
        self.s.row = row.min(self.s.live.len() - 1);
        self.moved_back();
    }

    /// A tab: to the next multiple of 8.
    pub(crate) fn tab(&mut self) {
        self.s.col = ((self.s.col / TAB + 1) * TAB).min(MAX_COLS);
    }

    /// Erase in line: 0 from the cursor on, 1 up to it, 2 all of it.
    pub(crate) fn erase_line(&mut self, mode: u16) {
        let col = self.s.col;
        let r = self.cur();
        let erased = match mode {
            0 => {
                let gone = r.cells.iter().skip(col).any(|c| !c.is_blank());
                r.cells.truncate(col);
                gone
            }
            1 => {
                let end = (col + 1).min(r.cells.len());
                let gone = r.cells[..end].iter().any(|c| !c.is_blank());
                r.cells[..end].fill(Cell::blank());
                gone
            }
            2 => {
                let gone = r.cells.iter().any(|c| !c.is_blank());
                r.cells.clear();
                gone
            }
            _ => false,
        };
        if erased {
            self.rewrite();
        }
    }

    /// Erase in display, inside the live area only: 0 from the cursor on,
    /// 1 up to it, 2 and 3 all of it (one empty row is left, the cursor on
    /// it).
    pub(crate) fn erase_display(&mut self, mode: u16) {
        match mode {
            0 => {
                self.erase_line(0);
                self.s.live.truncate(self.s.row + 1);
            }
            1 => {
                let row = self.s.row;
                for r in &mut self.s.live[..row] {
                    r.cells.clear();
                }
                self.erase_line(1);
            }
            2 | 3 => {
                self.s.live = vec![LiveRow::default()];
                self.s.row = 0;
                self.s.saved = None;
            }
            _ => {}
        }
    }

    /// Erase `n` characters from the cursor on, leaving blanks.
    pub(crate) fn erase_chars(&mut self, n: usize) {
        let col = self.s.col;
        let r = self.cur();
        let end = (col + n).min(r.cells.len());
        if col < end {
            r.cells[col..end].fill(Cell::blank());
        }
    }

    /// Delete `n` characters at the cursor; the rest of the row moves left.
    pub(crate) fn delete_chars(&mut self, n: usize) {
        let col = self.s.col;
        let r = self.cur();
        if col < r.cells.len() {
            let end = (col + n).min(r.cells.len());
            r.cells.drain(col..end);
        }
    }

    /// Insert `n` blanks at the cursor; the rest of the row moves right.
    pub(crate) fn insert_chars(&mut self, n: usize) {
        let col = self.s.col;
        let r = self.cur();
        if col < r.cells.len() {
            let n = n.min(MAX_COLS - r.cells.len().min(MAX_COLS));
            r.cells
                .splice(col..col, std::iter::repeat_n(Cell::blank(), n));
        }
    }

    /// `ESC 7`, `CSI s`.
    pub(crate) fn save_cursor(&mut self) {
        self.s.saved = Some((self.s.live.len() - 1 - self.s.row, self.s.col));
    }

    /// `ESC 8`, `CSI u`: back to the saved cursor, which keeps its distance
    /// from the bottom (rows may have become final since).
    pub(crate) fn restore_cursor(&mut self) {
        if let Some((from_bottom, col)) = self.s.saved {
            self.s.row = (self.s.live.len() - 1).saturating_sub(from_bottom);
            self.column(col);
            self.moved_back();
        }
    }

    /// A full-screen program starts (`CSI ?1049h`): what it draws isn't
    /// kept; one row of Kiln's says it ran.
    pub(crate) fn enter_alt(&mut self) {
        if self.s.alt {
            return;
        }
        let r = &self.s.live[self.s.row];
        if self.s.col > 0 || !r.cells.is_empty() {
            self.newline();
        }
        let (pen, kiln) = (std::mem::take(&mut self.s.pen), self.s.kiln);
        self.pen_id = None;
        self.s.kiln = true;
        for c in "(a full-screen program ran here; what it drew isn't kept)".chars() {
            self.put(c);
        }
        self.s.kiln = kiln;
        self.s.pen = pen;
        self.pen_id = None;
        self.newline();
        self.s.alt = true;
    }

    /// The full-screen program ended.
    pub(crate) fn leave_alt(&mut self) {
        self.s.alt = false;
    }

    /// `ESC c`: a full reset of the live area and pen.
    pub(crate) fn reset(&mut self) {
        self.erase_display(2);
        self.s.col = 0;
        self.s.pen = LogStyle::default();
        self.pen_id = None;
    }
}
