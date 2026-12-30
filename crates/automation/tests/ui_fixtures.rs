//! The diagram's test fixtures are the canonical bytes of the sample
//! definitions, so the UI reads exactly what this crate writes. A change to
//! the canonical form or to a sample fails here until the fixtures are
//! written again.

use automation::canonical::canonical_bytes;
use automation::parse::parse_file;

const SAMPLES: [&str; 3] = ["item-to-pr", "review-queue", "my-pr-feedback"];

/// Set to write the fixtures instead of checking them.
const WRITE_VAR: &str = "AUTOMATION_WRITE_UI_FIXTURES";

#[test]
fn the_ui_fixtures_are_the_canonical_bytes_of_the_samples() {
    let root = env!("CARGO_MANIFEST_DIR");
    let write = std::env::var_os(WRITE_VAR).is_some();
    let mut stale = Vec::new();
    for name in SAMPLES {
        let text = std::fs::read_to_string(format!("{root}/tests/samples/{name}.yml")).unwrap();
        let file = parse_file(&text).unwrap_or_else(|e| panic!("{name}: {e}"));
        let a = file
            .automations
            .get(name)
            .unwrap_or_else(|| panic!("sample {name} must define the automation `{name}`"));
        let bytes = canonical_bytes(a);
        let path = format!("{root}/../../desktop/ui/src/automation/fixtures/{name}.json");
        if write {
            std::fs::write(&path, &bytes).unwrap();
            continue;
        }
        if std::fs::read(&path).ok().as_deref() != Some(&bytes[..]) {
            stale.push(format!(
                "{name}.json should be:\n{}",
                String::from_utf8_lossy(&bytes)
            ));
        }
    }
    assert!(
        stale.is_empty(),
        "the diagram's fixtures under desktop/ui/src/automation/fixtures/ no longer match the \
         canonical bytes of the samples; write them again with\n  \
         {WRITE_VAR}=1 cargo test -p automation --test ui_fixtures\n\n{}",
        stale.join("\n\n")
    );
}
