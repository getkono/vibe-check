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
    /// A toolchain that falls back to mise: the repository's own mise pin
    /// wins, as for [`ToolKind::Toolchain`], and where it pins none, mise
    /// provisions it at the pinned version, as for [`ToolKind::Check`]. Only
    /// for a toolchain whose standalone release needs nothing else on `PATH`
    /// (bun, pnpm; not npm, which comes with node).
    Fallback,
    /// A check tool, provisioned through mise at the pinned version.
    Check,
}

/// One tool-map entry.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolDef {
    /// Toolchain, fallback toolchain, or check tool.
    pub kind: ToolKind,
    /// The mise backend, for check and fallback tools.
    #[serde(default)]
    pub mise: Option<String>,
    /// The pinned version, for check and fallback tools.
    #[serde(default)]
    pub pin: Option<String>,
    /// For a toolchain that ignores the repository's pin files, the channel
    /// it floats with instead (`cargo-nightly` follows rustup's current
    /// nightly, not `rust-toolchain.toml`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub floats: Option<String>,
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
/// for a check or fallback tool it does not pin, and the bare program, run
/// from `PATH`, for a toolchain it does not pin or a program no tool-map
/// entry provides. A fallback toolchain's pin is settled per scope
/// ([`Provisioner::resolve_fallbacks`]): it can sit in a scope's own mise
/// configuration, `package.json` or `.bun-version`.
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
    /// `MISE_CEILING_PATHS` for every command routed through mise: the
    /// repository root's parent, or `None` where the root is `/` or the
    /// mode is [`Provision::Path`].
    ceiling: Option<String>,
    /// Per scope and fallback tool, the spec `mise exec` is told to provide
    /// ([`Provisioner::resolve_fallbacks`]), or why the repository's pin for
    /// it could not be read.
    scope_pins: BTreeMap<(Utf8PathBuf, String), Result<String, String>>,
}

/// The mise configuration files a directory can pin a tool in, all of which
/// mise reads for a command run in that directory or below it.
pub const MISE_CONFIG_FILES: &[&str] = &[
    "mise.toml",
    ".mise.toml",
    ".config/mise.toml",
    ".config/mise/config.toml",
    "mise/config.toml",
    ".mise/config.toml",
    ".tool-versions",
];

/// Largest pin file read; a larger one is an error, not a skipped file.
const MAX_PIN_FILE: u64 = 1024 * 1024;

/// Where a scope's fallback toolchain ([`ToolKind::Fallback`]) comes from.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum FallbackPin {
    /// A mise configuration file in the scope or a directory above it pins
    /// the tool under this `[tools]` key; mise, run in the scope, reads the
    /// version from those files itself.
    Mise(String),
    /// A version another file states: the nearest `package.json`'s
    /// `packageManager` field, or for bun the nearest `.bun-version`.
    Version {
        /// The exact version.
        version: String,
        /// The repository-relative file that states it.
        source: Utf8PathBuf,
    },
    /// Nothing in the repository pins it: the tool map's pin applies.
    ToolMap,
}

/// `scope` and each directory above it, innermost first, ending at the
/// repository root (the empty path).
fn scope_chain(scope: &Utf8Path) -> Vec<Utf8PathBuf> {
    let mut out = Vec::new();
    let mut current = Some(scope);
    while let Some(dir) = current {
        if dir.as_str().is_empty() || dir == "." {
            break;
        }
        out.push(dir.to_owned());
        current = dir.parent();
    }
    out.push(Utf8PathBuf::new());
    out
}

/// Whether `version` is one exact version (`1.2.3`, `1.2.3-rc.1`), not a
/// range, a tag or a partial version.
fn is_exact_version(version: &str) -> bool {
    let (core, pre) = version
        .split_once('-')
        .map_or((version, None), |(c, p)| (c, Some(p)));
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
        && pre.is_none_or(|p| {
            !p.is_empty()
                && p.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
        })
}

/// The tool names a `.tool-versions` file pins, each with the key it is
/// written under.
fn tool_versions_keys(path: &Utf8Path, text: &str) -> Result<Vec<String>, String> {
    let mut keys = Vec::new();
    for line in text.lines() {
        let line = line.split_once('#').map_or(line, |(before, _)| before);
        let Some(key) = line.split_whitespace().next() else {
            continue;
        };
        if !is_mise_tool_key(key) {
            return Err(format!(
                "{path}: tool {key:?} is not a mise tool spec (NAME or BACKEND:NAME, not \
                 starting with `-`); vibe-check will not pass it to `mise exec`"
            ));
        }
        keys.push(key.to_owned());
    }
    Ok(keys)
}

/// Where the fallback toolchain `tool` comes from for a check scoped at
/// `scope`, reading repository-relative files through `read` (`Ok(None)`
/// for a file that does not exist).
///
/// The repository's own pin wins, wherever a normal developer setup would
/// honour it, in this order:
/// 1. any mise configuration file ([`MISE_CONFIG_FILES`]) in the scope or a
///    directory above it that pins the tool, which mise then resolves;
/// 2. the `packageManager` field (`bun@X`, `pnpm@X`, a `+sha…` suffix
///    ignored) of the nearest `package.json` that has one;
/// 3. for bun, the nearest `.bun-version`.
///
/// Only where none pins it does the tool map's pin apply. A version on
/// `PATH` never counts: it differs from machine to machine.
///
/// # Errors
/// A message naming the file, for a file that cannot be read or parsed, a
/// mise tool key that is not a tool spec, or a `packageManager` or
/// `.bun-version` for this tool that names no exact version (a range, a tag
/// or a partial version). None is skipped: skipping it would run a version
/// the repository did not ask for.
pub fn resolve_fallback(
    tool: &str,
    def: &ToolDef,
    scope: &Utf8Path,
    read: &dyn Fn(&Utf8Path) -> Result<Option<String>, String>,
) -> Result<FallbackPin, String> {
    let chain = scope_chain(scope);
    let names_tool = |key: &str| {
        let name = mise_key_name(key);
        name == tool || name == def.bin
    };
    for dir in &chain {
        for file in MISE_CONFIG_FILES {
            let path = dir.join(file);
            let Some(text) = read(&path)? else { continue };
            let keys = if *file == ".tool-versions" {
                tool_versions_keys(&path, &text)?
            } else {
                repo_mise_pins(&[(path.clone(), text)])?
                    .into_values()
                    .collect()
            };
            if let Some(key) = keys.into_iter().find(|k| names_tool(k)) {
                return Ok(FallbackPin::Mise(key));
            }
        }
    }
    for dir in &chain {
        let path = dir.join("package.json");
        let Some(text) = read(&path)? else { continue };
        let json: serde_json::Value = serde_json::from_str(&text).map_err(|e| {
            format!("{path}: not valid JSON, so its packageManager is unknown: {e}")
        })?;
        let Some(field) = json.get("packageManager") else {
            continue;
        };
        let field = field
            .as_str()
            .ok_or_else(|| format!("{path}: packageManager is not a string"))?;
        // The nearest field states the project's manager: one naming another
        // manager pins nothing for this tool.
        let (name, version) = field.split_once('@').unwrap_or((field, ""));
        if name.trim() != tool {
            break;
        }
        let version = version.split_once('+').map_or(version, |(v, _)| v);
        if !is_exact_version(version) {
            return Err(format!(
                "{path}: packageManager {field:?} names no exact {tool} version; vibe-check \
                 runs the version the repository pins, and a range or tag pins none"
            ));
        }
        return Ok(FallbackPin::Version {
            version: version.to_owned(),
            source: path,
        });
    }
    if tool == "bun" {
        for dir in &chain {
            let path = dir.join(".bun-version");
            let Some(text) = read(&path)? else { continue };
            let line = text.lines().map(str::trim).find(|l| !l.is_empty());
            let version = line.map(|l| l.strip_prefix('v').unwrap_or(l));
            return match version {
                Some(v) if is_exact_version(v) => Ok(FallbackPin::Version {
                    version: v.to_owned(),
                    source: path,
                }),
                _ => Err(format!(
                    "{path}: names no exact bun version ({:?}); vibe-check runs the version \
                     the repository pins, and a range or tag pins none",
                    line.unwrap_or("")
                )),
            };
        }
    }
    Ok(FallbackPin::ToolMap)
}

/// Read a repository file for [`resolve_fallback`]: `Ok(None)` where it does
/// not exist, an error naming it where it cannot be read, is larger than
/// 1 MiB, or is not UTF-8.
///
/// # Errors
/// As above.
pub fn read_pin_file(root: &Utf8Path, path: &Utf8Path) -> Result<Option<String>, String> {
    let full = root.join(path);
    let meta = match full.metadata() {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(format!(
                "{path}: cannot be read, so the pin it holds is unknown: {e}"
            ));
        }
    };
    if !meta.is_file() {
        return Ok(None);
    }
    if meta.len() > MAX_PIN_FILE {
        return Err(format!(
            "{path}: larger than {MAX_PIN_FILE} bytes, so the pin it holds is not read"
        ));
    }
    std::fs::read_to_string(&full)
        .map(Some)
        .map_err(|e| format!("{path}: cannot be read, so the pin it holds is unknown: {e}"))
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
/// configuration still do. Alongside these, `MISE_CEILING_PATHS` names the
/// repository root's parent ([`Provisioner::new`]), so a `mise.toml` in a
/// directory above the repository (`~/mise.toml`, or the main checkout's
/// above a worktree) adds no tools and no `[env]` either: mise reads no
/// configuration in a ceiling directory or above it.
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

/// Whether `key` reads as a mise tool spec: `NAME` or `BACKEND:NAME`, the
/// backend made of ASCII letters, digits, `.`, `_` and `-`, and nothing
/// blank, whitespace or control characters anywhere.
///
/// The key is the repository's, so a pull request controls it, and it is
/// passed to `mise exec` as an argument: one that starts with `-` would be
/// read as a flag (`-Cdir` runs the check in another directory), so it is
/// refused outright rather than quoted or skipped.
fn is_mise_tool_key(key: &str) -> bool {
    if key.is_empty()
        || key.starts_with('-')
        || key.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return false;
    }
    match key.split_once(':') {
        Some((backend, name)) => {
            !backend.is_empty()
                && !name.is_empty()
                && backend
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        }
        None => true,
    }
}

/// The tools the repository's own mise configuration pins: each tool's name
/// to the `[tools]` key it is pinned under, the first file's key winning.
///
/// # Errors
/// A message naming the file, for a file that is not valid TOML, or for a
/// `[tools]` key that is not a mise tool spec (`NAME` or `BACKEND:NAME`, not
/// starting with `-`). Neither is ever skipped: skipping would leave the
/// file's tools unpinned and change what a check runs.
pub fn repo_mise_pins(files: &[(Utf8PathBuf, String)]) -> Result<BTreeMap<String, String>, String> {
    let mut pins = BTreeMap::new();
    for (path, text) in files {
        let doc = toml::from_str::<toml::Table>(text).map_err(|e| {
            format!(
                "{path}: not valid TOML, so the tools it pins cannot be read: {}",
                e.message()
            )
        })?;
        if let Some(toml::Value::Table(tools)) = doc.get("tools") {
            for key in tools.keys() {
                if !is_mise_tool_key(key) {
                    return Err(format!(
                        "{path}: [tools] key {key:?} is not a mise tool spec \
                         (NAME or BACKEND:NAME, not starting with `-`); vibe-check \
                         will not pass it to `mise exec`"
                    ));
                }
                pins.entry(mise_key_name(key).to_owned())
                    .or_insert_with(|| key.clone());
            }
        }
    }
    Ok(pins)
}

impl Provisioner {
    /// A provisioner over `map`, knowing what the repository rooted at the
    /// absolute path `root` pins itself.
    ///
    /// # Errors
    /// A message naming the path, where `root` is relative or, under
    /// [`Provision::Mise`], its parent cannot be written as
    /// `MISE_CEILING_PATHS` (it holds the platform's path-list separator):
    /// mise would then read configuration above the repository.
    pub fn new(
        mode: Provision,
        map: ToolMap,
        repo_pins: BTreeMap<String, String>,
        root: &Utf8Path,
    ) -> Result<Self, String> {
        if !root.is_absolute() {
            return Err(format!(
                "the repository root {root} is not an absolute path"
            ));
        }
        // Under `Provision::Path` no command goes through mise, so there is
        // no ceiling to set and no separator to refuse.
        let ceiling = root
            .parent()
            .filter(|_| mode == Provision::Mise)
            .map(|parent| {
                std::env::join_paths([parent.as_os_str()])
                    .map(|_| parent.to_string())
                    .map_err(|_| {
                        format!(
                            "the repository root's parent {parent} cannot be set as \
                             MISE_CEILING_PATHS: it holds the path-list separator"
                        )
                    })
            })
            .transpose()?;
        Ok(Self {
            mode,
            map,
            repo_pins,
            ceiling,
            scope_pins: BTreeMap::new(),
        })
    }

    /// Settle, for each scope and tool in `uses`, which version of a
    /// fallback toolchain runs there ([`resolve_fallback`]), reading the
    /// repository's files through `read`. Other tools are left as they are.
    /// Under [`Provision::Path`] nothing is read: tools run from `PATH`.
    #[must_use]
    pub fn resolve_fallbacks(
        mut self,
        uses: impl IntoIterator<Item = (Utf8PathBuf, String)>,
        read: &dyn Fn(&Utf8Path) -> Result<Option<String>, String>,
    ) -> Self {
        if self.mode == Provision::Path {
            return self;
        }
        for (scope, tool) in uses {
            let Some(def) = self.map.get(&tool) else {
                continue;
            };
            let (ToolKind::Fallback, Some(backend), Some(pin)) = (def.kind, &def.mise, &def.pin)
            else {
                continue;
            };
            if self.scope_pins.contains_key(&(scope.clone(), tool.clone())) {
                continue;
            }
            let spec = resolve_fallback(&tool, def, &scope, read).map(|found| match found {
                FallbackPin::Mise(key) => key,
                FallbackPin::Version { version, .. } => format!("{backend}@{version}"),
                FallbackPin::ToolMap => format!("{backend}@{pin}"),
            });
            self.scope_pins.insert((scope, tool), spec);
        }
        self
    }

    /// Why the repository's pin for `tool` in `scope` could not be read, if
    /// it could not: a check that needs it errors rather than run another
    /// version.
    #[must_use]
    pub fn pin_error(&self, scope: &Utf8Path, tool: Option<&str>) -> Option<&str> {
        let tool = tool?;
        self.scope_pins
            .get(&(scope.to_owned(), tool.to_owned()))?
            .as_ref()
            .err()
            .map(String::as_str)
    }

    /// The directory `tool`'s version is probed in for a check scoped at
    /// `scope`: the scope itself for a fallback toolchain, whose version
    /// can differ from scope to scope, and the root for every other tool.
    #[must_use]
    pub fn probe_scope<'a>(&self, scope: &'a Utf8Path, tool: &str) -> &'a Utf8Path {
        match self.map.get(tool) {
            Some(def) if def.kind == ToolKind::Fallback => scope,
            _ => Utf8Path::new("."),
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
            "cargo" | "cargo-nightly" => Some("rust"),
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
    /// provides in a check scoped at `scope`, or `None` where the program
    /// runs directly.
    fn mise_spec(&self, scope: &Utf8Path, tool: Option<&str>) -> Option<String> {
        if self.mode == Provision::Path {
            return None;
        }
        let (id, def) = tool.and_then(|t| self.map.get(t).map(|d| (t, d)))?;
        if def.kind == ToolKind::Fallback
            && let Some(resolved) = self.scope_pins.get(&(scope.to_owned(), id.to_owned()))
        {
            // An unreadable pin never runs: `pin_error` stops the check
            // first. The repository's pin, failing that, is still named.
            return Some(resolved.as_ref().map_or_else(
                |_| self.repo_key(id, def).unwrap_or(id).to_owned(),
                Clone::clone,
            ));
        }
        match (self.repo_key(id, def), def.kind, &def.mise, &def.pin) {
            (Some(key), ..) => Some(key.to_owned()),
            (None, ToolKind::Check | ToolKind::Fallback, Some(backend), Some(pin)) => {
                Some(format!("{backend}@{pin}"))
            }
            _ => None,
        }
    }

    /// Whether a program `tool` provides runs through mise in a check scoped
    /// at `scope`.
    #[must_use]
    pub fn via_mise(&self, scope: &Utf8Path, tool: Option<&str>) -> bool {
        self.mise_spec(scope, tool).is_some()
    }

    /// The command line for `program args` provided by `tool`, in a check
    /// scoped at `scope` (`.` for the root).
    #[must_use]
    pub fn command(
        &self,
        scope: &Utf8Path,
        tool: Option<&str>,
        program: &str,
        args: &[String],
    ) -> (String, Vec<String>) {
        let Some(spec) = self.mise_spec(scope, tool) else {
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
        scope: &Utf8Path,
        tool: Option<&str>,
        (program, args): (String, Vec<String>),
        cwd: Utf8PathBuf,
    ) -> ProcessPlan {
        let mut plan = ProcessPlan::new(program, args, cwd);
        if self.via_mise(scope, tool) {
            for (key, value) in MISE_ISOLATION {
                plan.env.insert((*key).to_owned(), (*value).to_owned());
            }
            if let Some(ceiling) = &self.ceiling {
                plan.env
                    .insert("MISE_CEILING_PATHS".to_owned(), ceiling.clone());
            }
        }
        plan
    }

    /// The command that reports a tool's version in a check scoped at
    /// `scope`, or `None` for an unknown tool id.
    #[must_use]
    pub fn version_command(&self, scope: &Utf8Path, tool: &str) -> Option<(String, Vec<String>)> {
        let def = self.map.get(tool)?;
        let (program, args) = def.version.split_first()?;
        Some(self.command(scope, Some(tool), program, args))
    }

    /// The command that installs the Rust toolchain the nearest toolchain
    /// file names, with its components, when run from that file's directory.
    /// Routed as `cargo` is, so a repository whose mise configuration pins
    /// rust installs through that rust's rustup.
    #[must_use]
    pub fn rust_toolchain_install(&self) -> (String, Vec<String>) {
        self.command(
            Utf8Path::new("."),
            Some("cargo"),
            "rustup",
            &[
                "toolchain".to_owned(),
                "install".to_owned(),
                "--no-self-update".to_owned(),
            ],
        )
    }

    /// The command that installs rustup's current nightly toolchain with
    /// rustfmt, for [`NIGHTLY_TOOL`] steps. Routed as those steps are.
    #[must_use]
    pub fn rust_nightly_install(&self) -> (String, Vec<String>) {
        self.command(
            Utf8Path::new("."),
            Some(NIGHTLY_TOOL),
            "rustup",
            &[
                "toolchain",
                "install",
                "nightly",
                "--profile",
                "minimal",
                "--component",
                "rustfmt",
                "--no-self-update",
            ]
            .map(str::to_owned),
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
                // Named by its registry name, so the pin `mise use` writes is
                // the `[tools]` key the provisioner looks the tool up by.
                (Some(_), Some(pin), ToolKind::Fallback) => format!(
                    "pin it in the repository with `mise use {tool}@{pin}` (or the version \
                     it needs), or run with mise on PATH so vibe-check can provision \
                     {tool} {pin} ({})",
                    def.url
                ),
                _ => format!("install {} ({})", def.description, def.url),
            },
            None => format!("`{tool}` must be on PATH"),
        }
    }
}

/// The tool-map id of rustup's nightly toolchain. A step that names it runs
/// `cargo +nightly`, and the engine installs nightly once before any check
/// starts, instead of the toolchain the scope's toolchain file names.
pub const NIGHTLY_TOOL: &str = "cargo-nightly";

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

/// What follows [`MISE_MARKER`] when mise could not start a program at all:
/// a shim (or `mise exec`) whose tool is not installed, has no version set,
/// or cannot be executed. Unlike mise's other errors, these never come from
/// a program that ran: a repository command (`bun run gen.ts` with `bun` a
/// mise shim) that prints one never started its toolchain.
const MISE_EXEC_MARKERS: &[&str] = &[
    "couldn't exec process",
    "No version is set for shim",
    "not installed for shim",
];

/// Why a process whose stderr is `stderr` could not provision a tool, if it
/// says so: the process never got as far as checking anything, so its exit
/// code is no finding about the code. `via_mise` is whether vibe-check ran it
/// through mise; a program run directly that prints mise's marker (a
/// repository command that itself calls mise) has run, and failed, unless
/// the line says mise could not start a program at all (a shim whose tool is
/// not installed, has no version set, or cannot be executed): that program
/// never started, whoever called it.
#[must_use]
pub fn provisioning_failure(stderr: &[u8], via_mise: bool) -> Option<String> {
    let text = String::from_utf8_lossy(stderr);
    text.lines()
        .any(|line| {
            let mise = line.contains(MISE_MARKER);
            (mise && (via_mise || MISE_EXEC_MARKERS.iter().any(|m| line.contains(m))))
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

    /// A provisioner for a repository at `/work/repo`.
    fn provisioner(mode: Provision, pins: BTreeMap<String, String>) -> Provisioner {
        Provisioner::new(mode, map(), pins, Utf8Path::new("/work/repo")).unwrap()
    }

    fn root() -> &'static Utf8Path {
        Utf8Path::new(".")
    }

    fn pins_of(text: &str) -> Result<BTreeMap<String, String>, String> {
        repo_mise_pins(&[("mise.toml".into(), text.to_owned())])
    }

    #[test]
    fn a_tools_key_mise_would_read_as_a_flag_is_refused_by_name() {
        for key in [
            "-Cclean/rust",
            "--cd=/tmp",
            "-",
            "",
            "rust x",
            ":rust",
            "aqua:",
            "a b:c",
        ] {
            let err = pins_of(&format!("[tools]\n{key:?} = \"1\"\n"))
                .expect_err(&format!("{key:?} is not a tool spec"));
            assert!(err.contains(&format!("{key:?}")), "{err}");
            assert!(err.contains("mise.toml"), "{err}");
        }
        let accepted = pins_of(
            "[tools]\nrust = \"1\"\n\"aqua:EmbarkStudios/cargo-deny\" = \"1\"\n\
             \"npm:@scope/pkg\" = \"1\"\n\"go:github.com/a/b-c\" = \"1\"\n\
             \"ubi:owner/repo[exe=x]\" = \"1\"\n\"vfox-npm:prettier\" = \"1\"\n",
        )
        .unwrap();
        assert_eq!(accepted.len(), 6, "{accepted:?}");
    }

    #[test]
    fn a_mise_file_that_is_not_toml_is_refused_by_name_not_skipped() {
        let err = repo_mise_pins(&[
            (
                "/work/repo/mise.toml".into(),
                "[tools\nrust = \"1\"\n".to_owned(),
            ),
            (
                "/work/repo/.mise.toml".into(),
                "[tools]\ncargo-deny = \"1\"\n".to_owned(),
            ),
        ])
        .expect_err("an unparsable mise.toml must not be skipped");
        assert!(err.starts_with("/work/repo/mise.toml: "), "{err}");
        assert!(err.contains("not valid TOML"), "{err}");
    }

    #[test]
    fn mise_reads_no_configuration_above_the_repository() {
        let p = provisioner(Provision::Mise, BTreeMap::new());
        let deny = Some("cargo-deny");
        let plan = p.plan(
            root(),
            deny,
            p.command(root(), deny, "cargo", &["deny".into()]),
            Utf8PathBuf::from("/work/repo/sub"),
        );
        assert_eq!(
            plan.env.get("MISE_CEILING_PATHS").map(String::as_str),
            Some("/work")
        );
        let plan = p.plan(
            root(),
            Some("cargo"),
            p.command(root(), Some("cargo"), "cargo", &[]),
            Utf8PathBuf::from("/work/repo"),
        );
        assert!(!plan.env.contains_key("MISE_CEILING_PATHS"));
        assert!(
            Provisioner::new(
                Provision::Mise,
                map(),
                BTreeMap::new(),
                Utf8Path::new("repo")
            )
            .is_err(),
            "a relative root has no parent to stop mise at"
        );
        #[cfg(unix)]
        assert!(
            Provisioner::new(
                Provision::Mise,
                map(),
                BTreeMap::new(),
                Utf8Path::new("/a:b/repo")
            )
            .is_err(),
            "a parent mise would split in two is refused, not set"
        );
        #[cfg(unix)]
        {
            let on_path = Provisioner::new(
                Provision::Path,
                map(),
                BTreeMap::new(),
                Utf8Path::new("/a:b/repo"),
            )
            .expect("no command goes through mise under Provision::Path");
            let plan = on_path.plan(
                root(),
                deny,
                on_path.command(root(), deny, "cargo", &[]),
                Utf8PathBuf::from("/a:b/repo"),
            );
            assert!(!plan.env.contains_key("MISE_CEILING_PATHS"));
        }
        let at_fs_root =
            Provisioner::new(Provision::Mise, map(), BTreeMap::new(), Utf8Path::new("/")).unwrap();
        let plan = at_fs_root.plan(
            root(),
            deny,
            at_fs_root.command(root(), deny, "cargo", &[]),
            Utf8PathBuf::from("/"),
        );
        assert!(!plan.env.contains_key("MISE_CEILING_PATHS"));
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
                ToolKind::Check | ToolKind::Fallback => assert!(
                    def.mise.is_some() && def.pin.is_some() && def.floats.is_none(),
                    "{id}"
                ),
                ToolKind::Toolchain => assert!(def.mise.is_none() && def.pin.is_none(), "{id}"),
            }
            assert!(!def.version.is_empty(), "{id}");
        }
    }

    #[test]
    fn mise_mode_pins_check_tools_and_leaves_toolchains_alone() {
        let p = provisioner(Provision::Mise, BTreeMap::new());
        let (program, args) = p.command(root(), Some("cargo-deny"), "cargo", &["deny".into()]);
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
        let (program, _) = p.command(root(), Some("cargo"), "cargo", &[]);
        assert_eq!(program, "cargo");
        let (program, _) = p.command(root(), None, "make", &[]);
        assert_eq!(program, "make");
    }

    #[test]
    fn the_repository_pin_wins_and_names_only_its_own_tool() {
        let pins = repo_mise_pins(&[(
            "mise.toml".into(),
            "[tools]\n\"aqua:EmbarkStudios/cargo-deny\" = \"0.20.0\"\ngo = \"1.23\"\n\
             java = \"temurin-21.0.12+101.0.LTS\"\nnode = { version = \"22\" }\n"
                .into(),
        )])
        .unwrap();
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
        let p = provisioner(Provision::Mise, pins);
        let (_, args) = p.command(root(), Some("cargo-deny"), "cargo", &["deny".into()]);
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
        let (_, args) = p.command(root(), Some("go"), "go", &["test".into()]);
        assert_eq!(args, ["exec", "go", "--", "go", "test"]);
        let (_, args) = p.command(root(), Some("npm"), "npm", &["ci".into()]);
        assert_eq!(args, ["exec", "node", "--", "npm", "ci"]);
        let (_, args) = p.command(root(), Some("ruff"), "ruff", &[]);
        assert_eq!(args, ["exec", "aqua:astral-sh/ruff@0.17.7", "--", "ruff"]);
        assert_eq!(
            p.command(root(), Some("cargo"), "cargo", &[]),
            ("cargo".to_owned(), Vec::new()),
            "a toolchain the repository does not pin runs from PATH"
        );
        assert_eq!(
            p.command(root(), None, "make", &[]),
            ("make".to_owned(), Vec::new()),
            "a program no tool provides runs from PATH"
        );
    }

    #[test]
    fn a_js_package_manager_the_repository_does_not_pin_is_provisioned() {
        let map = map();
        let fallbacks: Vec<&str> = map
            .iter()
            .filter(|(_, def)| def.kind == ToolKind::Fallback)
            .map(|(id, _)| id.as_str())
            .collect();
        assert_eq!(fallbacks, ["bun", "pnpm"]);
        let p = provisioner(Provision::Mise, BTreeMap::new());
        for (tool, spec) in [
            ("bun", "core:bun@1.4.5"),
            ("pnpm", "aqua:pnpm/pnpm@12.29.0"),
        ] {
            assert_eq!(
                p.command(root(), Some(tool), tool, &["install".into()]),
                (
                    "mise".to_owned(),
                    ["exec", spec, "--", tool, "install"]
                        .map(str::to_owned)
                        .to_vec()
                ),
                "{tool}"
            );
        }
        assert_eq!(
            p.command(root(), Some("npm"), "npm", &[]),
            ("npm".to_owned(), Vec::new()),
            "npm comes with node, which vibe-check does not provision"
        );
    }

    #[test]
    fn a_js_package_manager_pin_in_the_repository_wins() {
        let pins = pins_of("[tools]\nbun = \"1.2.0\"\n\"aqua:pnpm/pnpm\" = \"10\"\n").unwrap();
        let p = provisioner(Provision::Mise, pins);
        let (_, args) = p.command(root(), Some("bun"), "bun", &["test".into()]);
        assert_eq!(args, ["exec", "bun", "--", "bun", "test"]);
        let (_, args) = p.command(root(), Some("pnpm"), "pnpm", &[]);
        assert_eq!(args, ["exec", "aqua:pnpm/pnpm", "--", "pnpm"]);
    }

    #[test]
    fn a_missing_js_package_manager_names_the_pin_to_add() {
        let p = provisioner(Provision::Path, BTreeMap::new());
        assert_eq!(
            p.command(root(), Some("bun"), "bun", &[]),
            ("bun".to_owned(), Vec::new())
        );
        let hint = p.install_hint("bun");
        assert!(hint.contains("`mise use bun@1.4.5`"), "{hint}");
        let hint = p.install_hint("pnpm");
        assert!(hint.contains("`mise use pnpm@12.29.0`"), "{hint}");
    }

    /// A reader over an in-memory repository.
    fn files(
        entries: &[(&str, &str)],
    ) -> impl Fn(&Utf8Path) -> Result<Option<String>, String> + use<> {
        let entries: BTreeMap<Utf8PathBuf, String> = entries
            .iter()
            .map(|(p, t)| (Utf8PathBuf::from(*p), (*t).to_owned()))
            .collect();
        move |path: &Utf8Path| Ok(entries.get(path).cloned())
    }

    fn resolve(tool: &str, scope: &str, entries: &[(&str, &str)]) -> Result<FallbackPin, String> {
        let map = map();
        resolve_fallback(
            tool,
            map.get(tool).unwrap(),
            Utf8Path::new(scope),
            &files(entries),
        )
    }

    fn version(version: &str, source: &str) -> FallbackPin {
        FallbackPin::Version {
            version: version.to_owned(),
            source: source.into(),
        }
    }

    #[test]
    fn every_mise_configuration_file_in_the_scope_or_above_pins_a_fallback() {
        for file in MISE_CONFIG_FILES {
            let text = if *file == ".tool-versions" {
                "# pins\nnode 22\nbun 1.2.0 # comment\n"
            } else {
                "[tools]\nnode = \"22\"\nbun = \"1.2.0\"\n"
            };
            for dir in ["", "web/", "web/app/"] {
                let path = format!("{dir}{file}");
                assert_eq!(
                    resolve("bun", "web/app", &[(&path, text)]),
                    Ok(FallbackPin::Mise("bun".to_owned())),
                    "{path}"
                );
            }
        }
        assert_eq!(
            resolve(
                "pnpm",
                ".",
                &[(
                    ".config/mise.toml",
                    "[tools]\n\"aqua:pnpm/pnpm\" = \"10\"\n"
                )]
            ),
            Ok(FallbackPin::Mise("aqua:pnpm/pnpm".to_owned()))
        );
        assert_eq!(
            resolve(
                "bun",
                "web",
                &[("other/mise.toml", "[tools]\nbun = \"1\"\n")]
            ),
            Ok(FallbackPin::ToolMap),
            "a sibling directory's configuration is not the scope's"
        );
    }

    #[test]
    fn a_package_manager_field_or_bun_version_file_pins_a_fallback() {
        assert_eq!(
            resolve(
                "pnpm",
                "web",
                &[(
                    "package.json",
                    r#"{"packageManager": "pnpm@9.1.0+sha512.abcdef"}"#
                )]
            ),
            Ok(version("9.1.0", "package.json"))
        );
        // The nearest field governs; a scope's own manifest without one
        // defers to the one above it.
        assert_eq!(
            resolve(
                "bun",
                "web",
                &[
                    ("web/package.json", r#"{"name": "web"}"#),
                    ("package.json", r#"{"packageManager": "bun@1.3.0"}"#),
                ]
            ),
            Ok(version("1.3.0", "package.json"))
        );
        assert_eq!(
            resolve(
                "bun",
                "web",
                &[
                    ("web/package.json", r#"{"packageManager": "pnpm@9.1.0"}"#),
                    ("package.json", r#"{"packageManager": "bun@1.3.0"}"#),
                ]
            ),
            Ok(FallbackPin::ToolMap),
            "a field naming another manager pins nothing for this one"
        );
        assert_eq!(
            resolve("bun", "web", &[("web/.bun-version", "v1.1.38\n")]),
            Ok(version("1.1.38", "web/.bun-version"))
        );
        assert_eq!(
            resolve("pnpm", ".", &[(".bun-version", "1.1.38\n")]),
            Ok(FallbackPin::ToolMap),
            ".bun-version pins bun only"
        );
        assert_eq!(resolve("bun", ".", &[]), Ok(FallbackPin::ToolMap));
    }

    #[test]
    fn mise_configuration_wins_over_package_json_and_package_json_over_bun_version() {
        let all = [
            ("package.json", r#"{"packageManager": "bun@1.3.0"}"#),
            (".bun-version", "1.1.0"),
            ("web/.tool-versions", "bun 1.2.0\n"),
        ];
        assert_eq!(
            resolve("bun", "web", &all),
            Ok(FallbackPin::Mise("bun".to_owned()))
        );
        assert_eq!(
            resolve("bun", "web", &all[..2]),
            Ok(version("1.3.0", "package.json"))
        );
    }

    #[test]
    fn a_pin_that_cannot_be_read_is_an_error_naming_its_file() {
        for (path, text) in [
            ("web/mise.toml", "[tools\n"),
            (".tool-versions", "-Cevil 1\n"),
            ("package.json", "{not json"),
            ("package.json", r#"{"packageManager": 1}"#),
            ("package.json", r#"{"packageManager": "bun@^1.2.0"}"#),
            ("package.json", r#"{"packageManager": "bun@latest"}"#),
            ("package.json", r#"{"packageManager": "bun@1.2"}"#),
            ("package.json", r#"{"packageManager": "bun"}"#),
            (".bun-version", "latest\n"),
            (".bun-version", "\n"),
        ] {
            let err = resolve("bun", "web", &[(path, text)]).unwrap_err();
            assert!(
                err.starts_with(&format!("{path}: ")),
                "{path} {text:?}: {err}"
            );
        }
        let unreadable = |path: &Utf8Path| -> Result<Option<String>, String> {
            Err(format!("{path}: cannot be read"))
        };
        let map = map();
        let err = resolve_fallback(
            "bun",
            map.get("bun").unwrap(),
            Utf8Path::new("."),
            &unreadable,
        )
        .unwrap_err();
        assert!(err.starts_with("mise.toml: "), "{err}");
    }

    #[test]
    fn a_scope_runs_the_fallback_version_its_repository_pins() {
        let uses = [
            ("web", "bun"),
            ("api", "bun"),
            ("docs", "bun"),
            ("broken", "bun"),
            ("web", "biome"),
        ]
        .map(|(s, t)| (Utf8PathBuf::from(s), t.to_owned()));
        let read = files(&[
            ("web/package.json", r#"{"packageManager": "bun@1.3.0"}"#),
            ("api/mise.toml", "[tools]\nbun = \"1.2\"\n"),
            ("broken/.bun-version", "^1\n"),
        ]);
        let p =
            provisioner(Provision::Mise, BTreeMap::new()).resolve_fallbacks(uses.clone(), &read);
        let spec = |scope: &str| {
            let (_, args) = p.command(Utf8Path::new(scope), Some("bun"), "bun", &[]);
            args[1].clone()
        };
        assert_eq!(spec("web"), "core:bun@1.3.0");
        assert_eq!(spec("api"), "bun", "mise reads the version in the scope");
        assert_eq!(spec("docs"), "core:bun@1.4.5", "nothing pins it");
        assert!(
            p.pin_error(Utf8Path::new("broken"), Some("bun"))
                .is_some_and(|e| e.starts_with("broken/.bun-version: ")),
            "an unreadable pin stops the check"
        );
        assert_eq!(p.pin_error(Utf8Path::new("web"), Some("bun")), None);
        assert_eq!(p.probe_scope(Utf8Path::new("web"), "bun"), "web");
        assert_eq!(p.probe_scope(Utf8Path::new("web"), "biome"), ".");

        let on_path = provisioner(Provision::Path, BTreeMap::new()).resolve_fallbacks(uses, &read);
        assert_eq!(
            on_path.pin_error(Utf8Path::new("broken"), Some("bun")),
            None,
            "nothing is read when tools come from PATH"
        );
    }

    #[test]
    fn no_command_is_a_bare_mise_exec() {
        let pins = repo_mise_pins(&[(
            "mise.toml".into(),
            "[tools]\nrust = \"1.90\"\njava = \"21\"\n".into(),
        )])
        .unwrap();
        let p = provisioner(Provision::Mise, pins);
        let map = map();
        let tools = map.iter().map(|(id, _)| Some(id.clone())).chain([None]);
        for tool in tools {
            let (program, args) = p.command(root(), tool.as_deref(), "x", &[]);
            if program == "mise" {
                assert_eq!(args[0], "exec", "{tool:?}");
                assert_ne!(args[1], "--", "{tool:?} names no tool: {args:?}");
                assert_eq!(args[2], "--", "{tool:?} names one tool: {args:?}");
            }
        }
    }

    #[test]
    fn mise_runs_without_the_users_own_configuration() {
        let p = provisioner(Provision::Mise, BTreeMap::new());
        let cwd = Utf8PathBuf::from("/repo");
        let deny = Some("cargo-deny");
        let plan = p.plan(
            root(),
            deny,
            p.command(root(), deny, "cargo", &["deny".into()]),
            cwd.clone(),
        );
        assert_eq!(plan.program, "mise");
        for key in ["MISE_GLOBAL_CONFIG_FILE", "MISE_SYSTEM_CONFIG_FILE"] {
            assert_eq!(plan.env.get(key).map(String::as_str), Some(NO_MISE_CONFIG));
        }
        let plan = p.plan(
            root(),
            Some("cargo"),
            p.command(root(), Some("cargo"), "cargo", &[]),
            cwd.clone(),
        );
        assert!(!plan.env.contains_key("MISE_GLOBAL_CONFIG_FILE"));
        let own = ["run".to_owned(), "gen".to_owned()];
        let plan = p.plan(root(), None, p.command(root(), None, "mise", &own), cwd);
        assert_eq!(plan.program, "mise");
        assert!(
            !plan.env.contains_key("MISE_GLOBAL_CONFIG_FILE"),
            "the repository's own mise command runs as it would by hand"
        );
        assert!(!p.via_mise(root(), None));
    }

    #[test]
    fn path_mode_runs_directly() {
        let p = provisioner(Provision::Path, BTreeMap::new());
        assert_eq!(
            p.command(root(), Some("cargo-deny"), "cargo", &["deny".into()]),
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
        let p = provisioner(Provision::Mise, BTreeMap::new());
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
        let p = provisioner(Provision::Mise, pins);
        let (program, args) = p.rust_toolchain_install();
        assert_eq!(program, "mise");
        assert_eq!(args[..4], ["exec", "rust", "--", "rustup"]);
    }

    #[test]
    fn nightly_installs_and_runs_through_the_same_route_as_cargo() {
        let p = provisioner(Provision::Mise, BTreeMap::new());
        let (program, args) = p.rust_nightly_install();
        assert_eq!(program, "rustup");
        assert_eq!(
            args,
            [
                "toolchain",
                "install",
                "nightly",
                "--profile",
                "minimal",
                "--component",
                "rustfmt",
                "--no-self-update"
            ]
        );
        assert_eq!(
            p.command(root(), Some(NIGHTLY_TOOL), "cargo", &[]).0,
            "cargo"
        );
        let pins = BTreeMap::from([("rust".to_owned(), "rust".to_owned())]);
        let p = provisioner(Provision::Mise, pins);
        let (program, args) = p.rust_nightly_install();
        assert_eq!(program, "mise");
        assert_eq!(args[..4], ["exec", "rust", "--", "rustup"]);
        let (program, args) = p.command(
            root(),
            Some(NIGHTLY_TOOL),
            "cargo",
            &["+nightly".to_owned()],
        );
        assert_eq!(
            (program.as_str(), &args[..]),
            (
                "mise",
                &["exec", "rust", "--", "cargo", "+nightly"].map(str::to_owned)[..]
            )
        );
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
    fn a_shim_that_cannot_start_its_program_is_a_provisioning_failure_wherever_it_ran() {
        // A repository command (a freshness command) is run directly; when
        // its program is a mise shim whose tool is missing, the program never
        // started, so nothing about the tree was learned.
        for line in [
            "mise ERROR \"bun\" couldn't exec process: No such file or directory (os error 2)",
            "mise ERROR No version is set for shim: bun",
            "mise ERROR Tool bun@1.2.0 not installed for shim: bun",
        ] {
            let stderr = format!("{line}\nmise ERROR Run with --verbose or MISE_VERBOSE=1\n");
            for via_mise in [false, true] {
                assert_eq!(
                    provisioning_failure(stderr.as_bytes(), via_mise).as_deref(),
                    Some(line),
                    "via_mise = {via_mise}"
                );
            }
        }
        // The same words from the program itself, not from mise, are output.
        assert_eq!(
            provisioning_failure(b"error: couldn't exec process for build step\n", false),
            None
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
