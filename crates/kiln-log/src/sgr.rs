//! The pen: SGR (`CSI … m`) styles and OSC 8 links.

use kiln_api::{LogColor, LogStyle};
use vte::Params;

use crate::Core;

/// The longest link kept; longer ones are dropped.
const MAX_LINK: usize = 4096;

fn byte(n: u16) -> u8 {
    u8::try_from(n).unwrap_or(u8::MAX)
}

/// An extended colour's arguments, after the 38, 48 or 58: `5;n` or
/// `2;r;g;b` (from `rest` when they came as separate parameters), or the
/// same after colons (`sub`, the 38's own subparameters).
fn extended<'a>(sub: &[u16], rest: &mut impl Iterator<Item = &'a [u16]>) -> Option<LogColor> {
    if sub.len() > 1 {
        return match sub[1] {
            5 => sub.get(2).map(|&n| LogColor::Index(byte(n))),
            // `38:2:cs:r:g:b`, with the colour space ID, or `38:2:r:g:b`.
            2 if sub.len() >= 6 => Some(LogColor::Rgb([byte(sub[3]), byte(sub[4]), byte(sub[5])])),
            2 if sub.len() == 5 => Some(LogColor::Rgb([byte(sub[2]), byte(sub[3]), byte(sub[4])])),
            _ => None,
        };
    }
    match rest.next()?.first()? {
        5 => rest.next().map(|p| LogColor::Index(byte(p[0]))),
        2 => {
            let mut c = [0; 3];
            for v in &mut c {
                *v = byte(rest.next()?[0]);
            }
            Some(LogColor::Rgb(c))
        }
        _ => None,
    }
}

impl Core {
    fn set_pen(&mut self, f: impl FnOnce(&mut LogStyle)) {
        f(&mut self.s.pen);
        self.pen_id = None;
    }

    /// Applies `CSI … m`.
    pub(crate) fn sgr(&mut self, params: &Params) {
        if params.is_empty() {
            self.set_pen(|p| {
                *p = LogStyle {
                    link: p.link.take(),
                    ..LogStyle::default()
                }
            });
            return;
        }
        let mut it = params.iter();
        while let Some(p) = it.next() {
            let n = p[0];
            match n {
                // Resets keep the link: links are OSC 8's alone.
                0 => self.set_pen(|p| {
                    *p = LogStyle {
                        link: p.link.take(),
                        ..LogStyle::default()
                    }
                }),
                1 => self.set_pen(|p| p.bold = true),
                2 => self.set_pen(|p| p.dim = true),
                3 => self.set_pen(|p| p.italic = true),
                // `4:0` is no underline; `4:n` other kinds of underline.
                4 => {
                    let on = p.get(1).is_none_or(|&k| k != 0);
                    self.set_pen(|s| s.underline = on);
                }
                7 => self.set_pen(|p| p.inverse = true),
                9 => self.set_pen(|p| p.strike = true),
                21 => self.set_pen(|p| p.underline = true),
                22 => self.set_pen(|p| {
                    p.bold = false;
                    p.dim = false;
                }),
                23 => self.set_pen(|p| p.italic = false),
                24 => self.set_pen(|p| p.underline = false),
                27 => self.set_pen(|p| p.inverse = false),
                29 => self.set_pen(|p| p.strike = false),
                30..=37 => self.set_pen(|s| s.fg = Some(LogColor::Index(byte(n - 30)))),
                38 => {
                    let c = extended(p, &mut it);
                    if c.is_some() {
                        self.set_pen(|s| s.fg = c);
                    }
                }
                39 => self.set_pen(|s| s.fg = None),
                40..=47 => self.set_pen(|s| s.bg = Some(LogColor::Index(byte(n - 40)))),
                48 => {
                    let c = extended(p, &mut it);
                    if c.is_some() {
                        self.set_pen(|s| s.bg = c);
                    }
                }
                49 => self.set_pen(|s| s.bg = None),
                // Underline colour: its arguments are read and dropped.
                58 => {
                    let _ = extended(p, &mut it);
                }
                90..=97 => self.set_pen(|s| s.fg = Some(LogColor::Index(byte(n - 90 + 8)))),
                100..=107 => self.set_pen(|s| s.bg = Some(LogColor::Index(byte(n - 100 + 8)))),
                // Blinking, fonts, overlines and the rest.
                _ => self.s.ignored += 1,
            }
        }
    }

    /// Applies OSC 8: starts a link to `uri`, or ends one if it's empty.
    /// Only `http` and `https` links are kept, without control characters.
    pub(crate) fn link(&mut self, uri: &[u8]) {
        let link = std::str::from_utf8(uri)
            .ok()
            .filter(|u| !u.is_empty() && u.len() <= MAX_LINK)
            .map(|u| u.chars().filter(|c| !c.is_control()).collect::<String>())
            .filter(|u| {
                let lower = u.to_ascii_lowercase();
                lower.starts_with("https://") || lower.starts_with("http://")
            });
        self.set_pen(|p| p.link = link);
    }
}
