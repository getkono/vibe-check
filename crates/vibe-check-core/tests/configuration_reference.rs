//! `docs/configuration.md` documents every key of `vibe-check.toml`.
//!
//! The reference is hand-written so that it reads well, which means it drifts
//! the moment a key is added to `config.rs` and not to the page. This test walks
//! the JSON Schema that `vibe-check schema` prints and requires, for every key,
//! a table row that starts with the key's dotted path in backticks
//! (`` | `rust.test` | ``), and, for a key that takes a fixed set of options,
//! every option quoted in that same row (`` `"nextest"` ``).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use serde_json::Value;
use vibe_check_core::config::Config;

const REFERENCE: &str = include_str!("../../../docs/configuration.md");

/// Follow `$ref`, and step through `Option` (`anyOf` with `null`) and list
/// (`items`) wrappers, to the schema that says what a value is.
fn resolve<'a>(root: &'a Value, node: &'a Value) -> Vec<&'a Value> {
    if let Some(Value::String(r)) = node.get("$ref") {
        let name = r.strip_prefix("#/$defs/").expect("a local $ref");
        return resolve(root, &root["$defs"][name]);
    }
    if let Some(Value::Array(variants)) = node.get("anyOf") {
        return variants
            .iter()
            .filter(|v| v.get("type") != Some(&Value::String("null".into())))
            .flat_map(|v| resolve(root, v))
            .collect();
    }
    if let Some(items) = node.get("items") {
        return resolve(root, items);
    }
    vec![node]
}

/// The string options an enumerated value accepts; empty for anything else.
fn options(root: &Value, node: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for schema in resolve(root, node) {
        if let Some(Value::Array(variants)) = schema.get("oneOf") {
            out.extend(
                variants
                    .iter()
                    .filter_map(|v| v.get("const").and_then(Value::as_str))
                    .map(str::to_owned),
            );
        }
        if let Some(Value::Array(values)) = schema.get("enum") {
            out.extend(values.iter().filter_map(Value::as_str).map(str::to_owned));
        }
    }
    out
}

/// Every key as a dotted path, with its options.
fn keys(root: &Value, node: &Value, prefix: &str, out: &mut Vec<(String, Vec<String>)>) {
    for schema in resolve(root, node) {
        let Some(Value::Object(properties)) = schema.get("properties") else {
            continue;
        };
        for (name, child) in properties {
            let path = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}.{name}")
            };
            out.push((path.clone(), options(root, child)));
            keys(root, child, &path, out);
        }
    }
}

fn row<'a>(key: &str) -> Option<&'a str> {
    let start = format!("| `{key}` |");
    REFERENCE.lines().find(|line| line.starts_with(&start))
}

#[test]
fn every_schema_key_and_option_is_in_the_reference() {
    let schema: Value = serde_json::from_str(&Config::json_schema()).unwrap();
    let mut found = Vec::new();
    keys(&schema, &schema, "", &mut found);
    assert!(
        found.len() > 40,
        "the schema walk found only {} keys; it has stopped descending",
        found.len()
    );

    let mut missing = Vec::new();
    for (key, options) in &found {
        let Some(line) = row(key) else {
            missing.push(format!("no row for `{key}`"));
            continue;
        };
        for option in options {
            if !line.contains(&format!("`\"{option}\"`")) {
                missing.push(format!("the `{key}` row does not list `\"{option}\"`"));
            }
        }
    }
    assert!(
        missing.is_empty(),
        "docs/configuration.md is behind the schema:\n{}",
        missing.join("\n")
    );
}

#[test]
fn the_walk_sees_nested_keys_and_options() {
    let schema: Value = serde_json::from_str(&Config::json_schema()).unwrap();
    let mut found = Vec::new();
    keys(&schema, &schema, "", &mut found);
    let get = |key: &str| {
        found
            .iter()
            .find(|(k, _)| k == key)
            .unwrap_or_else(|| panic!("the walk did not reach `{key}`"))
    };
    assert_eq!(get("rust.test").1, ["nextest", "cargo", "none"]);
    assert_eq!(get("repo.actions").1, ["actionlint", "zizmor"]);
    assert!(get("waive.until").1.is_empty());
    get("go.scope.path");
    assert_eq!(get("js.scope.package-manager").1, ["bun", "pnpm", "npm"]);
    assert_eq!(get("js.scope.test").1, ["script", "none"]);
    get("repo.freshness.command");
    assert_eq!(get("repo.command.group").1, ["none", "cargo"]);
    assert_eq!(get("repo.command.order").1, ["first"]);
}

#[test]
fn every_row_names_a_real_key() {
    let schema: Value = serde_json::from_str(&Config::json_schema()).unwrap();
    let mut found = Vec::new();
    keys(&schema, &schema, "", &mut found);
    let known: Vec<&str> = found.iter().map(|(k, _)| k.as_str()).collect();
    // Rows of the key tables start with a backticked key; other tables on the
    // page do not.
    let stale: Vec<&str> = REFERENCE
        .lines()
        .filter_map(|line| line.strip_prefix("| `")?.split_once("` |"))
        .map(|(key, _)| key)
        .filter(|key| !known.contains(key))
        .collect();
    assert!(
        stale.is_empty(),
        "docs/configuration.md documents keys the schema does not have: {stale:?}"
    );
}
