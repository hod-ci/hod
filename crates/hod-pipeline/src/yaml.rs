//! A YAML tree with source positions, built from yaml-rust2's parser events.
//!
//! Scalars stay strings: `on`, `yes` and `0` are text, never booleans or
//! numbers, so the compiler decides what each value means.

use yaml_rust2::parser::{Event, MarkedEventReceiver, Parser};
use yaml_rust2::scanner::{Marker, TScalarStyle};

use crate::diag::Pos;

/// One YAML node.
#[derive(Debug, Clone)]
pub(crate) struct Node {
    pub kind: Kind,
    /// Where the node starts. For quoted scalars this is the opening quote.
    pub pos: Pos,
}

#[derive(Debug, Clone)]
pub(crate) enum Kind {
    Scalar(Scalar),
    Seq(Vec<Node>),
    Map(Vec<(Node, Node)>),
    /// `*name`. Not supported; reported where it is used.
    Alias,
}

#[derive(Debug, Clone)]
pub(crate) struct Scalar {
    pub value: String,
    pub style: TScalarStyle,
    /// Byte offset in the file where `value` starts, if the value appears
    /// there verbatim (single line, no escapes). Exact error columns inside
    /// expressions need it.
    pub verbatim_at: Option<usize>,
}

impl Node {
    /// `~`, `null`, or nothing at all.
    pub fn is_null(&self) -> bool {
        match &self.kind {
            Kind::Scalar(s) => {
                s.style == TScalarStyle::Plain
                    && matches!(s.value.as_str(), "" | "~" | "null" | "Null" | "NULL")
            }
            _ => false,
        }
    }

    /// The value of `key` in this mapping: the first one, as the compiler
    /// keeps the first of duplicate keys. `None` if this isn't a mapping.
    pub fn get(&self, key: &str) -> Option<&Node> {
        let Kind::Map(pairs) = &self.kind else {
            return None;
        };
        pairs.iter().find_map(|(k, v)| match &k.kind {
            Kind::Scalar(s) if s.value == key => Some(v),
            _ => None,
        })
    }
}

/// A YAML syntax error.
#[derive(Debug)]
pub(crate) struct YamlError {
    pub pos: Pos,
    pub message: String,
}

/// Parses `src`, which must hold exactly one document.
pub(crate) fn parse(src: &str) -> Result<Node, YamlError> {
    let mut b = Builder {
        src,
        lines: line_starts(src),
        stack: Vec::new(),
        docs: Vec::new(),
    };
    Parser::new_from_str(src)
        .load(&mut b, true)
        .map_err(|e| YamlError {
            pos: Pos {
                line: line_or_column(e.marker().line()),
                column: line_or_column(e.marker().col() + 1),
            },
            message: e.info().to_string(),
        })?;
    let mut docs = b.docs.into_iter();
    match (docs.next(), docs.next()) {
        (Some(doc), None) => Ok(doc),
        (None, _) => Err(YamlError {
            pos: Pos { line: 1, column: 1 },
            message: "the file is empty".into(),
        }),
        (Some(_), Some(second)) => Err(YamlError {
            pos: second.pos,
            message: "the file must contain exactly one YAML document".into(),
        }),
    }
}

/// Byte offset of the start of each line.
fn line_starts(src: &str) -> Vec<usize> {
    std::iter::once(0)
        .chain(src.match_indices('\n').map(|(i, _)| i + 1))
        .collect()
}

/// Converts a 1-based line and column (in characters) to a byte offset.
#[cfg(test)]
pub(crate) fn byte_offset(src: &str, pos: Pos) -> Option<usize> {
    let start = *line_starts(src).get(pos.line.checked_sub(1)? as usize)?;
    let line = &src[start..];
    let col = pos.column.checked_sub(1)? as usize;
    line.char_indices()
        .map(|(i, _)| i)
        .chain(std::iter::once(line.len()))
        .nth(col)
        .map(|i| start + i)
}

/// Converts a byte offset to a 1-based line and column (in characters).
pub(crate) fn position(src: &str, offset: usize) -> Pos {
    let offset = offset.min(src.len());
    let before = &src[..offset];
    let line_start = before.rfind('\n').map_or(0, |i| i + 1);
    Pos {
        line: line_or_column(before.matches('\n').count() + 1),
        column: line_or_column(src[line_start..offset].chars().count() + 1),
    }
}

/// A line or column number. Saturates in files of over 4 billion lines.
fn line_or_column(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

enum Frame {
    Seq(Pos, Vec<Node>),
    Map(Pos, Vec<(Node, Node)>, Option<Node>),
}

struct Builder<'a> {
    src: &'a str,
    lines: Vec<usize>,
    stack: Vec<Frame>,
    docs: Vec<Node>,
}

impl Builder<'_> {
    fn pos(&self, m: Marker) -> Pos {
        Pos {
            line: line_or_column(m.line()),
            column: line_or_column(m.col() + 1),
        }
    }

    fn byte_at(&self, m: Marker) -> Option<usize> {
        let start = *self.lines.get(m.line().checked_sub(1)?)?;
        let line = &self.src[start..];
        line.char_indices()
            .map(|(i, _)| i)
            .chain(std::iter::once(line.len()))
            .nth(m.col())
            .map(|i| start + i)
    }

    fn push(&mut self, node: Node) {
        match self.stack.last_mut() {
            None => self.docs.push(node),
            Some(Frame::Seq(_, items)) => items.push(node),
            Some(Frame::Map(_, entries, key)) => match key.take() {
                None => *key = Some(node),
                Some(k) => entries.push((k, node)),
            },
        }
    }
}

impl MarkedEventReceiver for Builder<'_> {
    fn on_event(&mut self, ev: Event, mark: Marker) {
        match ev {
            Event::Scalar(value, style, ..) => {
                let quote = matches!(
                    style,
                    TScalarStyle::SingleQuoted | TScalarStyle::DoubleQuoted
                ) as usize;
                let verbatim_at = match style {
                    TScalarStyle::Plain
                    | TScalarStyle::SingleQuoted
                    | TScalarStyle::DoubleQuoted => self
                        .byte_at(mark)
                        .map(|b| b + quote)
                        .filter(|&b| self.src[b..].starts_with(value.as_str())),
                    _ => None,
                };
                let pos = self.pos(mark);
                self.push(Node {
                    kind: Kind::Scalar(Scalar {
                        value,
                        style,
                        verbatim_at,
                    }),
                    pos,
                });
            }
            Event::Alias(_) => {
                let pos = self.pos(mark);
                self.push(Node {
                    kind: Kind::Alias,
                    pos,
                });
            }
            Event::SequenceStart(..) => self.stack.push(Frame::Seq(self.pos(mark), Vec::new())),
            Event::MappingStart(..) => {
                self.stack
                    .push(Frame::Map(self.pos(mark), Vec::new(), None))
            }
            Event::SequenceEnd | Event::MappingEnd => {
                let node = match self.stack.pop() {
                    Some(Frame::Seq(pos, items)) => Node {
                        kind: Kind::Seq(items),
                        pos,
                    },
                    // A block mapping's start event is at its first ':'; use the first key.
                    Some(Frame::Map(pos, entries, _)) => {
                        let pos = entries.first().map_or(pos, |(k, _)| k.pos.min(pos));
                        Node {
                            kind: Kind::Map(entries),
                            pos,
                        }
                    }
                    None => return,
                };
                self.push(node);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scalar(n: &Node) -> &Scalar {
        match &n.kind {
            Kind::Scalar(s) => s,
            k => panic!("not a scalar: {k:?}"),
        }
    }

    #[test]
    fn positions_and_verbatim_offsets() {
        let src = "é: 'ünï x'\nk: \"a\\tb\"\nn:\nl: [1, two]\n";
        let root = parse(src).unwrap();
        let Kind::Map(entries) = &root.kind else {
            panic!()
        };
        let v = scalar(&entries[0].1);
        assert_eq!(
            entries[0].1.pos,
            Pos { line: 1, column: 4 },
            "the opening quote"
        );
        assert_eq!(&src[v.verbatim_at.unwrap()..][..v.value.len()], "ünï x");
        assert_eq!(
            scalar(&entries[1].1).verbatim_at,
            None,
            "escapes make it inexact"
        );
        assert!(entries[2].1.is_null());
        assert!(matches!(&entries[3].1.kind, Kind::Seq(items) if items.len() == 2));
    }

    #[test]
    fn block_mapping_starts_at_its_first_key() {
        let root = parse(
            "steps:
  - run: make
    dir: x
",
        )
        .unwrap();
        let Kind::Map(entries) = &root.kind else {
            panic!()
        };
        let Kind::Seq(steps) = &entries[0].1.kind else {
            panic!()
        };
        assert_eq!(steps[0].pos, Pos { line: 2, column: 5 });
        assert_eq!(root.pos, Pos { line: 1, column: 1 });
    }

    #[test]
    fn offsets_round_trip() {
        let src = "aé\nbc";
        for off in [0, 1, 3, 4, 5, 6] {
            assert_eq!(
                byte_offset(src, position(src, off)),
                Some(off),
                "offset {off}"
            );
        }
    }

    #[test]
    fn errors() {
        assert!(parse("a: [1").is_err());
        assert_eq!(parse("").err().unwrap().message, "the file is empty");
        assert!(
            parse("a: 1\n---\nb: 2\n")
                .err()
                .unwrap()
                .message
                .contains("exactly one")
        );
    }
}
