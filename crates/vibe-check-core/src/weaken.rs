//! Configuration changes that weaken checking, relative to the merge base.
//!
//! The configuration is read from the pull request's own head, so a pull
//! request can turn its own checks off. That is allowed — it is how a
//! repository changes its mind — but it is never silent: every check disabled,
//! waiver added, baseline widened, ecosystem ignored, compiler flag dropped
//! (`rust.rustflags`), leftover pattern dropped (`rust.test-leaks`), platform
//! dropped (`platforms` of a `[[repo.command]]`), package or file left out of
//! `rust.coverage` or host variable passed through (`[env]`) is listed in the
//! report.

use std::collections::{BTreeMap, BTreeSet};

use crate::catalogue::{self, RUSTFLAGS};
use crate::config::{Config, RustCoverage, leak_covers};
use crate::result::Weakening;

fn weakening(kind: &str, detail: String) -> Weakening {
    Weakening {
        kind: kind.to_owned(),
        detail,
    }
}

/// Compiler flags as units: a deny or forbid flag with its lint, whichever
/// way it is spelled (`-D x`, `-Dx`, `--deny=x`), and any other argument alone.
fn flag_units(flags: &[String]) -> Vec<(Option<char>, &str)> {
    let mut units = Vec::new();
    let mut rest = flags.iter().map(String::as_str);
    while let Some(flag) = rest.next() {
        let denied = [("--deny", 'D'), ("--forbid", 'F'), ("-D", 'D'), ("-F", 'F')]
            .into_iter()
            .find_map(|(spelling, level)| Some((level, flag.strip_prefix(spelling)?)));
        units.push(match denied {
            Some((level, "")) => (Some(level), rest.next().unwrap_or_default()),
            Some((level, lint)) => (Some(level), lint.strip_prefix('=').unwrap_or(lint)),
            None => (None, flag),
        });
    }
    units
}

/// Whether `head`'s compiler flags may let through what `base`'s did not:
/// they are anything but `base`'s own, in order, with deny or forbid flags
/// added. An added flag of any other kind can (`-A`, `--cap-lints`, a `--cfg`
/// that compiles code out), so it counts.
fn loosens(base: Option<&[String]>, head: Option<&[String]>) -> bool {
    let Some(head) = head else {
        return base.is_some();
    };
    // Setting no flags drops whatever the caller's `RUSTFLAGS` held.
    if base.is_none() && head.is_empty() {
        return true;
    }
    let mut kept = flag_units(base.unwrap_or_default()).into_iter().peekable();
    for unit in flag_units(head) {
        if kept.next_if_eq(&unit).is_none() && unit.0.is_none() {
            return true;
        }
    }
    kept.peek().is_some()
}

/// What `rust.coverage` measures at `head` that is less than, or may be less
/// than, at `base`. Which of two patterns matches more files is not judged, so
/// any pattern but the merge base's own counts.
fn coverage_narrowed(base: &RustCoverage, head: &RustCoverage) -> Vec<String> {
    fn line(key: &str, base: Option<&impl std::fmt::Debug>, head: &impl std::fmt::Debug) -> String {
        let base = base.map_or_else(|| "unset".to_owned(), |base| format!("`{base:?}`"));
        format!("`rust.coverage.{key}` is {base} on the merge base and `{head:?}` here")
    }
    let mut out = Vec::new();
    let old = base.packages.as_ref();
    if let Some(new) = &head.packages
        && old.is_none_or(|old| old.iter().any(|p| !new.contains(p)))
    {
        out.push(line("packages", old, new));
    }
    let old = base.ignore_filename_regex.as_ref();
    if let Some(new) = &head.ignore_filename_regex
        && old != Some(new)
    {
        out.push(line("ignore-filename-regex", old, new));
    }
    out
}

/// Each check `config` runs, by instance id, with the `rust.rustflags` it is
/// given: `None` where the key is unset or does not apply to the check.
fn given_flags(config: &Config) -> BTreeMap<String, Option<&[String]>> {
    catalogue::build(config)
        .iter()
        .map(|def| {
            let given = def.steps.iter().any(|s| s.env.contains_key(RUSTFLAGS));
            let flags = config.rustflags().filter(|_| given);
            (def.instance_id(), flags)
        })
        .collect()
}

/// Compare the merge base's configuration with the head's.
#[must_use]
pub fn compare(base: &Config, head: &Config) -> Vec<Weakening> {
    let mut out = Vec::new();

    let base_flags = given_flags(base);
    let head_flags = given_flags(head);
    for removed in base_flags.keys().filter(|id| !head_flags.contains_key(*id)) {
        out.push(weakening(
            "check-disabled",
            format!("`{removed}` runs on the merge base and not here"),
        ));
    }

    let key = (base.rustflags(), head.rustflags());
    let shown = |flags: Option<&[String]>, none: &str| {
        flags.map_or_else(|| none.to_owned(), |flags| format!("`{flags:?}`"))
    };
    if loosens(key.0, key.1) {
        out.push(weakening(
            "rustflags-changed",
            format!(
                "`rust.rustflags` is {} on the merge base and {} here",
                shown(key.0, "unset"),
                shown(key.1, "unset")
            ),
        ));
    }
    // A check can also gain or lose the flags by itself: a repository command
    // that joins or leaves the `cargo` group. One whose flags changed just as
    // the key did is covered by the line above.
    for (id, &new) in &head_flags {
        if let Some(&old) = base_flags.get(id)
            && (old, new) != key
            && loosens(old, new)
        {
            out.push(weakening(
                "rustflags-changed",
                format!(
                    "`{id}` is given {} from `rust.rustflags` on the merge base and {} here",
                    shown(old, "nothing"),
                    shown(new, "nothing")
                ),
            ));
        }
    }

    let coverage = |config: &Config| config.rust.as_ref().and_then(|r| r.coverage.clone());
    if let (Some(old), Some(new)) = (coverage(base), coverage(head)) {
        for detail in coverage_narrowed(&old, &new) {
            out.push(weakening("coverage-narrowed", detail));
        }
    }

    // Built without the compiler flags, compared above: they are in every
    // Rust check's steps, and would list each check as changed. And without
    // what coverage is measured over, also compared above, where measuring
    // more is told from measuring less.
    let stripped = |config: &Config| {
        let mut config = config.clone();
        if let Some(rust) = &mut config.rust {
            rust.rustflags = None;
            if let Some(coverage) = &mut rust.coverage {
                coverage.packages = None;
                coverage.ignore_filename_regex = None;
            }
        }
        catalogue::build(&config)
    };
    let base_defs = stripped(base);
    let head_defs = stripped(head);
    for def in &head_defs {
        if let Some(old) = base_defs
            .iter()
            .find(|d| d.instance_id() == def.instance_id())
            && old.steps != def.steps
        {
            out.push(weakening(
                "check-changed",
                format!(
                    "`{}` runs differently: `{}` on the merge base, `{}` here",
                    def.instance_id(),
                    old.steps
                        .iter()
                        .map(catalogue::Step::display)
                        .collect::<Vec<_>>()
                        .join(" && "),
                    def.steps
                        .iter()
                        .map(catalogue::Step::display)
                        .collect::<Vec<_>>()
                        .join(" && ")
                ),
            ));
        }
    }

    // No platforms means every one, so a first restriction always drops some:
    // even one naming each platform there is a name for leaves out the rest.
    for def in &head_defs {
        if let Some(old) = base_defs
            .iter()
            .find(|d| d.instance_id() == def.instance_id())
            && let Some(new) = def.only_on()
            && (old.platforms.is_empty() || !old.platforms.is_subset(&def.platforms))
        {
            out.push(weakening(
                "platforms-narrowed",
                format!(
                    "`{}` runs on {} on the merge base and only on {new} here",
                    def.instance_id(),
                    old.only_on().as_deref().unwrap_or("every platform")
                ),
            ));
        }
    }

    // Every check that has the patterns has the same ones, so the first that
    // runs on both sides and lost any says it for all. One that no longer
    // runs is listed as disabled.
    let narrowed = head_defs.iter().find_map(|def| {
        let old = base_defs
            .iter()
            .find(|d| d.instance_id() == def.instance_id())?;
        let kept = |p: &String| def.test_leaks.iter().any(|new| leak_covers(new, p));
        (!old.test_leaks.iter().all(kept)).then_some((&old.test_leaks, &def.test_leaks))
    });
    if let Some((old, new)) = narrowed {
        out.push(weakening(
            "test-leaks-narrowed",
            format!("`rust.test-leaks` is `{old:?}` on the merge base and `{new:?}` here"),
        ));
    }

    for waiver in &head.waive {
        match base.waive.iter().find(|w| w.check == waiver.check) {
            None => out.push(weakening(
                "waiver-added",
                format!(
                    "`{}` waived until {}: {}",
                    waiver.check, waiver.until, waiver.reason
                ),
            )),
            Some(old) if old.until < waiver.until => out.push(weakening(
                "waiver-extended",
                format!(
                    "`{}` waiver extended from {} to {}",
                    waiver.check, old.until, waiver.until
                ),
            )),
            Some(_) => {}
        }
    }

    // Compare effective values over every key either side overrides, so a
    // merge-base `false` the head simply deletes is caught when the check's
    // default is on.
    let effective = |config: &Config, key: &str| {
        config.baseline.get(key).copied().unwrap_or_else(|| {
            base_defs
                .iter()
                .chain(&head_defs)
                .find(|d| d.check == key || d.instance_id() == key)
                .is_some_and(|d| d.baseline_default)
        })
    };
    let keys: BTreeSet<&String> = base.baseline.keys().chain(head.baseline.keys()).collect();
    for key in keys {
        if effective(head, key) && !effective(base, key) {
            out.push(weakening(
                "baseline-enabled",
                format!("`{key}` now tolerates findings already on the merge base"),
            ));
        }
    }

    for ecosystem in &head.ignore {
        if !base.ignore.contains(ecosystem) {
            out.push(weakening(
                "ecosystem-ignored",
                format!("`{ecosystem}` is now ignored"),
            ));
        }
    }
    for path in &head.ignore_paths {
        if !base.ignore_paths.contains(path) {
            out.push(weakening(
                "path-ignored",
                format!("`{path}` no longer marks an ecosystem"),
            ));
        }
    }

    // A passed variable hands the host's value to pull-request code, so a
    // name new to `pass`, or new to `pass-secrets`, is listed.
    let base_env = base.env.clone().unwrap_or_default();
    let head_env = head.env.clone().unwrap_or_default();
    let base_passed = base_env.names();
    for (kind, head_list, base_list) in [
        ("env-passed", &head_env.pass, &base_passed),
        (
            "env-secret-passed",
            &head_env.pass_secrets,
            &base_env.pass_secrets,
        ),
    ] {
        let added: BTreeSet<&String> = head_list
            .iter()
            .filter(|name| !base_list.contains(name))
            .collect();
        for name in added {
            out.push(weakening(
                kind,
                format!("checks now see the host's `{name}`"),
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(base: &str, head: &str) -> Vec<String> {
        compare(&Config::parse(base).unwrap(), &Config::parse(head).unwrap())
            .into_iter()
            .map(|w| w.kind)
            .collect()
    }

    #[test]
    fn identical_configuration_weakens_nothing() {
        let text = "version = 1\n[rust]\n";
        assert!(kinds(text, text).is_empty());
    }

    #[test]
    fn disabling_a_check_is_surfaced() {
        assert_eq!(
            kinds(
                "version = 1\n[rust]\n",
                "version = 1\n[rust]\nclippy = false\n"
            ),
            ["check-disabled"]
        );
    }

    #[test]
    fn adding_or_extending_a_waiver_is_surfaced() {
        let base =
            "version = 1\n[[waive]]\ncheck = \"repo.typos\"\nreason = \"r\"\nuntil = 2027-01-01\n";
        let extended =
            "version = 1\n[[waive]]\ncheck = \"repo.typos\"\nreason = \"r\"\nuntil = 2028-01-01\n";
        assert_eq!(kinds("version = 1\n", base), ["waiver-added"]);
        assert_eq!(kinds(base, extended), ["waiver-extended"]);
        assert!(
            kinds(extended, base).is_empty(),
            "shortening is not weakening"
        );
    }

    #[test]
    fn widening_the_baseline_and_ignoring_are_surfaced() {
        assert_eq!(
            kinds(
                "version = 1\n",
                "version = 1\nignore = [\"go\"]\nignore-paths = [\"x\"]\n[baseline]\n\"repo.typos\" = true\n\"repo.dependable\" = true\n"
            ),
            ["baseline-enabled", "ecosystem-ignored", "path-ignored"]
        );
    }

    #[test]
    fn dropping_a_baseline_opt_out_is_surfaced() {
        let opted_out = "version = 1\n[baseline]\n\"repo.dependable\" = false\n";
        assert_eq!(kinds(opted_out, "version = 1\n"), ["baseline-enabled"]);
        assert!(
            kinds("version = 1\n", opted_out).is_empty(),
            "opting out narrows the baseline"
        );
        assert!(
            kinds(
                "version = 1\n[baseline]\n\"repo.typos\" = false\n",
                "version = 1\n"
            )
            .is_empty(),
            "dropping an override that matches the default changes nothing"
        );
    }

    #[test]
    fn changing_how_a_check_runs_is_surfaced() {
        assert_eq!(
            kinds(
                "version = 1\n[rust]\n",
                "version = 1\n[rust]\nfeatures = \"default\"\ntest = \"none\"\ndocs = false\nclippy = true\n"
            )
            .iter()
            .filter(|k| *k == "check-changed")
            .count(),
            1
        );
    }

    #[test]
    fn removing_a_leg_or_part_of_one_is_surfaced() {
        let leg = "version = 1\n[rust]\n[[rust.leg]]\nname = \"fault\"\n\
                   packages = [\"p\", \"q\"]\nfeatures = [\"f\", \"g\"]\n\
                   checks = [\"test\", \"clippy\"]\n";
        let none = "version = 1\n[rust]\n";
        assert_eq!(kinds(leg, none), ["check-disabled", "check-disabled"]);
        assert!(kinds(none, leg).is_empty(), "a new leg checks more");
        assert_eq!(
            details(leg, &leg.replace("\"test\", ", "")),
            [(
                "check-disabled".to_owned(),
                "`rust.test#fault` runs on the merge base and not here".to_owned()
            )]
        );
        for part in [", \"g\"", ", \"q\""] {
            assert_eq!(
                kinds(leg, &leg.replace(part, "")),
                ["check-changed", "check-changed"],
                "{part}"
            );
        }
    }

    #[test]
    fn losing_a_bare_leg_a_bench_build_or_the_feature_builds_is_surfaced() {
        let leg = "version = 1\n[rust]\n[[rust.leg]]\nname = \"bare\"\npackages = [\"p\"]\n\
                   default-features = false\nfeatures = [\"f\"]\n\
                   checks = [\"test\", \"bench-build\"]\n";
        let changed = ["check-changed", "check-changed"];
        assert_eq!(
            kinds(leg, &leg.replace("default-features = false\n", "")),
            changed
        );
        assert_eq!(kinds(leg, &leg.replace("\"f\"", "")), changed);
        assert_eq!(
            details(leg, &leg.replace(", \"bench-build\"", "")),
            [(
                "check-disabled".to_owned(),
                "`rust.bench-build#bare` runs on the merge base and not here".to_owned()
            )]
        );

        let powerset = |value: &str| format!("version = 1\n[rust]\npowerset = {value}\n");
        let (off, each, full) = (
            powerset("false"),
            powerset("\"each-feature\""),
            powerset("true"),
        );
        assert_eq!(kinds(&each, &off), ["check-disabled"]);
        assert_eq!(kinds(&full, &each), ["check-changed"]);
        assert!(kinds(&off, &each).is_empty());
    }

    #[test]
    fn testing_less_at_the_msrv_is_surfaced() {
        let toolchain = "[[rust.msrv-test.toolchain]]\nversion = \"1.88\"\n\
                         features = [\"geojson\", \"kml\"]\n";
        let off = "version = 1\n[rust]\nmsrv = true\n";
        let base = format!("{off}[rust.msrv-test]\nfeatures = [\"wkt\", \"gpx\"]\n");
        let on = format!("{base}{toolchain}");

        // The whole section, or the toolchain and its features.
        assert_eq!(kinds(&base, off), ["check-disabled"]);
        assert!(kinds(off, &base).is_empty());
        let gone = (
            "check-disabled".to_owned(),
            "`rust.msrv-test#1.88` runs on the merge base and not here".to_owned(),
        );
        assert_eq!(details(&on, &base)[0], gone);
        // Raised: the features are no longer tested at the version they had.
        assert_eq!(details(&on, &on.replace("1.88", "1.94")), [gone]);
        // A feature no longer tested.
        assert_eq!(kinds(&on, &on.replace(", \"gpx\"", "")), ["check-changed"]);
        // One the toolchain no longer has, which the rust-version builds then
        // turn on, so they change too.
        let dropped = kinds(&on, &on.replace(", \"kml\"", ""));
        assert_eq!(dropped, ["check-changed"; 3]);
        // One moved from the rust-version to a newer toolchain.
        let moved = on
            .replace(", \"gpx\"", "")
            .replace("\"kml\"", "\"kml\", \"gpx\"");
        assert_eq!(kinds(&on, &moved), ["check-changed"; 3]);
        // `rust.msrv` builds less once a toolchain has a feature.
        assert_eq!(kinds(off, &on), ["check-changed"]);
    }

    #[test]
    fn removing_a_target_or_changing_its_tool_is_surfaced() {
        let base = "version = 1\n[rust]\ntargets = [\"x86_64-unknown-linux-musl\", \
                    \"aarch64-apple-darwin\"]\n";
        let fewer = base.replace(", \"aarch64-apple-darwin\"", "");
        assert_eq!(
            details(base, &fewer),
            [(
                "check-disabled".to_owned(),
                "`rust.targets#aarch64-apple-darwin` runs on the merge base and not here"
                    .to_owned()
            )]
        );
        assert!(kinds(&fewer, base).is_empty(), "a new target checks more");
        assert_eq!(
            kinds(base, "version = 1\n[rust]\n"),
            ["check-disabled", "check-disabled"]
        );
        let cross = base.replace(
            "\"aarch64-apple-darwin\"",
            "{ triple = \"aarch64-apple-darwin\", tool = \"cross\" }",
        );
        assert_eq!(kinds(base, &cross), ["check-changed"]);
    }

    #[test]
    fn passing_a_host_variable_is_surfaced_and_its_value_is_not() {
        let base = "version = 1\n[env]\npass = [\"FFMPEG_DIR\"]\n";
        let head = "version = 1\n[env]\npass = [\"FFMPEG_DIR\", \"PKG_CONFIG_PATH\"]\n\
                    pass-secrets = [\"NPM_TOKEN\"]\n";
        assert_eq!(
            details(base, head),
            [
                (
                    "env-passed".to_owned(),
                    "checks now see the host's `PKG_CONFIG_PATH`".to_owned()
                ),
                (
                    "env-secret-passed".to_owned(),
                    "checks now see the host's `NPM_TOKEN`".to_owned()
                ),
            ]
        );
        assert_eq!(kinds("version = 1\n", base), ["env-passed"]);
        assert!(kinds(head, base).is_empty(), "passing less narrows");
        assert_eq!(
            kinds(
                base,
                "version = 1\n[env]\npass-secrets = [\"FFMPEG_DIR\"]\n"
            ),
            ["env-secret-passed"],
            "a name moved to the secrets list is surfaced"
        );
    }

    #[test]
    fn loosening_the_compiler_flags_is_surfaced_once() {
        let with = |flags: &str| {
            format!(
                "version = 1\n[rust]\n{flags}\n[repo]\n[[repo.command]]\nname = \"lean\"\n\
                 command = [\"cargo\", \"build\"]\ngroup = \"cargo\"\n"
            )
        };
        let list = |flags: &[&str]| with(&format!("rustflags = {flags:?}"));
        let unset = with("");
        let none = list(&[]);
        let deny = list(&["-D", "warnings"]);
        let cfg = list(&["-Dwarnings", "--cfg", "x"]);
        for (base, head) in [
            (&deny, &unset),
            (&none, &unset),
            (&unset, &none),
            (&deny, &none),
            (&cfg, &deny),
            (&deny, &cfg),
            (&cfg, &list(&["--cfg", "x", "-Dwarnings"])),
            (&deny, &list(&["-D", "warnings", "-A", "unused"])),
            (&deny, &list(&["-D", "unused"])),
            (&unset, &list(&["-A", "unused"])),
        ] {
            assert_eq!(kinds(base, head), ["rustflags-changed"], "{base}\n{head}");
        }
        for (base, head) in [
            (&unset, &deny),
            (&none, &deny),
            (&deny, &list(&["--deny=warnings"])),
            (
                &cfg,
                &list(&["-Funsafe_code", "-D", "warnings", "--cfg", "x", "-Dunused"]),
            ),
        ] {
            assert!(kinds(base, head).is_empty(), "{base}\n{head}");
        }
        assert_eq!(
            details(&deny, &unset)[0].1,
            "`rust.rustflags` is `[\"-D\", \"warnings\"]` on the merge base and unset here"
        );
    }

    #[test]
    fn turning_mutation_testing_off_is_surfaced() {
        let with = |rust: &str| format!("version = 1\n[rust]\n{rust}");
        for off in ["", "mutants = false\n"] {
            assert_eq!(
                details(&with("mutants = true\n"), &with(off)),
                [(
                    "check-disabled".to_owned(),
                    "`rust.mutants` runs on the merge base and not here".to_owned()
                )]
            );
        }
        assert!(kinds(&with(""), &with("mutants = true\n")).is_empty());
    }

    #[test]
    fn narrowing_the_leftover_patterns_is_surfaced_once() {
        let with = |rust: &str| format!("version = 1\n[rust]\ncoverage = 80\n{rust}\n");
        let list = |patterns: &[&str]| with(&format!("test-leaks = {patterns:?}"));
        let both = list(&["a-*", "b-*"]);
        for head in [
            with(""),
            list(&[]),
            list(&["a-*"]),
            list(&["a-*", "b-1*"]),
            list(&["a-*", "b-?"]),
        ] {
            assert_eq!(kinds(&both, &head), ["test-leaks-narrowed"], "{head}");
        }
        for head in [
            list(&["b-*", "a-*", "c"]),
            list(&["*"]),
            list(&["a*", "b*"]),
        ] {
            assert!(kinds(&both, &head).is_empty(), "{head}");
        }
        assert!(kinds(&with(""), &both).is_empty(), "a new key narrows none");
        assert_eq!(
            details(&both, &list(&["a-*"]))[0].1,
            "`rust.test-leaks` is `[\"a-*\", \"b-*\"]` on the merge base and `[\"a-*\"]` here"
        );

        // Coverage alone still ran them; with no check left there is nothing
        // the patterns applied to.
        let base = with("test = \"none\"\ntest-leaks = [\"a\"]");
        assert_eq!(
            kinds(&base, &with("test = \"none\"")),
            ["test-leaks-narrowed"]
        );
        assert!(
            kinds(
                "version = 1\n[rust]\ntest = \"none\"\ntest-leaks = [\"a\"]\n",
                "version = 1\n[rust]\ntest = \"none\"\n"
            )
            .is_empty()
        );
    }

    #[test]
    fn measuring_coverage_over_less_is_surfaced() {
        let with =
            |keys: &str| format!("version = 1\n[rust]\n[rust.coverage]\nlines = 80\n{keys}\n");
        let packages = |names: &[&str]| with(&format!("packages = {names:?}"));
        let ignored = |pattern: &str| with(&format!("ignore-filename-regex = \"{pattern}\""));
        let whole = "version = 1\n[rust]\ncoverage = 80\n".to_owned();
        let (a, both) = (packages(&["a"]), packages(&["a", "b"]));
        for (base, head) in [
            (&whole, &a),
            (&both, &a),
            // As many, but not the same ones.
            (&a, &packages(&["b"])),
            (&whole, &ignored("/vendor/")),
            (&ignored("/vendor/"), &ignored("/vendor/|/gen/")),
            // Whether this one matches less is not judged.
            (&ignored("/vendor/|/gen/"), &ignored("/vendor/")),
        ] {
            assert_eq!(kinds(base, head), ["coverage-narrowed"], "{base}\n{head}");
        }
        for (base, head) in [
            (&whole, &with("")),
            (&a, &whole),
            (&a, &both),
            (&both, &packages(&["b", "a"])),
            (&ignored("/vendor/"), &whole),
        ] {
            assert!(kinds(base, head).is_empty(), "{base}\n{head}");
        }
        assert!(
            kinds("version = 1\n[rust]\n", &a).is_empty(),
            "a new check checks more"
        );
        assert_eq!(
            kinds(&a, "version = 1\n[rust]\n"),
            ["check-disabled"],
            "a check that is gone is not also narrowed"
        );
        let narrow = with("packages = [\"a\"]\nignore-filename-regex = \"/vendor/\"");
        assert_eq!(
            details(&both, &narrow)
                .into_iter()
                .map(|d| d.1)
                .collect::<Vec<_>>(),
            [
                "`rust.coverage.packages` is `[\"a\", \"b\"]` on the merge base and `[\"a\"]` here",
                "`rust.coverage.ignore-filename-regex` is unset on the merge base and \
                 `\"/vendor/\"` here",
            ]
        );
        assert_eq!(
            kinds(&a, &a.replace("80", "70")),
            ["check-changed"],
            "the threshold is compared as before"
        );
    }

    #[test]
    fn limiting_a_command_to_fewer_platforms_is_surfaced() {
        let with = |extra: &str| {
            format!(
                "version = 1\n[repo]\n[[repo.command]]\nname = \"swift\"\n\
                 command = [\"swift\", \"test\"]\n{extra}\n"
            )
        };
        let list = |platforms: &[&str]| with(&format!("platforms = {platforms:?}"));
        let every = with("");
        let mac = list(&["macos"]);
        let both = list(&["linux", "macos"]);
        let all = list(&["linux", "macos", "windows"]);
        for (base, head) in [
            (&every, &mac),
            (&every, &all),
            (&both, &mac),
            (&all, &both),
            // As many platforms, but not the same ones.
            (&mac, &list(&["linux"])),
            (&mac, &list(&["linux", "windows"])),
        ] {
            assert_eq!(kinds(base, head), ["platforms-narrowed"], "{base}\n{head}");
        }
        for (base, head) in [
            (&mac, &every),
            (&mac, &both),
            (&both, &list(&["macos", "linux", "macos"])),
        ] {
            assert!(kinds(base, head).is_empty(), "{base}\n{head}");
        }
        assert!(
            kinds("version = 1\n[repo]\n", &mac).is_empty(),
            "a new command checks more"
        );
        assert_eq!(
            details(&every, &mac)[0].1,
            "`repo.command.swift` runs on every platform on the merge base and only on macos here"
        );
        assert_eq!(
            details(&both, &mac)[0].1,
            "`repo.command.swift` runs on linux, macos on the merge base and only on macos here"
        );
    }

    #[test]
    fn a_command_that_loses_the_configured_flags_is_surfaced() {
        let with = |flags: &str, group: &str| {
            format!(
                "version = 1\n[rust]\n{flags}\n[repo]\n[[repo.command]]\nname = \"lean\"\n\
                 command = [\"cargo\", \"build\"]\ngroup = \"{group}\"\n"
            )
        };
        let deny = "rustflags = [\"-D\", \"warnings\"]";
        let allow = "rustflags = [\"-A\", \"unused\"]";
        let none = "rustflags = []";
        assert_eq!(
            details(&with(deny, "cargo"), &with(deny, "none")),
            [(
                "rustflags-changed".to_owned(),
                "`repo.command.lean` is given `[\"-D\", \"warnings\"]` from `rust.rustflags` \
                 on the merge base and nothing here"
                    .to_owned()
            )]
        );
        // Joining the group can loosen as well, by the rule for the key.
        for (flags, leaving, joining) in [(deny, 1, 0), (allow, 1, 1), (none, 1, 1), ("", 0, 0)] {
            let (inside, outside) = (with(flags, "cargo"), with(flags, "none"));
            assert_eq!(kinds(&inside, &outside).len(), leaving, "leaving: {flags}");
            assert_eq!(kinds(&outside, &inside).len(), joining, "joining: {flags}");
        }
        // Both the key and the command's own loss, where they differ.
        assert_eq!(
            kinds(&with(deny, "cargo"), &with(allow, "none")),
            ["rustflags-changed", "rustflags-changed"]
        );
        // The command loses what the key loses: one line says it.
        assert_eq!(
            kinds(&with(deny, "cargo"), &with("", "none")),
            ["rustflags-changed"]
        );
        // The key is new, so the command had no configured flags to lose.
        assert!(kinds(&with("", "cargo"), &with(deny, "none")).is_empty());
    }

    const TWO_JS_SCOPES: &str = "version = 1\n[js]\npackage-manager = \"bun\"\n\
                                 [[js.scope]]\npath = \"docs\"\n\
                                 [[js.scope]]\npath = \"ui\"\n";

    fn details(base: &str, head: &str) -> Vec<(String, String)> {
        compare(&Config::parse(base).unwrap(), &Config::parse(head).unwrap())
            .into_iter()
            .map(|w| (w.kind, w.detail))
            .collect()
    }

    #[test]
    fn turning_off_one_js_scopes_check_is_surfaced() {
        let head = format!("{TWO_JS_SCOPES}test = \"none\"\n");
        assert_eq!(
            details(TWO_JS_SCOPES, &head),
            [(
                "check-disabled".to_owned(),
                "`js.test@ui` runs on the merge base and not here".to_owned()
            )]
        );
    }

    #[test]
    fn changing_one_js_scopes_package_manager_is_surfaced() {
        let head = format!("{TWO_JS_SCOPES}package-manager = \"npm\"\n");
        let found = details(TWO_JS_SCOPES, &head);
        assert!(!found.is_empty());
        for (kind, detail) in &found {
            assert_eq!(kind, "check-changed", "{detail}");
            assert!(detail.contains("@ui`"), "{detail}");
        }
        assert!(
            found
                .iter()
                .any(|(_, d)| d.starts_with("`js.test@ui` runs differently")
                    && d.contains("bun run test")
                    && d.contains("npm run test")),
            "{found:?}"
        );
    }
}
