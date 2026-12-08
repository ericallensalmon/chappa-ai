//! The content security policy of the built app.
//!
//! A release build hashes the bundled inline scripts and styles into the
//! policy. A source list that holds a hash makes the browser ignore
//! `'unsafe-inline'`, and the UI adds `<style>` elements while it runs, so
//! with style hashing on, a release build comes up unstyled (a dev build
//! does not hash, so it looks fine). Style hashing is turned off; script
//! hashing must stay on and scripts must never be allowed inline.

use serde_json::Value;

const CONF: &str = include_str!("../tauri.conf.json");

/// Every reason the given app config breaks the rule above; empty = fine.
fn csp_problems(conf: &Value) -> Vec<String> {
    let mut problems = Vec::new();
    let security = &conf["app"]["security"];

    match security.get("dangerousDisableAssetCspModification") {
        Some(Value::Array(list)) if list.len() == 1 && list[0] == "style-src" => {}
        other => problems.push(format!(
            "the asset CSP exemption must be exactly [\"style-src\"], found {other:?}"
        )),
    }

    for key in ["csp", "devCsp"] {
        let Some(policy) = security.get(key).and_then(Value::as_str) else {
            problems.push(format!("{key} must be a policy string"));
            continue;
        };
        let script = policy
            .split(';')
            .map(str::trim)
            .find(|d| d.split_whitespace().next() == Some("script-src"));
        let Some(script) = script else {
            problems.push(format!("{key} has no script-src directive"));
            continue;
        };
        for source in script.split_whitespace().skip(1) {
            let lower = source.to_ascii_lowercase();
            if matches!(
                lower.as_str(),
                "'unsafe-inline'" | "'unsafe-eval'" | "'unsafe-hashes'" | "*" | "data:" | "blob:"
            ) {
                problems.push(format!("{key} script-src allows {source}"));
            }
        }
    }
    problems
}

#[test]
fn release_builds_leave_styles_unhashed_and_keep_scripts_strict() {
    let conf: Value = serde_json::from_str(CONF).expect("tauri.conf.json parses");
    assert_eq!(csp_problems(&conf), Vec::<String>::new());
}

#[test]
fn the_csp_check_rejects_inline_scripts_and_a_wider_exemption() {
    let good: Value = serde_json::from_str(CONF).unwrap();
    assert!(csp_problems(&good).is_empty());

    let mutate = |f: &dyn Fn(&mut Value)| {
        let mut conf = good.clone();
        f(&mut conf);
        csp_problems(&conf)
    };

    // The exemption is missing: release builds would hash styles again.
    let missing = mutate(&|c: &mut Value| {
        c["app"]["security"]
            .as_object_mut()
            .unwrap()
            .remove("dangerousDisableAssetCspModification");
    });
    assert_eq!(missing.len(), 1, "{missing:?}");

    // Exempting scripts too, or everything, drops the script hashes.
    for wider in [
        serde_json::json!(["style-src", "script-src"]),
        serde_json::json!(["script-src"]),
        serde_json::json!(true),
    ] {
        let problems = mutate(&|c: &mut Value| {
            c["app"]["security"]["dangerousDisableAssetCspModification"] = wider.clone();
        });
        assert_eq!(problems.len(), 1, "{wider}: {problems:?}");
    }

    // Inline or eval'd scripts allowed, in either policy.
    for key in ["csp", "devCsp"] {
        for source in ["'unsafe-inline'", "'UNSAFE-EVAL'"] {
            let problems = mutate(&|c: &mut Value| {
                let policy = c["app"]["security"][key]
                    .as_str()
                    .unwrap()
                    .replace("script-src 'self'", &format!("script-src 'self' {source}"));
                c["app"]["security"][key] = Value::String(policy);
            });
            assert_eq!(problems.len(), 1, "{key} {source}: {problems:?}");
        }
    }

    // A policy without its own script-src is not accepted either.
    let no_script = mutate(&|c: &mut Value| {
        let policy = c["app"]["security"]["csp"]
            .as_str()
            .unwrap()
            .replace("script-src 'self'; ", "");
        c["app"]["security"]["csp"] = Value::String(policy);
    });
    assert_eq!(no_script.len(), 1, "{no_script:?}");
}
