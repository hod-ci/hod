//! Helpers for tests of the server and its clients.

use std::path::{Path, PathBuf};
use std::process::Command;

use uuid::Uuid;

/// A git repository in a temporary directory, deleted on drop.
pub struct GitRepo {
    /// The working tree.
    pub dir: PathBuf,
}

impl GitRepo {
    /// A repository whose default branch is `trunk`, with one commit holding
    /// `files`.
    pub fn new(name: &str, files: &[(&str, &str)]) -> GitRepo {
        let dir = std::env::temp_dir().join(format!(
            "kiln-fixture-{name}-{}-{}",
            std::process::id(),
            Uuid::now_v7()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let f = GitRepo { dir };
        f.git(&["init", "--quiet", "--initial-branch=trunk"]);
        f.commit(files);
        f
    }

    /// Runs git in the repository; returns its trimmed output.
    pub fn git(&self, args: &[&str]) -> String {
        let out = Command::new("git")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(&self.dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    /// Commits `files`; returns the commit's SHA.
    pub fn commit(&self, files: &[(&str, &str)]) -> String {
        for (path, content) in files {
            let p = self.dir.join(path);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, content).unwrap();
        }
        self.git(&["add", "-A"]);
        self.git(&["commit", "--quiet", "--allow-empty", "-m", "commit"]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// The repository's `file://` URL.
    pub fn url(&self) -> String {
        format!("file://{}", self.dir.display())
    }

    /// The working tree.
    pub fn path(&self) -> &Path {
        &self.dir
    }
}

impl Drop for GitRepo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
