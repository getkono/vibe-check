//! Configuration changes that weaken checking, relative to the merge base.
//!
//! The configuration is read from the pull request's own head, so a pull
//! request can turn its own checks off. That is allowed — it is how a
//! repository changes its mind — but it is never silent: every check disabled,
//! waiver added, baseline widened, ecosystem ignored or host variable passed
//! through (`[env]`) is listed in the report.

use std::collections::BTreeSet;

use crate::catalogue::{self, CheckDef};
use crate::config::Config;
use crate::result::Weakening;

fn weakening(kind: &str, detail: String) -> Weakening {
    Weakening {
        kind: kind.to_owned(),
        detail,
    }
}

/// Compare the merge base's configuration with the head's.
#[must_use]
pub fn compare(base: &Config, head: &Config) -> Vec<Weakening> {
    let mut out = Vec::new();

    let ids = |config: &Config| -> BTreeSet<String> {
        catalogue::build(config)
            .iter()
            .map(CheckDef::instance_id)
            .collect()
    };
    for removed in ids(base).difference(&ids(head)) {
        out.push(weakening(
            "check-disabled",
            format!("`{removed}` runs on the merge base and not here"),
        ));
    }

    let base_defs = catalogue::build(base);
    let head_defs = catalogue::build(head);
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
