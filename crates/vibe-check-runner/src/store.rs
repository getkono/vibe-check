//! The on-disk result cache.
//!
//! Only passes are stored, one JSON file per key. A missing, unreadable,
//! oversized or malformed entry is a miss, never an error and never a pass.

use camino::{Utf8Path, Utf8PathBuf};
use vibe_check_core::result::{CheckResult, Outcome};

/// Largest entry read back.
const MAX_ENTRY: u64 = 1024 * 1024;

/// Where results are cached, if anywhere.
#[derive(Clone, Debug)]
pub struct ResultCache {
    dir: Option<Utf8PathBuf>,
}

/// The default cache directory: `$XDG_CACHE_HOME/vibe-check/results`,
/// `~/.cache/vibe-check/results`, or `%LOCALAPPDATA%\vibe-check\results`.
#[must_use]
pub fn default_dir(env: &dyn Fn(&str) -> Option<String>) -> Option<Utf8PathBuf> {
    let base = env("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(Utf8PathBuf::from)
        .or_else(|| {
            env("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| Utf8PathBuf::from(h).join(".cache"))
        })
        .or_else(|| env("LOCALAPPDATA").map(Utf8PathBuf::from))?;
    Some(base.join("vibe-check").join("results"))
}

fn file_name(key: &str) -> Option<String> {
    let hex = key.strip_prefix("blake3:")?;
    hex.chars()
        .all(|c| c.is_ascii_hexdigit())
        .then(|| format!("{hex}.json"))
}

impl ResultCache {
    /// A cache in `dir`, or a disabled one.
    #[must_use]
    pub fn new(dir: Option<Utf8PathBuf>) -> Self {
        Self { dir }
    }

    /// The directory, when caching is on.
    #[must_use]
    pub fn dir(&self) -> Option<&Utf8Path> {
        self.dir.as_deref()
    }

    /// A stored pass for `key`.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<CheckResult> {
        let path = self.dir.as_ref()?.join(file_name(key)?);
        let meta = path.metadata().ok()?;
        if meta.len() > MAX_ENTRY {
            return None;
        }
        let bytes = std::fs::read(&path).ok()?;
        let result: CheckResult = serde_json::from_slice(&bytes).ok()?;
        (result.outcome == Outcome::Pass).then_some(result)
    }

    /// Store a pass. Anything else, and any write failure, is ignored: a
    /// cache that cannot be written is a slower run, not a wrong one.
    pub fn put(&self, key: &str, result: &CheckResult) {
        if result.outcome != Outcome::Pass {
            return;
        }
        let (Some(dir), Some(name)) = (self.dir.as_ref(), file_name(key)) else {
            return;
        };
        if std::fs::create_dir_all(dir).is_err() {
            return;
        }
        let Ok(bytes) = serde_json::to_vec(result) else {
            return;
        };
        let Ok(mut tmp) = tempfile::NamedTempFile::new_in(dir) else {
            return;
        };
        if std::io::Write::write_all(&mut tmp, &bytes).is_ok() {
            let _ = tmp.persist(dir.join(name));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "blake3:00ff";

    fn cache() -> (tempfile::TempDir, ResultCache) {
        let dir = tempfile::tempdir().unwrap();
        let path = Utf8Path::from_path(dir.path()).unwrap().join("c");
        (dir, ResultCache::new(Some(path)))
    }

    #[test]
    fn a_pass_round_trips_and_a_failure_is_not_stored() {
        let (_d, cache) = cache();
        assert!(cache.get(KEY).is_none());
        cache.put(KEY, &CheckResult::new("a", "a", Outcome::Fail, "x"));
        assert!(cache.get(KEY).is_none());
        cache.put(KEY, &CheckResult::new("a", "a", Outcome::Pass, "ok"));
        assert_eq!(cache.get(KEY).unwrap().summary, "ok");
    }

    #[test]
    fn a_corrupt_or_forged_entry_is_a_miss() {
        let (_d, cache) = cache();
        let dir = cache.dir().unwrap().to_owned();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("00ff.json"), b"{not json").unwrap();
        assert!(cache.get(KEY).is_none());
        let failing = serde_json::to_vec(&CheckResult::new("a", "a", Outcome::Fail, "x")).unwrap();
        std::fs::write(dir.join("00ff.json"), failing).unwrap();
        assert!(cache.get(KEY).is_none(), "only passes are ever served");
    }

    #[test]
    fn a_key_cannot_name_a_path() {
        let (_d, cache) = cache();
        assert!(cache.get("blake3:../../etc/passwd").is_none());
        assert!(cache.get("md5:00").is_none());
    }

    #[test]
    fn the_default_directory_follows_xdg_then_home() {
        let xdg = |k: &str| (k == "XDG_CACHE_HOME").then(|| "/x".to_owned());
        assert_eq!(default_dir(&xdg).unwrap(), "/x/vibe-check/results");
        let home = |k: &str| (k == "HOME").then(|| "/h".to_owned());
        assert_eq!(default_dir(&home).unwrap(), "/h/.cache/vibe-check/results");
        assert!(default_dir(&|_| None).is_none());
    }
}
