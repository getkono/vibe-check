//! Every `vibe-check` command in a code block of the user documentation parses
//! against the real command line, and the documented pre-push script asks for
//! the ranges git tells it about.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::ffi::OsString;

use clap::Parser as _;
use vibe_check::Cli;
use vibe_check::cli::with_default_command;

const CI: &str = include_str!("../../../docs/ci.md");
const DOCS: &[(&str, &str)] = &[
    ("README.md", include_str!("../../../README.md")),
    ("docs/ci.md", CI),
    (
        "docs/configuration.md",
        include_str!("../../../docs/configuration.md"),
    ),
];

/// The lines inside the fenced code blocks of `markdown`.
fn code_lines(markdown: &str) -> Vec<&str> {
    let mut inside = false;
    let mut out = Vec::new();
    for line in markdown.lines() {
        if line.trim_start().starts_with("```") {
            inside = !inside;
        } else if inside {
            out.push(line);
        }
    }
    assert!(!inside, "a code block is not closed");
    out
}

/// The arguments of the `vibe-check` command on `line`, if it holds one: alone,
/// after `exec`, or as a quoted value of a hook manager's configuration.
fn command(line: &str) -> Option<Vec<String>> {
    const NAME: &str = "vibe-check";
    let (before, after) = line.match_indices(NAME).find_map(|(at, _)| {
        let (before, after) = (&line[..at], &line[at + NAME.len()..]);
        let starts = before.trim().is_empty()
            || before.ends_with(['"', '\''])
            || ["exec ", "run: ", "entry: "]
                .iter()
                .any(|p| before.ends_with(p));
        (starts && (after.is_empty() || after.starts_with(' '))).then_some((before, after))
    })?;
    // `\"` is a quote inside the command, and an unescaped one ends it.
    let after = after.replace("\\\"", "");
    let command = match before.chars().next_back() {
        Some(quote @ ('"' | '\'')) => after.split(quote).next().unwrap(),
        _ => &after,
    };
    let mut args = Vec::new();
    for word in command.split_whitespace() {
        if word.starts_with('#') || matches!(word, "|" | "||" | "&&" | ">" | ";" | "\\") {
            break;
        }
        args.push(word.replace(['"', '\''], ""));
    }
    // pre-commit adds the message file itself.
    if before.ends_with("entry: ") && args == ["commit-msg"] {
        args.push("FILE".to_owned());
    }
    Some(args)
}

#[test]
fn a_command_is_found_where_the_documentation_puts_one() {
    for (line, args) in [
        ("vibe-check      # runs everything", Some("")),
        ("exec vibe-check run --fix", Some("run --fix")),
        (
            "  vibe-check run --range \"$a..$b\" || status=1",
            Some("run --range $a..$b"),
        ),
        (
            "check = \"vibe-check run --range \\\"$A..$B\\\"\"",
            Some("run --range $A..$B"),
        ),
        (
            "entry: sh -c 'vibe-check run --range \"$A..$B\"'",
            Some("run --range $A..$B"),
        ),
        ("entry: vibe-check commit-msg", Some("commit-msg FILE")),
        ("- uses: getkono/vibe-check@v0", None),
        ("name: vibe-check", None),
        ("[\"vibe-check\"] {", None),
        ("- id: vibe-check-push", None),
    ] {
        let found = command(line).map(|args| args.join(" "));
        // `["vibe-check"]` is quoted like a command, and has no arguments.
        let found = found.filter(|f| !(f.is_empty() && line.contains('[')));
        assert_eq!(found.as_deref(), args, "{line}");
    }
}

#[test]
fn the_documented_workflow_is_the_generated_one() {
    let documented = CI
        .split_once("`vibe-check init --workflow` writes")
        .and_then(|(_, rest)| rest.split_once("```yaml\n"))
        .and_then(|(_, rest)| rest.split_once("```"))
        .expect("docs/ci.md shows the workflow")
        .0;
    assert_eq!(documented, vibe_check_core::init::workflow("main").unwrap());
}

#[test]
fn every_documented_command_parses() {
    let mut hooks = Vec::new();
    for (name, text) in DOCS {
        for line in code_lines(text) {
            let Some(args) = command(line) else { continue };
            let full = std::iter::once("vibe-check".to_owned()).chain(args.clone());
            let full = with_default_command(full.map(OsString::from).collect());
            if let Err(e) = Cli::try_parse_from(full) {
                panic!("{name} documents `{}`: {e}", line.trim());
            }
            if *name == "docs/ci.md" {
                hooks.push(args.join(" "));
            }
        }
    }
    // One recipe per hook type for each of hk, lefthook and pre-commit, so the
    // test cannot pass by finding nothing. hk and lefthook share the pre-push
    // script.
    let count = |what: &str| hooks.iter().filter(|h| h.contains(what)).count();
    assert_eq!(count("commit-msg "), 3, "{hooks:?}");
    assert_eq!(count("--changed --range "), 2, "{hooks:?}");
    assert_eq!(CI.matches("sh scripts/pre-push.sh").count(), 2);
    assert!(count("--changed --fix ") >= 2, "{hooks:?}");
}

#[cfg(unix)]
#[test]
fn the_documented_pre_push_script_checks_each_pushed_branch() {
    use std::io::Write as _;
    use std::os::unix::fs::PermissionsExt as _;
    use std::process::{Command, Stdio};

    let script = CI
        .split_once("### A pre-push script")
        .and_then(|(_, rest)| rest.split_once("```sh\n"))
        .and_then(|(_, rest)| rest.split_once("```"))
        .expect("docs/ci.md has a pre-push script")
        .0;
    let dir = tempfile::tempdir().unwrap();
    let stub = dir.path().join("vibe-check");
    // Fails for one range, to show that a later pass does not hide it.
    std::fs::write(
        &stub,
        "#!/bin/sh\necho \"$*\"\ncase \"$*\" in *bad*) exit 1 ;; esac\n",
    )
    .unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    let run = |refs: &str| {
        let mut child = Command::new("sh")
            .args(["-c", script])
            .env("PATH", format!("{}:/usr/bin:/bin", dir.path().display()))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(refs.as_bytes()).unwrap();
        drop(stdin);
        let out = child.wait_with_output().unwrap();
        (
            out.status.code(),
            String::from_utf8(out.stdout).unwrap().replace('\n', "|"),
        )
    };
    let zero = "0".repeat(40);
    assert_eq!(
        run("refs/heads/a a1 refs/heads/a b2\n"),
        (Some(0), "run --changed --range b2..a1|".to_owned())
    );
    assert_eq!(
        run(&format!("refs/heads/a a1 refs/heads/a {zero}\n")),
        (Some(0), "run --changed --range origin/main..a1|".to_owned())
    );
    let nothing = format!("(delete) {zero} refs/heads/a b2\nrefs/tags/v1 a1 refs/tags/v1 {zero}\n");
    assert_eq!(run(&nothing), (Some(0), String::new()));
    assert_eq!(
        run("refs/heads/a a1 refs/heads/a bad\nrefs/heads/b a1 refs/heads/b c3\n"),
        (
            Some(1),
            "run --changed --range bad..a1|run --changed --range c3..a1|".to_owned()
        )
    );
}
