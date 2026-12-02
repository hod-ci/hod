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

    /// Like [`Self::add`], in the file `path` (`None`: the pipeline file).
    #[cfg(feature = "compile")]
    pub(crate) fn add_in(&mut self, path: Option<String>, pos: Pos, message: impl Into<String>) {
        self.items.push(Diagnostic {
            line: pos.line,
            column: pos.column,
            message: message.into(),
            path,
        });
    }

    /// Merges repeats of one problem in a file that several groups or
    /// templates use: the file is compiled once for each, and its problems
    /// differ only in the job's name (`job lint-pr/clippy: …`,
    /// `job lint-main/clippy: …`). The first is kept and names the others.
    #[cfg(feature = "compile")]
    pub(crate) fn merge_repeats(&mut self) {
        /// `job <group>/<job>: <rest>` as (`<group>/<job>`, `<job>: <rest>`).
        fn parts(m: &str) -> Option<(&str, &str)> {
            let rest = m.strip_prefix("job ")?;
            let (name, _) = rest.split_once(": ")?;
            let (group, _) = name.split_once('/')?;
            Some((name, &rest[group.len() + 1..]))
        }
        let mut out: Vec<Diagnostic> = Vec::new();
        let mut also: Vec<Vec<String>> = Vec::new();
        for d in std::mem::take(&mut self.items) {
            let key = d.path.as_ref().and_then(|_| parts(&d.message));
            if let Some((name, key)) = key
                && let Some(i) = out.iter().position(|o| {
                    o.path == d.path
                        && o.line == d.line
                        && o.column == d.column
                        && parts(&o.message).is_some_and(|(_, k)| k == key)
                })
            {
                let name = name.to_string();
                if !also[i].contains(&name) {
                    also[i].push(name);
                }
                continue;
            }
            out.push(d);
            also.push(Vec::new());
        }
        for (d, also) in out.iter_mut().zip(also) {
            if !also.is_empty() {
                d.message = format!("{} (also in job {})", d.message, also.join(", "));
            }
        }
        self.items = out;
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
