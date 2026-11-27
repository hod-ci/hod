//! Problems found while compiling a pipeline and the components it uses.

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
    /// The file it is in when that isn't the pipeline file, such as a
    /// component's `component.yaml`.
    pub path: Option<String>,
}

/// Every problem found while compiling a pipeline file and the components
/// it uses. Displays as `path:line:col: message` lines, the pipeline file's
/// first, each file's sorted by position.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Diagnostics {
    /// The pipeline file.
    pub path: String,
    /// The problems, in the order they were found.
    pub items: Vec<Diagnostic>,
    /// The file new problems are in, when not the pipeline file.
    #[cfg(feature = "compile")]
    pub(crate) current: Option<String>,
}

impl Diagnostics {
    #[cfg(feature = "compile")]
    pub(crate) fn new(path: &str) -> Self {
        Diagnostics {
            path: path.to_string(),
            items: Vec::new(),
            current: None,
        }
    }

    #[cfg(feature = "compile")]
    pub(crate) fn add(&mut self, pos: Pos, message: impl Into<String>) {
        self.items.push(Diagnostic {
            line: pos.line,
            column: pos.column,
            message: message.into(),
            path: self.current.clone(),
        });
    }

    /// Whether there are no problems.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The problems sorted by file (the pipeline file's first), then by
    /// position.
    pub fn sorted(&self) -> Vec<&Diagnostic> {
        let mut items: Vec<&Diagnostic> = self.items.iter().collect();
        items.sort_by_key(|d| (d.path.is_some(), d.path.clone(), d.line, d.column));
        items
    }

    /// The file `d` is in.
    pub fn path_of<'a>(&'a self, d: &'a Diagnostic) -> &'a str {
        d.path.as_deref().unwrap_or(&self.path)
    }
}

impl fmt::Display for Diagnostics {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, d) in self.sorted().into_iter().enumerate() {
            if i > 0 {
                writeln!(f)?;
            }
            write!(
                f,
                "{}:{}:{}: {}",
                self.path_of(d),
                d.line,
                d.column,
                d.message
            )?;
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
