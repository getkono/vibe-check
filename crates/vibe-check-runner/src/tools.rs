//! The embedded tool map, and turning a catalogue step into a command line
//! that runs the right version of the right tool.

use std::collections::{BTreeMap, BTreeSet};

use camino::{Utf8Path, Utf8PathBuf};
use serde::{Deserialize, Serialize};

use crate::exec::ProcessPlan;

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
///
/// Under mise, every command names the one tool it needs: `mise exec KEY --`
/// where the repository pins the tool (KEY as its `mise.toml` writes it, so
/// mise reads the version and options from there), `mise exec BACKEND@PIN --`
/// for a check tool it does not pin, and the bare program, run from `PATH`,
/// for a toolchain it does not pin or a program no tool-map entry provides.
/// Never a bare `mise exec --`: that installs every tool the repository's
/// mise configuration pins, so one unrelated pin that does not resolve fails
/// every check. Naming tools makes mise install those tools only; the
/// repository's other installed tools and its `[env]` are still applied.
#[derive(Clone, Debug)]
pub struct Provisioner {
    /// The mode in force.
    pub mode: Provision,
    map: ToolMap,
    /// Tool name to the `[tools]` key the repository pins it under.
    repo_pins: BTreeMap<String, String>,
}

/// A path that names no file. mise is pointed at it for its global and
/// system configuration, so the user's own configuration (its `conf.d`
/// included) cannot change what a check sees: a `TMPDIR` or a tool set in
/// `~/.config/mise` would otherwise make a local run disagree with CI.
/// `/dev/null` will not do: mise refuses it as an unknown config file type.
pub const NO_MISE_CONFIG: &str = "/nonexistent/vibe-check/mise-config.toml";

/// Variables every `mise` command runs with. Settings the user keeps in
/// their global configuration, `trusted_config_paths` among them, no longer
/// apply; settings in the environment (`MISE_*`) and in the repository's own
/// configuration still do.
pub const MISE_ISOLATION: &[(&str, &str)] = &[
    ("MISE_GLOBAL_CONFIG_FILE", NO_MISE_CONFIG),
    ("MISE_SYSTEM_CONFIG_FILE", NO_MISE_CONFIG),
];

/// The name a mise tools key refers to: `aqua:EmbarkStudios/cargo-deny` and
/// `cargo-deny` are both `cargo-deny`.
fn mise_key_name(key: &str) -> &str {
    let after_backend = key.rsplit_once(':').map_or(key, |(_, rest)| rest);
    after_backend
        .rsplit_once('/')
        .map_or(after_backend, |(_, rest)| rest)
}

/// The tools the repository's own mise configuration pins: each tool's name
/// to the `[tools]` key it is pinned under, the first file's key winning.
#[must_use]
pub fn repo_mise_pins(files: &[(Utf8PathBuf, String)]) -> BTreeMap<String, String> {
    let mut pins = BTreeMap::new();
    for (_, text) in files {
        let Ok(doc) = toml::from_str::<toml::Table>(text) else {
            continue;
        };
        if let Some(toml::Value::Table(tools)) = doc.get("tools") {
            for key in tools.keys() {
                pins.entry(mise_key_name(key).to_owned())
                    .or_insert_with(|| key.clone());
            }
        }
    }
    pins
}

impl Provisioner {
    /// A provisioner over `map`, knowing what the repository pins itself.
    #[must_use]
    pub fn new(mode: Provision, map: ToolMap, repo_pins: BTreeMap<String, String>) -> Self {
        Self {
            mode,
            map,
            repo_pins,
        }
    }

    /// The tool map.
    #[must_use]
    pub fn map(&self) -> &ToolMap {
        &self.map
    }

    /// The `[tools]` key the repository pins `id` under, if it does.
    fn repo_key(&self, id: &str, def: &ToolDef) -> Option<&str> {
        let alias = match id {
            "cargo" => Some("rust"),
            "npm" => Some("node"),
            _ => None,
        };
        [Some(id), Some(def.bin.as_str()), alias]
            .into_iter()
            .flatten()
            .find_map(|name| self.repo_pins.get(name))
            .map(String::as_str)
    }

    /// The one tool `mise exec` is told to provide for a program `tool`
    /// provides, or `None` where the program runs directly.
    fn mise_spec(&self, tool: Option<&str>) -> Option<String> {
        if self.mode == Provision::Path {
            return None;
        }
        let (id, def) = tool.and_then(|t| self.map.get(t).map(|d| (t, d)))?;
        match (self.repo_key(id, def), def.kind, &def.mise, &def.pin) {
            (Some(key), ..) => Some(key.to_owned()),
            (None, ToolKind::Check, Some(backend), Some(pin)) => Some(format!("{backend}@{pin}")),
            _ => None,
        }
    }

    /// Whether a program `tool` provides runs through mise.
    #[must_use]
    pub fn via_mise(&self, tool: Option<&str>) -> bool {
        self.mise_spec(tool).is_some()
    }

    /// The command line for `program args` provided by `tool`.
    #[must_use]
    pub fn command(
        &self,
        tool: Option<&str>,
        program: &str,
        args: &[String],
    ) -> (String, Vec<String>) {
        let Some(spec) = self.mise_spec(tool) else {
            return (program.to_owned(), args.to_vec());
        };
        let mut wrapped = vec!["exec".to_owned(), spec, "--".to_owned(), program.to_owned()];
        wrapped.extend(args.iter().cloned());
        ("mise".to_owned(), wrapped)
    }

    /// A process plan for a command line [`Self::command`] built for
    /// `tool`, run in `cwd`: one routed through mise runs isolated from the
    /// user's mise configuration ([`MISE_ISOLATION`]). A program that is
    /// itself `mise` (a repository's own freshness command) is the
    /// repository's to configure, and runs as it would by hand.
    #[must_use]
    pub fn plan(
        &self,
        tool: Option<&str>,
        (program, args): (String, Vec<String>),
        cwd: Utf8PathBuf,
    ) -> ProcessPlan {
        let mut plan = ProcessPlan::new(program, args, cwd);
        if self.via_mise(tool) {
            for (key, value) in MISE_ISOLATION {
                plan.env.insert((*key).to_owned(), (*value).to_owned());
            }
        }
        plan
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

/// What mise prints when it, not the program it runs, fails. mise `exec`s the
/// program, so a program that runs and fails never adds such a line; only a
/// command vibe-check routed through mise is read for it.
const MISE_MARKER: &str = "mise ERROR";

/// Lines only rustup failing to install a toolchain or component prints
/// (concurrent installs racing on `~/.rustup/downloads` among them).
const RUSTUP_MARKERS: &[&str] = &[
    "component download failed",
    "could not rename 'downloaded' file",
    "detected conflict: '",
    "failed to install component",
    "could not download file",
    "Missing manifest in toolchain",
];

/// Why a process whose stderr is `stderr` could not provision a tool, if it
/// says so: the process never got as far as checking anything, so its exit
/// code is no finding about the code. `via_mise` is whether vibe-check ran it
/// through mise; a program run directly that prints mise's marker (a
/// repository command that itself calls mise) has run, and failed.
#[must_use]
pub fn provisioning_failure(stderr: &[u8], via_mise: bool) -> Option<String> {
    let text = String::from_utf8_lossy(stderr);
    text.lines()
        .any(|line| {
            (via_mise && line.contains(MISE_MARKER))
                || RUSTUP_MARKERS.iter().any(|m| line.contains(m))
        })
        .then(|| error_excerpt(&text))
}

/// Lines of a failure kept by [`error_excerpt`], and characters per line.
const EXCERPT_LINES: usize = 8;
const EXCERPT_LINE_CHARS: usize = 300;

/// Lines mise prints after every error, which say nothing about the cause.
const MISE_BOILERPLATE: &[&str] = &["Run with --verbose", "mise ERROR Version: "];

/// A bounded excerpt of a failed process's output, on one line: its error
/// lines (mise's `ERROR` lines, rustup's `error:` lines), or, where it
/// printed none, its last lines; never mise's "run with --verbose" footer
/// alone, which hides the cause.
#[must_use]
pub fn error_excerpt(output: &str) -> String {
    let lines: Vec<&str> = output
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !MISE_BOILERPLATE.iter().any(|b| l.contains(b)))
        .collect();
    let errors: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|l| l.contains("ERROR") || l.starts_with("error"))
        .take(EXCERPT_LINES)
        .collect();
    let chosen = if errors.is_empty() {
        &lines[lines.len().saturating_sub(EXCERPT_LINES)..]
    } else {
        &errors[..]
    };
    if chosen.is_empty() {
        return "no output".to_owned();
    }
    chosen
        .iter()
        .map(|l| match l.char_indices().nth(EXCERPT_LINE_CHARS) {
            Some((cut, _)) => format!("{}…", &l[..cut]),
            None => (*l).to_owned(),
        })
        .collect::<Vec<_>>()
        .join("; ")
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
        let p = Provisioner::new(Provision::Mise, map(), BTreeMap::new());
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
    fn the_repository_pin_wins_and_names_only_its_own_tool() {
        let pins = repo_mise_pins(&[(
            "mise.toml".into(),
            "[tools]\n\"aqua:EmbarkStudios/cargo-deny\" = \"0.20.0\"\ngo = \"1.23\"\n\
             java = \"temurin-21.0.12+101.0.LTS\"\nnode = { version = \"22\" }\n"
                .into(),
        )]);
        assert_eq!(
            pins,
            BTreeMap::from(
                [
                    ("cargo-deny", "aqua:EmbarkStudios/cargo-deny"),
                    ("go", "go"),
                    ("java", "java"),
                    ("node", "node"),
                ]
                .map(|(k, v)| (k.to_owned(), v.to_owned()))
            )
        );
        let p = Provisioner::new(Provision::Mise, map(), pins);
        let (_, args) = p.command(Some("cargo-deny"), "cargo", &["deny".into()]);
        assert_eq!(
            args,
            [
                "exec",
                "aqua:EmbarkStudios/cargo-deny",
                "--",
                "cargo",
                "deny"
            ]
        );
        let (_, args) = p.command(Some("go"), "go", &["test".into()]);
        assert_eq!(args, ["exec", "go", "--", "go", "test"]);
        let (_, args) = p.command(Some("npm"), "npm", &["ci".into()]);
        assert_eq!(args, ["exec", "node", "--", "npm", "ci"]);
        let (_, args) = p.command(Some("ruff"), "ruff", &[]);
        assert_eq!(args, ["exec", "aqua:astral-sh/ruff@0.17.7", "--", "ruff"]);
        assert_eq!(
            p.command(Some("cargo"), "cargo", &[]),
            ("cargo".to_owned(), Vec::new()),
            "a toolchain the repository does not pin runs from PATH"
        );
        assert_eq!(
            p.command(None, "make", &[]),
            ("make".to_owned(), Vec::new()),
            "a program no tool provides runs from PATH"
        );
    }

    #[test]
    fn no_command_is_a_bare_mise_exec() {
        let pins = repo_mise_pins(&[(
            "mise.toml".into(),
            "[tools]\nrust = \"1.90\"\njava = \"21\"\n".into(),
        )]);
        let p = Provisioner::new(Provision::Mise, map(), pins);
        let map = map();
        let tools = map.iter().map(|(id, _)| Some(id.clone())).chain([None]);
        for tool in tools {
            let (program, args) = p.command(tool.as_deref(), "x", &[]);
            if program == "mise" {
                assert_eq!(args[0], "exec", "{tool:?}");
                assert_ne!(args[1], "--", "{tool:?} names no tool: {args:?}");
                assert_eq!(args[2], "--", "{tool:?} names one tool: {args:?}");
            }
        }
    }

    #[test]
    fn mise_runs_without_the_users_own_configuration() {
        let p = Provisioner::new(Provision::Mise, map(), BTreeMap::new());
        let cwd = Utf8PathBuf::from("/repo");
        let deny = Some("cargo-deny");
        let plan = p.plan(
            deny,
            p.command(deny, "cargo", &["deny".into()]),
            cwd.clone(),
        );
        assert_eq!(plan.program, "mise");
        for key in ["MISE_GLOBAL_CONFIG_FILE", "MISE_SYSTEM_CONFIG_FILE"] {
            assert_eq!(plan.env.get(key).map(String::as_str), Some(NO_MISE_CONFIG));
        }
        let plan = p.plan(
            Some("cargo"),
            p.command(Some("cargo"), "cargo", &[]),
            cwd.clone(),
        );
        assert!(!plan.env.contains_key("MISE_GLOBAL_CONFIG_FILE"));
        let own = ["run".to_owned(), "gen".to_owned()];
        let plan = p.plan(None, p.command(None, "mise", &own), cwd);
        assert_eq!(plan.program, "mise");
        assert!(
            !plan.env.contains_key("MISE_GLOBAL_CONFIG_FILE"),
            "the repository's own mise command runs as it would by hand"
        );
        assert!(!p.via_mise(None));
    }

    #[test]
    fn path_mode_runs_directly() {
        let p = Provisioner::new(Provision::Path, map(), BTreeMap::new());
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
        let p = Provisioner::new(Provision::Mise, map(), BTreeMap::new());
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
        let pins = BTreeMap::from([("rust".to_owned(), "rust".to_owned())]);
        let p = Provisioner::new(Provision::Mise, map(), pins);
        let (program, args) = p.rust_toolchain_install();
        assert_eq!(program, "mise");
        assert_eq!(args[..4], ["exec", "rust", "--", "rustup"]);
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
                provisioning_failure(stderr.as_bytes(), true).as_deref(),
                Some(line)
            );
        }
        assert_eq!(
            provisioning_failure(
                b"error[E0308]: mismatched types\nerror: could not compile `a`\n",
                true
            ),
            None
        );
        assert_eq!(
            provisioning_failure(b"mise ERROR task failed\n", false),
            None,
            "only a command vibe-check routed through mise is read for mise's errors"
        );
    }

    #[test]
    fn a_mise_failure_keeps_its_cause_not_its_footer() {
        let stderr = "mise WARN  some warning\n\
                      mise ERROR Failed to install github:a/b@1.0.0: option `exe` is not used \
                      by the github backend\n\
                      mise ERROR Version: 2026.11.14 linux-x64 (2026-11-24)\n\
                      mise ERROR Run with --verbose or MISE_VERBOSE=1 for more information\n";
        assert_eq!(
            provisioning_failure(stderr.as_bytes(), true).as_deref(),
            Some(
                "mise ERROR Failed to install github:a/b@1.0.0: option `exe` is not used by \
                 the github backend"
            )
        );
        assert_eq!(
            error_excerpt("a\nb\nmise ERROR Run with --verbose or MISE_VERBOSE=1\n"),
            "a; b"
        );
        assert_eq!(error_excerpt(""), "no output");
        let many: String = (0..20).map(|i| format!("line {i}\n")).collect();
        assert_eq!(error_excerpt(&many).split("; ").count(), EXCERPT_LINES);
        assert!(error_excerpt(&many).ends_with("line 19"));
        let long = format!("ERROR {}", "é".repeat(1000));
        assert_eq!(
            error_excerpt(&long).chars().count(),
            EXCERPT_LINE_CHARS + 1,
            "bounded per line, cut on a character boundary"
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
