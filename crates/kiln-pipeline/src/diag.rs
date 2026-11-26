//! Problems found while compiling a pipeline.

use std::fmt;

/// One problem, at a 1-based line and column (0 when unknown).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    /// 1-based line.
    pub line: u32,
    /// 1-based column, in characters.
    pub column: u32,
    /// What is wrong, prefixed with where (`job build: if: ...`).
    pub message: String,
}

/// Every problem found in one file. Displays as `path:line:col: message`
/// lines, sorted by position.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Diagnostics {
    /// The file the problems are in.
    pub path: String,
    /// The problems, in the order they were found.
    pub items: Vec<Diagnostic>,
}

impl Diagnostics {
    #[cfg(feature = "compile")]
    pub(crate) fn new(path: &str) -> Self {
        Diagnostics {
            path: path.to_string(),
            items: Vec::new(),
        }
    }

    #[cfg(feature = "compile")]
    pub(crate) fn add(&mut self, pos: Pos, message: impl Into<String>) {
        self.items.push(Diagnostic {
            line: pos.line,
            column: pos.column,
            message: message.into(),
        });
    }

    /// Whether there are no problems.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The problems sorted by position.
    pub fn sorted(&self) -> Vec<&Diagnostic> {
        let mut items: Vec<&Diagnostic> = self.items.iter().collect();
        items.sort_by_key(|d| (d.line, d.column));
        items
    }
}

impl fmt::Display for Diagnostics {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, d) in self.sorted().into_iter().enumerate() {
            if i > 0 {
                writeln!(f)?;
            }
            write!(f, "{}:{}:{}: {}", self.path, d.line, d.column, d.message)?;
        }
        Ok(())
    }
}

impl std::error::Error for Diagnostics {}

/// A 1-based line and column (in characters). `Pos::default()` is "unknown".
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Pos {
    /// 1-based line.
    pub line: u32,
    /// 1-based column, in characters.
    pub column: u32,
}
