//! Stack jobs under real rootless podman: the source is read-only, `none`
//! really has no network, the caps are on the container, a step past its
//! limit is stopped with its container, and results come back as plain
//! files. Linux CI runs these (`CHAPPA_TEST_PODMAN=1`); elsewhere they skip.

#![cfg(target_os = "linux")]

use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use contain::engine::{Cli, Engine as _};
use contain::job::{plan, Engine, JobSpec, Network, Os, Step};
use contain::jobrun::{self, Collect, Pile, Status};
use contain::plan::{HostOs, Keep};

const IMAGE: &str = "docker.io/library/alpine:3.20";

fn enabled() -> bool {
    if std::env::var("CHAPPA_TEST_PODMAN").as_deref() != Ok("1") {
        eprintln!("skipped: CHAPPA_TEST_PODMAN is not 1");
        return false;
    }
    true
}

/// A fresh `[a-z0-9]` id per job, so parallel tests never share names.
fn id() -> String {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .subsec_nanos();
    format!(
        "t{:x}{:x}{}",
        std::process::id(),
        nanos,
        N.fetch_add(1, Ordering::SeqCst)
    )
}

fn spec(id: &str, image_id: &str, steps: Vec<Step>, network: Network) -> JobSpec {
    JobSpec {
        id: id.to_owned(),
        cache_key: format!("test-{id}"),
        engine: Engine::Podman,
        os: Os::Linux,
        host: HostOs::Unix,
        machine: false,
        image: image_id.to_owned(),
        steps,
        source_at: "/src".into(),
        workdir: "/src".into(),
        output_at: "/out".into(),
        caches: Vec::new(),
        mounts: Vec::new(),
        allowed_mounts: Vec::new(),
        keep: vec![Keep::Home(
            std::env::var("HOME").unwrap_or("/root".into()).into(),
        )],
        memory_mb: 256,
        cpus: 0.5,
        pids_limit: 4096,
        network,
        gateway: None,
        app_mounts: Vec::new(),
        env: vec![("CI".into(), "1".into())],
    }
}

fn sh(line: &str, timeout_secs: u64) -> Step {
    Step {
        argv: vec!["/bin/sh".into(), "-c".into(), line.into()],
        timeout_secs,
    }
}

fn snapshot(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("snapshot.tar");
    let f = std::fs::File::create(&path).unwrap();
    let mut w = contain::tarball::Writer::new(f);
    w.file("a.txt", false, b"from the snapshot\n").unwrap();
    w.file("tools/run.sh", true, b"#!/bin/sh\necho ran\n")
        .unwrap();
    w.finish().unwrap();
    path
}

fn image_id(cli: &Cli) -> String {
    let mut log = Vec::new();
    jobrun::resolve_image(cli, Engine::Podman, IMAGE, &mut log)
        .expect("the test image resolves")
        .id
}

fn classify(p: &str) -> Option<Pile> {
    if p.starts_with("test/") {
        Some(Pile::Reports)
    } else if p.starts_with("bin/") {
        Some(Pile::Artifacts)
    } else {
        None
    }
}

fn leftovers(cli: &Cli, id: &str) -> (String, String) {
    let filter = format!("label=chappa.job={id}");
    let c = cli
        .run(&[
            "ps".into(),
            "-a".into(),
            "-q".into(),
            "--filter".into(),
            filter.clone(),
        ])
        .unwrap();
    let v = cli
        .run(&[
            "volume".into(),
            "ls".into(),
            "-q".into(),
            "--filter".into(),
            filter,
        ])
        .unwrap();
    (c, v)
}

/// The job sees its snapshot read-only, writes its output, has no network
/// interface but the loopback under `none`, and gets back only the picked
/// plain files; nothing of it stays behind.
#[test]
fn a_linux_job_runs_from_its_snapshot_read_only_without_a_network_and_brings_results_back() {
    if !enabled() {
        return;
    }
    let cli = Cli::new("podman");
    let image = image_id(&cli);
    let dir = tempfile::tempdir().unwrap();
    let snap = snapshot(dir.path());
    let script = "mkdir -p /out/test /out/bin; cat /src/a.txt > /out/test/r.trx; \
         if touch /src/x 2>/dev/null; then echo yes > /out/bin/WRITABLE; fi; \
         /src/tools/run.sh > /out/bin/ran; ls /sys/class/net > /out/bin/net; \
         if wget -q -T 3 -O /dev/null http://1.1.1.1/ 2>/dev/null; then echo yes > /out/bin/ONLINE; fi; \
         ln -s /etc/passwd /out/bin/evil; echo $CI > /out/bin/ci";
    let run = |network: Network| {
        let id = id();
        let p = plan(&spec(&id, &image, vec![sh(script, 120)], network)).unwrap();
        let dest = dir.path().join(&id);
        let log = dir.path().join(format!("{id}.log"));
        let out = jobrun::run(
            &cli,
            &p,
            &snap,
            &log,
            &AtomicBool::new(false),
            &Collect {
                classify: &classify,
                reports_max: 1 << 20,
                artifacts_max: 1 << 20,
                dest: dest.clone(),
            },
        );
        let log_text = std::fs::read_to_string(&log).unwrap_or_default();
        (id, out, dest, log_text)
    };
    let (id, out, dest, log) = run(Network::None);
    assert_eq!(out.status, Status::Done, "{out:?}\n{log}");
    let read = |p: &str| std::fs::read_to_string(dest.join(p)).unwrap_or_default();
    assert_eq!(read("reports/test/r.trx"), "from the snapshot\n");
    assert_eq!(read("artifacts/bin/ran"), "ran\n");
    assert_eq!(read("artifacts/bin/ci"), "1\n");
    assert!(
        !dest.join("artifacts/bin/WRITABLE").exists(),
        "the source was writable"
    );
    assert_eq!(
        read("artifacts/bin/net").trim(),
        "lo",
        "network none has an interface"
    );
    assert!(
        !dest.join("artifacts/bin/ONLINE").exists(),
        "network none reached out"
    );
    assert!(!dest.join("artifacts/bin/evil").exists());
    assert!(out
        .collected
        .notes
        .iter()
        .any(|n| n.starts_with("bin/evil")));
    assert_eq!(leftovers(&cli, &id), (String::new(), String::new()));
    // Negative control: the same job on an internal network has an
    // interface beside the loopback (so the check above can fail).
    let (_, out2, dest2, log2) = run(Network::Internal);
    assert_eq!(out2.status, Status::Done, "{log2}");
    let net = std::fs::read_to_string(dest2.join("artifacts/bin/net")).unwrap();
    assert_ne!(net.trim(), "lo", "{net}");
    assert!(
        !dest2.join("artifacts/bin/ONLINE").exists(),
        "an internal network reached out"
    );
}

/// A step that runs past its limit is stopped with its container; the
/// steps after it never run.
#[test]
fn a_step_past_its_limit_is_stopped_with_its_container() {
    if !enabled() {
        return;
    }
    let cli = Cli::new("podman");
    let image = image_id(&cli);
    let dir = tempfile::tempdir().unwrap();
    let snap = snapshot(dir.path());
    let id = id();
    let p = plan(&spec(
        &id,
        &image,
        vec![
            sh("sleep 300", 3),
            sh("mkdir -p /out/bin; echo no > /out/bin/after", 30),
        ],
        Network::None,
    ))
    .unwrap();
    let started = Instant::now();
    let out = jobrun::run(
        &cli,
        &p,
        &snap,
        &dir.path().join("log"),
        &AtomicBool::new(false),
        &Collect {
            classify: &classify,
            reports_max: 1 << 20,
            artifacts_max: 1 << 20,
            dest: dir.path().join("dest"),
        },
    );
    assert_eq!(out.status, Status::TimedOut, "{out:?}");
    assert!(out.steps[0].timed_out);
    assert_eq!(out.steps.len(), 1, "the next step ran");
    assert!(
        started.elapsed() < Duration::from_secs(60),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(leftovers(&cli, &id), (String::new(), String::new()));
}

/// The caps are on the running container, as the engine reports them.
#[test]
fn a_job_container_carries_its_caps_and_a_read_only_source() {
    if !enabled() {
        return;
    }
    let cli = Cli::new("podman");
    let image = image_id(&cli);
    let dir = tempfile::tempdir().unwrap();
    let snap = snapshot(dir.path());
    let id = id();
    let p = plan(&spec(&id, &image, vec![sh("sleep 8", 60)], Network::None)).unwrap();
    let name = p.steps[0].name.clone();
    let watcher = {
        let name = name.clone();
        std::thread::spawn(move || {
            let cli = Cli::new("podman");
            let deadline = Instant::now() + Duration::from_secs(60);
            while Instant::now() < deadline {
                if let Ok(out) = cli.run(&[
                    "inspect".into(),
                    "--format".into(),
                    "{{.HostConfig.Memory}} {{.HostConfig.NanoCpus}} {{.HostConfig.PidsLimit}} {{.HostConfig.NetworkMode}} {{range .Mounts}}{{.Destination}}={{.RW}};{{end}}".into(),
                    name.clone(),
                ]) {
                    return out;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            String::new()
        })
    };
    let out = jobrun::run(
        &cli,
        &p,
        &snap,
        &dir.path().join("log"),
        &AtomicBool::new(false),
        &Collect {
            classify: &classify,
            reports_max: 1,
            artifacts_max: 1,
            dest: dir.path().join("dest"),
        },
    );
    assert_eq!(out.status, Status::Done, "{out:?}");
    let seen = watcher.join().unwrap();
    let words: Vec<&str> = seen.split_whitespace().collect();
    assert_eq!(words.first().copied(), Some("268435456"), "{seen}");
    assert_eq!(words.get(1).copied(), Some("500000000"), "{seen}");
    assert_eq!(words.get(2).copied(), Some("4096"), "{seen}");
    assert_eq!(words.get(3).copied(), Some("none"), "{seen}");
    assert!(seen.contains("/src=false"), "{seen}");
    assert!(seen.contains("/out=true"), "{seen}");
}

/// The static gateway program CI builds (`CHAPPA_TEST_STATIC_BIN`). A run
/// with real podman needs it: the gateway container has no C library to
/// match a dynamic build.
fn gateway_bin() -> std::path::PathBuf {
    let dir = std::env::var_os("CHAPPA_TEST_STATIC_BIN")
        .expect("CHAPPA_TEST_STATIC_BIN names the folder of the static gateway build");
    let bin = std::path::PathBuf::from(dir).join("chappa-gateway");
    assert!(bin.is_file(), "no gateway program at {}", bin.display());
    bin
}

/// A loopback server answering every connection with `hello <name>`.
fn hello(name: &'static str) -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for c in l.incoming() {
            let Ok(mut c) = c else { continue };
            let _ = std::io::Write::write_all(&mut c, format!("hello {name}\n").as_bytes());
        }
    });
    port
}

fn names(cli: &Cli, what: &[&str], filter: &str) -> String {
    let mut args: Vec<String> = what.iter().map(|s| (*s).to_owned()).collect();
    args.push("--filter".into());
    args.push(filter.to_owned());
    cli.run(&args).unwrap_or_default()
}

/// A `registries` job reaches out only through its gateway: a host on the
/// list through the proxy, never one off it, the app's own feed port, and
/// nothing directly. The gateway, its networks and the job's volumes go
/// with the job.
#[test]
fn a_registries_job_reaches_only_listed_hosts_through_its_gateway() {
    if !enabled() {
        return;
    }
    use contain::host::{GatewayHost, HostConfig};
    use contain::job::{JobGateway, JobLink};
    let cli = Cli::new("podman");
    let image = image_id(&cli);
    let bin = gateway_bin();
    let dir = tempfile::tempdir().unwrap();
    let snap = snapshot(dir.path());
    let registry = hello("registry");
    let other = hello("other");
    let mut cfg = HostConfig::new(
        dir.path().join("gw"),
        vec!["registry.test".into()],
        Default::default(),
    );
    cfg.resolve = std::sync::Arc::new(move |host: &str, _| {
        let port = match host {
            "registry.test" => registry,
            "other.test" => other,
            _ => return Err(std::io::Error::other("unknown")),
        };
        Ok(vec![std::net::SocketAddr::from(([127, 0, 0, 1], port))])
    });
    cfg.allow_private_egress = true;
    cfg.egress_ports = vec![registry, other];
    cfg.services.insert(
        contain::feeds::FEED_PORT,
        std::sync::Arc::new(|conn: &mut dyn contain::host::Conn| {
            let mut head = Vec::new();
            let mut b = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") && conn.read(&mut b)? == 1 {
                head.push(b[0]);
            }
            conn.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\nfeed ok\n",
            )?;
            Ok(String::from_utf8_lossy(&head)
                .lines()
                .next()
                .unwrap_or("")
                .to_owned())
        }),
    );
    let host = GatewayHost::start(cfg).unwrap();
    let id = id();
    let script = "mkdir -p /out/bin; env | grep -i _proxy > /out/bin/proxyenv; \
        (printf 'CONNECT registry.test:%s HTTP/1.1\\r\\n\\r\\n' $REG; sleep 2) | nc -w 3 chappa-gateway 3128 > /out/bin/registry 2>&1; \
        (printf 'CONNECT other.test:%s HTTP/1.1\\r\\n\\r\\n' $OTHER; sleep 2) | nc -w 3 chappa-gateway 3128 > /out/bin/other 2>&1; \
        wget -Y off -q -T 10 -O /out/bin/feed http://chappa-gateway:3129/corp/x; \
        if wget -Y off -q -T 3 -O /dev/null http://1.1.1.1/ 2>/dev/null; then echo yes > /out/bin/ONLINE; fi";
    let mut s = spec(&id, &image, vec![sh(script, 120)], Network::Gateway);
    s.env.push(("REG".into(), registry.to_string()));
    s.env.push(("OTHER".into(), other.to_string()));
    s.gateway = Some(JobGateway {
        image: IMAGE.into(),
        bin,
        link: JobLink::Socket(dir.path().join("gw")),
        stack: false,
        stack_host: None,
    });
    let p = plan(&s).unwrap();
    let dest = dir.path().join("dest");
    let log = dir.path().join("log");
    let out = jobrun::run(
        &cli,
        &p,
        &snap,
        &log,
        &AtomicBool::new(false),
        &Collect {
            classify: &classify,
            reports_max: 1 << 20,
            artifacts_max: 1 << 20,
            dest: dest.clone(),
        },
    );
    let log_text = std::fs::read_to_string(&log).unwrap_or_default();
    assert_eq!(out.status, Status::Done, "{out:?}\n{log_text}");
    let read = |p: &str| std::fs::read_to_string(dest.join(p)).unwrap_or_default();
    let reached = read("artifacts/bin/registry");
    assert!(reached.contains("200 Connection established"), "{reached}");
    assert!(reached.contains("hello registry"), "{reached}");
    let refused = read("artifacts/bin/other");
    assert!(refused.contains("403"), "{refused}");
    assert!(!refused.contains("hello other"), "{refused}");
    assert_eq!(read("artifacts/bin/feed"), "feed ok\n");
    assert!(
        read("artifacts/bin/proxyenv").contains("HTTPS_PROXY=http://chappa-gateway:3128"),
        "{}",
        read("artifacts/bin/proxyenv")
    );
    assert!(
        !dest.join("artifacts/bin/ONLINE").exists(),
        "the job reached out past its gateway"
    );
    assert!(
        host.reached()
            .iter()
            .any(|(h, _)| *h == format!("registry.test:{registry}")),
        "{:?}",
        host.reached()
    );
    assert!(!host
        .reached()
        .iter()
        .any(|(h, _)| h.starts_with("other.test")));
    assert!(host.refusals().iter().any(|r| r.contains("other.test")));
    assert!(host.served().iter().any(|l| l.contains("GET /corp/x")));
    let filter = format!("label=chappa.job={id}");
    assert_eq!(names(&cli, &["ps", "-a", "-q"], &filter), "");
    assert_eq!(names(&cli, &["volume", "ls", "-q"], &filter), "");
    assert_eq!(
        names(&cli, &["network", "ls", "--format", "{{.Name}}"], &filter),
        ""
    );
}

/// After a crash, the sweep removes the containers, volumes and networks
/// that carry a job's label, and nothing else: not a cache, not a live
/// job's, not an unlabelled object even with a job's name.
#[test]
fn a_crash_sweep_removes_only_labelled_job_leftovers() {
    if !enabled() {
        return;
    }
    let cli = Cli::new("podman");
    let image = image_id(&cli);
    let id = id();
    let live = format!("{id}l");
    let run = |args: &[&str]| {
        cli.run(&args.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>())
            .unwrap()
    };
    let label = format!("chappa.job={id}");
    run(&[
        "volume",
        "create",
        "--label",
        &label,
        &format!("chappa-job-{id}-src"),
    ]);
    run(&[
        "network",
        "create",
        "--internal",
        "--label",
        &label,
        &format!("chappa-job-{id}"),
    ]);
    run(&[
        "create",
        "--label",
        &label,
        "--name",
        &format!("chappa-job-{id}-1"),
        &image,
        "true",
    ]);
    let live_label = format!("chappa.job={live}");
    run(&[
        "volume",
        "create",
        "--label",
        &live_label,
        &format!("chappa-job-{live}-src"),
    ]);
    let cache = format!("chappa-job-{id}c-cache");
    run(&[
        "volume",
        "create",
        "--label",
        "chappa.job-cache=test",
        &cache,
    ]);
    let unlabelled = format!("chappa-job-{id}u-src");
    run(&["volume", "create", &unlabelled]);
    let unlabelled_c = format!("chappa-job-{id}u-1");
    run(&["create", "--name", &unlabelled_c, &image, "true"]);

    let mine = id.clone();
    let keep_live = live.clone();
    let removed = jobrun::sweep(&cli, Engine::Podman, &|job| {
        !job.starts_with(&mine) || job == keep_live
    });
    for gone in [
        format!("chappa-job-{id}-src"),
        format!("chappa-job-{id}"),
        format!("chappa-job-{id}-1"),
    ] {
        assert!(removed.contains(&gone), "{gone} not removed: {removed:?}");
    }
    let vols = run(&["volume", "ls", "-q"]);
    let ctrs = run(&["ps", "-a", "--format", "{{.Names}}"]);
    let nets = run(&["network", "ls", "--format", "{{.Name}}"]);
    assert!(!vols.lines().any(|l| l == format!("chappa-job-{id}-src")));
    assert!(!nets.lines().any(|l| l == format!("chappa-job-{id}")));
    assert!(!ctrs.lines().any(|l| l == format!("chappa-job-{id}-1")));
    // Kept: a live job's, a cache, and whatever carries no job label.
    assert!(vols.lines().any(|l| l == format!("chappa-job-{live}-src")));
    assert!(vols.lines().any(|l| l == cache));
    assert!(vols.lines().any(|l| l == unlabelled));
    assert!(ctrs.lines().any(|l| l == unlabelled_c));
    run(&["rm", "-f", &unlabelled_c]);
    for v in [format!("chappa-job-{live}-src"), cache, unlabelled] {
        run(&["volume", "rm", "-f", &v]);
    }
}
