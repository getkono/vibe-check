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
//! tsconfig files are JSON with comments and trailing commas, which tsc
//! accepts; both are removed before parsing. The file is the pull request's
//! own content, so it is read with a size cap.

use std::io::Read;

use camino::{Utf8Path, Utf8PathBuf};
use vibe_check_core::catalogue::{CheckDef, Step};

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
    let solution = !def.solution_steps.is_empty() && is_solution(&tree.join(&path), &path)?;
    Ok(Some(ProjectFile { relative, solution }))
}

/// Whether the tsconfig at `full` (shown as `shown`) is solution-style.
fn is_solution(full: &Utf8Path, shown: &Utf8Path) -> Result<bool, String> {
    let why = |e: &dyn std::fmt::Display| {
        format!("cannot read `{shown}` to tell whether tsc checks any file from it: {e}")
    };
    let file = std::fs::File::open(full).map_err(|e| why(&e))?;
    let mut text = String::new();
    file.take(PROJECT_FILE_CAP + 1)
        .read_to_string(&mut text)
        .map_err(|e| why(&e))?;
    if text.len() as u64 > PROJECT_FILE_CAP {
        return Err(why(&format!("larger than {PROJECT_FILE_CAP} bytes")));
    }
    let value: serde_json::Value =
        serde_json::from_str(&strict_json(&text)).map_err(|e| why(&e))?;
    let Some(object) = value.as_object() else {
        return Err(why(&"not a JSON object"));
    };
    let empty_or_absent = |key: &str| {
        object
            .get(key)
            .is_none_or(|v| v.as_array().is_some_and(Vec::is_empty))
    };
    let has_references = object
        .get("references")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|r| !r.is_empty());
    // With neither `files` nor `include`, tsc includes every file below the
    // project, so only an explicitly empty input list checks nothing.
    let names_inputs = object.contains_key("files") || object.contains_key("include");
    Ok(has_references && names_inputs && empty_or_absent("files") && empty_or_absent("include"))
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
    fn strict_json_keeps_strings_and_drops_only_trailing_commas() {
        assert_eq!(
            strict_json(r#"{"a": "x // y, ]", "b": "q\"/*", "c": [1, 2,],}"#),
            r#"{"a": "x // y, ]", "b": "q\"/*", "c": [1, 2 ] }"#
        );
    }
}
