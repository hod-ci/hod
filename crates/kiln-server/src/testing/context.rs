//! [`TestContext`]: what an integration test sets up, in one place
//! (docs/design/testing.md, section 4).

use std::path::{Path, PathBuf};
use std::process::Command;

use super::{ForgejoServer, TestOptions, TestServer};

/// A test's sandbox, and the servers it starts. Made with
/// [`test_context!`](crate::test_context), which knows the test binary's
/// temporary directory:
///
/// ```ignore
/// let Some(ctx) = test_context!().with_server(TestOptions::default()).await else {
///     return;
/// };
/// let out = ctx.command(env!("CARGO_BIN_EXE_kiln")).arg("validate").output().unwrap();
/// insta::assert_snapshot!(ctx.filter(&String::from_utf8_lossy(&out.stdout)));
/// ```
///
/// The sandbox is a directory of its own, named after the nextest run and
/// the test, so two runs from one tree, or two tests, never share a path.
/// It is removed when the context is dropped; what a job left there owned by
/// root stays, under a name no later run reuses.
pub struct TestContext {
    /// The sandbox directory.
    root: PathBuf,
    /// The test server, once [`TestContext::with_server`] started it.
    pub server: Option<TestServer>,
    /// The Forgejo, once [`TestContext::with_forgejo`] started it.
    pub forgejo: Option<ForgejoServer>,
}

/// A [`TestContext`] in this test binary's temporary directory.
#[macro_export]
macro_rules! test_context {
    () => {
        $crate::testing::TestContext::new(::std::path::Path::new(env!("CARGO_TARGET_TMPDIR")))
    };
}

impl TestContext {
    /// A context whose sandbox is under `tmp` (the test binary's
    /// `CARGO_TARGET_TMPDIR`; use [`test_context!`](crate::test_context)).
    pub fn new(tmp: &Path) -> TestContext {
        let root = sandbox_dir(tmp);
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["home", "config", "cache", "data", "work"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        TestContext {
            root,
            server: None,
            forgejo: None,
        }
    }

    /// Starts a test server with `opts`, or `None` when the test can't run
    /// here (no Postgres), as [`TestServer::start_opts`].
    pub async fn with_server(mut self, opts: TestOptions) -> Option<TestContext> {
        self.server = Some(TestServer::start_opts(opts).await?);
        Some(self)
    }

    /// Starts, or joins, the shared test Forgejo, as
    /// [`ForgejoServer::start`].
    pub async fn with_forgejo(mut self) -> Option<TestContext> {
        self.forgejo = Some(ForgejoServer::start().await?);
        Some(self)
    }

    /// The test server.
    ///
    /// # Panics
    /// When none was started.
    pub fn server(&self) -> &TestServer {
        self.server
            .as_ref()
            .expect("no test server: use with_server")
    }

    /// The sandbox directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// A directory `name` in the sandbox, created empty.
    pub fn dir(&self, name: &str) -> PathBuf {
        let dir = self.root.join("work").join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A path `name` in the sandbox, not created.
    pub fn path(&self, name: &str) -> PathBuf {
        self.root.join("work").join(name)
    }

    /// `program` with the sandbox's environment ([`TestContext::sandbox`]),
    /// run in the sandbox's work directory.
    pub fn command(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut c = Command::new(program);
        self.sandbox(&mut c);
        c
    }

    /// Keeps `c` from the developer's machine: its home, config, cache and
    /// data directories are the sandbox's, git reads no global config and
    /// stops looking for a repository at the sandbox, output is 100 columns
    /// without colour, and the variables that point Kiln at a server are
    /// unset (tests set what they need).
    pub fn sandbox(&self, c: &mut Command) {
        let r = &self.root;
        c.current_dir(r.join("work"))
            .env("HOME", r.join("home"))
            .env("XDG_CONFIG_HOME", r.join("config"))
            .env("XDG_CACHE_HOME", r.join("cache"))
            .env("XDG_DATA_HOME", r.join("data"))
            .env("KILN_CONFIG_DIR", r.join("config").join("kiln"))
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CEILING_DIRECTORIES", r)
            .env("COLUMNS", "100")
            .env("NO_COLOR", "1");
        for var in [
            "KILN_SERVER",
            "KILN_TOKEN",
            "KILN_ORG",
            "CI",
            "CLICOLOR_FORCE",
        ] {
            c.env_remove(var);
        }
    }

    /// `text` with what varies from run to run replaced by placeholders,
    /// for snapshots (docs/design/testing.md, section 2): the sandbox's
    /// path (`[TMP]`), the test server's URL (`[SERVER]`), the Forgejo's
    /// (`[FORGEJO]`), UUIDs (`[ID]`), commit SHAs (`[SHA]`), RFC 3339 times
    /// (`[TIME]`) and durations (`[DURATION]`).
    pub fn filter(&self, text: &str) -> String {
        let mut out = text.replace(&*self.root.to_string_lossy(), "[TMP]");
        if let Some(s) = &self.server {
            out = out.replace(&s.url, "[SERVER]");
        }
        if let Some(f) = &self.forgejo {
            out = out.replace(&f.url, "[FORGEJO]");
        }
        filter_common(&out)
    }
}

impl Drop for TestContext {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// The placeholders of [`TestContext::filter`] that need no context.
pub fn filter_common(text: &str) -> String {
    use std::sync::LazyLock;

    use regex::Regex;
    static FILTERS: LazyLock<Vec<(Regex, &str)>> = LazyLock::new(|| {
        [
            (
                r"\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b",
                "[ID]",
            ),
            (r"\b[0-9a-f]{40}\b", "[SHA]"),
            (
                r"\b\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(\.\d+)?(Z|[+-]\d{2}:?\d{2})?\b",
                "[TIME]",
            ),
            (r"\b\d+(\.\d+)?(ms|µs|ns|s|m)\b", "[DURATION]"),
        ]
        .into_iter()
        .map(|(re, to)| (Regex::new(re).unwrap(), to))
        .collect()
    });
    let mut out = text.to_string();
    for (re, to) in FILTERS.iter() {
        out = re.replace_all(&out, *to).into_owned();
    }
    out
}

/// The sandbox directory of this test, under `tmp`: named after the nextest
/// run and the test, so no other test or run shares it.
pub fn sandbox_dir(tmp: &Path) -> PathBuf {
    static PRUNED: std::sync::Once = std::sync::Once::new();
    PRUNED.call_once(|| prune_runs(tmp));
    tmp.join(run_dir()).join(test_dir())
}

/// Removes the directories of runs from more than a day ago, as far as it
/// can: files a job left owned by root stay.
fn prune_runs(tmp: &Path) {
    let day = std::time::Duration::from_secs(24 * 3600);
    let Ok(entries) = std::fs::read_dir(tmp) else {
        return;
    };
    for e in entries.flatten() {
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > day);
        if old && e.file_name().to_string_lossy().starts_with("run-") {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

/// This run's directory: `run-<id>` from nextest's run ID, or the process's
/// ID under `cargo test`, which runs a binary's tests in one process.
fn run_dir() -> String {
    match std::env::var("NEXTEST_RUN_ID") {
        Ok(id) if !id.is_empty() => format!("run-{}", &id[..id.len().min(8)]),
        _ => format!("run-pid{}", std::process::id()),
    }
}

/// This test's directory: its name from nextest, or the thread's name,
/// which `cargo test` sets to the test's.
fn test_dir() -> String {
    let name = std::env::var("NEXTEST_TEST_NAME")
        .ok()
        .or_else(|| std::thread::current().name().map(str::to_string))
        .unwrap_or_else(|| uuid::Uuid::now_v7().simple().to_string());
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_filters_hide_what_varies() {
        let text = "run 0195d1c2-7b3a-7c00-8000-0123456789ab at 2026-11-25T20:21:18.123Z \
                    on 82b3d5ae55f7080f1e6022629cdb57bfae7cccc7 took 1.25s";
        assert_eq!(
            filter_common(text),
            "run [ID] at [TIME] on [SHA] took [DURATION]"
        );
    }

    #[test]
    fn a_context_sandboxes_commands_and_cleans_up() {
        let tmp = std::env::temp_dir().join(format!("kiln-ctx-{}", uuid::Uuid::now_v7().simple()));
        let ctx = TestContext::new(&tmp);
        let root = ctx.root().to_path_buf();
        assert!(root.starts_with(&tmp), "{}", root.display());
        let out = ctx
            .command("sh")
            .args(["-c", "echo $HOME; pwd"])
            .output()
            .unwrap();
        let text = String::from_utf8(out.stdout).unwrap();
        assert_eq!(ctx.filter(&text), "[TMP]/home\n[TMP]/work\n");
        drop(ctx);
        assert!(!root.exists());
        let _ = std::fs::remove_dir_all(tmp);
    }
}
