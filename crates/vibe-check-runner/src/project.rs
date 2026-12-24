//! The project file a check's tool reads, and what kind of project it is.
//!
//! A tool such as tsc reads its project from a file in the directory it runs
//! in or in one above it ([`CheckDef::project_files`]). [`find`] looks for
//! that file on disk the way the tool does, so a missing one errors naming
//! the file instead of running a tool with no project.
//!
//! For a check with [`CheckDef::solution_steps`], [`find`] also reads the
//! file and tells whether it is a solution-style `tsconfig.json`: one with
//! `references` and no inputs of its own (`"files": []`, and no `include`).
//! `tsc --noEmit` over such a file checks no file at all and exits 0, so the
//! check runs its solution steps (`tsc -b`, which checks every referenced
//! project) instead. A file that cannot be read or parsed is an error naming
//! it, never a plain project: the plain run could be the one that checks
//! nothing and passes.
//!
//! `files` and `include` are inherited through `extends`, so a file with
//! `references` and no input list of its own takes them from its bases, which
//! are followed when named by a relative path within the repository. Where
//! the inputs cannot be known that way (a base that is a package, lies
//! outside the repository or in `node_modules`, cannot be read, or forms a
//! cycle, or bases more than 16 deep or 64 `extends` entries in all), a file
//! with `references` is an error naming it, for the same reason. Each base is
//! read once however many routes reach it. `references` itself is never
//! inherited.
//!
//! tsconfig files are JSON with comments and trailing commas, which tsc
//! accepts; both are removed before parsing. The file is the pull request's
//! own content, so it is read with a size cap.
//!
//! The two workflow linters fail where there is nothing for them to read
//! (both exit 3), so [`no_workflow`] tells that case from the repository's
//! files before either runs. The exit cannot tell it: zizmor also exits 3,
//! with the same message, over an `action.yml` it could not parse.

use std::io::Read;

use camino::{Utf8Path, Utf8PathBuf};
use vibe_check_core::catalogue::{CheckDef, Step};

use crate::git;

/// The largest project file read; a larger one is an error.
const PROJECT_FILE_CAP: u64 = 1024 * 1024;

/// The project file found for a check's scope.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct ProjectFile {
    /// Its path relative to the scope: `tsconfig.json`, or
    /// `../tsconfig.json` for one in the directory above.
    pub relative: Utf8PathBuf,
    /// Whether it is a solution-style project, which the check's solution
    /// steps must check instead of its steps.
    pub solution: bool,
}

/// The project file `def`'s tool reads in `tree` (the worktree root, or the
/// merge-base checkout): `Ok(None)` for a check that reads none, and an
/// error naming the file when there is none in the scope or a directory
/// above it within `tree`, or when it cannot be read to tell what it holds.
pub(crate) fn find(def: &CheckDef, tree: &Utf8Path) -> Result<Option<ProjectFile>, String> {
    if def.project_files.is_empty() {
        return Ok(None);
    }
    let scope = if def.scope == "." {
        Utf8Path::new("")
    } else {
        def.scope.as_path()
    };
    let found = scope.ancestors().enumerate().find_map(|(up, dir)| {
        def.project_files
            .iter()
            .find(|name| tree.join(dir).join(name).is_file())
            .map(|name| (up, dir.join(name)))
    });
    let Some((up, path)) = found else {
        let names = def
            .project_files
            .iter()
            .map(|n| format!("`{n}`"))
            .collect::<Vec<_>>()
            .join(" or ");
        let program = def.steps.first().map_or_else(String::new, Step::display);
        return Err(format!(
            "no {names} in `{}` or a directory above it in the repository, so `{program}` \
             has no project to check; add one, or turn the check off in vibe-check.toml",
            def.scope
        ));
    };
    let mut relative = Utf8PathBuf::new();
    for _ in 0..up {
        relative.push("..");
    }
    relative.push(path.file_name().unwrap_or_default());
    let solution = !def.solution_steps.is_empty() && is_solution(tree, &path)?;
    Ok(Some(ProjectFile { relative, solution }))
}

/// Where GitHub reads workflows from.
const WORKFLOWS: &str = ".github/workflows";

/// What zizmor reads at the repository's root and nowhere below it, besides
/// workflows. It knows the pre-commit files by these names only, not `.yml`.
const ZIZMOR_ROOT_FILES: [&str; 4] = [
    ".github/dependabot.yml",
    ".github/dependabot.yaml",
    ".pre-commit-config.yaml",
    ".pre-commit-hooks.yaml",
];

/// Why `repo.actionlint` or `repo.zizmor` has nothing to check in `tree`,
/// whose files git lists as `listed`; `None` where its tool must run, and for
/// every other check.
///
/// `.github/workflows` must be missing both on disk and from the list: a
/// directory that holds no workflow, one that cannot be looked up, and one a
/// sparse checkout left out are the tool's to judge. zizmor also reads
/// composite actions anywhere, those in a checked-out submodule included, and
/// the root's Dependabot and pre-commit files, so any of those means it runs.
pub(crate) fn no_workflow<'a>(
    def: &CheckDef,
    tree: &Utf8Path,
    listed: impl IntoIterator<Item = &'a Utf8PathBuf>,
) -> Option<&'static str> {
    let (zizmor, why) = match def.check.as_str() {
        "repo.actionlint" => (false, "no workflow to check: there is no .github/workflows"),
        "repo.zizmor" => (
            true,
            "no workflow to check: there is no .github/workflows, composite action, \
             Dependabot configuration or pre-commit file",
        ),
        _ => return None,
    };
    let missing = tree
        .join(WORKFLOWS)
        .symlink_metadata()
        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
    let read = |path: &Utf8PathBuf| {
        path.starts_with(WORKFLOWS)
            || zizmor
                && (ZIZMOR_ROOT_FILES.iter().any(|file| path == file)
                    || is_action(path)
                    || submodule_may_hold_action(&tree.join(path)))
    };
    (missing && !listed.into_iter().any(read)).then_some(why)
}

/// Whether `path` is named as a composite action's metadata is.
fn is_action(path: &Utf8Path) -> bool {
    matches!(path.file_name(), Some("action.yml" | "action.yaml"))
}

/// Whether `path`, an entry of git's list, is a submodule in which zizmor may
/// find an action: git lists the submodule and nothing inside it. zizmor
/// follows no link to a directory and reads only actions there. One never
/// checked out is empty; one that cannot be listed may hold an action.
fn submodule_may_hold_action(path: &Utf8Path) -> bool {
    if !path.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
        return false;
    }
    if path
        .read_dir()
        .is_ok_and(|mut inside| inside.next().is_none())
    {
        return false;
    }
    // In a directory that is no checkout of its own, git would answer for the
    // repository around it, and list nothing.
    if git::checked_out_commit(path).is_err() {
        return true;
    }
    git::tracked_files(path).map_or(true, |files| {
        files
            .iter()
            .any(|file| is_action(file) || submodule_may_hold_action(&path.join(file)))
    })
}

/// Whether the tsconfig at `path` (relative to `tree`) is solution-style.
fn is_solution(tree: &Utf8Path, path: &Utf8Path) -> Result<bool, String> {
    let object = read_object(&tree.join(path)).map_err(|e| {
        format!("cannot read `{path}` to tell whether tsc checks any file from it: {e}")
    })?;
    // `references` is never inherited through `extends`, so only the file's
    // own list counts, and without one its inputs do not matter.
    let has_references = object
        .get("references")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|r| !r.is_empty());
    if !has_references {
        return Ok(false);
    }
    let mut walk = Walk::new(tree);
    let mut input = |key: &str| {
        walk.inherited(path, &object, key, &mut Vec::new())
            .map_err(|e| {
                format!(
                    "cannot tell which files `{path}` gives tsc, so its `references` could go \
                 unchecked: {e}; give it its own `files` and `include`, or extend a \
                 tsconfig by a relative path within the repository"
                )
            })
    };
    let files = input("files")?;
    let include = input("include")?;
    let empty_or_absent = |v: &Option<serde_json::Value>| {
        v.as_ref()
            .is_none_or(|v| v.as_array().is_some_and(Vec::is_empty))
    };
    // With neither `files` nor `include`, tsc includes every file below the
    // project, so only an explicitly empty input list checks nothing.
    let names_inputs = files.is_some() || include.is_some();
    Ok(names_inputs && empty_or_absent(&files) && empty_or_absent(&include))
}

/// How many `extends` hops are followed before the inputs count as unknown.
const EXTENDS_DEPTH: usize = 16;

/// How many `extends` entries one [`find`] follows, across `files` and
/// `include` together, before the inputs count as unknown. Depth alone does
/// not bound the work: 16 levels of arrays listing k bases each are k^16
/// entries.
const EXTENDS_FOLLOWED: usize = 64;

/// One walk of a tsconfig's `extends` graph: the bases read so far, by
/// canonical path, so a base reached by two routes or for both `files` and
/// `include` is read once, and how many `extends` entries have been followed.
struct Walk<'a> {
    tree: &'a Utf8Path,
    read: std::collections::BTreeMap<Utf8PathBuf, serde_json::Map<String, serde_json::Value>>,
    followed: usize,
}

impl<'a> Walk<'a> {
    fn new(tree: &'a Utf8Path) -> Self {
        Self {
            tree,
            read: std::collections::BTreeMap::new(),
            followed: 0,
        }
    }

    /// The value of `key` (`files` or `include`) that the tsconfig `object`
    /// at `path` ends up with: its own, or else the one it inherits through
    /// `extends`, where a later base in an array overrides an earlier one, as
    /// in tsc. `chain` holds the bases being followed, to catch a cycle. An
    /// error means the value cannot be known: a base that is a package, lies
    /// outside the repository, or cannot be read, or a graph too deep or too
    /// large to follow.
    fn inherited(
        &mut self,
        path: &Utf8Path,
        object: &serde_json::Map<String, serde_json::Value>,
        key: &str,
        chain: &mut Vec<Utf8PathBuf>,
    ) -> Result<Option<serde_json::Value>, String> {
        if let Some(value) = object.get(key) {
            return Ok(Some(value.clone()));
        }
        let bases: Vec<&str> = match object.get("extends") {
            None => return Ok(None),
            Some(serde_json::Value::String(base)) => vec![base.as_str()],
            Some(serde_json::Value::Array(bases)) => bases
                .iter()
                .map(|b| {
                    b.as_str().ok_or_else(|| {
                        format!("`{path}` has an `extends` entry that is not a string")
                    })
                })
                .collect::<Result<_, _>>()?,
            Some(_) => return Err(format!("`{path}` has an `extends` that is not a string")),
        };
        for spec in bases.into_iter().rev() {
            self.followed += 1;
            if self.followed > EXTENDS_FOLLOWED {
                return Err(format!(
                    "`{path}` leads to more than {EXTENDS_FOLLOWED} `extends` entries"
                ));
            }
            let base = resolve_extends(self.tree, path, spec)?;
            if chain.contains(&base) {
                return Err(format!("`{path}` extends `{base}`, which extends it back"));
            }
            if chain.len() >= EXTENDS_DEPTH {
                return Err(format!(
                    "`{path}` is more than {EXTENDS_DEPTH} `extends` deep"
                ));
            }
            let base_object = self.read(&base)?;
            chain.push(base.clone());
            let value = self.inherited(&base, &base_object, key, chain);
            chain.pop();
            if let Some(value) = value? {
                return Ok(Some(value));
            }
        }
        Ok(None)
    }

    /// The tsconfig object at `base` (relative to the tree), read once per
    /// canonical path.
    fn read(
        &mut self,
        base: &Utf8Path,
    ) -> Result<serde_json::Map<String, serde_json::Value>, String> {
        let full = self.tree.join(base);
        let canonical = full.canonicalize_utf8().unwrap_or(full);
        if let Some(object) = self.read.get(&canonical) {
            return Ok(object.clone());
        }
        let object = read_object(&canonical).map_err(|e| format!("cannot read `{base}`: {e}"))?;
        self.read.insert(canonical, object.clone());
        Ok(object)
    }
}

/// The tsconfig, relative to `tree`, that `spec` in the `extends` of the one
/// at `from` names. Only a relative path within the repository and outside
/// `node_modules` is followed: a package's tsconfig is not the repository's
/// own content and may not be installed yet.
fn resolve_extends(tree: &Utf8Path, from: &Utf8Path, spec: &str) -> Result<Utf8PathBuf, String> {
    if !(spec.starts_with("./") || spec.starts_with("../")) {
        return Err(format!(
            "`{from}` extends `{spec}`, a package or absolute path vibe-check does not follow"
        ));
    }
    let outside = || format!("`{from}` extends `{spec}`, which is outside the repository");
    let mut resolved = Utf8PathBuf::new();
    for part in from
        .parent()
        .unwrap_or(Utf8Path::new(""))
        .join(spec)
        .components()
    {
        match part {
            camino::Utf8Component::Normal(name) => resolved.push(name),
            camino::Utf8Component::ParentDir => {
                if !resolved.pop() {
                    return Err(outside());
                }
            }
            camino::Utf8Component::CurDir => {}
            camino::Utf8Component::RootDir | camino::Utf8Component::Prefix(_) => {
                return Err(outside());
            }
        }
    }
    if resolved.components().any(|c| c.as_str() == "node_modules") {
        return Err(format!(
            "`{from}` extends `{spec}`, which is in node_modules"
        ));
    }
    // tsc tries the name as written, then with `.json` added.
    if !tree.join(&resolved).is_file() && resolved.extension() != Some("json") {
        resolved.set_extension(match resolved.extension() {
            Some(ext) => format!("{ext}.json"),
            None => "json".to_owned(),
        });
    }
    // A symlink must not lead the read out of the repository.
    if let (Ok(root), Ok(target)) = (
        tree.canonicalize_utf8(),
        tree.join(&resolved).canonicalize_utf8(),
    ) && !target.starts_with(&root)
    {
        return Err(outside());
    }
    Ok(resolved)
}

/// The JSON object in the tsconfig at `full`, read with a size cap.
fn read_object(full: &Utf8Path) -> Result<serde_json::Map<String, serde_json::Value>, String> {
    let file = std::fs::File::open(full).map_err(|e| e.to_string())?;
    let mut text = String::new();
    file.take(PROJECT_FILE_CAP + 1)
        .read_to_string(&mut text)
        .map_err(|e| e.to_string())?;
    if text.len() as u64 > PROJECT_FILE_CAP {
        return Err(format!("larger than {PROJECT_FILE_CAP} bytes"));
    }
    match serde_json::from_str(&strict_json(&text)).map_err(|e| e.to_string())? {
        serde_json::Value::Object(object) => Ok(object),
        _ => Err("not a JSON object".to_owned()),
    }
}

/// `text` without the comments and trailing commas tsc accepts in a
/// tsconfig, and without a leading byte-order mark. Strings are copied as
/// they are, so a `//` inside one is kept.
fn strict_json(text: &str) -> String {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    // Where a comma outside a string was written, until a token shows
    // whether it trails.
    let mut pending_comma: Option<usize> = None;
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                pending_comma = None;
                out.push(c);
                let mut escaped = false;
                for s in chars.by_ref() {
                    out.push(s);
                    if escaped {
                        escaped = false;
                    } else if s == '\\' {
                        escaped = true;
                    } else if s == '"' {
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'/') => {
                for s in chars.by_ref() {
                    if s == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut star = false;
                for s in chars.by_ref() {
                    if star && s == '/' {
                        break;
                    }
                    star = s == '*';
                }
                out.push(' ');
            }
            '}' | ']' => {
                if let Some(at) = pending_comma.take() {
                    out.replace_range(at..=at, " ");
                }
                out.push(c);
            }
            ',' => {
                pending_comma = Some(out.len());
                out.push(c);
            }
            c if c.is_whitespace() => out.push(c),
            _ => {
                pending_comma = None;
                out.push(c);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use vibe_check_core::config::Config;
    use vibe_check_testkit::TestRepo;

    use super::*;

    fn defs(config: &str) -> Vec<CheckDef> {
        vibe_check_core::catalogue::build(&Config::parse(config).unwrap())
    }

    fn typecheck<'a>(defs: &'a [CheckDef], scope: &str) -> &'a CheckDef {
        defs.iter()
            .find(|d| d.check == "js.typecheck" && d.scope == scope)
            .unwrap()
    }

    fn tree() -> (tempfile::TempDir, Utf8PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(dir.path()).unwrap().to_owned();
        (dir, root)
    }

    #[test]
    fn a_project_file_is_found_in_the_scope_or_above_it_and_named_when_missing() {
        let defs = defs(
            "version = 1\n[js]\n[[js.scope]]\npath = \"packages/a\"\n\
             [[js.scope]]\npath = \"packages/b\"\n",
        );
        let (_dir, tree) = tree();
        std::fs::create_dir_all(tree.join("packages/a")).unwrap();
        std::fs::create_dir_all(tree.join("packages/b")).unwrap();

        let why = find(typecheck(&defs, "packages/a"), &tree).unwrap_err();
        assert!(why.contains("no `tsconfig.json` in `packages/a`"), "{why}");

        std::fs::write(tree.join("packages/a/tsconfig.json"), "{}").unwrap();
        assert_eq!(
            find(typecheck(&defs, "packages/a"), &tree).unwrap(),
            Some(ProjectFile {
                relative: "tsconfig.json".into(),
                solution: false
            })
        );
        assert!(find(typecheck(&defs, "packages/b"), &tree).is_err());

        // tsc walks up from where it runs, so a root tsconfig.json serves
        // every scope below it; `tsc -b` is given its path from the scope.
        std::fs::write(tree.join("tsconfig.json"), "{}").unwrap();
        assert_eq!(
            find(typecheck(&defs, "packages/b"), &tree)
                .unwrap()
                .unwrap()
                .relative,
            "../../tsconfig.json"
        );

        // A check that reads no project file never asks.
        let install = defs.iter().find(|d| d.check == "js.install").unwrap();
        assert_eq!(find(install, Utf8Path::new("/nonexistent")), Ok(None));
    }

    #[test]
    fn a_workflow_linter_is_left_out_only_where_it_has_nothing_to_read() {
        let defs = defs("version = 1\n");
        let def = |check: &str| defs.iter().find(|d| d.check == check).unwrap();
        // Whether actionlint, then zizmor, is left out in `tree`.
        let left_out = |tree: &Utf8Path, listed: &[&str]| {
            let listed: Vec<Utf8PathBuf> = listed.iter().map(Utf8PathBuf::from).collect();
            ["repo.actionlint", "repo.zizmor"]
                .map(|check| no_workflow(def(check), tree, &listed).is_some())
        };
        let (_dir, tree) = tree();

        assert_eq!(left_out(&tree, &["README.md", "a.yml"]), [true, true]);
        assert_eq!(no_workflow(def("repo.typos"), &tree, &[]), None);
        // Listed but not on disk, as a sparse checkout leaves it.
        let listed = [".github/workflows/ci.yml"];
        assert_eq!(left_out(&tree, &listed), [false, false]);
        // What zizmor reads besides workflows.
        for path in [
            "action.yml",
            "tools/setup/action.yaml",
            ".github/dependabot.yml",
            ".github/dependabot.yaml",
            ".pre-commit-config.yaml",
            ".pre-commit-hooks.yaml",
        ] {
            assert_eq!(left_out(&tree, &[path]), [true, false], "{path}");
        }
        // Root files only.
        assert_eq!(
            left_out(&tree, &["sub/.pre-commit-config.yaml"]),
            [true, true]
        );

        // `.github` as a file: the lookup fails, but not with "not found".
        std::fs::write(tree.join(".github"), "").unwrap();
        assert_eq!(left_out(&tree, &[".github"]), [false, false]);
        // A directory with no workflow in it.
        std::fs::remove_file(tree.join(".github")).unwrap();
        std::fs::create_dir_all(tree.join(WORKFLOWS)).unwrap();
        assert_eq!(left_out(&tree, &[]), [false, false]);
    }

    #[test]
    fn a_submodule_makes_zizmor_run_only_where_it_may_hold_an_action() {
        let defs = defs("version = 1\n");
        let zizmor = defs.iter().find(|d| d.check == "repo.zizmor").unwrap();
        let mut inner = TestRepo::init();
        inner.write(".gitignore", "ignored\n");
        inner.commit("chore: inner");
        let mut lib = TestRepo::init();
        lib.write(".pre-commit-config.yaml", "repos: []\n");
        lib.add_submodule("deep", &inner);
        lib.commit("chore: lib");
        let mut repo = TestRepo::init();
        repo.add_submodule("vendor/lib", &lib);
        repo.commit("chore: a submodule");
        let left_out = || {
            let listed = git::tracked_files(repo.root()).unwrap();
            assert!(listed.contains(&"vendor/lib".into()), "{listed:?}");
            no_workflow(zizmor, repo.root(), &listed).is_some()
        };
        let sub = repo.root().join("vendor/lib");
        // `deep` is not checked out, and zizmor reads no other root file here.
        assert!(left_out());

        repo.write("vendor/lib/setup/action.yml", "");
        assert!(!left_out());
        std::fs::remove_dir_all(sub.join("setup")).unwrap();
        assert!(left_out());

        // A submodule of the submodule.
        repo.git(&[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "update",
            "--quiet",
            "--init",
            "--recursive",
        ]);
        repo.write("vendor/lib/deep/ignored/action.yml", "");
        assert!(left_out());
        repo.write("vendor/lib/deep/action.yaml", "");
        assert!(!left_out());
        std::fs::remove_file(sub.join("deep/action.yaml")).unwrap();
        assert!(left_out());

        // Files, but no repository git can list them from.
        std::fs::remove_file(sub.join(".git")).unwrap();
        assert!(!left_out());

        // Never checked out.
        std::fs::remove_dir_all(&sub).unwrap();
        std::fs::create_dir(&sub).unwrap();
        assert!(left_out());
    }

    #[test]
    fn only_a_tsconfig_with_references_and_no_inputs_of_its_own_is_a_solution() {
        let defs = defs("version = 1\n[js]\n");
        let def = typecheck(&defs, ".");
        let (_dir, tree) = tree();
        let solution = |text: &str| {
            std::fs::write(tree.join("tsconfig.json"), text).unwrap();
            find(def, &tree).map(|p| p.unwrap().solution)
        };
        assert_eq!(
            solution(r#"{"files": [], "references": [{"path": "./a"}]}"#),
            Ok(true)
        );
        assert_eq!(
            solution(r#"{"include": [], "references": [{"path": "./a"}]}"#),
            Ok(true)
        );
        // Comments, trailing commas and a byte-order mark, as tsc allows.
        assert_eq!(
            solution(
                "\u{feff}{\n  // the solution\n  \"files\": [ /* none */ ],\n  \
                 \"references\": [\n    { \"path\": \"./a//b\", },\n  ],\n}\n"
            ),
            Ok(true)
        );
        // Inputs of its own: tsc checks them.
        assert_eq!(
            solution(r#"{"include": ["src"], "references": [{"path": "./a"}]}"#),
            Ok(false)
        );
        // No input list at all: tsc checks every file below it.
        assert_eq!(solution(r#"{"references": [{"path": "./a"}]}"#), Ok(false));
        assert_eq!(solution(r#"{"files": [], "references": []}"#), Ok(false));
        assert_eq!(
            solution(r#"{"compilerOptions": {"strict": true}}"#),
            Ok(false)
        );

        // Unreadable is an error naming the file, never a plain project.
        let why = solution(r#"{"files": [], "references": [{"path": "./a"}]"#).unwrap_err();
        assert!(why.contains("cannot read `tsconfig.json`"), "{why}");
        assert!(solution("[]").is_err());
    }

    #[test]
    fn inputs_inherited_through_relative_extends_decide_a_solution() {
        let defs = defs("version = 1\n[js]\n");
        let def = typecheck(&defs, ".");
        let (_dir, tree) = tree();
        let write = |path: &str, text: &str| {
            let full = tree.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, text).unwrap();
        };
        let solution = |text: &str| {
            write("tsconfig.json", text);
            find(def, &tree).map(|p| p.unwrap().solution)
        };
        let refs = r#""references": [{"path": "./a"}]"#;

        // `"files": []` inherited from a base, with or without `.json`, and
        // through a chain of bases in other directories.
        write("base.json", r#"{"files": []}"#);
        assert_eq!(
            solution(&format!(r#"{{"extends": "./base.json", {refs}}}"#)),
            Ok(true)
        );
        assert_eq!(
            solution(&format!(r#"{{"extends": "./base", {refs}}}"#)),
            Ok(true)
        );
        write("config/mid.json", r#"{"extends": "../base.json"}"#);
        assert_eq!(
            solution(&format!(r#"{{"extends": "./config/mid.json", {refs}}}"#)),
            Ok(true)
        );

        // Inherited inputs, or the file's own, are checked by plain tsc.
        write("src.json", r#"{"include": ["src"]}"#);
        assert_eq!(
            solution(&format!(r#"{{"extends": "./src.json", {refs}}}"#)),
            Ok(false)
        );
        assert_eq!(
            solution(&format!(
                r#"{{"extends": "./base.json", "include": ["src"], {refs}}}"#
            )),
            Ok(false)
        );
        // A later base in an array overrides an earlier one.
        write("none.json", r#"{"include": []}"#);
        assert_eq!(
            solution(&format!(
                r#"{{"extends": ["./src.json", "./none.json"], {refs}}}"#
            )),
            Ok(true)
        );
        assert_eq!(
            solution(&format!(
                r#"{{"extends": ["./none.json", "./src.json"], {refs}}}"#
            )),
            Ok(false)
        );
        // A base with no input list: tsc checks every file below it.
        write("opts.json", r#"{"compilerOptions": {"strict": true}}"#);
        assert_eq!(
            solution(&format!(r#"{{"extends": "./opts.json", {refs}}}"#)),
            Ok(false)
        );
    }

    #[test]
    fn a_tsconfig_with_references_whose_inputs_cannot_be_known_is_an_error() {
        let defs = defs("version = 1\n[js]\n");
        let def = typecheck(&defs, ".");
        let (_dir, tree) = tree();
        let write = |path: &str, text: &str| {
            let full = tree.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, text).unwrap();
        };
        let solution = |text: &str| {
            write("tsconfig.json", text);
            find(def, &tree).map(|p| p.unwrap().solution)
        };
        let refs = r#""references": [{"path": "./a"}]"#;
        let unknown = |text: &str, cause: &str| {
            let why = solution(text).unwrap_err();
            assert!(
                why.contains("cannot tell which files `tsconfig.json` gives tsc"),
                "{why}"
            );
            assert!(why.contains(cause), "{cause}: {why}");
        };

        write(
            "node_modules/@tsconfig/base/tsconfig.json",
            r#"{"files": []}"#,
        );
        unknown(
            &format!(r#"{{"extends": "@tsconfig/base/tsconfig.json", {refs}}}"#),
            "a package",
        );
        unknown(
            &format!(r#"{{"extends": "./node_modules/@tsconfig/base/tsconfig.json", {refs}}}"#),
            "in node_modules",
        );
        unknown(
            &format!(r#"{{"extends": "../outside.json", {refs}}}"#),
            "outside the repository",
        );
        unknown(
            &format!(r#"{{"extends": "./missing.json", {refs}}}"#),
            "cannot read `missing.json`",
        );
        write("bad.json", r#"{"files": "#);
        unknown(
            &format!(r#"{{"extends": "./bad.json", {refs}}}"#),
            "cannot read `bad.json`",
        );
        write("loop-a.json", r#"{"extends": "./loop-b.json"}"#);
        write("loop-b.json", r#"{"extends": "./loop-a.json"}"#);
        unknown(
            &format!(r#"{{"extends": "./loop-a.json", {refs}}}"#),
            "extends it back",
        );
        unknown(&format!(r#"{{"extends": 1, {refs}}}"#), "not a string");

        // A symlink inside the repository that leads out of it.
        #[cfg(unix)]
        {
            let (_outside_dir, outside) = self::tree();
            std::fs::write(outside.join("base.json"), r#"{"files": []}"#).unwrap();
            std::os::unix::fs::symlink(outside.join("base.json"), tree.join("link.json")).unwrap();
            unknown(
                &format!(r#"{{"extends": "./link.json", {refs}}}"#),
                "outside the repository",
            );
        }

        // A chain of 16 bases is followed; a 17th is one too deep.
        for n in 1..=17 {
            write(
                &format!("deep/{n}.json"),
                &format!(r#"{{"extends": "./{}.json"}}"#, n + 1),
            );
        }
        write("deep/17.json", r#"{"files": []}"#);
        write("deep/16.json", r#"{"files": []}"#);
        assert_eq!(
            solution(&format!(r#"{{"extends": "./deep/1.json", {refs}}}"#)),
            Ok(true)
        );
        write("deep/16.json", r#"{"extends": "./17.json"}"#);
        unknown(
            &format!(r#"{{"extends": "./deep/1.json", {refs}}}"#),
            "more than 16 `extends` deep",
        );

        // Arrays that fan out are capped by the entries followed in all, not
        // by depth: 8 levels listing a base three times are 3^8 entries,
        // all within the depth limit.
        for n in 1..=8 {
            let next = format!("./{}.json", n + 1);
            write(
                &format!("fan/{n}.json"),
                &format!(r#"{{"extends": ["{next}", "{next}", "{next}"]}}"#),
            );
        }
        write("fan/9.json", r#"{"compilerOptions": {}}"#);
        unknown(
            &format!(r#"{{"extends": "./fan/1.json", {refs}}}"#),
            "more than 64 `extends` entries",
        );

        // Bases are not read when the answer does not depend on them: no
        // `references`, or both input lists of the file's own.
        assert_eq!(
            solution(r#"{"extends": "@tsconfig/node20/tsconfig.json"}"#),
            Ok(false)
        );
        assert_eq!(
            solution(&format!(
                r#"{{"extends": "@tsconfig/node20", "files": [], "include": [], {refs}}}"#
            )),
            Ok(true)
        );
    }

    #[test]
    fn a_base_reached_by_two_routes_is_read_once() {
        let (_dir, tree) = tree();
        for (name, text) in [
            ("b.json", r#"{"extends": "./d.json"}"#),
            ("c.json", r#"{"extends": "./d"}"#),
            ("d.json", r#"{"compilerOptions": {}}"#),
        ] {
            std::fs::write(tree.join(name), text).unwrap();
        }
        let top = read_object(&{
            std::fs::write(
                tree.join("tsconfig.json"),
                r#"{"extends": ["./b.json", "./c.json"]}"#,
            )
            .unwrap();
            tree.join("tsconfig.json")
        })
        .unwrap();
        let mut walk = Walk::new(&tree);
        for key in ["files", "include"] {
            let value = walk.inherited(Utf8Path::new("tsconfig.json"), &top, key, &mut Vec::new());
            assert_eq!(value, Ok(None));
        }
        assert_eq!(walk.read.len(), 3);
        assert_eq!(walk.followed, 8);
    }

    #[test]
    fn strict_json_keeps_strings_and_drops_only_trailing_commas() {
        assert_eq!(
            strict_json(r#"{"a": "x // y, ]", "b": "q\"/*", "c": [1, 2,],}"#),
            r#"{"a": "x // y, ]", "b": "q\"/*", "c": [1, 2 ] }"#
        );
    }
}
