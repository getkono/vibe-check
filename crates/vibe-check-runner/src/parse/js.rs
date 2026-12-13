//! Parsers for the JS/TS tools: biome and tsc.

use vibe_check_core::result::Finding;

use super::{Ctx, Sink, strip_ansi};

/// Undo the escaping GitHub workflow commands apply to a property value
/// (`%25`, `%0D`, `%0A`, `%3A`, `%2C`) or to the message (the first three).
fn unescape(text: &str) -> String {
    text.replace("%0D", "\r")
        .replace("%0A", "\n")
        .replace("%3A", ":")
        .replace("%2C", ",")
        .replace("%25", "%")
}

/// biome's `--reporter=github` lines:
/// `::error title=RULE,file=PATH,line=N,endLine=N,col=N,endColumn=N::MESSAGE`.
///
/// Only `::error` lines are findings. Warnings do not fail `biome ci`, so
/// counting one would let a new warning block a run whose every error is
/// pre-existing. The rule is the title: `lint/suspicious/noDebugger`, or
/// `format` for a file whose formatting differs.
pub(crate) fn biome(ctx: &Ctx<'_>, stdout: &str, stderr: &str) -> Vec<Finding> {
    let text = strip_ansi(&format!("{stdout}\n{stderr}"));
    let mut sink = Sink::dedup();
    for line in text.lines() {
        let Some(rest) = line.trim().strip_prefix("::error ") else {
            continue;
        };
        let Some((props, message)) = rest.split_once("::") else {
            continue;
        };
        let mut title = None;
        let mut file = None;
        let mut line_no = None;
        for prop in props.split(',') {
            match prop.split_once('=') {
                Some(("title", v)) => title = Some(unescape(v)),
                Some(("file", v)) => file = Some(unescape(v)),
                Some(("line", v)) => line_no = v.parse().ok(),
                _ => {}
            }
        }
        let finding = ctx.finding(file.as_deref(), line_no, title, unescape(message));
        if !sink.push(finding) {
            break;
        }
    }
    sink.into_findings()
}

/// tsc's `path(line,col): error TSnnnn: message` lines, as `--pretty false`
/// prints them. The continuation lines of a long message are indented and
/// left out; the first line names the problem.
pub(crate) fn tsc(ctx: &Ctx<'_>, stdout: &str, stderr: &str) -> Vec<Finding> {
    let text = strip_ansi(&format!("{stdout}\n{stderr}"));
    let mut sink = Sink::dedup();
    for line in text.lines() {
        let Some((location, rest)) = line.split_once("): error ") else {
            continue;
        };
        let Some((path, position)) = location.rsplit_once('(') else {
            continue;
        };
        if path.is_empty() || path.starts_with(char::is_whitespace) {
            continue;
        }
        let line_no = position
            .split_once(',')
            .and_then(|(l, _)| l.parse::<u32>().ok());
        let (rule, message) = match rest.split_once(": ") {
            Some((code, message)) if code.starts_with("TS") => {
                (Some(code.to_owned()), message.to_owned())
            }
            _ => (None, rest.to_owned()),
        };
        if !sink.push(ctx.finding(Some(path), line_no, rule, message)) {
            break;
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
            scope: Utf8Path::new("web"),
        }
    }

    #[test]
    fn biome_keeps_errors_and_unescapes_them() {
        let found = biome(
            &ctx(),
            "::warning title=lint/x,file=/repo/web/a.ts,line=1::unused\n\
             ::error title=lint/y,file=/repo/web/a.ts,line=2,col=1::100%25 wrong%0Areally\n\
             ::error title=format,file=b.ts,line=1::differs\n",
            "",
        );
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].path.as_deref(), Some("web/a.ts"));
        assert_eq!(found[0].line, Some(2));
        assert_eq!(found[0].rule.as_deref(), Some("lint/y"));
        assert_eq!(found[0].message, "100% wrong\nreally");
        assert_eq!(found[1].path.as_deref(), Some("web/b.ts"));
    }

    #[test]
    fn tsc_lines_split_into_path_line_code_and_message() {
        let found = tsc(
            &ctx(),
            "src/a.ts(5,7): error TS2322: Type 'string' is not assignable.\n  \
             Continuation.\n\
             error TS5083: Cannot read file 'tsconfig.json'.\n",
            "",
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].path.as_deref(), Some("web/src/a.ts"));
        assert_eq!(found[0].line, Some(5));
        assert_eq!(found[0].rule.as_deref(), Some("TS2322"));
        assert_eq!(found[0].message, "Type 'string' is not assignable.");
    }
}
