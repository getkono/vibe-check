//! `vibe-check ci cache-spec`: which directories a CI should cache, and under
//! which keys, so any CI can restore them before a run and save them after.
//!
//! Keys hash the files that decide a cache's contents (lockfiles, toolchain
//! pins, the tool map) and never the wall clock. The result cache is keyed on
//! the head commit with a prefix restore, so each run starts from the most
//! recent results and saves its own.

use std::collections::BTreeMap;

use camino::{Utf8Path, Utf8PathBuf};
use serde::Serialize;
use vibe_check_core::config::{Config, PackageManager, SaveDependencies};

use crate::tools::TOOLS_TOML;

/// One cache to restore and save.
#[derive(Clone, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "kebab-case")]
pub struct CacheEntry {
    /// Short name.
    pub name: String,
    /// Directories; `~` is the home directory.
    pub paths: Vec<String>,
    /// Exact key to save under and restore first.
    pub key: String,
    /// Prefixes to fall back to.
    pub restore_keys: Vec<String>,
}

/// The whole specification.
#[derive(Clone, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "kebab-case")]
pub struct CacheSpec {
    /// Format version.
    pub version: u32,
    /// Which runs may save every entry but `results`, from
    /// `cache.save-dependencies`.
    pub save_dependencies: SaveDependencies,
    /// Every cache, sorted by name.
    pub entries: Vec<CacheEntry>,
}

/// Inputs to the specification.
#[derive(Clone, Debug)]
pub struct SpecRequest<'a> {
    /// Repository root.
    pub root: &'a Utf8Path,
    /// Configuration.
    pub config: &'a Config,
    /// Tracked files.
    pub tracked: &'a [Utf8PathBuf],
    /// Head commit, when there is one.
    pub head: Option<&'a str>,
    /// The result cache directory.
    pub results_dir: Option<&'a Utf8Path>,
    /// `RUNNER_OS`-style platform name.
    pub os: &'a str,
    /// Environment, for tool home overrides.
    pub env: &'a BTreeMap<String, String>,
}

fn digest_files(root: &Utf8Path, tracked: &[Utf8PathBuf], names: &[&str], extra: &str) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(extra.as_bytes());
    for path in tracked {
        if path.file_name().is_some_and(|n| names.contains(&n)) {
            hasher.update(path.as_str().as_bytes());
            hasher.update(&[0]);
            if let Ok(bytes) = std::fs::read(root.join(path)) {
                hasher.update(blake3::hash(&bytes).as_bytes());
            }
        }
    }
    hasher.finalize().to_hex()[..16].to_owned()
}

fn entry(name: &str, os: &str, paths: Vec<String>, digest: &str) -> CacheEntry {
    let prefix = format!("vibe-check-{name}-{os}-");
    CacheEntry {
        name: name.to_owned(),
        paths,
        key: format!("{prefix}{digest}"),
        restore_keys: vec![prefix],
    }
}

/// Build the specification.
#[must_use]
pub fn spec(request: &SpecRequest<'_>) -> CacheSpec {
    let SpecRequest {
        root,
        config,
        tracked,
        head,
        results_dir,
        os,
        env,
    } = *request;
    let home_or =
        |var: &str, default: &str| env.get(var).cloned().unwrap_or_else(|| default.to_owned());
    let mut entries = Vec::new();

    if let Some(dir) = results_dir {
        entries.push(entry(
            "results",
            os,
            vec![dir.to_string()],
            head.unwrap_or("none"),
        ));
    }
    let mise_files = digest_files(root, tracked, &["mise.toml", ".mise.toml"], TOOLS_TOML);
    entries.push(entry(
        "mise",
        os,
        vec![home_or("MISE_DATA_DIR", "~/.local/share/mise")],
        &mise_files,
    ));

    if let Some(rust) = &config.rust {
        let cargo_home = home_or("CARGO_HOME", "~/.cargo");
        let mut paths = vec![
            format!("{cargo_home}/registry/index"),
            format!("{cargo_home}/registry/cache"),
            format!("{cargo_home}/git/db"),
        ];
        if rust.scope.is_empty() {
            paths.push("target".to_owned());
        } else {
            paths.extend(rust.scope.iter().map(|s| format!("{}/target", s.path)));
        }
        entries.push(entry(
            "cargo",
            os,
            paths,
            &digest_files(
                root,
                tracked,
                &["Cargo.lock", "rust-toolchain.toml", "rust-toolchain"],
                "",
            ),
        ));
    }
    if let Some(js) = &config.js {
        // A `[[js.scope]]` may pick its own package manager, so the entry
        // caches the store of every manager some unit uses, keyed on all of
        // their lockfiles and on which managers they are.
        let units = js.units();
        let used = [
            PackageManager::Bun,
            PackageManager::Pnpm,
            PackageManager::Npm,
        ]
        .into_iter()
        .filter(|pm| units.iter().any(|(_, s)| s.package_manager == *pm));
        let mut paths = Vec::new();
        let mut locks: Vec<&str> = Vec::new();
        let mut names = String::new();
        for pm in used {
            let (path, lock, name): (String, &[&str], &str) = match pm {
                PackageManager::Bun => (
                    home_or("BUN_INSTALL_CACHE_DIR", "~/.bun/install/cache"),
                    &["bun.lock", "bun.lockb"],
                    "bun",
                ),
                PackageManager::Pnpm => (
                    home_or("PNPM_STORE_DIR", "~/.local/share/pnpm/store"),
                    &["pnpm-lock.yaml"],
                    "pnpm",
                ),
                PackageManager::Npm => (
                    home_or("NPM_CONFIG_CACHE", "~/.npm"),
                    &["package-lock.json"],
                    "npm",
                ),
            };
            paths.push(path);
            locks.extend(lock);
            names.push_str(name);
            names.push('\0');
        }
        // One manager keys on its lockfiles alone, as it always has, so a
        // repository that does not use overrides keeps its cache key.
        let extra = if paths.len() > 1 { names.as_str() } else { "" };
        entries.push(entry(
            "js",
            os,
            paths,
            &digest_files(root, tracked, &locks, extra),
        ));
    }
    if config.python.is_some() {
        entries.push(entry(
            "uv",
            os,
            vec![home_or("UV_CACHE_DIR", "~/.cache/uv")],
            &digest_files(root, tracked, &["uv.lock", ".python-version"], ""),
        ));
    }
    if config.go.is_some() {
        entries.push(entry(
            "go",
            os,
            vec![
                home_or("GOMODCACHE", "~/go/pkg/mod"),
                home_or("GOCACHE", "~/.cache/go-build"),
            ],
            &digest_files(root, tracked, &["go.sum", "go.mod"], ""),
        ));
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    CacheSpec {
        version: 1,
        save_dependencies: config.save_dependencies(),
        entries,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(config: &str, lock: &str) -> CacheSpec {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(dir.path()).unwrap();
        std::fs::write(root.join("Cargo.lock"), lock).unwrap();
        let config = Config::parse(config).unwrap();
        let tracked = vec![Utf8PathBuf::from("Cargo.lock")];
        let env = BTreeMap::new();
        spec(&SpecRequest {
            root,
            config: &config,
            tracked: &tracked,
            head: Some("abc"),
            results_dir: Some(Utf8Path::new("/cache/results")),
            os: "Linux",
            env: &env,
        })
    }

    #[test]
    fn entries_follow_the_configured_ecosystems() {
        let spec = build("version = 1\n[rust]\n[go]\n", "a");
        let names: Vec<&str> = spec.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["cargo", "go", "mise", "results"]);
        let results = spec.entries.iter().find(|e| e.name == "results").unwrap();
        assert_eq!(results.key, "vibe-check-results-Linux-abc");
        assert_eq!(results.restore_keys, ["vibe-check-results-Linux-"]);
    }

    #[test]
    fn the_js_entry_covers_every_package_manager_a_scope_uses() {
        let js = |config: &str| {
            build(config, "a")
                .entries
                .into_iter()
                .find(|e| e.name == "js")
                .unwrap()
        };
        let one = js("version = 1\n[js]\n[[js.scope]]\npath = \"a\"\n");
        assert_eq!(one.paths, ["~/.bun/install/cache"]);
        let mixed = js("version = 1\n[js]\n[[js.scope]]\npath = \"a\"\n\
             [[js.scope]]\npath = \"b\"\npackage-manager = \"npm\"\n");
        assert_eq!(mixed.paths, ["~/.bun/install/cache", "~/.npm"]);
        assert_ne!(one.key, mixed.key, "the key names the managers in use");
        let all_npm = js("version = 1\n[js]\npackage-manager = \"npm\"\n");
        assert_eq!(
            js("version = 1\n[js]\n[[js.scope]]\npath = \"a\"\npackage-manager = \"npm\"\n").key,
            all_npm.key,
            "an override that leaves one manager keys like the section value"
        );
    }

    #[test]
    fn the_spec_carries_who_may_save_dependencies() {
        let save = |config: &str| {
            serde_json::to_value(build(config, "a")).unwrap()["save-dependencies"].clone()
        };
        assert_eq!(save("version = 1\n"), "always");
        assert_eq!(save("version = 1\n[cache]\n"), "always");
        assert_eq!(
            save("version = 1\n[cache]\nsave-dependencies = \"default-branch\"\n"),
            "default-branch"
        );
    }

    #[test]
    fn the_cargo_key_follows_the_lockfile() {
        let a = build("version = 1\n[rust]\n", "a");
        let b = build("version = 1\n[rust]\n", "b");
        let key = |s: &CacheSpec| {
            s.entries
                .iter()
                .find(|e| e.name == "cargo")
                .unwrap()
                .key
                .clone()
        };
        assert_ne!(key(&a), key(&b));
        assert_eq!(key(&a), key(&build("version = 1\n[rust]\n", "a")));
    }
}
