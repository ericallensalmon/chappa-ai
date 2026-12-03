//! A trust record holds only a hash. How the prompts show what a trust
//! covers may change; the hash must not, or every record already given
//! would stop counting and ask again. These pin the hashes of fixed content:
//! a project file with an auto-start script and a stack runner whose
//! definition runs scripts on its own and on a click, and a source manifest
//! with views, links, folders, item actions and issue keys.

use std::path::Path;

use app_lib::sources::manifest::{parse_manifest, trust_hash};
use app_lib::sources::source_trust_hash;
use app_lib::stack_trust::trust_hash_on_disk;
use serde_json::json;

fn write(root: &Path, rel: &str, text: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

const PROJECT: &str = "processes:
  web:
    command: [node, scripts/serve.mjs, --port, \"3000\"]
    env: { MODE: dev }
  stack:
    command: [chappa-stack, serve]
    source: {}
    auto_start: false
  lint:
    command: npm run lint
    auto_start: false
stacks:
  app:
    components:
      api:
        driver: script
        up: [node, scripts/up.js, \"{slot}\"]
        status: [node, scripts/status.js]
";

#[test]
fn a_project_files_trust_hash_is_the_one_its_records_hold() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    write(root, "chappa.yml", PROJECT);
    write(root, "scripts/serve.mjs", "console.log('serve')\n");
    write(root, "scripts/up.js", "console.log('up')\n");
    write(root, "scripts/status.js", "console.log('status')\n");
    assert_eq!(
        trust_hash_on_disk(root).unwrap(),
        "d9f15102a9d260eb8657e8a06788836cf32bfab1bffc3d78871666c63167ffae",
        "the project trust hash moved: every trusted project would ask again"
    );
}

#[test]
fn a_plain_project_files_trust_hash_is_its_content_hash() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    write(
        root,
        "chappa.yml",
        "processes:\n  lint:\n    command: npm run lint\n    auto_start: false\n",
    );
    assert_eq!(
        trust_hash_on_disk(root).unwrap(),
        project_model::hash::file_content_hash(&root.join("chappa.yml")).unwrap()
    );
}

#[test]
fn a_source_manifests_trust_hash_is_the_one_its_records_hold() {
    let value = json!({
        "contract": 1,
        "source": {"id": "tracker", "label": "Tracker", "version": "1.2.0"},
        "linkHosts": ["tracker.example", "localhost:*"],
        "roots": ["/srv/worktrees"],
        "views": {
            "work": {"list": "/work", "pollSeconds": 60},
            "prs": {"list": "/prs"}
        },
        "actions": "/actions",
        "itemActions": [{
            "kind": "endpoint", "id": "later", "label": "Review later", "mutates": false,
            "on": {"view": "prs", "sources": "*"}
        }],
        "issueKeys": {"pattern": "[A-Z]{2,5}-\\d{1,6}", "url": "https://tracker.example/browse/{key}"}
    });
    let manifest = parse_manifest(&value).unwrap();
    let hash = trust_hash(&manifest);
    assert_eq!(
        hash, "170ea2d6760a367a41c4dcb4f11e4d353ac7f75fdbc6aa1bfa3bc3c99c9e25e0",
        "the source trust hash moved: every trusted source would ask again"
    );
    // Nothing known about what it runs: the manifest's hash alone.
    assert_eq!(source_trust_hash(&hash, None), hash);
}
