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
    /// What precedes the version on its line, for a tool whose first line of
    /// output is something else. `None` reads the whole first line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_prefix: Option<String>,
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
///
/// A program run directly gets that `[env]` too, but not by wrapping it in
/// `mise exec`: `mise env --json`, which installs nothing, prints it
/// ([`Provisioner::mise_env_plan`]), and the engine sets it on the command.
/// So the settings that keep mise from installing or writing reach that one
/// call only, and a repository's script that runs mise itself runs it as it
/// would by hand.
#[derive(Clone, Debug)]
pub struct Provisioner {
    /// The mode in force.
    pub mode: Provision,
    map: ToolMap,
    /// Tool name to the `[tools]` key the repository pins it under.
    repo_pins: BTreeMap<String, String>,
    /// Per scope and fallback tool, the spec `mise exec` is told to provide
    /// ([`Provisioner::resolve_fallbacks`]), or why the repository's pin for
    /// it could not be read.
    scope_pins: BTreeMap<(Utf8PathBuf, String), Result<String, String>>,
    /// The mise environments in force ([`mise_environments`]), which decide
    /// the configuration files that can declare an `[env]`.
    mise_envs: Vec<String>,
}

/// The shared (not `.local`, not environment) mise configuration files a
/// directory can pin a tool in, lowest precedence first, as mise 2026.11.14
/// lists them (`SHARED_CONFIG_FILENAMES` in its `src/config/mod.rs`). mise
/// reads every one of them for a command run in that directory or below it.
///
/// A `*` is one directory entry, never a hidden one: `conf.d/*.toml` is each
/// `.toml` file directly in `conf.d`, in name order, and `conf.d/*/mise.toml`
/// each folder's `mise.toml`. [`mise_config_files`] places the
/// `mise.$MISE_ENV.toml` files above these, then [`MISE_LOCAL_CONFIG_FILES`],
/// then the `mise.$MISE_ENV.local.toml` files.
///
/// This is the list under mise's default settings. A `.miserc.toml`, or a
/// `MISE_OVERRIDE_CONFIG_FILENAMES`, `MISE_OVERRIDE_TOOL_VERSIONS_FILENAMES`,
/// `MISE_DEFAULT_CONFIG_FILENAME`, `MISE_DEFAULT_TOOL_VERSIONS_FILENAME`,
/// `MISE_IGNORED_CONFIG_PATHS`, `MISE_AUTO_ENV` or `MISE_ENV_CONF_D`
/// variable, can change which files mise reads; vibe-check does not follow
/// them.
pub const MISE_CONFIG_FILES: &[&str] = &[
    ".tool-versions",
    ".config/mise/conf.d/*.toml",
    ".config/mise/conf.d/*/mise.toml",
    ".config/mise/config.toml",
    ".config/mise/mise.toml",
    ".config/mise.toml",
    ".mise/conf.d/*.toml",
    ".mise/conf.d/*/mise.toml",
    ".mise/config.toml",
    "mise/conf.d/*.toml",
    "mise/conf.d/*/mise.toml",
    "mise/config.toml",
    "mise.toml",
    ".mise.toml",
];

/// The `.local` mise configuration files, lowest precedence first
/// (`LOCAL_OVERRIDE_CONFIG_FILENAMES` in mise). They outrank every shared and
/// environment file in the same directory. Usually ignored by git, so absent
/// in CI, but mise reads them in a local checkout, and so does vibe-check.
pub const MISE_LOCAL_CONFIG_FILES: &[&str] = &[
    ".config/mise/conf.d/*/mise.local.toml",
    ".config/mise/config.local.toml",
    ".config/mise/mise.local.toml",
    ".config/mise.local.toml",
    ".mise/conf.d/*/mise.local.toml",
    ".mise/config.local.toml",
    "mise/conf.d/*/mise.local.toml",
    "mise/config.local.toml",
    "mise.local.toml",
    ".mise.local.toml",
];

/// Refuse a mise environment name that is not a plain file name part: one
/// holding a path separator or `..` would address files outside the
/// configuration directories, and one holding a glob character would be
/// expanded by [`expand_mise_pattern`] where mise escapes it.
fn check_mise_env(env: &str) -> Result<(), String> {
    if env.contains(['/', '\\', '*', '?', '[', ']', '{', '}']) || env.contains("..") {
        return Err(format!(
            "mise environment {env:?} (from MISE_ENV, MISE_PROFILE or MISE_ENVIRONMENT) holds \
             a path separator, `..` or a glob character; vibe-check reads no configuration \
             file for it"
        ));
    }
    Ok(())
}

/// The configuration files of the mise environment `env` (`.local` ones
/// where `local`), lowest precedence first, as mise's `env_config_patterns`
/// lists them. `env` has passed [`check_mise_env`].
fn mise_env_config_files(env: &str, local: bool) -> Vec<String> {
    let env = if local {
        format!("{env}.local")
    } else {
        env.to_owned()
    };
    [".config/mise", "mise", ".mise"]
        .into_iter()
        .flat_map(|dir| {
            [
                format!("{dir}/conf.d/*/mise.{env}.toml"),
                format!("{dir}/config.{env}.toml"),
                format!("{dir}.{env}.toml"),
            ]
        })
        .collect()
}

/// The mise environments in force, as mise reads them from the variables
/// `var` returns: the first of `MISE_ENV`, `MISE_PROFILE` and
/// `MISE_ENVIRONMENT` that is set, split at commas, the last one listed
/// winning. vibe-check passes every `MISE_*` variable on to mise, so mise
/// sees the same ones.
#[must_use]
pub fn mise_environments(var: &dyn Fn(&str) -> Option<String>) -> Vec<String> {
    ["MISE_ENV", "MISE_PROFILE", "MISE_ENVIRONMENT"]
        .into_iter()
        .find_map(var)
        .map(|value| {
            value
                .split(',')
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// What a repository directory holds, for the `*` in a mise configuration
/// file pattern: the names of its files and of its directories, each in
/// name order. A link counts as what it points to; [`RepoFiles`] refuses one
/// that points outside the repository root.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct PinDir {
    /// Regular files.
    pub files: Vec<String>,
    /// Directories.
    pub dirs: Vec<String>,
}

/// The repository files [`resolve_fallback`] reads, by repository-relative
/// path. It reads nothing itself, so it stays a pure function of them.
pub trait PinFiles {
    /// A file's text, or `Ok(None)` where no file exists at `path`.
    ///
    /// # Errors
    /// A message naming the file, where it exists and cannot be read.
    fn read(&self, path: &Utf8Path) -> Result<Option<String>, String>;

    /// What the directory `dir` holds; empty where it is not a directory.
    ///
    /// # Errors
    /// A message naming the directory, where it exists and cannot be listed.
    fn list(&self, dir: &Utf8Path) -> Result<PinDir, String>;
}

/// The repository's files on disk, below `root`.
#[derive(Clone, Copy, Debug)]
pub struct RepoFiles<'a> {
    /// The repository root.
    pub root: &'a Utf8Path,
}

impl PinFiles for RepoFiles<'_> {
    fn read(&self, path: &Utf8Path) -> Result<Option<String>, String> {
        read_pin_file(self.root, path)
    }

    fn list(&self, dir: &Utf8Path) -> Result<PinDir, String> {
        list_pin_dir(self.root, dir)
    }
}

/// Expand one mise configuration file pattern in `dir`: the paths it names,
/// lowest precedence first. Patterns from [`MISE_CONFIG_FILES`] hold at most
/// one `*`, a whole directory entry, which skips hidden entries, as mise's
/// glob does.
fn expand_mise_pattern(
    dir: &Utf8Path,
    pattern: &str,
    files: &dyn PinFiles,
) -> Result<Vec<Utf8PathBuf>, String> {
    let Some((head, tail)) = pattern.split_once("/*") else {
        return Ok(vec![dir.join(pattern)]);
    };
    let parent = dir.join(head);
    let listing = files.list(&parent)?;
    let visible = |name: &&String| !name.starts_with('.');
    Ok(match tail.strip_prefix('/') {
        // `conf.d/*/NAME`: each folder's NAME.
        Some(name) => listing
            .dirs
            .iter()
            .filter(visible)
            .map(|d| parent.join(d).join(name))
            .collect(),
        // `conf.d/*.toml`: each file with that suffix.
        None => listing
            .files
            .iter()
            .filter(visible)
            .filter(|f| f.ends_with(tail))
            .map(|f| parent.join(f))
            .collect(),
    })
}

/// The mise configuration files mise can read in `dir` under the mise
/// environments `envs` ([`mise_environments`]), highest precedence first:
/// for one tool, mise takes the version from the first of them that pins it.
/// Files that do not exist are left to the reader; patterns are expanded
/// against what `files` lists.
///
/// # Errors
/// A message naming a directory that cannot be listed, or a mise
/// environment that holds a path separator, `..` or a glob character.
pub fn mise_config_files(
    dir: &Utf8Path,
    envs: &[String],
    files: &dyn PinFiles,
) -> Result<Vec<Utf8PathBuf>, String> {
    for env in envs {
        check_mise_env(env)?;
    }
    let env_files = |local: bool| {
        envs.iter()
            .flat_map(move |env| mise_env_config_files(env, local))
    };
    let patterns: Vec<String> = MISE_CONFIG_FILES
        .iter()
        .map(|p| (*p).to_owned())
        .chain(env_files(false))
        .chain(MISE_LOCAL_CONFIG_FILES.iter().map(|p| (*p).to_owned()))
        .chain(env_files(true))
        .collect();
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for pattern in patterns.iter().rev() {
        for path in expand_mise_pattern(dir, pattern, files)?.into_iter().rev() {
            if seen.insert(path.clone()) {
                out.push(path);
            }
        }
    }
    Ok(out)
}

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
/// `scope`, under the mise environments `envs` ([`mise_environments`]),
/// reading repository-relative files through `files`.
///
/// The repository's own pin wins, wherever a normal developer setup would
/// honour it, in this order:
/// 1. any mise configuration file ([`mise_config_files`]) in the scope or a
///    directory above it that pins the tool, which mise then resolves; the
///    key is the one mise itself would use, from the innermost directory
///    and, within it, the file of highest precedence;
/// 2. the `packageManager` field (`bun@X`, `pnpm@X`, a `+sha…` suffix
///    ignored) of the nearest `package.json` that has one;
/// 3. for bun, the nearest `.bun-version`.
///
/// Only where none pins it does the tool map's pin apply. A version on
/// `PATH` never counts: it differs from machine to machine.
///
/// # Errors
/// A message naming the file, for a file that cannot be read or parsed, a
/// directory that cannot be listed, a mise tool key that is not a tool
/// spec, or a `packageManager` or `.bun-version` for this tool that names no
/// exact version (a range, a tag or a partial version). None is skipped:
/// skipping it would run a version the repository did not ask for.
pub fn resolve_fallback(
    tool: &str,
    def: &ToolDef,
    scope: &Utf8Path,
    envs: &[String],
    files: &dyn PinFiles,
) -> Result<FallbackPin, String> {
    let chain = scope_chain(scope);
    let names_tool = |key: &str| {
        let name = mise_key_name(key);
        name == tool || name == def.bin
    };
    let read = |path: &Utf8Path| files.read(path);
    for dir in &chain {
        for path in mise_config_files(dir, envs, files)? {
            let Some(text) = read(&path)? else { continue };
            if let Some(key) = mise_file_keys(&path, &text)?
                .into_iter()
                .find(|k| names_tool(k))
            {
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

/// Whether an I/O error says nothing exists at the path: it is missing, or
/// a component above it is a file (`mise/config.toml` where `mise` is a
/// file), so no file can be there.
fn is_absent(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
    )
}

/// Most entries [`list_pin_dir`] reads from one directory; more is an error,
/// not a truncated listing: the checkout is untrusted.
pub const MAX_PIN_DIR_ENTRIES: usize = 1_000;

/// `root/path` with every symbolic link resolved, `Ok(None)` where nothing
/// exists there. It must stay under `base`, the canonical repository root: a
/// link in the untrusted checkout may point anywhere on the host, and a pin
/// read from outside it is not the repository's. `unknown` words an I/O
/// error.
fn resolve_inside(
    root: &Utf8Path,
    base: &Utf8Path,
    path: &Utf8Path,
    unknown: &dyn Fn(&dyn std::fmt::Display) -> String,
) -> Result<Option<Utf8PathBuf>, String> {
    let real = match root.join(path).canonicalize_utf8() {
        Ok(real) => real,
        Err(e) if is_absent(&e) => return Ok(None),
        Err(e) => return Err(unknown(&e)),
    };
    if real.starts_with(base) {
        Ok(Some(real))
    } else {
        Err(format!(
            "{path}: resolves outside the repository root through a symbolic link; vibe-check \
             reads pins only under it"
        ))
    }
}

/// The canonical form of the repository root `root`.
fn canonical_root(root: &Utf8Path) -> Result<Utf8PathBuf, String> {
    root.canonicalize_utf8()
        .map_err(|e| format!("cannot resolve the repository root {root}: {e}"))
}

/// Read a repository file for [`resolve_fallback`]: `Ok(None)` where it does
/// not exist, an error naming it where it cannot be read, resolves outside
/// the repository root through a symbolic link, is larger than 1 MiB, or is
/// not UTF-8.
///
/// # Errors
/// As above.
pub fn read_pin_file(root: &Utf8Path, path: &Utf8Path) -> Result<Option<String>, String> {
    let unknown = |e: &dyn std::fmt::Display| {
        format!("{path}: cannot be read, so the pin it holds is unknown: {e}")
    };
    let base = canonical_root(root)?;
    let Some(full) = resolve_inside(root, &base, path, &unknown)? else {
        return Ok(None);
    };
    let meta = match full.metadata() {
        Ok(meta) => meta,
        Err(e) if is_absent(&e) => return Ok(None),
        Err(e) => return Err(unknown(&e)),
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

/// The dependency tables of a `package.json` whose packages a frozen install
/// puts in the scope's `node_modules`. `peerDependencies` is not one: whether
/// a peer is installed depends on the package manager and its settings.
pub const INSTALLED_DEPENDENCY_TABLES: &[&str] =
    &["dependencies", "devDependencies", "optionalDependencies"];

/// The repository-relative path of the `package.json` in `scope` (`.` for
/// the root).
#[must_use]
pub fn package_json(scope: &Utf8Path) -> Utf8PathBuf {
    if scope == "." {
        Utf8PathBuf::from("package.json")
    } else {
        scope.join("package.json")
    }
}

/// Whether the `package.json` in the repository-relative directory `scope`
/// declares `package` in one of [`INSTALLED_DEPENDENCY_TABLES`], read
/// through `files`: such a package is the project's pin of the tool it
/// provides ([`vibe_check_core::catalogue::ProjectTool`]). `false` where the
/// scope has no `package.json`.
///
/// # Errors
/// A message naming the file, where it cannot be read ([`PinFiles::read`]),
/// is not JSON, is not an object, or has a dependency table that is not an
/// object: whether the project pins the tool is then unknown, and the check
/// does not run another version in its place.
pub fn declares_package(
    files: &dyn PinFiles,
    scope: &Utf8Path,
    package: &str,
) -> Result<bool, String> {
    let path = package_json(scope);
    let Some(text) = files.read(&path)? else {
        return Ok(false);
    };
    let unknown = |why: &str| {
        format!("{path}: {why}, so whether it declares {package} (and pins its version) is unknown")
    };
    let json: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| unknown(&format!("not valid JSON ({e})")))?;
    let manifest = json
        .as_object()
        .ok_or_else(|| unknown("not a JSON object"))?;
    for table in INSTALLED_DEPENDENCY_TABLES {
        match manifest.get(*table) {
            None => {}
            Some(serde_json::Value::Object(deps)) => {
                if deps.contains_key(package) {
                    return Ok(true);
                }
            }
            Some(_) => return Err(unknown(&format!("its {table} is not an object"))),
        }
    }
    Ok(false)
}

/// The project's installed `node_modules/.bin/<bin>` for the
/// repository-relative directory `scope`, with every symbolic link
/// resolved: the scope's own, else the nearest in a directory above it up to
/// the repository root, where a workspace install hoists it. `Ok(None)`
/// where none is there.
///
/// It is run by this path, never looked up on `PATH`, so nothing but the
/// project's install can stand in for it.
///
/// # Errors
/// A message naming the entry, where it cannot be resolved, resolves
/// outside a `node_modules` directory under the repository root (a link in
/// the untrusted checkout may point anywhere on the host), or is not a file.
pub fn installed_bin(
    root: &Utf8Path,
    scope: &Utf8Path,
    bin: &str,
) -> Result<Option<Utf8PathBuf>, String> {
    let base = canonical_root(root)?;
    let mut dir = Some(if scope == "." {
        Utf8Path::new("")
    } else {
        scope
    });
    while let Some(here) = dir {
        let entry = here.join("node_modules").join(".bin").join(bin);
        let unknown = |e: &dyn std::fmt::Display| format!("{entry}: cannot be resolved: {e}");
        let real = match root.join(&entry).canonicalize_utf8() {
            Ok(real) => real,
            Err(e) if is_absent(&e) => {
                dir = here.parent();
                continue;
            }
            Err(e) => return Err(unknown(&e)),
        };
        let inside = real
            .strip_prefix(&base)
            .is_ok_and(|rel| rel.components().any(|c| c.as_str() == "node_modules"));
        if !inside {
            return Err(format!(
                "{entry}: resolves outside the repository's node_modules through a symbolic \
                 link, to {real}; vibe-check runs only the project's own install"
            ));
        }
        return match real.metadata() {
            Ok(meta) if meta.is_file() => Ok(Some(real)),
            Ok(_) => Err(format!("{entry}: not a file")),
            Err(e) => Err(unknown(&e)),
        };
    }
    Ok(None)
}

/// List a repository directory for [`resolve_fallback`]: empty where it
/// does not exist or is not a directory, an error naming it where it, or an
/// entry in it, cannot be read, resolves outside the repository root through
/// a symbolic link, or an entry's name is not UTF-8, and where it holds more
/// than [`MAX_PIN_DIR_ENTRIES`] entries. A link that leads nowhere is
/// neither file nor directory, and mise skips it too.
///
/// # Errors
/// As above.
pub fn list_pin_dir(root: &Utf8Path, dir: &Utf8Path) -> Result<PinDir, String> {
    let unknown = |e: &dyn std::fmt::Display| {
        format!("{dir}: cannot be listed, so the mise configuration in it is unknown: {e}")
    };
    let base = canonical_root(root)?;
    let Some(real) = resolve_inside(root, &base, dir, &unknown)? else {
        return Ok(PinDir::default());
    };
    let entries = match real.read_dir_utf8() {
        Ok(entries) => entries,
        Err(e) if is_absent(&e) => return Ok(PinDir::default()),
        Err(e) => return Err(unknown(&e)),
    };
    let mut listing = PinDir::default();
    for (count, entry) in entries.enumerate() {
        if count >= MAX_PIN_DIR_ENTRIES {
            return Err(format!(
                "{dir}: holds more than {MAX_PIN_DIR_ENTRIES} entries; vibe-check reads no more, \
                 so the mise configuration in it is unknown"
            ));
        }
        let entry = entry.map_err(|e| unknown(&e))?;
        let name = entry.file_name().to_owned();
        let Some(target) = resolve_inside(root, &base, &dir.join(&name), &unknown)? else {
            continue;
        };
        let meta = match target.metadata() {
            Ok(meta) => meta,
            Err(e) if is_absent(&e) => continue,
            Err(e) => return Err(unknown(&e)),
        };
        if meta.is_dir() {
            listing.dirs.push(name);
        } else if meta.is_file() {
            listing.files.push(name);
        }
    }
    listing.files.sort();
    listing.dirs.sort();
    Ok(listing)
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
/// parent of the checkout the command runs in ([`mise_ceiling`]), so a
/// `mise.toml` in a directory above it (`~/mise.toml`, the main checkout's
/// above a worktree, or one in `$TMPDIR` above the merge-base checkout a
/// baseline runs in) adds no tools and no `[env]` either: mise reads no
/// configuration in a ceiling directory or above it.
///
/// `MISE_ACTIVATE_AGGRESSIVE=1` puts the tools mise provides first on `PATH`
/// (#274). By default mise keeps the directories that come before its shims
/// ahead of them. It resolves the program it starts to the pinned one all the
/// same, but not a program that one runs in turn: `cargo nextest` would run a
/// `cargo-nextest` from an earlier directory, under the version the pinned
/// one reported. That alone does not hold for cargo, which looks in its home's
/// `bin` before all of `PATH` where `PATH` lacks that directory, so the engine
/// adds it last (#287, [`ProcessPlan::path_last`]).
///
/// Provisioning also leaves the tree it checks alone (#172), whatever the
/// repository's own `[settings]` say, since mise ranks its environment above
/// every configuration file:
///
/// - `MISE_LOCKFILE=false` turns lockfiles off: with them on (the default
///   for a `mise.lock` that exists, or `lockfile = true`), `mise exec`
///   auto-installing a tool rewrites `mise.lock`, adding entries for other
///   platforms. Locked mode (`MISE_LOCKED`) would not write either, but it
///   fails every tool the lockfile does not list, and a tool named on the
///   command line, as every check tool is here, is always held to it.
/// - `MISE_NO_HOOKS=1` skips the configuration's `[hooks]` (`postinstall`
///   running `hk install` installed git hooks into a clone). A tool's own
///   `postinstall` option is not covered; a run that changes a tracked
///   file anyway is an error naming it (`engine`).
///
/// A repository that turns locked mode on (`[settings] locked = true`, or
/// `[tool_config] locked = true`) cannot be provisioned with lockfiles off:
/// mise refuses every install. `MISE_LOCKED=false` would get past that, but
/// only by switching off the checksum and pin enforcement the repository
/// asked for, so it is left on and the install fails, with
/// [`LOCKED_CONFLICT`] saying why.
pub const MISE_ISOLATION: &[(&str, &str)] = &[
    ("MISE_GLOBAL_CONFIG_FILE", NO_MISE_CONFIG),
    ("MISE_SYSTEM_CONFIG_FILE", NO_MISE_CONFIG),
    ("MISE_LOCKFILE", "false"),
    ("MISE_NO_HOOKS", "1"),
    ("MISE_ACTIVATE_AGGRESSIVE", "1"),
];

/// What mise prints when locked mode is on and lockfiles are off (mise
/// 2026.11.14, `src/backend/mod.rs`).
const LOCKED_WITHOUT_LOCKFILE: &str = "locked mode requires lockfile to be enabled";

/// What a mise failure caused by the repository's locked mode is reported
/// as, ahead of mise's own error, whose hint (remove `lockfile = false`)
/// names a setting the repository does not hold ([`MISE_ISOLATION`]).
pub const LOCKED_CONFLICT: &str = "the repository's mise configuration turns on locked mode \
     (`locked = true`), which mise cannot honour while vibe-check provisions tools with \
     `MISE_LOCKFILE=false` so that no run rewrites `mise.lock`; remove locked mode from the \
     repository's mise configuration, or run with `--tools path` and provision the tools \
     yourself";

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

/// The tool keys one mise configuration file pins: a `.tool-versions`
/// file's tool names ([`tool_versions_keys`]), or a TOML file's `[tools]`
/// keys.
///
/// # Errors
/// As [`repo_mise_pins`].
fn mise_file_keys(path: &Utf8Path, text: &str) -> Result<Vec<String>, String> {
    if path.file_name() == Some(".tool-versions") {
        return tool_versions_keys(path, text);
    }
    let doc = toml::from_str::<toml::Table>(text).map_err(|e| {
        format!(
            "{path}: not valid TOML, so the tools it pins cannot be read: {}",
            e.message()
        )
    })?;
    let mut keys = Vec::new();
    if let Some(toml::Value::Table(tools)) = doc.get("tools") {
        for key in tools.keys() {
            if !is_mise_tool_key(key) {
                return Err(format!(
                    "{path}: [tools] key {key:?} is not a mise tool spec \
                     (NAME or BACKEND:NAME, not starting with `-`); vibe-check \
                     will not pass it to `mise exec`"
                ));
            }
            keys.push(key.clone());
        }
    }
    Ok(keys)
}

/// The tools the repository's own mise configuration pins: each tool's name
/// to the key it is pinned under, the first file's key winning, so `files`
/// lists the file of highest precedence first. A file named
/// `.tool-versions` is read as one; any other as TOML.
///
/// # Errors
/// A message naming the file, for a TOML file that is not valid TOML, or for
/// a `[tools]` key or `.tool-versions` tool that is not a mise tool spec
/// (`NAME` or `BACKEND:NAME`, not starting with `-`). Neither is ever
/// skipped: skipping would leave the file's tools unpinned and change what a
/// check runs.
pub fn repo_mise_pins(files: &[(Utf8PathBuf, String)]) -> Result<BTreeMap<String, String>, String> {
    let mut pins = BTreeMap::new();
    for (path, text) in files {
        for key in mise_file_keys(path, text)? {
            pins.entry(mise_key_name(&key).to_owned()).or_insert(key);
        }
    }
    Ok(pins)
}

/// The tools the repository root's own mise configuration pins
/// ([`repo_mise_pins`]), for check tools and toolchains: every file mise
/// reads at the root under the mise environments `envs`
/// ([`mise_config_files`]), so each tool's key is the one from the file mise
/// itself takes the version from. Files are read through `files`, whose
/// [`RepoFiles`] bounds each file's size and a directory's entries and
/// refuses a link out of the repository.
///
/// # Errors
/// A message naming the file or directory, where one cannot be read or
/// listed, or a file cannot be parsed ([`repo_mise_pins`]), or a message
/// naming a mise environment that holds a path separator, `..` or a glob
/// character. None is skipped: the tool map's version would run in place of
/// the one the repository pins.
pub fn root_mise_pins(
    envs: &[String],
    files: &dyn PinFiles,
) -> Result<BTreeMap<String, String>, String> {
    let mut read = Vec::new();
    for path in mise_config_files(Utf8Path::new(""), envs, files)? {
        if let Some(text) = files.read(&path)? {
            read.push((path, text));
        }
    }
    repo_mise_pins(&read)
}

/// `MISE_CEILING_PATHS` for a command run in the checkout rooted at `tree`
/// (the repository root, or the merge-base checkout a baseline runs in):
/// the tree's parent, or `None` where the tree is `/`. Taken from the tree
/// itself, never from a subdirectory a check is scoped to, so a scope still
/// sees the mise configuration between it and the tree's root.
///
/// # Errors
/// A message naming the path, where `tree` is relative (it has no parent
/// to stop mise at), or its parent cannot be written as `MISE_CEILING_PATHS`
/// because it holds the platform's path-list separator. Neither is ever
/// answered by leaving the ceiling out: mise would then read configuration
/// above the checkout.
pub fn mise_ceiling(tree: &Utf8Path) -> Result<Option<String>, String> {
    if !tree.is_absolute() {
        return Err(format!("the checkout {tree} is not an absolute path"));
    }
    tree.parent()
        .map(|parent| {
            std::env::join_paths([parent.as_os_str()])
                .map(|_| parent.to_string())
                .map_err(|_| {
                    format!(
                        "the parent {parent} of the checkout {tree} cannot be set as \
                         MISE_CEILING_PATHS: it holds the path-list separator"
                    )
                })
        })
        .transpose()
}

/// Isolate a `mise` command run in the checkout rooted at `tree` from the
/// user's mise configuration ([`MISE_ISOLATION`]) and any above the checkout
/// ([`mise_ceiling`]).
fn isolate(plan: &mut ProcessPlan, tree: &Utf8Path) -> Result<(), String> {
    for (key, value) in MISE_ISOLATION {
        plan.env.insert((*key).to_owned(), (*value).to_owned());
    }
    if let Some(ceiling) = mise_ceiling(tree)? {
        plan.env.insert("MISE_CEILING_PATHS".to_owned(), ceiling);
    }
    Ok(())
}

/// The variables `mise env --json` printed: what the configuration's `[env]`
/// sets, and `PATH` with its `_.path` entries and the installed tools it
/// pins. A variable it unsets (`NAME = false`) is not in mise's output.
///
/// # Errors
/// Where the output is not a JSON object of strings. The message never
/// quotes it: a value may be a secret.
pub fn parse_mise_env(stdout: &[u8]) -> Result<BTreeMap<String, String>, String> {
    let unreadable = || "`mise env --json` printed no JSON object of strings".to_owned();
    let Ok(serde_json::Value::Object(vars)) = serde_json::from_slice(stdout) else {
        return Err(unreadable());
    };
    vars.into_iter()
        .map(|(name, value)| match value {
            serde_json::Value::String(value) => Ok((name, value)),
            _ => Err(unreadable()),
        })
        .collect()
}

impl Provisioner {
    /// A provisioner over `map`, knowing what the repository rooted at the
    /// absolute path `root` pins itself.
    ///
    /// # Errors
    /// A message naming the path, where `root` is relative or, under
    /// [`Provision::Mise`], its parent cannot be written as
    /// `MISE_CEILING_PATHS` ([`mise_ceiling`]). Refused here so a run in
    /// such a repository fails before any check starts; every plan still
    /// sets its own ceiling from the tree it runs in ([`Self::plan`]).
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
        if mode == Provision::Mise {
            mise_ceiling(root)?;
        }
        Ok(Self {
            mode,
            map,
            repo_pins,
            scope_pins: BTreeMap::new(),
            mise_envs: Vec::new(),
        })
    }

    /// Settle, for each scope and tool in `uses`, which version of a
    /// fallback toolchain runs there ([`resolve_fallback`]) under the mise
    /// environments `envs`, reading the repository's files through `files`.
    /// Other tools are left as they are. `envs` also decides which files
    /// [`Self::mise_env_plan`] looks for. Under [`Provision::Path`] nothing
    /// is read: tools run from `PATH`.
    #[must_use]
    pub fn resolve_fallbacks(
        mut self,
        uses: impl IntoIterator<Item = (Utf8PathBuf, String)>,
        envs: &[String],
        files: &dyn PinFiles,
    ) -> Self {
        if self.mode == Provision::Path {
            return self;
        }
        self.mise_envs = envs.to_vec();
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
            let spec = resolve_fallback(&tool, def, &scope, envs, files).map(|found| match found {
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

    /// The `[tools]` key the repository pins `id` under, if it does. The
    /// aliases are the names mise resolves to the same tool, including the
    /// asdf plugin names (`nodejs`, `golang`) a `.tool-versions` file uses.
    fn repo_key(&self, id: &str, def: &ToolDef) -> Option<&str> {
        let aliases: &[&str] = match id {
            "cargo" | "cargo-nightly" => &["rust"],
            "npm" => &["node", "nodejs"],
            "go" => &["golang"],
            _ => &[],
        };
        [id, def.bin.as_str()]
            .into_iter()
            .chain(aliases.iter().copied())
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
        self.via_mise_with(scope, tool, &[])
    }

    /// [`Self::via_mise`] for a program that also runs the programs of the
    /// tools in `with`: whether any of them is provided through mise.
    #[must_use]
    pub fn via_mise_with(&self, scope: &Utf8Path, tool: Option<&str>, with: &[String]) -> bool {
        !self.mise_specs(scope, tool, with).is_empty()
    }

    /// The tools `mise exec` is told to provide: `tool`'s, then each of
    /// `with`'s, leaving out those that run directly.
    fn mise_specs(&self, scope: &Utf8Path, tool: Option<&str>, with: &[String]) -> Vec<String> {
        std::iter::once(tool)
            .chain(with.iter().map(|w| Some(w.as_str())))
            .filter_map(|t| self.mise_spec(scope, t))
            .collect()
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
        self.command_with(scope, tool, &[], program, args)
    }

    /// [`Self::command`] for a program that also runs the programs of the
    /// tools in `with` (`cargo llvm-cov nextest` runs `cargo nextest`): one
    /// `mise exec` provides them all, so each is on the program's `PATH`.
    #[must_use]
    pub fn command_with(
        &self,
        scope: &Utf8Path,
        tool: Option<&str>,
        with: &[String],
        program: &str,
        args: &[String],
    ) -> (String, Vec<String>) {
        let specs = self.mise_specs(scope, tool, with);
        if specs.is_empty() {
            return (program.to_owned(), args.to_vec());
        }
        let mut wrapped = vec!["exec".to_owned()];
        wrapped.extend(specs);
        wrapped.extend(["--".to_owned(), program.to_owned()]);
        wrapped.extend(args.iter().cloned());
        ("mise".to_owned(), wrapped)
    }

    /// A process plan for a command line [`Self::command`] built for
    /// `tool`, run in `dir` (relative) of the checkout rooted at `tree`: one
    /// routed through mise runs isolated from the user's mise configuration
    /// ([`MISE_ISOLATION`]), and reads none above `tree` ([`mise_ceiling`]).
    /// A program that is itself `mise` (a repository's own freshness
    /// command) is the repository's to configure, and runs as it would by
    /// hand.
    ///
    /// # Errors
    /// For a command routed through mise, where `tree` has no ceiling mise
    /// can be given ([`mise_ceiling`]): the command is not run without one.
    pub fn plan(
        &self,
        tree: &Utf8Path,
        scope: &Utf8Path,
        tool: Option<&str>,
        (program, args): (String, Vec<String>),
        dir: &Utf8Path,
    ) -> Result<ProcessPlan, String> {
        self.plan_with(tree, scope, tool, &[], (program, args), dir)
    }

    /// [`Self::plan`] for a command line [`Self::command_with`] built.
    ///
    /// # Errors
    /// As [`Self::plan`].
    pub fn plan_with(
        &self,
        tree: &Utf8Path,
        scope: &Utf8Path,
        tool: Option<&str>,
        with: &[String],
        (program, args): (String, Vec<String>),
        dir: &Utf8Path,
    ) -> Result<ProcessPlan, String> {
        let mut plan = ProcessPlan::new(program, args, tree.join(dir));
        if self.via_mise_with(scope, tool, with) {
            isolate(&mut plan, tree)?;
        }
        Ok(plan)
    }

    /// The command that prints the environment the repository's mise
    /// configuration declares for a command run in `dir` (relative) of the
    /// checkout rooted at `tree`, read back by [`parse_mise_env`]. `None`
    /// where no command goes through mise ([`Provision::Path`]), or no mise
    /// configuration file that can declare an `[env]` (any but
    /// `.tool-versions`) is in `dir` or a directory above it in `tree`.
    ///
    /// `mise env` installs nothing: a pinned tool that is missing is a
    /// warning. It runs isolated, as a tool routed through mise does.
    ///
    /// `copy` says `tree` is a checkout vibe-check made (the merge base, or
    /// a throwaway copy), whose configuration is then trusted: mise records
    /// trust by path, so it would refuse a templated `[env]` there although
    /// the repository's own checkout is trusted. The engine reads the
    /// repository's own first, and there mise's refusal stands.
    ///
    /// # Errors
    /// A message naming the file or directory, where one cannot be read or
    /// listed ([`mise_config_files`]), or as [`mise_ceiling`].
    pub fn mise_env_plan(
        &self,
        tree: &Utf8Path,
        dir: &Utf8Path,
        copy: bool,
    ) -> Result<Option<ProcessPlan>, String> {
        if self.mode == Provision::Path || !self.declares_env(tree, dir)? {
            return Ok(None);
        }
        let args = vec!["env".to_owned(), "--json".to_owned()];
        let mut plan = ProcessPlan::new("mise", args, tree.join(dir));
        isolate(&mut plan, tree)?;
        plan.env
            .insert("MISE_AUTO_INSTALL".to_owned(), "false".to_owned());
        if copy {
            plan.env
                .insert("MISE_TRUSTED_CONFIG_PATHS".to_owned(), tree.to_string());
        }
        Ok(Some(plan))
    }

    /// Whether a mise configuration file that can declare an `[env]` is in
    /// `dir` or a directory above it in `tree`.
    fn declares_env(&self, tree: &Utf8Path, dir: &Utf8Path) -> Result<bool, String> {
        let files = RepoFiles { root: tree };
        for dir in scope_chain(dir) {
            for path in mise_config_files(&dir, &self.mise_envs, &files)? {
                if path.file_name() != Some(".tool-versions") && files.read(&path)?.is_some() {
                    return Ok(true);
                }
            }
        }
        Ok(false)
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

    /// The command that installs the Rust toolchain `version`, for a step that
    /// runs `cargo +VERSION`. Routed as `cargo` is.
    #[must_use]
    pub fn rust_version_install(&self, version: &str) -> (String, Vec<String>) {
        self.command(
            Utf8Path::new("."),
            Some("cargo"),
            "rustup",
            &[
                "toolchain",
                "install",
                version,
                "--profile",
                "minimal",
                "--no-self-update",
            ]
            .map(str::to_owned),
        )
    }

    /// The command that installs the standard library for `triple` into the
    /// toolchain of the directory it runs in, and does nothing where it is
    /// there. Routed as `cargo` is.
    #[must_use]
    pub fn rust_target_add(&self, triple: &str) -> (String, Vec<String>) {
        self.command(
            Utf8Path::new("."),
            Some("cargo"),
            "rustup",
            &["target", "add", triple].map(str::to_owned),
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
/// alone, which hides the cause. A failure caused by the repository's locked
/// mode leads with [`LOCKED_CONFLICT`].
#[must_use]
pub fn error_excerpt(output: &str) -> String {
    let excerpt = excerpt_lines(output);
    if output.contains(LOCKED_WITHOUT_LOCKFILE) {
        format!("{LOCKED_CONFLICT}: {excerpt}")
    } else {
        excerpt
    }
}

fn excerpt_lines(output: &str) -> String {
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
    fn the_mise_env_is_read_only_where_a_file_in_force_can_declare_one() {
        let tmp = tempfile::tempdir().unwrap();
        let tree = Utf8Path::from_path(tmp.path())
            .unwrap()
            .canonicalize_utf8()
            .unwrap();
        std::fs::create_dir_all(tree.join("web")).unwrap();
        std::fs::write(tree.join(".tool-versions"), "node 24\n").unwrap();
        std::fs::write(tree.join("web/mise.trial.toml"), "[env]\nA = \"1\"\n").unwrap();
        let plan = |mode, envs: &[&str], dir: &str, copy| {
            let envs: Vec<String> = envs.iter().map(|e| (*e).to_owned()).collect();
            Provisioner::new(mode, map(), BTreeMap::new(), &tree)
                .unwrap()
                .resolve_fallbacks(Vec::new(), &envs, &RepoFiles { root: &tree })
                .mise_env_plan(&tree, Utf8Path::new(dir), copy)
                .unwrap()
        };
        assert_eq!(plan(Provision::Mise, &[], "web", false), None);
        assert_eq!(plan(Provision::Mise, &["trial"], ".", false), None);
        assert_eq!(plan(Provision::Path, &["trial"], "web", false), None);

        let own = plan(Provision::Mise, &["trial"], "web", false).unwrap();
        assert_eq!(own.display(), "mise env --json");
        assert_eq!(own.cwd, tree.join("web"));
        for (key, value) in MISE_ISOLATION {
            assert_eq!(own.env.get(*key).map(String::as_str), Some(*value), "{key}");
        }
        assert_eq!(
            own.env.get("MISE_CEILING_PATHS").map(String::as_str),
            tree.parent().map(Utf8Path::as_str)
        );
        assert!(!own.env.contains_key("MISE_TRUSTED_CONFIG_PATHS"));

        let copy = plan(Provision::Mise, &["trial"], "web", true).unwrap();
        assert_eq!(
            copy.env.get("MISE_TRUSTED_CONFIG_PATHS"),
            Some(&tree.to_string())
        );
    }

    #[test]
    fn an_unreadable_mise_env_is_an_error_that_quotes_no_value() {
        assert_eq!(
            parse_mise_env(br#"{"A": "1", "PATH": "/bin"}"#).unwrap(),
            BTreeMap::from([
                ("A".to_owned(), "1".to_owned()),
                ("PATH".to_owned(), "/bin".to_owned())
            ])
        );
        for bad in ["", "[]", r#"{"A": {"value": "s3cret"}}"#, r#""s3cret""#] {
            let e = parse_mise_env(bad.as_bytes()).unwrap_err();
            assert!(!e.contains("s3cret"), "{e}");
        }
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
        let tree = Utf8Path::new("/work/repo");
        let sub = Utf8Path::new("sub");
        let plan = p
            .plan(
                tree,
                sub,
                deny,
                p.command(sub, deny, "cargo", &["deny".into()]),
                sub,
            )
            .unwrap();
        assert_eq!(plan.cwd, "/work/repo/sub");
        assert_eq!(
            plan.env.get("MISE_CEILING_PATHS").map(String::as_str),
            Some("/work"),
            "the ceiling is the tree's parent, not the scope's"
        );
        let plan = p
            .plan(
                tree,
                root(),
                Some("cargo"),
                p.command(root(), Some("cargo"), "cargo", &[]),
                root(),
            )
            .unwrap();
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
            let plan = on_path
                .plan(
                    Utf8Path::new("/a:b/repo"),
                    root(),
                    deny,
                    on_path.command(root(), deny, "cargo", &[]),
                    root(),
                )
                .unwrap();
            assert!(!plan.env.contains_key("MISE_CEILING_PATHS"));
        }
        let at_fs_root =
            Provisioner::new(Provision::Mise, map(), BTreeMap::new(), Utf8Path::new("/")).unwrap();
        let plan = at_fs_root
            .plan(
                Utf8Path::new("/"),
                root(),
                deny,
                at_fs_root.command(root(), deny, "cargo", &[]),
                root(),
            )
            .unwrap();
        assert!(!plan.env.contains_key("MISE_CEILING_PATHS"));
    }

    #[test]
    fn each_plan_stops_mise_above_the_tree_it_runs_in() {
        let p = provisioner(Provision::Mise, BTreeMap::new());
        let deny = Some("cargo-deny");
        let command = || p.command(root(), deny, "cargo", &["deny".into()]);
        // A baseline runs in a merge-base checkout far from the repository:
        // the repository root's parent would let mise read `/tmp/x`.
        let plan = p
            .plan(
                Utf8Path::new("/tmp/x/base"),
                root(),
                deny,
                command(),
                root(),
            )
            .unwrap();
        assert_eq!(plan.cwd, "/tmp/x/base");
        assert_eq!(
            plan.env.get("MISE_CEILING_PATHS").map(String::as_str),
            Some("/tmp/x")
        );
        let err = p
            .plan(Utf8Path::new("base"), root(), deny, command(), root())
            .expect_err("a relative tree has no parent to stop mise at");
        assert!(err.contains("not an absolute path"), "{err}");
        #[cfg(unix)]
        {
            let err = p
                .plan(
                    Utf8Path::new("/tmp/a:b/base"),
                    root(),
                    deny,
                    command(),
                    root(),
                )
                .expect_err("a parent mise would split in two fails, never runs unbounded");
            assert!(
                err.contains("/tmp/a:b") && err.contains("MISE_CEILING_PATHS"),
                "{err}"
            );
        }
        // Under `Provision::Path` nothing goes through mise: no ceiling to refuse.
        #[cfg(unix)]
        {
            let on_path = provisioner(Provision::Path, BTreeMap::new());
            let plan = on_path
                .plan(
                    Utf8Path::new("/tmp/a:b/base"),
                    root(),
                    deny,
                    on_path.command(root(), deny, "cargo", &[]),
                    root(),
                )
                .unwrap();
            assert!(!plan.env.contains_key("MISE_CEILING_PATHS"));
        }
    }

    #[test]
    fn every_tool_a_catalogue_check_names_is_in_the_map() {
        let config = Config::parse(
            "version = 1\n[rust]\nmsrv = true\nsemver = true\npowerset = true\ncoverage = 1\n\
             mutants = true\nunused-deps = true\ntargets = [{ triple = \"wasm32-wasip1\", tool = \"cross\" }]\n\
             [rust.msrv-test]\n[go]\n[python]\n[repo]\nshell = [\"shellcheck\", \"shfmt\"]\n",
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
    fn a_step_with_companion_tools_gets_them_all_from_one_mise_exec() {
        let p = provisioner(Provision::Mise, BTreeMap::new());
        let llvm_cov = p.map().get("cargo-llvm-cov").unwrap();
        let nextest = p.map().get("cargo-nextest").unwrap();
        let with = ["cargo-nextest".to_owned()];
        let (program, args) = p.command_with(
            root(),
            Some("cargo-llvm-cov"),
            &with,
            "cargo",
            &["llvm-cov".into(), "nextest".into()],
        );
        assert_eq!(program, "mise");
        let spec = |d: &ToolDef| {
            format!(
                "{}@{}",
                d.mise.as_deref().unwrap(),
                d.pin.as_deref().unwrap()
            )
        };
        assert_eq!(
            args,
            [
                "exec".to_owned(),
                spec(llvm_cov),
                spec(nextest),
                "--".to_owned(),
                "cargo".to_owned(),
                "llvm-cov".to_owned(),
                "nextest".to_owned(),
            ]
        );
        assert!(p.via_mise_with(root(), Some("cargo"), &with));
        let plan = p
            .plan_with(
                Utf8Path::new("/repo"),
                root(),
                Some("cargo"),
                &with,
                p.command_with(root(), Some("cargo"), &with, "cargo", &[]),
                root(),
            )
            .unwrap();
        assert_eq!(plan.env["MISE_LOCKFILE"], "false");

        let on_path = provisioner(Provision::Path, BTreeMap::new());
        let (program, _) =
            on_path.command_with(root(), Some("cargo-llvm-cov"), &with, "cargo", &[]);
        assert_eq!(program, "cargo");
        assert!(!on_path.via_mise_with(root(), Some("cargo-llvm-cov"), &with));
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

    #[test]
    fn a_package_the_scope_installs_is_declared_and_an_unreadable_manifest_is_an_error() {
        let declares = |text: Option<&str>| {
            let entries: Vec<(&str, &str)> =
                text.map(|t| ("web/package.json", t)).into_iter().collect();
            declares_package(&files(&entries), Utf8Path::new("web"), "@biomejs/biome")
        };
        for table in INSTALLED_DEPENDENCY_TABLES {
            let text = format!("{{\"{table}\": {{\"@biomejs/biome\": \"2.3.11\"}}}}");
            assert_eq!(declares(Some(&text)), Ok(true), "{table}");
        }
        for text in [
            "{}",
            r#"{"devDependencies": {"typescript": "5.9.3"}}"#,
            r#"{"peerDependencies": {"@biomejs/biome": "2"}}"#,
            r#"{"name": "@biomejs/biome"}"#,
        ] {
            assert_eq!(declares(Some(text)), Ok(false), "{text}");
        }
        assert_eq!(declares(None), Ok(false));
        for (text, why) in [
            ("{", "not valid JSON"),
            ("[]", "not a JSON object"),
            (
                r#"{"devDependencies": []}"#,
                "its devDependencies is not an object",
            ),
        ] {
            let e = declares(Some(text)).unwrap_err();
            assert!(e.starts_with("web/package.json: "), "{e}");
            assert!(e.contains(why), "{e}");
            assert!(e.contains("whether it declares @biomejs/biome"), "{e}");
        }
    }

    /// An in-memory repository: each file by its path.
    struct MemFiles(BTreeMap<Utf8PathBuf, String>);

    impl PinFiles for MemFiles {
        fn read(&self, path: &Utf8Path) -> Result<Option<String>, String> {
            Ok(self.0.get(path).cloned())
        }

        fn list(&self, dir: &Utf8Path) -> Result<PinDir, String> {
            let mut files = BTreeSet::new();
            let mut dirs = BTreeSet::new();
            for path in self.0.keys() {
                let Ok(rest) = path.strip_prefix(dir) else {
                    continue;
                };
                let mut parts = rest.components();
                match (parts.next(), parts.next()) {
                    (Some(name), None) => files.insert(name.as_str().to_owned()),
                    (Some(name), Some(_)) => dirs.insert(name.as_str().to_owned()),
                    _ => false,
                };
            }
            Ok(PinDir {
                files: files.into_iter().collect(),
                dirs: dirs.into_iter().collect(),
            })
        }
    }

    fn files(entries: &[(&str, &str)]) -> MemFiles {
        MemFiles(
            entries
                .iter()
                .map(|(p, t)| (Utf8PathBuf::from(*p), (*t).to_owned()))
                .collect(),
        )
    }

    fn resolve_in(
        tool: &str,
        scope: &str,
        envs: &[&str],
        entries: &[(&str, &str)],
    ) -> Result<FallbackPin, String> {
        let map = map();
        let envs: Vec<String> = envs.iter().map(|e| (*e).to_owned()).collect();
        resolve_fallback(
            tool,
            map.get(tool).unwrap(),
            Utf8Path::new(scope),
            &envs,
            &files(entries),
        )
    }

    fn resolve(tool: &str, scope: &str, entries: &[(&str, &str)]) -> Result<FallbackPin, String> {
        resolve_in(tool, scope, &[], entries)
    }

    /// A concrete file each mise configuration file pattern names, `*`
    /// filled in.
    fn concrete(pattern: &str) -> String {
        pattern.replace("/*/", "/node/").replace("/*.", "/node.")
    }

    fn version(version: &str, source: &str) -> FallbackPin {
        FallbackPin::Version {
            version: version.to_owned(),
            source: source.into(),
        }
    }

    #[test]
    fn every_mise_configuration_file_in_the_scope_or_above_pins_a_fallback() {
        let env_files = mise_env_config_files("dev", false)
            .into_iter()
            .chain(mise_env_config_files("dev", true));
        let patterns = MISE_CONFIG_FILES
            .iter()
            .chain(MISE_LOCAL_CONFIG_FILES)
            .map(|p| (*p).to_owned())
            .chain(env_files);
        for pattern in patterns {
            let file = concrete(&pattern);
            let text = if file == ".tool-versions" {
                "# pins\nnode 22\nbun 1.2.0 # comment\n"
            } else {
                "[tools]\nnode = \"22\"\nbun = \"1.2.0\"\n"
            };
            for dir in ["", "web/", "web/app/"] {
                let path = format!("{dir}{file}");
                assert_eq!(
                    resolve_in("bun", "web/app", &["dev"], &[(&path, text)]),
                    Ok(FallbackPin::Mise("bun".to_owned())),
                    "{path}"
                );
            }
        }
        for file in ["mise.local.toml", ".config/mise/conf.d/node.toml"] {
            assert_eq!(
                resolve("bun", ".", &[(file, "[tools]\nbun = \"1\"\n")]),
                Ok(FallbackPin::Mise("bun".to_owned())),
                "{file} is read with no mise environment"
            );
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

    /// The key of each file, keyed so the winner is visible: `aqua:X/bun`
    /// names bun whatever X is.
    fn pinning(paths: &[&str]) -> Vec<(String, String)> {
        paths
            .iter()
            .map(|p| {
                let text = if p.ends_with(".tool-versions") {
                    format!("aqua:{}/bun 1\n", p.replace('/', "_"))
                } else {
                    format!("[tools]\n\"aqua:{}/bun\" = \"1\"\n", p.replace('/', "_"))
                };
                ((*p).to_owned(), text)
            })
            .collect()
    }

    /// The file whose key wins for bun at `scope` under `envs`.
    fn winner(scope: &str, envs: &[&str], paths: &[&str]) -> String {
        let entries = pinning(paths);
        let entries: Vec<(&str, &str)> = entries
            .iter()
            .map(|(p, t)| (p.as_str(), t.as_str()))
            .collect();
        match resolve_in("bun", scope, envs, &entries) {
            Ok(FallbackPin::Mise(key)) => key
                .strip_prefix("aqua:")
                .and_then(|k| k.strip_suffix("/bun"))
                .unwrap()
                .replace('_', "/"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_mise_file_of_highest_precedence_names_the_key() {
        // mise 2026.11.14, `mise config ls` under vibe-check's isolation,
        // lowest precedence first, with MISE_ENV=dev,ci.
        let order = [
            ".tool-versions",
            ".config/mise/conf.d/a.toml",
            ".config/mise/conf.d/b.toml",
            ".config/mise/conf.d/c.local.toml",
            ".config/mise/conf.d/x.dev.toml",
            ".config/mise/conf.d/f/mise.toml",
            ".config/mise/config.toml",
            ".config/mise/mise.toml",
            ".config/mise.toml",
            ".mise/conf.d/a.toml",
            ".mise/conf.d/f/mise.toml",
            ".mise/config.toml",
            "mise/conf.d/a.toml",
            "mise/conf.d/f/mise.toml",
            "mise/config.toml",
            "mise.toml",
            ".mise.toml",
            ".config/mise/conf.d/f/mise.dev.toml",
            ".config/mise/config.dev.toml",
            ".config/mise.dev.toml",
            "mise/config.dev.toml",
            "mise.dev.toml",
            ".mise.dev.toml",
            "mise.ci.toml",
            ".config/mise/conf.d/f/mise.local.toml",
            ".config/mise/config.local.toml",
            ".config/mise/mise.local.toml",
            ".config/mise.local.toml",
            ".mise/config.local.toml",
            "mise/config.local.toml",
            "mise.local.toml",
            ".mise.local.toml",
            ".config/mise.dev.local.toml",
            "mise/conf.d/f/mise.dev.local.toml",
            "mise.dev.local.toml",
            ".mise.dev.local.toml",
        ];
        for top in (0..order.len()).rev() {
            assert_eq!(
                winner(".", &["dev", "ci"], &order[..=top]),
                order[top],
                "{:?}",
                &order[..=top]
            );
        }
    }

    #[test]
    fn mise_environments_select_their_own_files_only() {
        let all = [
            "mise.toml",
            "mise.dev.toml",
            "mise.ci.toml",
            "mise.ci.local.toml",
        ];
        assert_eq!(winner(".", &[], &all), "mise.toml");
        assert_eq!(winner(".", &["dev"], &all), "mise.dev.toml");
        assert_eq!(winner(".", &["ci", "dev"], &all), "mise.ci.local.toml");
        assert_eq!(
            winner(".", &["dev", "ci"], &all[..3]),
            "mise.ci.toml",
            "the last environment listed wins"
        );
        assert_eq!(
            resolve("bun", ".", &[("mise.dev.toml", "[tools]\nbun = \"1\"\n")]),
            Ok(FallbackPin::ToolMap),
            "an environment not selected pins nothing"
        );
    }

    #[test]
    fn the_innermost_directory_wins_over_any_file_above_it() {
        assert_eq!(
            winner(
                "web",
                &["dev"],
                &[".mise.dev.local.toml", "web/.tool-versions"]
            ),
            "web/.tool-versions"
        );
    }

    #[test]
    fn conf_d_reads_visible_toml_files_and_folders_by_name() {
        assert_eq!(
            winner(
                ".",
                &[],
                &[".config/mise/conf.d/a.toml", ".config/mise/conf.d/b.toml"]
            ),
            ".config/mise/conf.d/b.toml",
            "the later name wins"
        );
        for skipped in [
            ".config/mise/conf.d/.hidden.toml",
            ".config/mise/conf.d/.hidden/mise.toml",
            ".config/mise/conf.d/node/other.toml",
            ".config/mise/conf.d/notes.txt",
            ".config/mise/conf.d/deep/er/mise.toml",
        ] {
            assert_eq!(
                resolve("bun", ".", &[(skipped, "[tools]\nbun = \"1\"\n")]),
                Ok(FallbackPin::ToolMap),
                "{skipped} is not mise configuration"
            );
        }
    }

    #[test]
    fn the_mise_environment_comes_from_the_first_variable_set() {
        let vars = |pairs: &'static [(&'static str, &'static str)]| {
            move |key: &str| {
                pairs
                    .iter()
                    .find(|(k, _)| *k == key)
                    .map(|(_, v)| (*v).to_owned())
            }
        };
        assert_eq!(mise_environments(&vars(&[])), Vec::<String>::new());
        assert_eq!(
            mise_environments(&vars(&[("MISE_ENV", "dev,,ci"), ("MISE_PROFILE", "prod")])),
            ["dev", "ci"]
        );
        assert_eq!(
            mise_environments(&vars(&[("MISE_ENV", ""), ("MISE_PROFILE", "prod")])),
            Vec::<String>::new(),
            "an empty MISE_ENV selects nothing"
        );
        assert_eq!(
            mise_environments(&vars(&[("MISE_ENVIRONMENT", "staging")])),
            ["staging"]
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
        /// Every file unreadable; every directory unlistable where `list`
        /// is false.
        struct Unreadable {
            list: bool,
        }
        impl PinFiles for Unreadable {
            fn read(&self, path: &Utf8Path) -> Result<Option<String>, String> {
                Err(format!("{path}: cannot be read"))
            }
            fn list(&self, dir: &Utf8Path) -> Result<PinDir, String> {
                if self.list {
                    Ok(PinDir::default())
                } else {
                    Err(format!("{dir}: cannot be listed"))
                }
            }
        }
        let map = map();
        let resolve = |files: &dyn PinFiles| {
            resolve_fallback(
                "bun",
                map.get("bun").unwrap(),
                Utf8Path::new("."),
                &[],
                files,
            )
            .unwrap_err()
        };
        let err = resolve(&Unreadable { list: true });
        assert!(err.starts_with(".mise.local.toml: "), "{err}");
        let err = resolve(&Unreadable { list: false });
        assert!(err.contains("conf.d: cannot be listed"), "{err}");
    }

    /// The key [`root_mise_pins`] names for `tool`, reading `entries` under
    /// `envs`.
    fn root_pin(tool: &str, envs: &[&str], entries: &[(&str, &str)]) -> Option<String> {
        let envs: Vec<String> = envs.iter().map(|e| (*e).to_owned()).collect();
        root_mise_pins(&envs, &files(entries))
            .unwrap()
            .get(tool)
            .cloned()
    }

    #[test]
    fn every_mise_configuration_file_at_the_root_pins_a_check_tool() {
        let env_files = mise_env_config_files("dev", false)
            .into_iter()
            .chain(mise_env_config_files("dev", true));
        let patterns = MISE_CONFIG_FILES
            .iter()
            .chain(MISE_LOCAL_CONFIG_FILES)
            .map(|p| (*p).to_owned())
            .chain(env_files);
        for pattern in patterns {
            let file = concrete(&pattern);
            let text = if file == ".tool-versions" {
                "# pins\nrust 1.90.0\naqua:EmbarkStudios/cargo-deny 0.22.3 # comment\n"
            } else {
                "[tools]\nrust = \"1.90.0\"\n\"aqua:EmbarkStudios/cargo-deny\" = \"0.22.3\"\n"
            };
            assert_eq!(
                root_pin("cargo-deny", &["dev"], &[(&file, text)]).as_deref(),
                Some("aqua:EmbarkStudios/cargo-deny"),
                "{file}"
            );
            assert_eq!(
                root_pin("rust", &["dev"], &[(&file, text)]).as_deref(),
                Some("rust"),
                "{file}"
            );
            assert_eq!(
                root_pin("cargo-deny", &["dev"], &[(&format!("web/{file}"), text)]),
                None,
                "web/{file} is a scope's, not the root's"
            );
        }
        assert_eq!(
            root_pin(
                "cargo-deny",
                &[],
                &[("mise.dev.toml", "[tools]\ncargo-deny = \"1\"\n")]
            ),
            None,
            "an environment not selected pins nothing"
        );
    }

    #[test]
    fn the_root_file_of_highest_precedence_names_a_check_tool_key() {
        let key = |p: &str| format!("aqua:{}/cargo-deny", p.replace('/', "_"));
        let entries: Vec<(String, String)> = [
            ".tool-versions",
            ".config/mise/conf.d/a.toml",
            ".config/mise/config.toml",
            "mise.toml",
            ".mise.toml",
            "mise.dev.toml",
            "mise.local.toml",
            "mise.dev.local.toml",
        ]
        .iter()
        .map(|p| {
            let text = if p.ends_with(".tool-versions") {
                format!("{} 1\n", key(p))
            } else {
                format!("[tools]\n\"{}\" = \"1\"\n", key(p))
            };
            ((*p).to_owned(), text)
        })
        .collect();
        for top in 0..entries.len() {
            let present: Vec<(&str, &str)> = entries[..=top]
                .iter()
                .map(|(p, t)| (p.as_str(), t.as_str()))
                .collect();
            assert_eq!(
                root_pin("cargo-deny", &["dev"], &present),
                Some(key(&entries[top].0)),
                "{:?}",
                &entries[..=top]
            );
        }
    }

    #[test]
    fn a_root_pin_that_cannot_be_read_is_an_error_naming_its_file() {
        for (path, text) in [
            (".config/mise/config.toml", "[tools\n"),
            (".tool-versions", "-Cevil 1\n"),
            ("mise.local.toml", "[tools]\n\"-Cevil\" = \"1\"\n"),
        ] {
            let err = root_mise_pins(&[], &files(&[(path, text)])).unwrap_err();
            assert!(err.starts_with(&format!("{path}: ")), "{path}: {err}");
        }
        let err = root_mise_pins(&["../x".to_owned()], &files(&[])).unwrap_err();
        assert!(err.contains("\"../x\""), "{err}");
    }

    #[test]
    fn a_repository_directory_lists_its_files_and_folders_in_name_order() {
        let repo = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(repo.path()).unwrap();
        let conf_d = root.join(".config/mise/conf.d");
        std::fs::create_dir_all(conf_d.join("web")).unwrap();
        for name in ["b.toml", "a.toml"] {
            std::fs::write(conf_d.join(name), "").unwrap();
        }
        std::fs::write(root.join("mise"), "a file, not a directory").unwrap();
        assert_eq!(
            list_pin_dir(root, Utf8Path::new(".config/mise/conf.d")),
            Ok(PinDir {
                files: vec!["a.toml".to_owned(), "b.toml".to_owned()],
                dirs: vec!["web".to_owned()],
            })
        );
        for absent in ["missing/conf.d", "mise", "mise/conf.d"] {
            assert_eq!(
                list_pin_dir(root, Utf8Path::new(absent)),
                Ok(PinDir::default()),
                "{absent}"
            );
        }
        assert_eq!(
            read_pin_file(root, Utf8Path::new("mise/config.toml")),
            Ok(None),
            "no file can sit below a file"
        );
    }

    #[test]
    fn a_directory_with_too_many_entries_is_an_error_not_a_partial_listing() {
        let repo = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(repo.path()).unwrap();
        let conf_d = root.join("mise/conf.d");
        std::fs::create_dir_all(&conf_d).unwrap();
        for i in 0..MAX_PIN_DIR_ENTRIES {
            std::fs::write(conf_d.join(format!("{i}.toml")), "").unwrap();
        }
        let listed = list_pin_dir(root, Utf8Path::new("mise/conf.d")).unwrap();
        assert_eq!(
            listed.files.len(),
            MAX_PIN_DIR_ENTRIES,
            "the cap itself is read"
        );
        std::fs::write(conf_d.join("one-more.toml"), "").unwrap();
        let err = list_pin_dir(root, Utf8Path::new("mise/conf.d")).unwrap_err();
        assert!(
            err.starts_with("mise/conf.d: ")
                && err.contains(&format!("more than {MAX_PIN_DIR_ENTRIES} entries")),
            "{err}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_out_of_the_repository_is_an_error_naming_it() {
        use std::os::unix::fs::symlink;
        let outside = tempfile::tempdir().unwrap();
        let outside = Utf8Path::from_path(outside.path()).unwrap();
        std::fs::write(outside.join("mise.toml"), "[tools]\nbun = \"1\"\n").unwrap();
        std::fs::create_dir(outside.join("conf.d")).unwrap();
        let repo = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(repo.path()).unwrap();
        symlink(outside.join("mise.toml"), root.join("mise.toml")).unwrap();
        symlink(outside.join("conf.d"), root.join(".mise")).unwrap();
        std::fs::create_dir_all(root.join("mise/conf.d")).unwrap();
        symlink(outside.join("conf.d"), root.join("mise/conf.d/away")).unwrap();
        let outside_err = |err: &str, path: &str| {
            assert!(
                err.starts_with(&format!("{path}: resolves outside the repository root")),
                "{path}: {err}"
            );
        };
        outside_err(
            &read_pin_file(root, Utf8Path::new("mise.toml")).unwrap_err(),
            "mise.toml",
        );
        outside_err(
            &list_pin_dir(root, Utf8Path::new(".mise")).unwrap_err(),
            ".mise",
        );
        outside_err(
            &list_pin_dir(root, Utf8Path::new("mise/conf.d")).unwrap_err(),
            "mise/conf.d/away",
        );
        // A link that stays inside the repository reads as its target.
        std::fs::create_dir(root.join("real")).unwrap();
        std::fs::write(root.join("real/a.toml"), "x").unwrap();
        symlink(root.join("real"), root.join(".config")).unwrap();
        symlink("a.toml", root.join("real/b.toml")).unwrap();
        assert_eq!(
            list_pin_dir(root, Utf8Path::new(".config")),
            Ok(PinDir {
                files: vec!["a.toml".to_owned(), "b.toml".to_owned()],
                dirs: vec![],
            })
        );
        assert_eq!(
            read_pin_file(root, Utf8Path::new(".config/b.toml")),
            Ok(Some("x".to_owned()))
        );
    }

    #[test]
    fn a_mise_environment_that_is_not_a_plain_name_is_refused_by_name() {
        for env in ["../up", "a/b", "a\\b", "*", "ci?", "[ab]", "{a,b}", ".."] {
            let err =
                mise_config_files(Utf8Path::new(""), &[env.to_owned()], &files(&[])).unwrap_err();
            assert!(
                err.contains(&format!("mise environment {env:?}")),
                "{env}: {err}"
            );
        }
        assert!(
            mise_config_files(Utf8Path::new(""), &["ci.local".to_owned()], &files(&[])).is_ok()
        );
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
        let p = provisioner(Provision::Mise, BTreeMap::new()).resolve_fallbacks(
            uses.clone(),
            &[],
            &read,
        );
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

        let on_path =
            provisioner(Provision::Path, BTreeMap::new()).resolve_fallbacks(uses, &[], &read);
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
        let tree = Utf8Path::new("/repo");
        let deny = Some("cargo-deny");
        let plan = p
            .plan(
                tree,
                root(),
                deny,
                p.command(root(), deny, "cargo", &["deny".into()]),
                root(),
            )
            .unwrap();
        assert_eq!(plan.program, "mise");
        for key in ["MISE_GLOBAL_CONFIG_FILE", "MISE_SYSTEM_CONFIG_FILE"] {
            assert_eq!(plan.env.get(key).map(String::as_str), Some(NO_MISE_CONFIG));
        }
        assert_eq!(
            plan.env.get("MISE_LOCKFILE").map(String::as_str),
            Some("false"),
            "provisioning never writes mise.lock"
        );
        assert_eq!(
            plan.env.get("MISE_NO_HOOKS").map(String::as_str),
            Some("1"),
            "provisioning never runs the configuration's hooks"
        );
        assert_eq!(
            plan.env.get("MISE_ACTIVATE_AGGRESSIVE").map(String::as_str),
            Some("1"),
            "the tools mise provides come first on PATH"
        );
        assert_eq!(
            plan.env.get("MISE_LOCKED"),
            None,
            "a repository's locked mode is never switched off"
        );
        let plan = p
            .plan(
                tree,
                root(),
                Some("cargo"),
                p.command(root(), Some("cargo"), "cargo", &[]),
                root(),
            )
            .unwrap();
        assert!(!plan.env.contains_key("MISE_GLOBAL_CONFIG_FILE"));
        let own = ["run".to_owned(), "gen".to_owned()];
        let plan = p
            .plan(
                tree,
                root(),
                None,
                p.command(root(), None, "mise", &own),
                root(),
            )
            .unwrap();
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
    fn asdf_plugin_names_in_tool_versions_pin_go_and_node() {
        let pins = repo_mise_pins(&[(
            ".tool-versions".into(),
            "golang 1.21.0\nnodejs 18\n".to_owned(),
        )])
        .unwrap();
        let p = provisioner(Provision::Mise, pins);
        for (tool, key, program) in [("go", "golang", "go"), ("npm", "nodejs", "npm")] {
            let (run, args) = p.command(root(), Some(tool), program, &[]);
            assert_eq!(
                (run.as_str(), &args[..]),
                ("mise", &["exec", key, "--", program].map(str::to_owned)[..]),
                "{tool}"
            );
        }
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

    #[cfg(unix)]
    #[test]
    fn an_installed_bin_is_the_scopes_or_a_hoisted_one_and_never_outside_node_modules() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(dir.path())
            .unwrap()
            .canonicalize_utf8()
            .unwrap();
        let mkdir = |p: &str| std::fs::create_dir_all(root.join(p)).unwrap();
        let resolve = |scope: &str| installed_bin(&root, Utf8Path::new(scope), "biome");
        mkdir("web/app");
        assert_eq!(resolve("web/app"), Ok(None));
        assert_eq!(resolve("."), Ok(None));

        // npm and bun link it to the package's script; the hoisted one at
        // the root serves a scope that has none of its own.
        mkdir("node_modules/@biomejs/biome/bin");
        mkdir("node_modules/.bin");
        let script = root.join("node_modules/@biomejs/biome/bin/biome");
        std::fs::write(&script, "#!/usr/bin/env node\n").unwrap();
        symlink(
            "../@biomejs/biome/bin/biome",
            root.join("node_modules/.bin/biome"),
        )
        .unwrap();
        assert_eq!(resolve("."), Ok(Some(script.clone())));
        assert_eq!(resolve("web/app"), Ok(Some(script)));

        // The scope's own wins over the hoisted one (pnpm writes a wrapper).
        mkdir("web/node_modules/.bin");
        std::fs::write(root.join("web/node_modules/.bin/biome"), "#!/bin/sh\n").unwrap();
        assert_eq!(
            resolve("web/app"),
            Ok(Some(root.join("web/node_modules/.bin/biome")))
        );

        // A link out of node_modules, in the repository or out of it, is an
        // error, not a fall back to another one.
        std::fs::write(root.join("web/biome"), "#!/bin/sh\n").unwrap();
        mkdir("web/app/node_modules/.bin");
        symlink(
            "../../../biome",
            root.join("web/app/node_modules/.bin/biome"),
        )
        .unwrap();
        let e = resolve("web/app").unwrap_err();
        assert!(
            e.starts_with(
                "web/app/node_modules/.bin/biome: resolves outside the repository's node_modules"
            ),
            "{e}"
        );
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("biome"), "#!/bin/sh\n").unwrap();
        std::fs::remove_file(root.join("web/app/node_modules/.bin/biome")).unwrap();
        symlink(
            outside.path().join("biome"),
            root.join("web/app/node_modules/.bin/biome"),
        )
        .unwrap();
        assert!(resolve("web/app").unwrap_err().contains("resolves outside"));
        std::fs::remove_file(root.join("web/app/node_modules/.bin/biome")).unwrap();
        mkdir("web/app/node_modules/.bin/biome");
        assert_eq!(
            resolve("web/app"),
            Err("web/app/node_modules/.bin/biome: not a file".to_owned())
        );
    }
}
