//! The result cache key.
//!
//! A cached pass is reused only when nothing it depended on changed: the
//! check's definition (which carries the configuration slice that shaped its
//! command line), the version of every tool it runs, the inherited
//! environment that reaches those tools (build flags such as `RUSTFLAGS`),
//! and the content of every input file, or the commit range for a commit
//! check. Checks whose result
//! depends on the outside world (advisory databases) have no key at all and
//! always run.

use camino::Utf8PathBuf;

use crate::catalogue::{CheckDef, Inputs};

/// What the key is computed from, besides the definition.
#[derive(Clone, Debug, Default)]
pub struct KeyInputs {
    /// `(tool id, version string)`, sorted.
    pub tool_versions: Vec<(String, String)>,
    /// `(repository-relative path, content hash)`, sorted.
    pub files: Vec<(Utf8PathBuf, String)>,
    /// `(merge base, head)` for commit-range checks.
    pub range: Option<(String, String)>,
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
        _ => {}
    }
    let document = serde_json::json!({
        "v": 2,
        "def": def,
        "tools": inputs.tool_versions,
        "files": inputs.files,
        "range": inputs.range,
        "env": inputs.env,
    });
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

        let fmt = def("rust.fmt", config);
        let base = key_over(&fmt, &tree);
        assert_ne!(base, key_over(&fmt, &changed("rustfmt.toml")));
        assert_eq!(
            base,
            key_over(&fmt, &changed("crates/b/src/lib.rs")),
            "another scope's sources are not formatting inputs"
        );
    }

    #[test]
    fn the_key_moves_with_the_fmt_toolchain_choice() {
        let stable = def("rust.fmt", "version = 1\n[rust]\n");
        let nightly = def("rust.fmt", "version = 1\n[rust]\nfmt = \"nightly\"\n");
        assert_ne!(key(&stable, &inputs("a")), key(&nightly, &inputs("a")));
    }

    #[test]
    fn advisory_checks_are_never_cached() {
        let advisories = def("rust.advisories", "version = 1\n[rust]\n");
        assert_eq!(key(&advisories, &inputs("a")), None);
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
