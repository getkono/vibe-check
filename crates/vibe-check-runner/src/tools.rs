//! The embedded tool map, and turning a catalogue step into a command line
//! that runs the right version of the right tool.

use std::collections::{BTreeMap, BTreeSet};

use camino::{Utf8Path, Utf8PathBuf};
use serde::{Deserialize, Serialize};

/// The tool map, compiled in.
pub const TOOLS_TOML: &str = include_str!("tools.toml");

/// Whether vibe-check provisions a tool or expects its native installer to
/// have.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ToolKind {
    /// A language toolchain, run from `PATH` (or the repository's mise pin).
    Toolchain,
    /// A check tool, provisioned through mise at the pinned version.
    Check,
}

/// One tool-map entry.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolDef {
    /// Toolchain or check tool.
    pub kind: ToolKind,
    /// The mise backend, for check tools.
    #[serde(default)]
    pub mise: Option<String>,
    /// The pinned version, for check tools.
    #[serde(default)]
    pub pin: Option<String>,
    /// The executable whose presence means the tool is installed.
    pub bin: String,
    /// The command that prints the installed version.
    pub version: Vec<String>,
    /// One line for humans.
    pub description: String,
    /// Where to read about it.
    pub url: String,
}

/// Every tool, by id.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ToolMap(BTreeMap<String, ToolDef>);

impl ToolMap {
    /// The compiled-in map.
    ///
    /// # Errors
    /// A description of the parse failure; a test asserts it never happens.
    pub fn builtin() -> Result<Self, String> {
        toml::from_str(TOOLS_TOML)
            .map(Self)
            .map_err(|e| format!("the embedded tool map is invalid: {e}"))
    }

    /// One tool.
    #[must_use]
    pub fn get(&self, id: &str) -> Option<&ToolDef> {
        self.0.get(id)
    }

    /// Every tool, sorted by id.
    pub fn iter(&self) -> impl Iterator<Item = (&String, &ToolDef)> {
        self.0.iter()
    }
}

/// Where tools come from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Provision {
    /// Through `mise exec`, at pinned versions.
    Mise,
    /// Whatever is on `PATH`; versions are not pinned.
    Path,
}

/// Turns steps into command lines.
#[derive(Clone, Debug)]
pub struct Provisioner {
    /// The mode in force.
    pub mode: Provision,
    map: ToolMap,
    repo_pins: BTreeSet<String>,
    repo_has_mise: bool,
}

/// The name a mise tools key refers to: `aqua:EmbarkStudios/cargo-deny` and
/// `cargo-deny` are both `cargo-deny`.
fn mise_key_name(key: &str) -> &str {
    let after_backend = key.rsplit_once(':').map_or(key, |(_, rest)| rest);
    after_backend
        .rsplit_once('/')
        .map_or(after_backend, |(_, rest)| rest)
}

/// Tool names the repository's own mise configuration pins.
#[must_use]
pub fn repo_mise_pins(files: &[(Utf8PathBuf, String)]) -> BTreeSet<String> {
    let mut pins = BTreeSet::new();
    for (_, text) in files {
        let Ok(doc) = toml::from_str::<toml::Table>(text) else {
            continue;
        };
        if let Some(toml::Value::Table(tools)) = doc.get("tools") {
            pins.extend(tools.keys().map(|k| mise_key_name(k).to_owned()));
        }
    }
    pins
}

impl Provisioner {
    /// A provisioner over `map`, knowing what the repository pins itself.
    #[must_use]
    pub fn new(
        mode: Provision,
        map: ToolMap,
        repo_pins: BTreeSet<String>,
        repo_has_mise: bool,
    ) -> Self {
        Self {
            mode,
            map,
            repo_pins,
            repo_has_mise,
        }
    }

    /// The tool map.
    #[must_use]
    pub fn map(&self) -> &ToolMap {
        &self.map
    }

    fn pinned_by_repo(&self, id: &str, def: &ToolDef) -> bool {
        self.repo_pins.contains(id)
            || self.repo_pins.contains(&def.bin)
            || (id == "cargo" && self.repo_pins.contains("rust"))
            || (id == "npm" && self.repo_pins.contains("node"))
    }

    /// The command line for `program args` provided by `tool`.
    #[must_use]
    pub fn command(
        &self,
        tool: Option<&str>,
        program: &str,
        args: &[String],
    ) -> (String, Vec<String>) {
        let direct = || (program.to_owned(), args.to_vec());
        if self.mode == Provision::Path {
            return direct();
        }
        let mut wrapped = vec!["exec".to_owned()];
        match tool.and_then(|t| self.map.get(t).map(|d| (t, d))) {
            Some((id, def)) if self.pinned_by_repo(id, def) => {}
            Some((_, def)) if def.kind == ToolKind::Check => {
                if let (Some(backend), Some(pin)) = (&def.mise, &def.pin) {
                    wrapped.push(format!("{backend}@{pin}"));
                }
            }
            _ if self.repo_has_mise => {}
            _ => return direct(),
        }
        wrapped.push("--".to_owned());
        wrapped.push(program.to_owned());
        wrapped.extend(args.iter().cloned());
        ("mise".to_owned(), wrapped)
    }

    /// The command that reports a tool's version, or `None` for an unknown
    /// tool id.
    #[must_use]
    pub fn version_command(&self, tool: &str) -> Option<(String, Vec<String>)> {
        let def = self.map.get(tool)?;
        let (program, args) = def.version.split_first()?;
        Some(self.command(Some(tool), program, args))
    }

    /// The command that installs the Rust toolchain the nearest toolchain
    /// file names, with its components, when run from that file's directory.
    /// Routed as `cargo` is, so a repository whose mise configuration pins
    /// rust installs through that rust's rustup.
    #[must_use]
    pub fn rust_toolchain_install(&self) -> (String, Vec<String>) {
        self.command(
            Some("cargo"),
            "rustup",
            &[
                "toolchain".to_owned(),
                "install".to_owned(),
                "--no-self-update".to_owned(),
            ],
        )
    }

    /// How to install a tool, for an error message.
    #[must_use]
    pub fn install_hint(&self, tool: &str) -> String {
        match self.map.get(tool) {
            Some(def) => match (&def.mise, &def.pin, def.kind) {
                (Some(backend), Some(pin), ToolKind::Check) => format!(
                    "install it with `mise use {backend}@{pin}`, or run with mise on PATH so \
                     vibe-check can provision it ({})",
                    def.url
                ),
                _ => format!("install {} ({})", def.description, def.url),
            },
            None => format!("`{tool}` must be on PATH"),
        }
    }
}

/// The files rustup reads a directory's toolchain from.
pub const RUST_TOOLCHAIN_FILES: &[&str] = &["rust-toolchain.toml", "rust-toolchain"];

/// The repository-relative directory holding the toolchain file rustup
/// reads for a check scoped at `scope`: the nearest one at or above it, or
/// `None` where no tracked file pins a toolchain and the default one applies.
#[must_use]
pub fn rust_toolchain_dir(
    tracked: &BTreeSet<Utf8PathBuf>,
    scope: &Utf8Path,
) -> Option<Utf8PathBuf> {
    let scope = if scope == "." {
        Utf8Path::new("")
    } else {
        scope
    };
    scope.ancestors().find_map(|dir| {
        RUST_TOOLCHAIN_FILES
            .iter()
            .any(|name| tracked.contains(&dir.join(name)))
            .then(|| dir.to_owned())
    })
}

/// Lines only a failure to provision a tool prints: mise failing to install
/// or resolve one, and rustup failing to install a toolchain or component
/// (concurrent installs racing on `~/.rustup/downloads` among them).
const PROVISIONING_MARKERS: &[&str] = &[
    "mise ERROR",
    "component download failed",
    "could not rename 'downloaded' file",
    "detected conflict: '",
    "failed to install component",
    "could not download file",
    "Missing manifest in toolchain",
];

/// The first line of `stderr` saying a tool could not be provisioned, if
/// one does: the process that failed never got as far as checking anything,
/// so its exit code is no finding about the code.
#[must_use]
pub fn provisioning_failure(stderr: &[u8]) -> Option<String> {
    String::from_utf8_lossy(stderr)
        .lines()
        .find(|line| PROVISIONING_MARKERS.iter().any(|m| line.contains(m)))
        .map(|line| line.trim().to_owned())
}

/// Find `bin` on `PATH`.
#[must_use]
#[allow(
    clippy::disallowed_types,
    reason = "std::env::split_paths yields std paths; each is checked for UTF-8 and skipped otherwise"
)]
pub fn which(bin: &str, path_var: Option<&std::ffi::OsStr>) -> Option<Utf8PathBuf> {
    let path_var = path_var?;
    let exts: Vec<String> = if cfg!(windows) {
        std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".EXE;.CMD;.BAT".to_owned())
            .split(';')
            .map(str::to_ascii_lowercase)
            .collect()
    } else {
        vec![String::new()]
    };
    for dir in std::env::split_paths(path_var) {
        let Ok(dir) = Utf8PathBuf::from_path_buf(dir) else {
            continue;
        };
        for ext in &exts {
            let candidate = dir.join(format!("{bin}{ext}"));
            if is_executable(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

fn is_executable(path: &Utf8Path) -> bool {
    let Ok(meta) = path.metadata() else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vibe_check_core::catalogue;
    use vibe_check_core::config::Config;

    fn map() -> ToolMap {
        ToolMap::builtin().unwrap()
    }

    #[test]
    fn every_tool_a_catalogue_check_names_is_in_the_map() {
        let config = Config::parse(
            "version = 1\n[rust]\nmsrv = true\nsemver = true\npowerset = true\ncoverage = 1\n\
             unused-deps = true\n[go]\n[python]\n[repo]\nshell = [\"shellcheck\", \"shfmt\"]\n",
        )
        .unwrap();
        let mut configs = vec![config];
        for pm in ["bun", "pnpm", "npm"] {
            configs.push(
                Config::parse(&format!("version = 1\n[js]\npackage-manager = \"{pm}\"\n")).unwrap(),
            );
        }
        let map = map();
        for config in configs {
            for def in catalogue::build(&config) {
                for tool in def.tools() {
                    assert!(
                        map.get(tool).is_some(),
                        "{} needs unknown tool {tool}",
                        def.check
                    );
                }
            }
        }
    }

    #[test]
    fn check_tools_are_pinned_and_toolchains_are_not() {
        for (id, def) in map().iter() {
            match def.kind {
                ToolKind::Check => assert!(def.mise.is_some() && def.pin.is_some(), "{id}"),
                ToolKind::Toolchain => assert!(def.mise.is_none() && def.pin.is_none(), "{id}"),
            }
            assert!(!def.version.is_empty(), "{id}");
        }
    }

    #[test]
    fn mise_mode_pins_check_tools_and_leaves_toolchains_alone() {
        let p = Provisioner::new(Provision::Mise, map(), BTreeSet::new(), false);
        let (program, args) = p.command(Some("cargo-deny"), "cargo", &["deny".into()]);
        assert_eq!(program, "mise");
        assert_eq!(
            args,
            [
                "exec",
                "aqua:EmbarkStudios/cargo-deny@0.22.3",
                "--",
                "cargo",
                "deny"
            ]
        );
        let (program, _) = p.command(Some("cargo"), "cargo", &[]);
        assert_eq!(program, "cargo");
        let (program, _) = p.command(None, "make", &[]);
        assert_eq!(program, "make");
    }

    #[test]
    fn the_repository_pin_wins() {
        let pins = repo_mise_pins(&[(
            "mise.toml".into(),
            "[tools]\n\"aqua:EmbarkStudios/cargo-deny\" = \"0.20.0\"\ngo = \"1.23\"\n".into(),
        )]);
        assert_eq!(
            pins,
            BTreeSet::from(["cargo-deny".to_owned(), "go".to_owned()])
        );
        let p = Provisioner::new(Provision::Mise, map(), pins, true);
        let (_, args) = p.command(Some("cargo-deny"), "cargo", &["deny".into()]);
        assert_eq!(args, ["exec", "--", "cargo", "deny"]);
        let (program, args) = p.command(Some("go"), "go", &["test".into()]);
        assert_eq!((program.as_str(), args[0].as_str()), ("mise", "exec"));
        let (program, _) = p.command(None, "make", &[]);
        assert_eq!(
            program, "mise",
            "a repository mise config supplies the environment"
        );
    }

    #[test]
    fn path_mode_runs_directly() {
        let p = Provisioner::new(Provision::Path, map(), BTreeSet::new(), true);
        assert_eq!(
            p.command(Some("cargo-deny"), "cargo", &["deny".into()]),
            ("cargo".to_owned(), vec!["deny".to_owned()])
        );
        assert!(
            p.install_hint("cargo-deny")
                .contains("mise use aqua:EmbarkStudios/cargo-deny@0.22.3")
        );
    }

    #[test]
    fn the_nearest_toolchain_file_names_the_directory() {
        let tracked: BTreeSet<Utf8PathBuf> =
            ["rust-toolchain.toml", "b/rust-toolchain", "b/c/x.rs"]
                .into_iter()
                .map(Utf8PathBuf::from)
                .collect();
        assert_eq!(
            rust_toolchain_dir(&tracked, Utf8Path::new(".")),
            Some(Utf8PathBuf::new())
        );
        assert_eq!(
            rust_toolchain_dir(&tracked, Utf8Path::new("a")),
            Some(Utf8PathBuf::new())
        );
        assert_eq!(
            rust_toolchain_dir(&tracked, Utf8Path::new("b/c")),
            Some(Utf8PathBuf::from("b"))
        );
        assert_eq!(
            rust_toolchain_dir(&BTreeSet::new(), Utf8Path::new(".")),
            None
        );
    }

    #[test]
    fn the_toolchain_installs_through_the_same_route_as_cargo() {
        let p = Provisioner::new(Provision::Mise, map(), BTreeSet::new(), false);
        assert_eq!(
            p.rust_toolchain_install(),
            (
                "rustup".to_owned(),
                vec![
                    "toolchain".to_owned(),
                    "install".to_owned(),
                    "--no-self-update".to_owned()
                ]
            )
        );
        let pins = BTreeSet::from(["rust".to_owned()]);
        let p = Provisioner::new(Provision::Mise, map(), pins, true);
        let (program, args) = p.rust_toolchain_install();
        assert_eq!(program, "mise");
        assert_eq!(args[..3], ["exec", "--", "rustup"]);
    }

    #[test]
    fn provisioning_failures_are_told_from_findings() {
        for line in [
            "error: component download failed for clippy-x86_64-unknown-linux-gnu: could not \
             rename 'downloaded' file from 'a.partial' to 'a': No such file or directory",
            "error: detected conflict: 'lib/rustlib/x86_64-unknown-linux-gnu/bin/llc'",
            "mise ERROR Failed to install aqua:EmbarkStudios/cargo-deny@0.22.3",
        ] {
            let stderr = format!("info: syncing channel updates\n{line}\n");
            assert_eq!(
                provisioning_failure(stderr.as_bytes()).as_deref(),
                Some(line)
            );
        }
        assert_eq!(
            provisioning_failure(b"error[E0308]: mismatched types\nerror: could not compile `a`\n"),
            None
        );
    }

    #[cfg(unix)]
    #[test]
    fn which_finds_executables_only() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(dir.path()).unwrap();
        std::fs::write(root.join("tool"), "#!/bin/sh\n").unwrap();
        std::fs::write(root.join("data"), "").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(root.join("tool"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        let path = std::ffi::OsString::from(root.as_str());
        assert_eq!(which("tool", Some(&path)), Some(root.join("tool")));
        assert_eq!(which("data", Some(&path)), None);
        assert_eq!(which("tool", None), None);
    }
}
