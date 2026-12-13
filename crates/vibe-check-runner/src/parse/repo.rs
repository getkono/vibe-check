//! Parsers for the repository-wide tools.

use serde_json::Value;
use vibe_check_core::result::Finding;

use super::{Ctx, Sink, strip_ansi};

/// taplo's `ERROR taplo:format_files: the file is not properly formatted
/// path="/abs/x.toml"` log lines, on stderr.
pub(crate) fn taplo(ctx: &Ctx<'_>, stdout: &str, stderr: &str) -> Vec<Finding> {
    let text = strip_ansi(&format!("{stdout}\n{stderr}"));
    let mut sink = Sink::dedup();
    for line in text.lines() {
        if !line.contains("not properly formatted") {
            continue;
        }
        let Some((_, rest)) = line.split_once("path=\"") else {
            continue;
        };
        let Some((path, _)) = rest.split_once('"') else {
            continue;
        };
        if !sink.push(ctx.finding(Some(path), None, None, "not formatted".to_owned())) {
            break;
        }
    }
    sink.into_findings()
}

/// convco's `FAIL  <sha>  <reason>  <subject>` lines.
///
/// The commit hash is left out of the finding: the subject and the reason
/// identify the problem, and a rebase that changes the hash does not fix it.
pub(crate) fn convco(ctx: &Ctx<'_>, stdout: &str, stderr: &str) -> Vec<Finding> {
    let text = strip_ansi(&format!("{stdout}\n{stderr}"));
    let mut sink = Sink::new();
    for line in text.lines() {
        let Some(rest) = line.strip_prefix("FAIL") else {
            continue;
        };
        let fields: Vec<&str> = rest
            .split("  ")
            .map(str::trim)
            .filter(|f| !f.is_empty())
            .collect();
        let message = match fields.as_slice() {
            [_sha, reason, subject @ ..] if !subject.is_empty() => {
                format!("`{}`: {reason}", subject.join("  "))
            }
            [_sha, reason] => (*reason).to_owned(),
            _ => continue,
        };
        if !sink.push(ctx.finding(None, None, None, message)) {
            break;
        }
    }
    sink.into_findings()
}

/// dependable's `check --format json` document: one finding per known
/// vulnerability of each dependency.
///
/// The rule is the advisory id and the path the manifest that declares the
/// dependency. The version is left out of the message, so the same advisory
/// on a bumped but still affected version is still the same finding.
pub(crate) fn dependable(ctx: &Ctx<'_>, stdout: &str) -> Vec<Finding> {
    let Ok(doc) = serde_json::from_str::<Value>(stdout.trim()) else {
        return Vec::new();
    };
    let mut sink = Sink::dedup();
    let results = doc.get("results").and_then(Value::as_array);
    for result in results.into_iter().flatten() {
        let Some(name) = result.get("name").and_then(Value::as_str) else {
            continue;
        };
        let ecosystem = result
            .get("ecosystem")
            .and_then(Value::as_str)
            .unwrap_or("unknown ecosystem");
        let manifest = result.get("manifest").and_then(Value::as_str);
        let vulnerabilities = result.get("vulnerabilities").and_then(Value::as_array);
        for id in vulnerabilities
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            let finding = ctx.finding(
                manifest,
                None,
                Some(id.to_owned()),
                format!("`{name}` ({ecosystem}) is affected by {id}"),
            );
            if !sink.push(finding) {
                return sink.into_findings();
            }
        }
    }
    sink.into_findings()
}

#[cfg(test)]
mod tests {
    use camino::Utf8Path;

    use super::*;

    fn ctx() -> Ctx<'static> {
        Ctx {
            check: "c",
            root: Utf8Path::new("/repo"),
            scope: Utf8Path::new("."),
        }
    }

    #[test]
    fn convco_lines_drop_the_hash() {
        let a = convco(&ctx(), "FAIL  adaca0b  bad type  Bad message\n", "");
        let b = convco(&ctx(), "FAIL  1234567  bad type  Bad message\n", "");
        assert_eq!(a[0].message, "`Bad message`: bad type");
        assert_eq!(a[0].fingerprint, b[0].fingerprint);
        assert!(convco(&ctx(), "1/2 failed\n", "").is_empty());
    }

    #[test]
    fn taplo_paths_are_repository_relative() {
        let found = taplo(
            &ctx(),
            "",
            "ERROR taplo:format_files: the file is not properly formatted path=\"/repo/a/x.toml\"\n",
        );
        assert_eq!(found[0].path.as_deref(), Some("a/x.toml"));
    }

    #[test]
    fn dependable_garbage_is_no_finding() {
        assert!(dependable(&ctx(), "not json").is_empty());
        assert!(dependable(&ctx(), "{\"results\":[{\"name\":\"x\"}]}").is_empty());
    }
}
