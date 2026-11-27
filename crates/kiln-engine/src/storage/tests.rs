use super::*;

const DAY: Duration = Duration::from_secs(24 * 3600);

/// A state directory of its own, removed when dropped.
struct State(PathBuf);

impl State {
    fn new(name: &str) -> State {
        let dir =
            std::env::temp_dir().join(format!("kiln-prune-caches-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        State(dir)
    }

    fn storage(&self) -> LocalStorage {
        LocalStorage::new(&self.0, &self.0.join("run"))
    }

    /// Stores a step cache entry of `bytes` bytes, last used `age` ago.
    fn step(&self, key: &str, bytes: usize, age: Duration) -> PathBuf {
        let staged = self.0.join("staged");
        fs::create_dir_all(&staged).unwrap();
        fs::write(staged.join("f"), vec![0u8; bytes]).unwrap();
        self.storage().cache_put(key, &staged).unwrap();
        let entry = self.0.join("steps").join(key);
        set_age(&entry.join("done"), age);
        entry
    }

    /// Stores a dependency cache entry of `bytes` bytes, last used `age` ago.
    fn deps(&self, family: &str, key: &str, bytes: usize, age: Duration) -> PathBuf {
        let staged = self.0.join("staged");
        fs::create_dir_all(staged.join("p0")).unwrap();
        fs::write(staged.join("p0/f"), vec![0u8; bytes]).unwrap();
        self.storage().deps_put(family, key, &staged).unwrap();
        let entry = self.0.join("deps").join(family).join(key);
        set_age(&entry.join("done"), age);
        entry
    }
}

impl Drop for State {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn set_age(file: &Path, age: Duration) {
    let t = SystemTime::now() - age;
    fs::File::options()
        .write(true)
        .open(file)
        .unwrap()
        .set_modified(t)
        .unwrap();
}

#[test]
fn an_entry_records_its_size() {
    let s = State::new("size");
    let entry = s.step("k", 1000, Duration::ZERO);
    assert_eq!(fs::read_to_string(entry.join("done")).unwrap(), "1000");
}

#[test]
fn entries_unused_for_the_keep_time_go() {
    let s = State::new("expiry");
    let old = s.step("old", 10, 8 * DAY);
    let fresh = s.step("fresh", 10, DAY);
    let old_family = s.deps("fam-old", "k", 10, 8 * DAY);
    let fresh_family = s.deps("fam-fresh", "k", 10, DAY);
    prune_caches_with(&s.0, 7 * DAY, u64::MAX);
    assert!(!old.exists());
    assert!(fresh.exists());
    assert!(!old_family.exists());
    assert!(
        !s.0.join("deps/fam-old").exists(),
        "an emptied family goes too"
    );
    assert!(fresh_family.exists());
}

#[test]
fn past_the_cap_the_least_recently_used_go_first() {
    let s = State::new("cap");
    let a = s.step("a", 100, 3 * DAY);
    let b = s.deps("fam", "b", 100, 2 * DAY);
    let c = s.step("c", 100, DAY);
    prune_caches_with(&s.0, 7 * DAY, 250);
    assert!(!a.exists(), "the oldest goes");
    assert!(b.exists() && c.exists(), "the rest fit under the cap");
    prune_caches_with(&s.0, 7 * DAY, 100);
    assert!(!b.exists());
    assert!(c.exists());
}

#[test]
fn a_hit_counts_as_a_use() {
    let s = State::new("hit");
    let step = s.step("old", 10, 8 * DAY);
    let deps = s.deps("fam", "k", 10, 8 * DAY);
    let storage = s.storage();
    assert!(storage.cache_get("old").unwrap().is_some());
    // A hit on the family's newest entry, not its key.
    assert!(storage.deps_get("fam", "other").unwrap().is_some());
    prune_caches_with(&s.0, 7 * DAY, u64::MAX);
    assert!(step.exists());
    assert!(deps.exists());
}

#[test]
fn entries_being_built_stay() {
    let s = State::new("building");
    let tmp = s.0.join("steps/k.tmp-1-ThreadId(1)");
    fs::create_dir_all(tmp.join("entry")).unwrap();
    let unfinished = s.0.join("deps/fam/k");
    fs::create_dir_all(unfinished.join("entry")).unwrap();
    prune_caches_with(&s.0, Duration::ZERO, 0);
    assert!(tmp.exists());
    assert!(unfinished.exists());
}

#[test]
fn entries_from_before_sizes_were_recorded_are_measured() {
    let s = State::new("unsized");
    let entry = s.step("k", 100, DAY);
    fs::write(entry.join("done"), "").unwrap();
    set_age(&entry.join("done"), DAY);
    prune_caches_with(&s.0, 7 * DAY, 99);
    assert!(!entry.exists(), "100 bytes are over a 99-byte cap");
}
