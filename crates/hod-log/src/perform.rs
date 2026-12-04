//! `vte`'s callbacks, applied to the model (logs.md, section 2, "Applying
//! the input"). What isn't applied is counted.

use vte::{Params, Perform};

use crate::Core;

/// Applies what the parser finds. `dispatched`: a sequence ended, so the
/// parser is at rest; `Model::feed` stops there to note where.
pub(crate) struct Perf<'a> {
    pub(crate) c: &'a mut Core,
    pub(crate) dispatched: bool,
}

/// Applies nothing: replays bytes into a fresh parser on restore.
pub(crate) struct Mute;

impl Perform for Mute {}

/// A parameter, with `default` for 0 or absent (as for cursor counts).
fn arg(params: &Params, i: usize, default: u16) -> usize {
    match params.iter().nth(i).map(|p| p[0]) {
        None | Some(0) => usize::from(default),
        Some(n) => usize::from(n),
    }
}

/// Whether a sequence has no parameters: the parser gives an absent one as 0,
/// so `CSI s` comes as one 0, never as none.
fn bare(params: &Params) -> bool {
    params.iter().all(|p| p.iter().all(|&v| v == 0))
}

impl Perform for Perf<'_> {
    fn print(&mut self, c: char) {
        self.c.print(c);
    }

    fn execute(&mut self, byte: u8) {
        let c = &mut *self.c;
        if c.s.alt {
            return;
        }
        match byte {
            b'\n' | 0x0b | 0x0c => c.newline(),
            b'\r' => c.carriage_return(),
            0x08 => {
                let col = c.s.col.saturating_sub(1);
                c.column(col);
            }
            b'\t' => c.tab(),
            // Bells, and switching character sets.
            0x07 | 0x0e | 0x0f => c.s.ignored += 1,
            // Other controls show as their symbols (␀, ␛, ...).
            0x00..=0x1f => c.print(char::from_u32(0x2400 + u32::from(byte)).unwrap_or('\u{fffd}')),
            0x7f => c.print('\u{2421}'),
            // C1 controls, from bytes that aren't UTF-8.
            _ => c.print('\u{fffd}'),
        }
    }

    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], ignore: bool, action: char) {
        self.dispatched = true;
        let c = &mut *self.c;
        if ignore {
            c.s.ignored += 1;
            return;
        }
        let private = intermediates == b"?";
        if private {
            let alt = params.iter().any(|p| matches!(p[0], 47 | 1047 | 1049));
            match action {
                'h' if alt => c.enter_alt(),
                'l' if alt => c.leave_alt(),
                _ => c.s.ignored += 1,
            }
            return;
        }
        if c.s.alt || !intermediates.is_empty() {
            c.s.ignored += 1;
            return;
        }
        match action {
            'm' => c.sgr(params),
            'A' => c.up(arg(params, 0, 1)),
            'B' => c.down(arg(params, 0, 1)),
            'C' => {
                let col = c.s.col + arg(params, 0, 1);
                c.column(col);
            }
            'D' => {
                let col = c.s.col.saturating_sub(arg(params, 0, 1));
                c.column(col);
            }
            'E' => {
                c.down(arg(params, 0, 1));
                c.column(0);
            }
            'F' => {
                c.up(arg(params, 0, 1));
                c.column(0);
            }
            'G' | '`' => c.column(arg(params, 0, 1) - 1),
            'H' | 'f' => {
                c.goto_row(arg(params, 0, 1) - 1);
                c.column(arg(params, 1, 1) - 1);
            }
            'd' => c.goto_row(arg(params, 0, 1) - 1),
            'K' => c.erase_line(params.iter().next().map_or(0, |p| p[0])),
            'J' => c.erase_display(params.iter().next().map_or(0, |p| p[0])),
            'X' => c.erase_chars(arg(params, 0, 1)),
            'P' => c.delete_chars(arg(params, 0, 1)),
            '@' => c.insert_chars(arg(params, 0, 1)),
            // With parameters it is DECSLRM, the left and right margins.
            's' if bare(params) => c.save_cursor(),
            'u' => c.restore_cursor(),
            _ => c.s.ignored += 1,
        }
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], _ignore: bool, byte: u8) {
        self.dispatched = true;
        let c = &mut *self.c;
        if c.s.alt || !intermediates.is_empty() {
            c.s.ignored += 1;
            return;
        }
        match byte {
            b'7' => c.save_cursor(),
            b'8' => c.restore_cursor(),
            b'c' => c.reset(),
            b'D' => {
                let col = c.s.col;
                c.newline();
                c.column(col);
            }
            b'E' => c.newline(),
            b'M' => c.up(1),
            _ => c.s.ignored += 1,
        }
    }

    fn osc_dispatch(&mut self, params: &[&[u8]], bell_terminated: bool) {
        // Ended by `ESC \`, the parser is still on its `ESC`: at rest only
        // after the `\` (esc_dispatch).
        self.dispatched = bell_terminated;
        let c = &mut *self.c;
        match params {
            [b"8", _, uri @ ..] if !c.s.alt => c.link(&uri.join(&b';')),
            _ => c.s.ignored += 1,
        }
    }

    fn hook(&mut self, _params: &Params, _intermediates: &[u8], _ignore: bool, _action: char) {
        self.c.s.ignored += 1;
    }

    fn terminated(&self) -> bool {
        self.dispatched
    }
}
