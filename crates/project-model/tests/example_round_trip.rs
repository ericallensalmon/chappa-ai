//! The project files in this repository read, write and read back to the
//! same model: a write-back of a real file changes nothing it says.

use std::path::{Path, PathBuf};

use project_model::yml::ProjectYml;

fn project_files() -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut out = vec![root.join("chappa.yml")];
    let examples = root.join("desktop/stack/examples");
    for e in std::fs::read_dir(&examples).unwrap().flatten() {
        let p = e.path().join("chappa.yml");
        if p.is_file() {
            out.push(p);
        }
    }
    out.sort();
    out
}

#[test]
fn every_project_file_in_the_repository_round_trips() {
    let files = project_files();
    assert!(files.len() >= 3, "{files:?}");
    for path in files {
        let text = std::fs::read_to_string(&path).unwrap();
        let model = ProjectYml::parse(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let written = model.to_yaml_string().unwrap();
        let back = ProjectYml::parse(&written)
            .unwrap_or_else(|e| panic!("{} as written: {e}\n{written}", path.display()));
        assert_eq!(back, model, "{}", path.display());
        // Writing again is stable.
        assert_eq!(
            back.to_yaml_string().unwrap(),
            written,
            "{}",
            path.display()
        );
        // The stack document in the file reads the same before and after.
        let before =
            stack_core::definition::StacksDocument::parse_from_project_file(&text).unwrap();
        let after =
            stack_core::definition::StacksDocument::parse_from_project_file(&written).unwrap();
        assert_eq!(before, after, "{}", path.display());
    }
}
