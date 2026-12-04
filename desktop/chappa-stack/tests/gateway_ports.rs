//! The ports the app's gateways may forward for an instance: those of its
//! running components, named with the instance, and current when asked for
//! (a stopped component's port is gone within a second, not at the next
//! Environment build).

mod common;

use std::time::{Duration, Instant};

use chappa_stack::procs::{ProcessEntry, ProcessTable};
use chappa_stack::server::DefinitionPin;
use common::*;
use stack_core::cli::FakeCli;
use stack_core::probe::FakeHttp;

const YML: &str = r#"name: live
processes:
  web-dev:
    command: [npm, run, dev]
stacks:
  env:
    slots: { count: 2, portBase: 15000, portStride: 50 }
    hostname: dev.example.test
    components:
      web:
        driver: process
        command: web-dev
        modes: { dev: { repo: ../web } }
        outputs: { url: "http://{hostname}:{port:web}" }
"#;

fn ports_of(v: &serde_json::Value) -> Vec<u64> {
    v["ports"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_u64().unwrap())
        .collect()
}

#[test]
fn a_stopped_components_port_leaves_the_gateway_list_at_once() {
    let p = Project::with(YML, &[]);
    let f = fakes(FakeCli::default(), FakeHttp::default());
    let mut table = ProcessTable::default();
    table.processes.insert(
        "web".into(),
        ProcessEntry {
            id: FakeProcs::id(4321),
            argv: vec!["npm".into(), "run".into(), "dev".into()],
            cwd: p.dir.join("../web"),
            log: chappa_stack::procs::log_path(&p.work(), "env-0", "web"),
            started_utc: "2026-11-13T11:00:00Z".into(),
            stopped_utc: None,
        },
    );
    table.save(&p.work(), "env-0").unwrap();
    f.procs.set_alive(4321);
    let src = source(f.world.clone(), &p.dir);

    let (status, v) = get(&src, "/api/gateway-ports");
    assert_eq!(status, 200, "{v}");
    assert_eq!(v["instance"], "env-0", "{v}");
    let running = ports_of(&v);
    assert_eq!(running, [15000], "{v}");

    // The process ends; nobody builds the Environment.
    f.procs.kill(4321);
    let start = Instant::now();
    let gone = loop {
        let (_, v) = get(&src, "/api/gateway-ports");
        if ports_of(&v).is_empty() {
            break start.elapsed();
        }
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "the port stayed listed: {v}"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(gone < Duration::from_secs(1), "{gone:?}");

    // An untrusted definition lists nothing, running or not.
    f.procs.set_alive(4321);
    src.set_definition_pin(DefinitionPin::Nothing);
    std::thread::sleep(Duration::from_millis(800));
    let (_, v) = get(&src, "/api/gateway-ports");
    assert!(ports_of(&v).is_empty(), "{v}");
}
