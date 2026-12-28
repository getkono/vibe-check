//! The result cache key.
//!
//! A cached pass is reused only when nothing it depended on changed: the
//! check's definition (which carries the configuration slice that shaped its
//! command line), the version of every tool it runs, the inherited
//! environment that reaches those tools (build flags such as `RUSTFLAGS`),
//! and the content and execute bits of every input file, or the commit range
//! for a commit check, and the merge base for a check that is given it
//! ([`Arg::Base`](crate::catalogue::Arg::Base)) or the diff from it
//! ([`Arg::Diff`](crate::catalogue::Arg::Diff)): what it compares against can
//! change while every file stays the same. Checks whose result depends on the outside world
//! (advisory databases) have no key at all and always run.
//!
//! The input files are a superset of every file the tool can read. A key that
//! misses one is a cache that fails open: a cached pass is served for a tree
//! the tool would fail, as a stale `js.biome` pass hid an unformatted
//! workflow file, which biome formats and a JS extension list left out.
//! So each catalogue entry's [`Inputs`] is chosen by the tool's file set:
//!
//! - A tool given its files as arguments, or one that reads a fixed set of
//!   extensions whatever the project configures, keys on those extensions
//!   plus the configuration it finds by walking up ([`Inputs::Files`]):
//!   shellcheck (`.shellcheckrc`), shfmt (`.editorconfig`), taplo (its
//!   configuration is TOML), gofmt (none), and actionlint and zizmor, which
//!   read YAML anywhere in the repository (local actions' `action.yml`).
//!   Only the extension-matched files are passed as arguments; the
//!   configuration is hashed, never handed to the tool as a file to check.
//!   Of these, gofmt, actionlint and zizmor find their files themselves, in
//!   submodules too, where git lists the submodule's path and no file. They
//!   also key on the state of each submodule, whatever its name
//!   ([`Inputs::matches_directory`]): an edit there to a file the tool does
//!   not read is a needless miss.
//! - A tool that compiles, tests, installs, or follows paths out of its
//!   scope keys on the repository ([`Inputs::Repository`]): cargo's checks
//!   (`cargo fmt --all` formats local path dependencies wherever they sit),
//!   golangci-lint, the type checkers and test runners, typos, freshness.
//!   So do biome and ruff: the project configures their file set, and from
//!   a scope they read configuration an `extends` or `extend` names
//!   anywhere, and biome's project rules read sibling packages' modules.
//!   They still run in the scope alone; only the key is repository-wide.
//!
//! Where the tool's reach is in doubt, the wider set wins: a needless miss
//! costs a run, a needless hit costs a missed failure. A change to a
//! catalogue entry's inputs changes its definition, which the key hashes, so
//! widening one never serves a pass cached under the narrower set.

use std::collections::BTreeSet;

use camino::Utf8PathBuf;

use crate::catalogue::{CheckDef, Inputs};

/// What the key is computed from, besides the definition.
#[derive(Clone, Debug, Default)]
pub struct KeyInputs {
    /// `(tool id, version string)`, sorted.
    pub tool_versions: Vec<(String, String)>,
    /// `(repository-relative path, state)`, sorted: for a file, a hash of its
    /// content and its execute bits.
    pub files: Vec<(Utf8PathBuf, String)>,
    /// `(merge base, head)` for commit-range checks.
    pub range: Option<(String, String)>,
    /// The merge base, for a check that is given it
    /// ([`CheckDef::is_given_base`]); `None` for every other check, whose
    /// result does not depend on it.
    pub base: Option<String>,
    /// `(name, value)` of every inherited environment variable that can
    /// change a tool's result (`RUSTFLAGS`, `GOFLAGS`, ...), sorted.
    pub env: Vec<(String, String)>,
}

/// The cache key for a check, or `None` when its result must never be
/// reused.
#[must_use]
pub fn key(def: &CheckDef, inputs: &KeyInputs) -> Option<String> {
    match def.inputs {
        Inputs::Uncacheable => return None,
        Inputs::CommitRange if inputs.range.is_none() => return None,
        _ if def.is_given_base() && inputs.base.is_none() => return None,
        _ => {}
    }
    // When a check starts, which platforms it is limited to and what a report
    // calls it change nothing it does, so none is part of the key.
    let def = CheckDef {
        start_first: None,
        platforms: BTreeSet::new(),
        description: None,
        ..def.clone()
    };
    let mut document = serde_json::json!({
        // Raised when what a field records changes, so that no pass stored
        // under the older meaning is served. 3: a file's execute bits. 4: a
        // tool's version, which before could name the pinned tool while an
        // earlier one on `PATH` had run.
        "v": 4,
        "def": def,
        "tools": inputs.tool_versions,
        "files": inputs.files,
        "range": inputs.range,
        "env": inputs.env,
    });
    // Present only where there is one, so that adding it moved no other
    // check's key.
    if let Some(base) = &inputs.base {
        document["base"] = base.as_str().into();
    }
    // serde_json maps are ordered (no `preserve_order` feature), and every
    // list above is sorted by the caller, so this is canonical.
    let bytes = serde_json::to_vec(&document).ok()?;
    Some(format!("blake3:{}", blake3::hash(&bytes).to_hex()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalogue::build;
    use crate::config::Config;

    fn def(id: &str, config: &str) -> CheckDef {
        build(&Config::parse(config).unwrap())
            .into_iter()
            .find(|d| d.check == id)
            .unwrap()
    }

    fn inputs(content: &str) -> KeyInputs {
        KeyInputs {
            tool_versions: vec![("cargo".into(), "1.0".into())],
            files: vec![("src/lib.rs".into(), content.into())],
            range: None,
            base: None,
            env: vec![("RUSTFLAGS".into(), String::new())],
        }
    }

    #[test]
    fn the_key_moves_with_the_inherited_build_environment() {
        let clippy = def("rust.clippy", "version = 1\n[rust]\n");
        let mut flagged = inputs("a");
        flagged.env[0].1 = "-Dwarnings".into();
        assert_ne!(key(&clippy, &inputs("a")), key(&clippy, &flagged));
    }

    #[test]
    fn the_key_moves_with_inputs_tool_version_and_config() {
        let clippy = def("rust.clippy", "version = 1\n[rust]\n");
        let base = key(&clippy, &inputs("a")).unwrap();
        assert_eq!(Some(base.clone()), key(&clippy, &inputs("a")));
        assert_ne!(Some(base.clone()), key(&clippy, &inputs("b")));

        let mut newer = inputs("a");
        newer.tool_versions[0].1 = "1.1".into();
        assert_ne!(Some(base.clone()), key(&clippy, &newer));

        let narrower = def(
            "rust.clippy",
            "version = 1\n[rust]\nfeatures = \"default\"\n",
        );
        assert_ne!(Some(base), key(&narrower, &inputs("a")));
    }

    #[test]
    fn the_key_moves_with_the_msrv_toolchains_and_features() {
        let config = "version = 1\n[rust]\nmsrv = true\n[rust.msrv-test]\n\
                      features = [\"wkt\"]\n[[rust.msrv-test.toolchain]]\n\
                      version = \"1.88\"\nfeatures = [\"geojson\"]\n";
        let keyed = |id: &str, config: &str| key(&def(id, config), &inputs("a")).unwrap();
        for (id, from, to) in [
            ("rust.msrv-test", "\"wkt\"", "\"wkt\", \"gpx\""),
            ("rust.msrv-test", "\"geojson\"", "\"h3\""),
            ("rust.msrv", "\"geojson\"", "\"h3\""),
            ("rust.msrv-test#1.88", "\"geojson\"", "\"h3\""),
        ] {
            let changed = config.replace(from, to);
            assert_ne!(keyed(id, config), keyed(id, &changed), "{id}: {to}");
        }
        let raised = config.replace("1.88", "1.89");
        assert_ne!(
            keyed("rust.msrv-test#1.88", config),
            keyed("rust.msrv-test#1.89", &raised)
        );
    }

    #[test]
    fn a_pass_stored_under_format_3_is_not_served() {
        let clippy = def("rust.clippy", "version = 1\n[rust]\n");
        let inputs = inputs("a");
        let in_format = |format: u32| {
            let document = serde_json::json!({
                "v": format,
                "def": clippy,
                "tools": inputs.tool_versions,
                "files": inputs.files,
                "range": inputs.range,
                "env": inputs.env,
            });
            let bytes = serde_json::to_vec(&document).unwrap();
            Some(format!("blake3:{}", blake3::hash(&bytes).to_hex()))
        };
        let current = key(&clippy, &inputs);
        // The document above is the one `key` hashes, so only the format
        // separates the two keys.
        assert_eq!(current, in_format(4));
        assert_ne!(current, in_format(3));
    }

    /// The key over a tracked tree, with its files selected the way the
    /// engine selects them: every tracked path the check's inputs match.
    fn key_over(def: &CheckDef, tree: &[(&str, &str)]) -> Option<String> {
        let files = tree
            .iter()
            .filter(|(path, _)| def.inputs.matches(&def.scope, camino::Utf8Path::new(path)))
            .map(|(path, hash)| ((*path).into(), (*hash).to_owned()))
            .collect();
        key(
            def,
            &KeyInputs {
                files,
                ..KeyInputs::default()
            },
        )
    }

    #[test]
    fn a_scoped_key_moves_with_inputs_outside_the_scope() {
        let config = "version = 1\n[rust]\n[[rust.scope]]\npath = \"crates/a\"\n";
        let tree = [
            ("Cargo.lock", "1"),
            (".cargo/config.toml", "1"),
            ("rustfmt.toml", "1"),
            ("shared/src/lib.rs", "1"),
            ("crates/a/src/lib.rs", "1"),
            ("crates/b/src/lib.rs", "1"),
        ];
        let changed = |path: &str| {
            let mut changed = tree;
            for entry in &mut changed {
                if entry.0 == path {
                    entry.1 = "2";
                }
            }
            changed
        };

        let clippy = def("rust.clippy", config);
        let base = key_over(&clippy, &tree);
        for outside in ["Cargo.lock", ".cargo/config.toml", "shared/src/lib.rs"] {
            assert_ne!(base, key_over(&clippy, &changed(outside)), "{outside}");
        }

        // `cargo fmt --all` formats the scope's path dependencies, which may
        // be anywhere.
        let fmt = def("rust.fmt", config);
        let base = key_over(&fmt, &tree);
        for outside in ["rustfmt.toml", "shared/src/lib.rs"] {
            assert_ne!(base, key_over(&fmt, &changed(outside)), "{outside}");
        }
    }

    /// The tree with `path` set to hash `hash`, added when absent.
    fn with_file(
        tree: &[(&'static str, &'static str)],
        path: &'static str,
        hash: &'static str,
    ) -> Vec<(&'static str, &'static str)> {
        let mut out: Vec<_> = tree.iter().copied().filter(|(p, _)| *p != path).collect();
        out.push((path, hash));
        out.sort_unstable();
        out
    }

    #[test]
    fn each_widened_key_moves_with_a_non_code_file_its_tool_reads() {
        let config = "version = 1\n\
             [js]\n[[js.scope]]\npath = \"web\"\n\
             [python]\n[[python.scope]]\npath = \"tools\"\n\
             [repo]\nactions = [\"actionlint\", \"zizmor\"]\n\
             shell = [\"shellcheck\", \"shfmt\"]\n";
        let tree = [
            ("web/src/index.ts", "1"),
            ("tools/a.py", "1"),
            ("bin/run.sh", "1"),
            (".github/workflows/ci.yml", "1"),
        ];
        for (check, read) in [
            // The trial's miss: biome formats YAML.
            ("js.biome", "web/.github/workflows/ci.yml"),
            ("js.biome", "web/docs/guide.md"),
            ("js.biome", "biome.json"),
            ("js.biome", ".editorconfig"),
            // Outside the scope and not a configuration name above it: an
            // `extends` target, and a sibling package biome's project rules
            // resolve.
            ("js.biome", "config/biome-base.json"),
            ("js.biome", "packages/ui/src/index.ts"),
            ("python.format", "tools/notebook.ipynb"),
            ("python.format", ".ruff.toml"),
            ("python.format", "config/ruff-base.toml"),
            ("python.lint", "tools/notebook.ipynb"),
            ("python.lint", "pyproject.toml"),
            ("python.lint", "config/ruff-base.toml"),
            ("repo.actionlint", "actions/setup/action.yml"),
            ("repo.actionlint", ".shellcheckrc"),
            ("repo.zizmor", "action.yml"),
            ("repo.zizmor", ".github/dependabot.yml"),
            ("repo.shellcheck", ".shellcheckrc"),
            ("repo.shfmt", ".editorconfig"),
        ] {
            let def = def(check, config);
            let before = key_over(&def, &with_file(&tree, read, "1"));
            let after = key_over(&def, &with_file(&tree, read, "2"));
            assert!(before.is_some(), "{check} is cacheable");
            assert_ne!(before, after, "{check} reads {read}");
        }
    }

    #[test]
    fn the_key_moves_with_the_fmt_toolchain_choice() {
        let stable = def("rust.fmt", "version = 1\n[rust]\n");
        let nightly = def("rust.fmt", "version = 1\n[rust]\nfmt = \"nightly\"\n");
        assert_ne!(key(&stable, &inputs("a")), key(&nightly, &inputs("a")));
    }

    #[test]
    fn the_key_ignores_when_and_where_a_repository_command_runs_and_its_description() {
        let command = |before: &str, extra: &str| {
            let config = format!(
                "version = 1\n[repo]\n{before}\
                 [[repo.command]]\nname = \"b\"\ncommand = [\"b\"]\n{extra}"
            );
            def("repo.command.b", &config)
        };
        let other = "[[repo.command]]\nname = \"a\"\ncommand = [\"a\"]\n";
        let first = "order = \"first\"\n";
        let base = key(&command("", ""), &inputs("a"));
        assert!(base.is_some());
        for (before, position) in [("", 0), (other, 1)] {
            let marked = command(before, first);
            assert_eq!(marked.start_first, Some(position));
            assert_eq!(key(&marked, &inputs("a")), base);
        }
        let described = command("", "description = \"D-59\"\n");
        assert_eq!(described.description.as_deref(), Some("D-59"));
        assert_eq!(key(&described, &inputs("a")), base);
        let limited = command("", "platforms = [\"linux\"]\n");
        assert_eq!(limited.platforms.len(), 1);
        assert_eq!(key(&limited, &inputs("a")), base);
    }

    #[test]
    fn advisory_checks_are_never_cached() {
        let advisories = def("rust.advisories", "version = 1\n[rust]\n");
        assert_eq!(key(&advisories, &inputs("a")), None);
    }

    #[test]
    fn a_check_given_the_merge_base_keys_on_it() {
        let config = "version = 1\n[rust]\nsemver = true\nmutants = true\n[repo]\n\
             [[repo.command]]\nname = \"ratchet\"\ncommand = [\"ratchet\", \"{base}\"]\n";
        for check in ["repo.command.ratchet", "rust.semver", "rust.mutants"] {
            let def = def(check, config);
            let at = |base: Option<&str>| {
                let base = base.map(str::to_owned);
                key(
                    &def,
                    &KeyInputs {
                        base,
                        ..inputs("a")
                    },
                )
            };
            assert_eq!(at(None), None, "{check}: no base, no key");
            assert!(at(Some("b1")).is_some(), "{check}");
            assert_eq!(at(Some("b1")), at(Some("b1")), "{check}");
            assert_ne!(at(Some("b1")), at(Some("b2")), "{check}");
        }
    }

    #[test]
    fn commit_checks_key_on_the_range() {
        let commits = def("repo.commits", "version = 1\n");
        assert_eq!(key(&commits, &KeyInputs::default()), None);
        let a = KeyInputs {
            range: Some(("b".into(), "h1".into())),
            ..KeyInputs::default()
        };
        let mut b = a.clone();
        b.range = Some(("b".into(), "h2".into()));
        assert_ne!(key(&commits, &a), key(&commits, &b));
    }
}
