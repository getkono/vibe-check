//! What the members of a Cargo workspace declare: a `rust-version`, for
//! `rust.msrv`, their features, for a `[[rust.leg]]` ([`check_legs`]) and
//! `[rust.msrv-test]` ([`check_members`]), and their names, for
//! `rust.coverage` ([`check_coverage`]).
//!
//! `rust.msrv` builds every member at the `rust-version` it declares, and
//! cargo-hack refuses `--rust-version` outright on a member that declares
//! none. A member without one promises no floor, so it is excluded by name:
//! [`exclude_without_rust_version`] reads the scope's `Cargo.toml` and its
//! members' manifests and returns the `--exclude NAME` arguments.
//!
//! The manifests are the pull request's own content, so they are read with
//! a size cap, the member globs are walked with a cap on what they visit, and
//! a member path that leaves the workspace root is refused: in its text (`..`
//! or absolute), and on disk, where a symbolic link anywhere along a
//! manifest's path or a literal glob component's path must resolve under the
//! root. The walk itself never follows a link it lists. A manifest that
//! cannot be read or parsed is an error naming it, never a member without a
//! `rust-version`: that would quietly drop it from the check. And a workspace
//! where no member declares one is an error too, because excluding every
//! member would leave a check that builds nothing and passes.
//!
//! Membership itself stays cargo's: the step keeps `--workspace` and only
//! subtracts. A member this reading misses (one cargo adds implicitly as a
//! path dependency, say) is still built, and if it declares no
//! `rust-version` cargo-hack fails on it, which blocks rather than passes.
//!
//! Whether any member can have doctests ([`no_doctests`]) is not read from
//! the manifests. There a member this reading misses would be a library whose
//! doctests are dropped without a word, so cargo is asked for its own list of
//! members and targets. So it is for the packages `rust.msrv-test` names one by
//! one ([`member_runs`]), where a missed member would go untested.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;

use camino::{Utf8Path, Utf8PathBuf};
use serde::Deserialize;
use vibe_check_core::catalogue::{MemberFeatures, Packages};
use vibe_check_core::config::RustLeg;

/// The largest manifest read; a larger one is an error.
pub const MANIFEST_CAP: u64 = 1024 * 1024;

/// The most directories a member glob may visit, and the most members.
pub const VISIT_CAP: usize = 10_000;

/// How deep a `**` member glob descends.
const DEPTH_CAP: usize = 16;

/// The cargo arguments that print what [`no_doctests`] reads: every workspace
/// member with its targets. `--no-deps` resolves nothing, so it needs no
/// network and never writes `Cargo.lock`.
pub const METADATA: [&str; 4] = ["metadata", "--no-deps", "--format-version", "1"];

/// The target kinds cargo runs no doctests for. A library is listed under its
/// crate types, and rustdoc can link only against a `lib`, `rlib` or
/// `proc-macro`. `cargo test --doc` counts the other three as no library.
const NO_DOCTESTS: [&str; 8] = [
    "bin",
    "example",
    "test",
    "bench",
    "custom-build",
    "cdylib",
    "dylib",
    "staticlib",
];

/// The part of `cargo metadata`'s output [`no_doctests`] reads.
#[derive(Deserialize)]
struct Metadata {
    packages: Vec<MetadataPackage>,
}

#[derive(Deserialize)]
struct MetadataPackage {
    name: String,
    targets: Vec<MetadataTarget>,
}

#[derive(Deserialize)]
struct MetadataTarget {
    kind: Vec<String>,
}

/// Whether `metadata`, what cargo prints for [`METADATA`], shows that none of
/// `packages` has a target that can have doctests, which is where
/// `cargo test --doc` fails with "no library targets found".
///
/// `false` where it does not show that: output that cannot be read, a package
/// it does not list, no package at all, or a kind of target not known here.
#[must_use]
pub fn no_doctests(metadata: &[u8], packages: &Packages) -> bool {
    let Ok(metadata) = serde_json::from_slice::<Metadata>(metadata) else {
        return false;
    };
    let mut listed = metadata.packages;
    if let Packages::Named(names) = packages {
        if !names.iter().all(|n| listed.iter().any(|p| p.name == *n)) {
            return false;
        }
        listed.retain(|p| names.contains(&p.name));
    }
    !listed.is_empty()
        && listed
            .iter()
            .flat_map(|p| &p.targets)
            .all(|t| !t.kind.is_empty() && t.kind.iter().all(|k| NO_DOCTESTS.contains(&k.as_str())))
}

/// One workspace member, as its manifest declares it.
#[derive(Clone, PartialEq, Eq, Debug)]
struct Member {
    name: String,
    has_rust_version: bool,
    /// Each feature it declares, with what that feature turns on.
    features: BTreeMap<String, Vec<String>>,
}

/// The part of `cargo metadata`'s output [`member_runs`] reads.
#[derive(Deserialize)]
struct Listed {
    packages: Vec<ListedPackage>,
}

#[derive(Deserialize)]
struct ListedPackage {
    name: String,
    /// `null` for a package that declares none.
    #[serde(default)]
    rust_version: Option<String>,
    features: BTreeMap<String, Vec<String>>,
}

/// The features of `declared` that turn on one of `off`, those themselves
/// included. What they turn on in another package (`other/feature`) is not
/// followed: a feature name here stands for one of the package's own.
fn turning_on<'a>(
    declared: &'a BTreeMap<String, Vec<String>>,
    off: &[String],
) -> BTreeSet<&'a str> {
    let mut found: BTreeSet<&str> = declared
        .keys()
        .filter(|f| off.contains(f))
        .map(String::as_str)
        .collect();
    loop {
        let before = found.len();
        for (feature, on) in declared {
            if on.iter().any(|e| own(e).is_some_and(|e| found.contains(e))) {
                found.insert(feature);
            }
        }
        if found.len() == before {
            return found;
        }
    }
}

/// The feature of the same package that `entry`, in a feature's list, turns
/// on: `dependency/feature` also turns on the one an optional dependency
/// has, and `dependency?/feature` and `dep:dependency` do not.
fn own(entry: &str) -> Option<&str> {
    match entry.split_once('/') {
        Some((dependency, _)) => (!dependency.ends_with('?')).then_some(dependency),
        None => (!entry.starts_with("dep:")).then_some(entry),
    }
}

/// The arguments that turn on in `member` what `select` says.
///
/// # Errors
/// Where a feature `select` names turns on one that must stay off.
fn feature_args(member: &Member, select: &MemberFeatures) -> Result<Vec<String>, String> {
    let declared = &member.features;
    let off = turning_on(declared, &select.off);
    let Some(on) = &select.on else {
        if off.is_empty() {
            return Ok(vec!["--all-features".to_owned()]);
        }
        let kept = declared.keys().filter(|f| !off.contains(f.as_str()));
        return Ok(alone(kept.map(String::as_str).collect()));
    };
    let on: Vec<&str> = on
        .iter()
        .filter(|f| declared.contains_key(*f))
        .map(String::as_str)
        .collect();
    if let Some(feature) = on.iter().find(|f| off.contains(*f)) {
        return Err(format!(
            "the feature `{feature}` of `{}` turns on one that rust.msrv-test gives a newer \
             toolchain ({}); list it for that toolchain too",
            member.name,
            select.off.join(", ")
        ));
    }
    if !off.contains("default") {
        return Ok(if on.is_empty() {
            Vec::new()
        } else {
            vec!["--features".to_owned(), on.join(",")]
        });
    }
    // `default` itself has to go, so what it turns on is named instead.
    let mut kept: BTreeSet<&str> = on.into_iter().collect();
    let mut seen = BTreeSet::new();
    let mut open = vec!["default"];
    while let Some(feature) = open.pop() {
        if !off.contains(feature) {
            kept.insert(feature);
        } else if seen.insert(feature) {
            let entries = declared.get(feature).into_iter().flatten();
            open.extend(
                entries
                    .filter_map(|e| own(e))
                    .filter(|e| declared.contains_key(*e)),
            );
        }
    }
    Ok(alone(kept))
}

/// The arguments that turn on `features` and nothing else.
fn alone(features: BTreeSet<&str>) -> Vec<String> {
    let mut args = vec!["--no-default-features".to_owned()];
    if !features.is_empty() {
        let features: Vec<&str> = features.into_iter().collect();
        args.extend(["--features".to_owned(), features.join(",")]);
    }
    args
}

/// The arguments of each run `select` takes: `-p NAME` for the members of the
/// workspace that need the same features, then those features. `metadata` is
/// what cargo prints for [`METADATA`], so no member cargo has is missed.
///
/// # Errors
///
/// Output that cannot be read, no member that declares a `rust-version` and is
/// selected, or a named feature that turns on one that must stay off.
pub fn member_runs(metadata: &[u8], select: &MemberFeatures) -> Result<Vec<Vec<String>>, String> {
    let listed: Listed = serde_json::from_slice(metadata)
        .map_err(|e| format!("cannot read what `cargo metadata` printed: {e}"))?;
    let mut runs: BTreeMap<Vec<String>, BTreeSet<String>> = BTreeMap::new();
    for package in listed.packages {
        let member = Member {
            name: package.name,
            has_rust_version: package.rust_version.is_some(),
            features: package.features,
        };
        let mut on = select.on.iter().flatten();
        let left_out = select.declaring && !on.any(|f| member.features.contains_key(f));
        if member.has_rust_version && !left_out {
            let features = feature_args(&member, select)?;
            runs.entry(features).or_default().insert(member.name);
        }
    }
    if runs.is_empty() {
        return Err(if select.declaring {
            "no workspace member that declares a rust-version has these features".to_owned()
        } else {
            "no workspace member declares a rust-version, so nothing would run".to_owned()
        });
    }
    Ok(runs
        .into_iter()
        .map(|(features, names)| {
            let packages = names.into_iter().flat_map(|n| ["-p".to_owned(), n]);
            packages.chain(features).collect()
        })
        .collect())
}

/// Check that each feature `selects`, those of `[rust.msrv-test]`, name is
/// declared by a member of the workspace rooted at `root` with a
/// `rust-version`, on the terms of [`check_legs`], and turns on none that must
/// stay off.
///
/// # Errors
///
/// [`SelectionError::Unknown`] for a feature that is not there,
/// [`SelectionError::Unapplied`] for one that cannot be on by itself, and
/// [`SelectionError::Unreadable`] where the members cannot be read.
pub fn check_members<'a>(
    root: &Utf8Path,
    selects: impl Iterator<Item = &'a MemberFeatures>,
) -> Result<(), SelectionError> {
    let named = |s: &&MemberFeatures| s.on.as_ref().is_some_and(|on| !on.is_empty());
    let mut selects = selects.filter(named).peekable();
    if selects.peek().is_none() {
        return Ok(());
    }
    let mut members = members(root).map_err(SelectionError::Unreadable)?;
    members.retain(|m| m.has_rust_version);
    for select in selects {
        for feature in select.on.iter().flatten() {
            if !members.iter().any(|m| m.features.contains_key(feature)) {
                return Err(SelectionError::Unknown(format!(
                    "rust.msrv-test names the feature `{feature}`, which no package that \
                     declares a rust-version has"
                )));
            }
        }
        for member in &members {
            feature_args(member, select).map_err(SelectionError::Unapplied)?;
        }
    }
    Ok(())
}

/// `--exclude NAME` for each member of the workspace rooted at `root` that
/// declares no `rust-version`, sorted by name.
///
/// # Errors
///
/// A manifest that cannot be read or parsed, a member path that leaves the
/// root, a glob too large to walk, a `rust-version.workspace = true` with no
/// workspace value to inherit, or no member declaring a `rust-version`.
pub fn exclude_without_rust_version(root: &Utf8Path) -> Result<Vec<String>, String> {
    let members = members(root)?;
    if !members.iter().any(|m| m.has_rust_version) {
        return Err(format!(
            "no workspace member declares a rust-version ({} member(s) read), so rust.msrv \
             would build nothing; declare one, or turn rust.msrv off",
            members.len()
        ));
    }
    let skipped: BTreeSet<&str> = members
        .iter()
        .filter(|m| !m.has_rust_version)
        .map(|m| m.name.as_str())
        .collect();
    Ok(skipped
        .into_iter()
        .flat_map(|name| ["--exclude".to_owned(), name.to_owned()])
        .collect())
}

/// Why the packages or features the configuration names cannot be used.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum SelectionError {
    /// It names a package or feature that is not there.
    Unknown(String),
    /// Cargo would run it with other features than it names.
    Unapplied(String),
    /// The workspace's manifests could not be read, so nobody can tell.
    Unreadable(String),
}

/// The one of `members` that `key`, a part of the configuration, names.
fn named<'a>(
    members: &'a [Member],
    key: &str,
    package: &str,
) -> Result<&'a Member, SelectionError> {
    members.iter().find(|m| m.name == package).ok_or_else(|| {
        SelectionError::Unknown(format!(
            "{key} names the package `{package}`, which is neither the root package nor one in \
             `workspace.members`"
        ))
    })
}

/// Check that each of `packages`, those `rust.coverage` measures, is a member
/// of the workspace rooted at `root`, on the terms of [`check_legs`]. Without
/// this, a name nothing has would fail the check only when it runs, or, as a
/// pattern cargo's `-p` takes, measure something else.
///
/// # Errors
///
/// [`SelectionError::Unknown`] for a name that is not there, and
/// [`SelectionError::Unreadable`] where the members cannot be read.
pub fn check_coverage(root: &Utf8Path, packages: &[String]) -> Result<(), SelectionError> {
    if packages.is_empty() {
        return Ok(());
    }
    let members = members(root).map_err(SelectionError::Unreadable)?;
    for package in packages {
        named(&members, "rust.coverage", package)?;
    }
    Ok(())
}

/// Check that each of `legs` names members of the workspace rooted at
/// `root`, and features at least one of them declares, which is what cargo
/// asks of `-p` and `--features`.
///
/// Unlike [`exclude_without_rust_version`], this cannot leave a member it
/// misses to cargo, so one cargo adds implicitly has to be listed in
/// `workspace.members` before a leg can name it.
///
/// Under feature resolver 1, cargo gives `--features` to the root package
/// alone, whatever `-p` selects, so a leg over another member would pass with
/// its features off. Such a leg is refused.
///
/// A leg that turns the default features off is refused under resolver 1
/// whatever it names. Cargo passes over `--no-default-features` in the same
/// way, and where it does not, resolver 1 also turns on the features that
/// dependencies of another platform or of a build script ask for, so the leg
/// could pass with features on that it exists to do without.
///
/// # Errors
///
/// [`SelectionError::Unknown`] for a name that is not there,
/// [`SelectionError::Unapplied`] for a leg cargo would run without its features, and
/// [`SelectionError::Unreadable`] where the workspace's members cannot be read.
pub fn check_legs<'a>(
    root: &Utf8Path,
    legs: impl Iterator<Item = &'a RustLeg>,
) -> Result<(), SelectionError> {
    let mut legs = legs.peekable();
    if legs.peek().is_none() {
        return Ok(());
    }
    let members = members(root).map_err(SelectionError::Unreadable)?;
    let resolver = resolver(root).map_err(SelectionError::Unreadable)?;
    for leg in legs {
        let mut declared = BTreeSet::new();
        for package in &leg.packages {
            let member = named(&members, &format!("rust.leg `{}`", leg.name), package)?;
            declared.extend(member.features.keys());
        }
        if let Some(feature) = leg.features.iter().find(|f| !declared.contains(f)) {
            return Err(SelectionError::Unknown(format!(
                "rust.leg `{}` names the feature `{feature}`, which none of its packages ({}) \
                 declares",
                leg.name,
                leg.packages.join(", ")
            )));
        }
        if !leg.default_features && resolver != Resolver::PerPackage {
            return Err(SelectionError::Unapplied(format!(
                "rust.leg `{}` sets `default-features = false`, but this workspace uses cargo's \
                 feature resolver 1, which can leave features on that the leg turns off; set \
                 `resolver = \"2\"` in the root Cargo.toml",
                leg.name
            )));
        }
        if let Resolver::RootOnly(taker) = &resolver
            && let Some(other) = leg.packages.iter().find(|p| *p != taker)
        {
            return Err(SelectionError::Unapplied(format!(
                "rust.leg `{}` names the package `{other}`, but this workspace uses cargo's \
                 feature resolver 1, which turns `--features` on for the root package \
                 (`{taker}`) alone; set `resolver = \"2\"` in the root Cargo.toml",
                leg.name
            )));
        }
    }
    Ok(())
}

/// How cargo applies a command line's features to a workspace.
#[derive(Clone, PartialEq, Eq, Debug)]
enum Resolver {
    /// Resolver 2 or later: to every selected member.
    PerPackage,
    /// Resolver 1 with a root package, which has this name: to it alone.
    RootOnly(String),
    /// Resolver 1 without a root package: to every selected member.
    Virtual,
}

/// The feature resolver of the workspace rooted at `root`: the one
/// `[workspace]` or `[package]` names, or else 2 from the root package's
/// edition 2021 on, and 1 without a root package. An edition or resolver that
/// is not a string is taken for the old one; cargo refuses it.
fn resolver(root: &Utf8Path) -> Result<Resolver, String> {
    let path = "Cargo.toml";
    let base = root
        .canonicalize_utf8()
        .map_err(|e| format!("cannot resolve the workspace root {root}: {e}"))?;
    let manifest = read_manifest(root, &base, Utf8Path::new(path))?;
    let package = package_table(&manifest, path)?;
    let workspace = table(&manifest, "workspace", path)?;
    let resolver = workspace
        .and_then(|w| w.get("resolver"))
        .or_else(|| package.and_then(|p| p.get("resolver")));
    let old = if let Some(resolver) = resolver {
        resolver.as_str().is_none_or(|r| r == "1")
    } else {
        let edition = match package.and_then(|p| p.get("edition")) {
            // `edition.workspace = true`
            Some(toml::Value::Table(_)) => match workspace {
                Some(w) => table(w, "package", path)?.and_then(|p| p.get("edition")),
                None => None,
            },
            own => own,
        };
        edition
            .and_then(toml::Value::as_str)
            .is_none_or(|e| e < "2021")
    };
    Ok(if !old {
        Resolver::PerPackage
    } else if package.is_some() {
        Resolver::RootOnly(member(&manifest, path, true)?.name)
    } else {
        Resolver::Virtual
    })
}

/// The features a manifest declares, each with what it turns on: its
/// `[features]`, and one for each optional dependency no feature names as
/// `dep:NAME`. A part of the wrong shape declares nothing; cargo refuses it.
fn features(manifest: &toml::Table) -> BTreeMap<String, Vec<String>> {
    let table = |parent: &toml::Table, key: &str| {
        parent
            .get(key)
            .and_then(toml::Value::as_table)
            .cloned()
            .unwrap_or_default()
    };
    let explicit = table(manifest, "features");
    let hidden: BTreeSet<&str> = explicit
        .values()
        .filter_map(toml::Value::as_array)
        .flatten()
        .filter_map(|v| v.as_str()?.strip_prefix("dep:"))
        .collect();
    let targets = table(manifest, "target");
    let implicit = targets
        .values()
        .filter_map(toml::Value::as_table)
        .chain([manifest])
        .flat_map(|t| [table(t, "dependencies"), table(t, "build-dependencies")])
        .flatten()
        .filter(|(name, dep)| {
            dep.get("optional").and_then(toml::Value::as_bool) == Some(true)
                && !hidden.contains(name.as_str())
        })
        .map(|(name, _)| (name, Vec::new()));
    let explicit = explicit.iter().map(|(name, on)| {
        let on = on.as_array().into_iter().flatten();
        let on = on.filter_map(|v| v.as_str().map(ToOwned::to_owned));
        (name.clone(), on.collect())
    });
    // One a feature list and an optional dependency both declare keeps the
    // list.
    implicit.chain(explicit).collect()
}

/// Every member of the workspace rooted at `root`: the root package, if
/// any, and each `workspace.members` entry not under a `workspace.exclude`.
fn members(root: &Utf8Path) -> Result<Vec<Member>, String> {
    let base = root
        .canonicalize_utf8()
        .map_err(|e| format!("cannot resolve the workspace root {root}: {e}"))?;
    let root_manifest = read_manifest(root, &base, Utf8Path::new("Cargo.toml"))?;
    let workspace = table(&root_manifest, "workspace", "Cargo.toml")?;
    let inherited = match workspace {
        Some(ws) => match table(ws, "package", "Cargo.toml")? {
            Some(package) => package.contains_key("rust-version"),
            None => false,
        },
        None => false,
    };
    let mut out = Vec::new();
    if package_table(&root_manifest, "Cargo.toml")?.is_some() {
        out.push(member(&root_manifest, "Cargo.toml", inherited)?);
    }
    let Some(workspace) = workspace else {
        if out.is_empty() {
            return Err("Cargo.toml declares neither [package] nor [workspace]".to_owned());
        }
        return Ok(out);
    };
    let excluded = strings(workspace, "exclude")?
        .iter()
        .map(|e| relative(e))
        .collect::<Result<Vec<_>, _>>()?;
    let mut dirs = BTreeSet::new();
    let mut visited = 0;
    for pattern in strings(workspace, "members")? {
        let path = relative(&pattern)?;
        if is_glob(&pattern) {
            for dir in glob(root, &base, &path, &mut visited)? {
                let excluded = excluded.iter().any(|e| dir.starts_with(e));
                if !excluded && root.join(&dir).join("Cargo.toml").is_file() {
                    dirs.insert(dir);
                }
            }
        } else {
            dirs.insert(path);
        }
        if dirs.len() > VISIT_CAP {
            return Err(format!(
                "the workspace has more than {VISIT_CAP} members; vibe-check reads no more"
            ));
        }
    }
    // The root package is listed already; a `members = ["."]` names it again.
    dirs.remove(Utf8Path::new(""));
    for dir in dirs {
        let manifest = dir.join("Cargo.toml");
        let parsed = read_manifest(root, &base, &manifest)?;
        out.push(member(&parsed, manifest.as_str(), inherited)?);
    }
    Ok(out)
}

/// A member's name, and whether it declares a `rust-version` of its own or
/// inherits one the workspace declares.
fn member(manifest: &toml::Table, path: &str, inherited: bool) -> Result<Member, String> {
    let Some(package) = package_table(manifest, path)? else {
        return Err(format!("workspace member {path} has no [package]"));
    };
    let name = package
        .get("name")
        .and_then(toml::Value::as_str)
        .ok_or_else(|| format!("{path} has no package.name"))?
        .to_owned();
    let has_rust_version = match package.get("rust-version") {
        None => false,
        Some(toml::Value::String(_)) => true,
        Some(toml::Value::Table(t))
            if t.len() == 1 && t.get("workspace") == Some(&toml::Value::Boolean(true)) =>
        {
            if !inherited {
                return Err(format!(
                    "{path} inherits rust-version from the workspace, which declares none \
                     in [workspace.package]"
                ));
            }
            true
        }
        Some(_) => {
            return Err(format!(
                "{path} has a package.rust-version cargo cannot read"
            ));
        }
    };
    Ok(Member {
        name,
        has_rust_version,
        features: features(manifest),
    })
}

/// Read and parse `root/path`, refusing one over [`MANIFEST_CAP`] and one
/// that resolves outside `base`, the canonical root.
fn read_manifest(root: &Utf8Path, base: &Utf8Path, path: &Utf8Path) -> Result<toml::Table, String> {
    let real = inside(root, base, path)?;
    let file = std::fs::File::open(real).map_err(|e| format!("cannot read {path}: {e}"))?;
    let mut text = String::new();
    file.take(MANIFEST_CAP + 1)
        .read_to_string(&mut text)
        .map_err(|e| format!("cannot read {path}: {e}"))?;
    if text.len() as u64 > MANIFEST_CAP {
        return Err(format!("{path} is larger than {MANIFEST_CAP} bytes"));
    }
    text.parse::<toml::Table>()
        .map_err(|e| format!("cannot parse {path}: {}", e.message()))
}

/// A manifest's `[package]`, or else its `[project]`: cargo still takes that
/// deprecated spelling, and ignores it beside a `[package]`.
fn package_table<'a>(
    manifest: &'a toml::Table,
    path: &str,
) -> Result<Option<&'a toml::Table>, String> {
    match table(manifest, "package", path)? {
        None => table(manifest, "project", path),
        package => Ok(package),
    }
}

/// `key` in `parent`, which must be a table if present.
fn table<'a>(
    parent: &'a toml::Table,
    key: &str,
    path: &str,
) -> Result<Option<&'a toml::Table>, String> {
    match parent.get(key) {
        None => Ok(None),
        Some(toml::Value::Table(t)) => Ok(Some(t)),
        Some(_) => Err(format!("{path}: `{key}` is not a table")),
    }
}

/// `key` in `parent`, an array of strings, empty if absent.
fn strings(parent: &toml::Table, key: &str) -> Result<Vec<String>, String> {
    let Some(value) = parent.get(key) else {
        return Ok(Vec::new());
    };
    value
        .as_array()
        .and_then(|a| {
            a.iter()
                .map(|v| v.as_str().map(ToOwned::to_owned))
                .collect::<Option<Vec<_>>>()
        })
        .ok_or_else(|| format!("Cargo.toml: workspace.{key} is not an array of strings"))
}

/// A member or exclude path, normalised, that stays under the root.
fn relative(path: &str) -> Result<Utf8PathBuf, String> {
    let mut out = Utf8PathBuf::new();
    for part in path.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => {
                return Err(format!(
                    "workspace path `{path}` leaves the workspace root; vibe-check reads only \
                     members under it"
                ));
            }
            part if part.contains(':') => {
                return Err(format!("workspace path `{path}` is not relative"));
            }
            part => out.push(part),
        }
    }
    if path.starts_with(['/', '\\']) {
        return Err(format!("workspace path `{path}` is not relative"));
    }
    Ok(out)
}

/// `root/path` with every symbolic link resolved, which must stay under
/// `base`, the canonical root: a link in the checkout may point anywhere on
/// the host, and the manifests are untrusted.
fn inside(root: &Utf8Path, base: &Utf8Path, path: &Utf8Path) -> Result<Utf8PathBuf, String> {
    let real = root
        .join(path)
        .canonicalize_utf8()
        .map_err(|e| format!("cannot read {path}: {e}"))?;
    if real.starts_with(base) {
        Ok(real)
    } else {
        Err(format!(
            "workspace path `{path}` resolves outside the workspace root through a symbolic \
             link; vibe-check reads only members under it"
        ))
    }
}

fn is_glob(pattern: &str) -> bool {
    pattern.contains(['*', '?', '['])
}

/// The directories under `root` that `pattern` matches, relative to `root`.
/// `*` and `?` match within one component and `**` any number of them;
/// a character class is refused rather than guessed at.
fn glob(
    root: &Utf8Path,
    base: &Utf8Path,
    pattern: &Utf8Path,
    visited: &mut usize,
) -> Result<BTreeSet<Utf8PathBuf>, String> {
    if pattern.as_str().contains('[') {
        return Err(format!(
            "workspace member glob `{pattern}` uses a character class, which vibe-check \
             does not resolve; list the members instead"
        ));
    }
    let mut current = BTreeSet::from([Utf8PathBuf::new()]);
    for part in pattern.components().map(|c| c.as_str()) {
        let mut next = BTreeSet::new();
        for dir in &current {
            if part == "**" {
                descend(root, dir, 0, visited, &mut next)?;
            } else if is_glob(part) {
                for name in children(root, dir, visited)? {
                    if wildcard(part, &name) {
                        next.insert(dir.join(name));
                    }
                }
            } else {
                // A literal component is followed even through a link, so
                // where it resolves is checked before anything under it is
                // listed; one that does not exist matches nothing.
                let path = dir.join(part);
                if root.join(&path).symlink_metadata().is_ok()
                    && inside(root, base, &path)?.is_dir()
                {
                    next.insert(path);
                }
            }
        }
        current = next;
    }
    Ok(current)
}

/// `dir` and every directory under it, to [`DEPTH_CAP`].
fn descend(
    root: &Utf8Path,
    dir: &Utf8Path,
    depth: usize,
    visited: &mut usize,
    out: &mut BTreeSet<Utf8PathBuf>,
) -> Result<(), String> {
    out.insert(dir.to_owned());
    if depth >= DEPTH_CAP {
        return Ok(());
    }
    for name in children(root, dir, visited)? {
        descend(root, &dir.join(name), depth + 1, visited, out)?;
    }
    Ok(())
}

/// The names of the directories in `root/dir`, sorted, symbolic links left
/// out so a link cannot loop a walk, and `.git` and `target` left out so a
/// `**` does not spend the visit cap on them.
fn children(root: &Utf8Path, dir: &Utf8Path, visited: &mut usize) -> Result<Vec<String>, String> {
    let full = root.join(dir);
    let entries = full
        .read_dir_utf8()
        .map_err(|e| format!("cannot list {dir} for a workspace member glob: {e}"))?;
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| format!("cannot list {dir}: {e}"))?;
        *visited += 1;
        if *visited > VISIT_CAP {
            return Err(format!(
                "the workspace member globs visit more than {VISIT_CAP} entries; list the \
                 members instead"
            ));
        }
        let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
        if is_dir && !matches!(entry.file_name(), "target" | ".git") {
            names.push(entry.file_name().to_owned());
        }
    }
    names.sort();
    Ok(names)
}

/// Whether `name` matches `pattern`, where `*` matches any run of
/// characters and `?` any one.
fn wildcard(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let n: Vec<char> = name.chars().collect();
    let (mut pi, mut ni) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ni < n.len() {
        match p.get(pi) {
            Some('?') => {
                pi += 1;
                ni += 1;
            }
            Some('*') => {
                star = Some((pi, ni));
                pi += 1;
            }
            Some(c) if *c == n[ni] => {
                pi += 1;
                ni += 1;
            }
            _ => match star {
                Some((sp, sn)) => {
                    pi = sp + 1;
                    ni = sn + 1;
                    star = Some((sp, sn + 1));
                }
                None => return false,
            },
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (path, text) in files {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        dir
    }

    fn excludes(files: &[(&str, &str)]) -> Result<Vec<String>, String> {
        let dir = tree(files);
        exclude_without_rust_version(Utf8Path::from_path(dir.path()).unwrap())
    }

    fn versioned(name: &str) -> String {
        format!("[package]\nname = \"{name}\"\nrust-version = \"1.80\"\n")
    }

    fn leg(packages: &[&str], features: &[&str]) -> RustLeg {
        let owned = |list: &[&str]| list.iter().map(|&s| s.to_owned()).collect();
        RustLeg {
            name: "x".to_owned(),
            packages: owned(packages),
            default_features: true,
            features: owned(features),
            checks: Vec::new(),
            scope: None,
        }
    }

    /// [`check_legs`] of a leg over `packages` with no features at all.
    fn bare(root: &Utf8Path, packages: &[&str]) -> Result<(), SelectionError> {
        let leg = RustLeg {
            default_features: false,
            ..leg(packages, &[])
        };
        check_legs(root, std::iter::once(&leg))
    }

    fn unversioned(name: &str) -> String {
        format!("[package]\nname = \"{name}\"\n")
    }

    #[test]
    fn a_leg_names_members_and_features_one_of_them_declares() {
        let dir = tree(&[
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"crates/*\"]\n[package]\nname = \"root\"\n\
                 edition = \"2021\"\n[features]\nr = []\n",
            ),
            (
                "crates/a/Cargo.toml",
                "[package]\nname = \"a\"\n[features]\nf = [\"dep:hidden\"]\n\
                 [dependencies]\nplain = \"1\"\nhidden = { version = \"1\", optional = true }\n\
                 seen = { workspace = true, optional = true }\n\
                 [target.'cfg(unix)'.build-dependencies]\nunix = { path = \"u\", optional = true }\n",
            ),
            ("crates/b/Cargo.toml", "[package]\nname = \"b\"\n"),
        ]);
        let root = Utf8Path::from_path(dir.path()).unwrap();
        let check = |packages: &[&str], features: &[&str]| {
            check_legs(root, std::iter::once(&leg(packages, features)))
        };
        assert_eq!(check(&["a"], &["f", "seen", "unix"]), Ok(()));
        assert_eq!(check(&["root", "b"], &["r"]), Ok(()));
        for (packages, features, named) in [
            (&["a", "c"][..], &["f"][..], "the package `c`"),
            // A pattern or version is not a name, though cargo's `-p` takes one.
            (&["*"], &["f"], "the package `*`"),
            (&["a@1.0.0"], &["f"], "the package `a@1.0.0`"),
            (&["a"], &["f", "g"], "the feature `g`"),
            (&["b"], &["f"], "the feature `f`"),
            (&["a"], &["hidden"], "the feature `hidden`"),
            (&["a"], &["plain"], "the feature `plain`"),
            (&["a"], &["a/f"], "the feature `a/f`"),
        ] {
            match check(packages, features) {
                Err(SelectionError::Unknown(why)) => assert!(why.contains(named), "{why}"),
                other => panic!("{packages:?} {features:?}: {other:?}"),
            }
        }

        std::fs::write(root.join("crates/b/Cargo.toml"), "[package").unwrap();
        assert!(matches!(
            check(&["a"], &["f"]),
            Err(SelectionError::Unreadable(_))
        ));
        // Without a leg nothing is read.
        assert_eq!(check_legs(root, std::iter::empty()), Ok(()));
    }

    #[test]
    fn coverage_packages_are_members() {
        let dir = tree(&[
            (
                "Cargo.toml",
                "[package]\nname = \"root\"\n[workspace]\nmembers = [\"a\"]\n",
            ),
            ("a/Cargo.toml", "[package]\nname = \"a\"\n"),
        ]);
        let root = Utf8Path::from_path(dir.path()).unwrap();
        let check = |packages: &[&str]| {
            let owned: Vec<String> = packages.iter().map(|&p| p.to_owned()).collect();
            check_coverage(root, &owned)
        };
        assert_eq!(check(&["root", "a"]), Ok(()));
        for bad in ["b", "*", "a@1.0.0", ""] {
            match check(&["a", bad]) {
                Err(SelectionError::Unknown(why)) => {
                    assert!(why.contains(&format!("the package `{bad}`")), "{why}");
                }
                other => panic!("{bad}: {other:?}"),
            }
        }
        std::fs::write(root.join("a/Cargo.toml"), "[package").unwrap();
        assert!(matches!(
            check(&["root"]),
            Err(SelectionError::Unreadable(_))
        ));
        // Without a list nothing is read.
        assert_eq!(check(&[]), Ok(()));
    }

    #[test]
    fn a_leg_over_a_member_is_refused_where_only_the_root_package_takes_features() {
        let member = "[package]\nname = \"a\"\n[features]\nf = []\n";
        // Lines of the root's [package], of its [workspace], and whether cargo
        // gives `--features` to the member `a`.
        for (package, workspace, applies) in [
            ("", "", false),
            ("edition = \"2018\"", "", false),
            ("edition = \"2021\"", "", true),
            ("edition = \"2024\"", "", true),
            ("edition = \"2021\"", "resolver = \"1\"", false),
            ("edition = \"2021\"\nresolver = \"1\"", "", false),
            ("edition = \"2018\"", "resolver = \"2\"", true),
            ("edition = \"2018\"\nresolver = \"2\"", "", true),
            ("edition = \"2018\"", "resolver = \"3\"", true),
            (
                "edition.workspace = true",
                "package.edition = \"2021\"",
                true,
            ),
            (
                "edition.workspace = true",
                "package.edition = \"2018\"",
                false,
            ),
        ] {
            let rest = format!(
                "name = \"root\"\n{package}\n[features]\nf = []\n\
                 [workspace]\nmembers = [\"a\"]\n{workspace}\n"
            );
            // The deprecated `[project]` is the same table, and a `[package]`
            // beside it wins.
            for manifest in [
                format!("[package]\n{rest}"),
                format!("[project]\n{rest}"),
                format!("[project]\nname = \"old\"\nresolver = \"2\"\n[package]\n{rest}"),
                format!("[project]\nname = \"old\"\nresolver = \"1\"\n[package]\n{rest}"),
            ] {
                let dir = tree(&[("Cargo.toml", &manifest), ("a/Cargo.toml", member)]);
                let root = Utf8Path::from_path(dir.path()).unwrap();
                let check =
                    |packages: &[&str]| check_legs(root, std::iter::once(&leg(packages, &["f"])));
                assert_eq!(check(&["root"]), Ok(()), "{manifest}");
                // Without the default features, the root package too.
                for packages in [&["root"][..], &["a"]] {
                    assert_eq!(bare(root, packages).is_ok(), applies, "{manifest}");
                }
                for packages in [&["a"][..], &["root", "a"]] {
                    match check(packages) {
                        Ok(()) => assert!(applies, "{manifest}"),
                        Err(SelectionError::Unapplied(why)) => {
                            assert!(!applies, "{manifest}");
                            assert!(why.contains("the package `a`"), "{why}");
                        }
                        other => panic!("{manifest}: {other:?}"),
                    }
                }
            }
        }
        // Without a root package, every selected member takes them.
        let dir = tree(&[
            ("Cargo.toml", "[workspace]\nmembers = [\"a\"]\n"),
            ("a/Cargo.toml", member),
        ]);
        let root = Utf8Path::from_path(dir.path()).unwrap();
        let checked = check_legs(root, std::iter::once(&leg(&["a"], &["f"])));
        assert_eq!(checked, Ok(()));
        // Such a workspace has resolver 1 unless it names another, whatever
        // its members' edition.
        match bare(root, &["a"]) {
            Err(SelectionError::Unapplied(why)) => {
                assert!(why.contains("`default-features = false`"), "{why}");
                assert!(why.contains("resolver 1"), "{why}");
            }
            other => panic!("{other:?}"),
        }
        for (resolver, applies) in [("1", false), ("2", true), ("3", true)] {
            let text = format!("[workspace]\nmembers = [\"a\"]\nresolver = \"{resolver}\"\n");
            std::fs::write(root.join("Cargo.toml"), text).unwrap();
            assert_eq!(bare(root, &["a"]).is_ok(), applies, "{resolver}");
        }
    }

    #[test]
    fn members_without_a_rust_version_are_excluded_by_name() {
        let (a, b, c) = (versioned("a"), unversioned("b-ffi"), unversioned("c"));
        let got = excludes(&[
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"crates/*\", \"tools/c\"]\n",
            ),
            ("crates/a/Cargo.toml", &a),
            ("crates/b/Cargo.toml", &b),
            ("tools/c/Cargo.toml", &c),
        ]);
        assert_eq!(got.unwrap(), ["--exclude", "b-ffi", "--exclude", "c"]);
    }

    #[test]
    fn a_workspace_where_every_member_declares_one_excludes_nothing() {
        let (a, b) = (versioned("a"), versioned("b"));
        let got = excludes(&[
            ("Cargo.toml", "[workspace]\nmembers = [\"a\", \"b\"]\n"),
            ("a/Cargo.toml", &a),
            ("b/Cargo.toml", &b),
        ]);
        assert_eq!(got.unwrap(), Vec::<String>::new());
    }

    #[test]
    fn an_inherited_rust_version_counts_only_where_the_workspace_declares_one() {
        let member = "[package]\nname = \"a\"\nrust-version.workspace = true\n";
        let other = unversioned("b");
        let got = excludes(&[
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"a\", \"b\"]\n[workspace.package]\nrust-version = \"1.80\"\n",
            ),
            ("a/Cargo.toml", member),
            ("b/Cargo.toml", &other),
        ]);
        assert_eq!(got.unwrap(), ["--exclude", "b"]);

        let err = excludes(&[
            ("Cargo.toml", "[workspace]\nmembers = [\"a\"]\n"),
            ("a/Cargo.toml", member),
        ])
        .unwrap_err();
        assert!(err.contains("a/Cargo.toml inherits rust-version"), "{err}");
    }

    #[test]
    fn the_root_package_is_a_member() {
        let root = format!(
            "{}[workspace]\nmembers = [\".\", \"x\"]\n",
            versioned("root")
        );
        let x = unversioned("x");
        let got = excludes(&[("Cargo.toml", &root), ("x/Cargo.toml", &x)]);
        assert_eq!(got.unwrap(), ["--exclude", "x"]);

        let single = excludes(&[("Cargo.toml", &versioned("solo"))]);
        assert_eq!(single.unwrap(), Vec::<String>::new());
    }

    #[test]
    fn a_member_spelled_project_is_read_like_a_package() {
        let project = |manifest: String| manifest.replace("[package]", "[project]");
        let root = format!(
            "{}[workspace]\nmembers = [\"a\", \"b\"]\n",
            project(unversioned("root"))
        );
        let (a, b) = (project(versioned("a")), project(unversioned("b")));
        let got = excludes(&[
            ("Cargo.toml", &root),
            ("a/Cargo.toml", &a),
            ("b/Cargo.toml", &b),
        ]);
        assert_eq!(got.unwrap(), ["--exclude", "b", "--exclude", "root"]);
    }

    #[test]
    fn no_member_with_a_rust_version_is_an_error_not_an_empty_check() {
        let (a, b) = (unversioned("a"), unversioned("b"));
        let err = excludes(&[
            ("Cargo.toml", "[workspace]\nmembers = [\"*\"]\n"),
            ("a/Cargo.toml", &a),
            ("b/Cargo.toml", &b),
        ])
        .unwrap_err();
        assert!(
            err.contains("no workspace member declares a rust-version"),
            "{err}"
        );
        assert!(err.contains("2 member(s)"), "{err}");

        let err = excludes(&[("Cargo.toml", &unversioned("solo"))]).unwrap_err();
        assert!(err.contains("no workspace member declares"), "{err}");
    }

    #[test]
    fn an_unreadable_or_unparsable_manifest_is_an_error_naming_it() {
        let a = versioned("a");
        let err = excludes(&[
            ("Cargo.toml", "[workspace]\nmembers = [\"a\", \"b\"]\n"),
            ("a/Cargo.toml", &a),
            ("b/Cargo.toml", "[package\nname = "),
        ])
        .unwrap_err();
        assert!(err.starts_with("cannot parse b/Cargo.toml"), "{err}");

        let err = excludes(&[
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"a\", \"missing\"]\n",
            ),
            ("a/Cargo.toml", &a),
        ])
        .unwrap_err();
        assert!(err.starts_with("cannot read missing/Cargo.toml"), "{err}");

        let err = excludes(&[
            ("Cargo.toml", "[workspace]\nmembers = [\"a\"]\n"),
            ("a/Cargo.toml", "[package]\nrust-version = \"1.80\"\n"),
        ])
        .unwrap_err();
        assert!(err.contains("a/Cargo.toml has no package.name"), "{err}");

        let err = excludes(&[("Cargo.toml", "[workspace]\nmembers = \"a\"\n")]).unwrap_err();
        assert!(err.contains("workspace.members is not an array"), "{err}");
    }

    #[test]
    fn a_manifest_over_the_cap_is_refused_unread() {
        let big = format!(
            "{}# {}\n",
            versioned("a"),
            "x".repeat(MANIFEST_CAP as usize)
        );
        let err = excludes(&[
            ("Cargo.toml", "[workspace]\nmembers = [\"a\"]\n"),
            ("a/Cargo.toml", &big),
        ])
        .unwrap_err();
        assert!(err.contains("a/Cargo.toml is larger than"), "{err}");
    }

    #[test]
    fn members_outside_the_root_are_refused() {
        for members in ["\"../other\"", "\"/abs\"", "\"a/../../x\""] {
            let root = format!("[workspace]\nmembers = [{members}]\n");
            let err = excludes(&[("Cargo.toml", &root)]).unwrap_err();
            assert!(
                err.contains("leaves the workspace root") || err.contains("is not relative"),
                "{members}: {err}"
            );
        }
    }

    #[test]
    fn globs_skip_excluded_and_manifestless_directories() {
        let (a, b) = (versioned("a"), unversioned("b"));
        let got = excludes(&[
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"crates/*\"]\nexclude = [\"crates/b\"]\n",
            ),
            ("crates/a/Cargo.toml", &a),
            ("crates/b/Cargo.toml", &b),
            ("crates/notes/README", "not a crate"),
        ]);
        assert_eq!(got.unwrap(), Vec::<String>::new());
    }

    #[test]
    fn recursive_and_partial_globs_resolve() {
        let (a, b, c) = (versioned("a"), unversioned("b"), unversioned("c"));
        let got = excludes(&[
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"nested/**\", \"lib-?\"]\n",
            ),
            ("nested/deep/a/Cargo.toml", &a),
            ("nested/b/Cargo.toml", &b),
            ("lib-c/Cargo.toml", &c),
        ]);
        assert_eq!(got.unwrap(), ["--exclude", "b", "--exclude", "c"]);
    }

    #[test]
    fn character_classes_are_refused_rather_than_guessed() {
        let err =
            excludes(&[("Cargo.toml", "[workspace]\nmembers = [\"crates/[ab]\"]\n")]).unwrap_err();
        assert!(err.contains("character class"), "{err}");
    }

    #[test]
    fn more_members_than_the_cap_is_an_error() {
        let list = (0..=VISIT_CAP)
            .map(|i| format!("\"m{i}\""))
            .collect::<Vec<_>>()
            .join(",");
        let root = format!("[workspace]\nmembers = [{list}]\n");
        let err = excludes(&[("Cargo.toml", &root)]).unwrap_err();
        assert!(
            err.contains(&format!("more than {VISIT_CAP} members")),
            "{err}"
        );
    }

    #[test]
    fn a_glob_visiting_more_entries_than_the_cap_is_an_error() {
        let dir = tree(&[("Cargo.toml", "[workspace]\nmembers = [\"big/*\"]\n")]);
        let big = dir.path().join("big");
        std::fs::create_dir(&big).unwrap();
        for i in 0..=VISIT_CAP {
            std::fs::write(big.join(i.to_string()), "").unwrap();
        }
        let err =
            exclude_without_rust_version(Utf8Path::from_path(dir.path()).unwrap()).unwrap_err();
        assert!(
            err.contains(&format!("visit more than {VISIT_CAP} entries")),
            "{err}"
        );
    }

    #[test]
    fn a_recursive_glob_stops_at_the_depth_cap() {
        let at_cap = format!("nested/{}", vec!["d"; DEPTH_CAP].join("/"));
        let past_cap = format!("{at_cap}/d");
        let (a, edge, deep) = (versioned("a"), unversioned("edge"), unversioned("deep"));
        let got = excludes(&[
            ("Cargo.toml", "[workspace]\nmembers = [\"nested/**\"]\n"),
            ("nested/a/Cargo.toml", &a),
            (&format!("{at_cap}/Cargo.toml"), &edge),
            (&format!("{past_cap}/Cargo.toml"), &deep),
        ]);
        assert_eq!(got.unwrap(), ["--exclude", "edge"]);
    }

    #[test]
    fn a_recursive_glob_does_not_walk_git_or_target() {
        let (a, t, g) = (versioned("a"), unversioned("t"), unversioned("g"));
        let got = excludes(&[
            ("Cargo.toml", "[workspace]\nmembers = [\"**\"]\n"),
            ("a/Cargo.toml", &a),
            ("target/t/Cargo.toml", &t),
            (".git/g/Cargo.toml", &g),
        ]);
        assert_eq!(got.unwrap(), Vec::<String>::new());
    }

    #[cfg(unix)]
    #[test]
    fn a_glob_does_not_walk_a_symlinked_directory() {
        let (a, b) = (versioned("a"), unversioned("b"));
        let dir = tree(&[
            ("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\n"),
            ("crates/a/Cargo.toml", &a),
            ("elsewhere/b/Cargo.toml", &b),
        ]);
        std::os::unix::fs::symlink(
            dir.path().join("elsewhere/b"),
            dir.path().join("crates/link"),
        )
        .unwrap();
        let got = exclude_without_rust_version(Utf8Path::from_path(dir.path()).unwrap());
        assert_eq!(got.unwrap(), Vec::<String>::new());
    }

    /// A workspace whose `link` is a symbolic link to `target`, and the
    /// result of reading it.
    #[cfg(unix)]
    fn linked(
        files: &[(&str, &str)],
        link: &str,
        target: &Utf8Path,
    ) -> Result<Vec<String>, String> {
        let dir = tree(files);
        let at = dir.path().join(link);
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(target, at).unwrap();
        exclude_without_rust_version(Utf8Path::from_path(dir.path()).unwrap())
    }

    #[cfg(unix)]
    #[test]
    fn paths_that_resolve_outside_the_root_through_a_link_are_refused() {
        let a = versioned("a");
        let outside = tree(&[("x/Cargo.toml", &unversioned("x"))]);
        let x = Utf8Path::from_path(outside.path()).unwrap().join("x");

        // A literal member that is a link to a directory outside.
        let err = linked(
            &[
                ("Cargo.toml", "[workspace]\nmembers = [\"a\", \"m\"]\n"),
                ("a/Cargo.toml", &a),
            ],
            "m",
            &x,
        )
        .unwrap_err();
        assert!(err.contains("`m/Cargo.toml` resolves outside"), "{err}");

        // A literal glob component that is a link: refused before it is listed.
        let err = linked(
            &[
                ("Cargo.toml", "[workspace]\nmembers = [\"a\", \"link/*\"]\n"),
                ("a/Cargo.toml", &a),
            ],
            "link",
            &x,
        )
        .unwrap_err();
        assert!(err.contains("`link` resolves outside"), "{err}");

        // A member manifest that is itself a link to a file outside.
        let err = linked(
            &[
                ("Cargo.toml", "[workspace]\nmembers = [\"a\", \"m\"]\n"),
                ("a/Cargo.toml", &a),
            ],
            "m/Cargo.toml",
            &x.join("Cargo.toml"),
        )
        .unwrap_err();
        assert!(err.contains("`m/Cargo.toml` resolves outside"), "{err}");

        // The same, found by a glob rather than listed.
        let err = linked(
            &[
                ("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\n"),
                ("crates/a/Cargo.toml", &a),
            ],
            "crates/m/Cargo.toml",
            &x.join("Cargo.toml"),
        )
        .unwrap_err();
        assert!(
            err.contains("`crates/m/Cargo.toml` resolves outside"),
            "{err}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_that_stays_under_the_root_is_read() {
        let (a, b) = (versioned("a"), unversioned("b"));
        let dir = tree(&[
            ("Cargo.toml", "[workspace]\nmembers = [\"a\", \"alias\"]\n"),
            ("a/Cargo.toml", &a),
            ("real/b/Cargo.toml", &b),
        ]);
        std::os::unix::fs::symlink(dir.path().join("real/b"), dir.path().join("alias")).unwrap();
        let got = exclude_without_rust_version(Utf8Path::from_path(dir.path()).unwrap());
        assert_eq!(got.unwrap(), ["--exclude", "b"]);
    }

    #[test]
    fn doctests_are_ruled_out_only_where_every_target_is_known_to_have_none() {
        // `cargo metadata` for packages `a`, `b`, ... with these target kinds.
        let metadata = |packages: &[&[&[&str]]]| {
            let packages: Vec<_> = ["a", "b"]
                .iter()
                .zip(packages)
                .map(|(name, targets)| {
                    let targets: Vec<_> = targets
                        .iter()
                        .map(|kind| serde_json::json!({ "kind": kind }))
                        .collect();
                    serde_json::json!({ "name": name, "targets": targets })
                })
                .collect();
            serde_json::to_vec(&serde_json::json!({ "packages": packages })).unwrap()
        };
        let all = Packages::Workspace;
        let named = |names: &[&str]| Packages::Named(names.iter().map(|&n| n.into()).collect());

        let bins: &[&[&str]] = &[
            &["bin"],
            &["test"],
            &["example"],
            &["bench"],
            &["custom-build"],
        ];
        assert!(no_doctests(&metadata(&[bins, bins]), &all));
        for kind in ["cdylib", "dylib", "staticlib"] {
            assert!(no_doctests(&metadata(&[&[&[kind]]]), &all), "{kind}");
        }
        for kinds in [
            &["lib"][..],
            &["rlib"],
            &["proc-macro"],
            &["cdylib", "rlib"],
            &["new"],
            &[],
        ] {
            let one = metadata(&[bins, &[&["bin"], kinds]]);
            assert!(!no_doctests(&one, &all), "{kinds:?}");
            // Only the named packages count.
            assert!(no_doctests(&one, &named(&["a"])), "{kinds:?}");
            assert!(!no_doctests(&one, &named(&["b"])), "{kinds:?}");
            assert!(!no_doctests(&one, &named(&["a", "b"])), "{kinds:?}");
        }

        // What does not say rules nothing out.
        assert!(!no_doctests(&metadata(&[bins]), &named(&["a", "c"])));
        assert!(!no_doctests(&metadata(&[]), &all));
        assert!(!no_doctests(&metadata(&[bins]), &named(&[])));
        for text in ["", "{}", "error: no", "{\"packages\":[{\"name\":\"a\"}]}"] {
            assert!(!no_doctests(text.as_bytes(), &all), "{text}");
        }
    }

    fn select(on: Option<&[&str]>, off: &[&str], declaring: bool) -> MemberFeatures {
        let owned = |list: &[&str]| list.iter().map(|&f| f.to_owned()).collect();
        MemberFeatures {
            on: on.map(owned),
            off: owned(off),
            declaring,
        }
    }

    #[test]
    fn each_member_runs_with_its_own_features_and_never_one_that_is_off() {
        let metadata = serde_json::json!({ "packages": [
            { "name": "geo", "rust_version": "1.85", "features": {
                "default": ["std", "full", "serde?/std"], "std": [], "wkt": [],
                "full": ["geojson", "kml"], "kml": ["dep:kml"],
                "geojson": ["dep:geojson"], "deep": ["geojson/x"], "weak": ["geojson?/x"],
            } },
            { "name": "a", "rust_version": "1.80", "features": { "std": [], "wkt": [] } },
            { "name": "b", "rust_version": "1.80", "features": {} },
            { "name": "ffi", "rust_version": null, "features": { "geojson": [] } },
        ] });
        let metadata = serde_json::to_vec(&metadata).unwrap();
        let runs = |select: &MemberFeatures| {
            member_runs(&metadata, select).map(|runs| {
                let runs = runs.iter().map(|args| args.join(" "));
                runs.collect::<Vec<_>>()
            })
        };
        assert_eq!(
            runs(&select(None, &[], false)).unwrap(),
            ["-p a -p b -p geo --all-features"]
        );
        assert_eq!(
            runs(&select(None, &["geojson"], false)).unwrap(),
            [
                "-p a -p b --all-features",
                "-p geo --no-default-features --features kml,std,weak,wkt"
            ]
        );
        // The default features stay on where they turn on nothing that is off.
        assert_eq!(
            runs(&select(Some(&["wkt"]), &["deep"], false)).unwrap(),
            ["-p b", "-p a -p geo --features wkt"]
        );
        assert_eq!(
            runs(&select(Some(&["wkt"]), &["geojson"], false)).unwrap(),
            [
                "-p b",
                "-p a --features wkt",
                "-p geo --no-default-features --features kml,std,wkt"
            ]
        );
        assert_eq!(
            runs(&select(Some(&["geojson"]), &[], true)).unwrap(),
            ["-p geo --features geojson"]
        );
        for named in ["geojson", "full", "deep"] {
            let err = runs(&select(Some(&[named]), &["geojson"], false)).unwrap_err();
            assert!(
                err.contains(&format!("the feature `{named}` of `geo`")),
                "{err}"
            );
        }
        let err = runs(&select(Some(&["nope"]), &[], true)).unwrap_err();
        assert!(err.contains("has these features"), "{err}");

        // What cargo did not say is not taken for an empty workspace.
        for text in [
            "",
            "{}",
            "{\"packages\":[{\"name\":\"a\"}]}",
            "{\"packages\":[]}",
        ] {
            assert!(member_runs(text.as_bytes(), &select(None, &[], false)).is_err());
        }
    }

    #[test]
    fn features_named_for_the_msrv_are_checked_against_the_manifests() {
        let dir = tree(&[
            ("Cargo.toml", "[workspace]\nmembers = [\"a\", \"ffi\"]\n"),
            (
                "a/Cargo.toml",
                "[package]\nname = \"a\"\nrust-version = \"1.80\"\n[features]\n\
                 wkt = []\nfull = [\"h3\"]\n[dependencies]\nh3 = { version = \"1\", optional = true }\n",
            ),
            (
                "ffi/Cargo.toml",
                "[package]\nname = \"ffi\"\n[features]\nraw = []\n",
            ),
        ]);
        let root = Utf8Path::from_path(dir.path()).unwrap();
        let check = |s: MemberFeatures| check_members(root, [s].iter());
        assert_eq!(check(select(Some(&["wkt"]), &["h3"], false)), Ok(()));
        assert_eq!(check(select(Some(&["h3"]), &[], true)), Ok(()));
        // `raw` is declared, but only where no rust-version is.
        for unknown in ["nope", "raw", "a/wkt"] {
            let err = check(select(Some(&[unknown]), &[], false)).unwrap_err();
            assert!(
                matches!(&err, SelectionError::Unknown(why) if why.contains(unknown)),
                "{err:?}"
            );
        }
        let err = check(select(Some(&["full"]), &["h3"], false)).unwrap_err();
        assert!(matches!(err, SelectionError::Unapplied(_)), "{err:?}");
        // Nothing named, nothing read.
        let nowhere = Utf8Path::new("/nonexistent");
        assert_eq!(
            check_members(nowhere, [select(None, &[], false)].iter()),
            Ok(())
        );
        let err = check_members(nowhere, [select(Some(&["x"]), &[], false)].iter());
        assert!(matches!(err, Err(SelectionError::Unreadable(_))), "{err:?}");
    }

    #[test]
    fn wildcards_match_within_a_name() {
        assert!(wildcard("*", "anything"));
        assert!(wildcard("vibe-*", "vibe-check"));
        assert!(wildcard("a*c", "abbbc"));
        assert!(wildcard("?b", "ab"));
        assert!(!wildcard("?b", "abb"));
        assert!(!wildcard("vibe-*", "check"));
        assert!(wildcard("*-ffi*", "geo-ffi"));
    }
}
