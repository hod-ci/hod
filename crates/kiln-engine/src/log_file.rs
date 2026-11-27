//! A job's log files (`logs/00-setup.log`, `logs/<NN>.log`,
//! `logs/service-<name>.log`). A file that can't be created or written
//! doesn't stop the job, but says so once, so a missing or cut log is never
//! silent: the caller shows the warning in the live log, which goes over
//! another path.

use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;

/// One log file, written line by line.
pub(crate) struct LogFile {
    path: PathBuf,
    file: Option<fs::File>,
    /// Why the file stopped taking lines, until it is reported.
    error: Option<io::Error>,
}

impl LogFile {
    /// Creates (or truncates) the file at `path`.
    pub(crate) fn create(path: PathBuf) -> LogFile {
        match fs::File::create(&path) {
            Ok(f) => LogFile {
                path,
                file: Some(f),
                error: None,
            },
            Err(e) => LogFile {
                path,
                file: None,
                error: Some(e),
            },
        }
    }

    /// Appends `line`, already masked. Returns a warning to show the first
    /// time the file can't take it; after that, lines are dropped quietly.
    pub(crate) fn write(&mut self, line: &str) -> Option<String> {
        if let Some(f) = self.file.as_mut()
            && let Err(e) = writeln!(f, "{line}")
        {
            self.file = None;
            self.error = Some(e);
        }
        self.error.take().map(|e| {
            format!(
                "kiln: the log file {} is incomplete: {e}",
                self.path.display()
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_lines() {
        let dir = std::env::temp_dir().join(format!("kiln-log-file-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("01.log");
        let mut f = LogFile::create(path.clone());
        assert_eq!(f.write("one"), None);
        assert_eq!(f.write("two"), None);
        drop(f);
        assert_eq!(fs::read_to_string(&path).unwrap(), "one\ntwo\n");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_file_that_cant_be_made_warns_once() {
        let path = PathBuf::from("/nonexistent/kiln/logs/01.log");
        let mut f = LogFile::create(path);
        let warning = f.write("one").expect("a warning");
        assert!(
            warning.starts_with("kiln: the log file /nonexistent/kiln/logs/01.log is incomplete: "),
            "{warning}"
        );
        assert_eq!(f.write("two"), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_full_disk_warns_once() {
        let mut f = LogFile::create(PathBuf::from("/dev/full"));
        assert!(f.write("one").is_some());
        assert_eq!(f.write("two"), None);
    }
}
