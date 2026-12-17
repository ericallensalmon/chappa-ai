//! How fast a contained agent's worktree is under each place it can live,
//! measured, not assumed:
//!
//! - **host**: the worktree is a host folder bind-mounted into the
//!   container (what contained agents get today). On a Linux host that is a
//!   plain bind mount; where podman runs in a machine VM (Windows), the
//!   folder is reached through the VM's drive share (`/mnt/c/...`);
//! - **volume**: the worktree lives in a podman volume inside the engine,
//!   filled once from the host (`podman volume import`), its changes read
//!   back by a short helper container (`git diff --binary`), never by
//!   mounting the volume on the host.
//!
//! The same workloads run in both: a walk that stats every file, a read of
//! every byte, writing and removing many small files, `git add`/`commit`,
//! `git status` (what an agent's tools and a hot-reload watcher do most),
//! and the change export the volume way needs. Plus whether a change made
//! from outside the container is seen by an inotify watcher inside.
//!
//! Not run by default (it pulls an image and takes minutes):
//!
//! ```text
//! cargo test -p contain --test worktree_speed -- --ignored --nocapture
//! ```
//!
//! Settings by variable: `CHAPPA_SPEED_FILES` (default 20000 files of 2 KB
//! in 200 folders), `CHAPPA_SPEED_DIR` (the host folder the corpus is made
//! in; default the system's temp folder, which on Windows is on `C:`, so
//! the bind mount goes through the machine's drive share),
//! `CHAPPA_SPEED_IMAGE` (an image with `git` and a busybox or coreutils
//! `sh`; default `docker.io/alpine/git:latest`), `CHAPPA_SPEED_ROUNDS`
//! (default 3; the table shows the median of whole container runs, and the
//! time of an empty run to compare with).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use contain::job::engine_source;
use contain::plan::HostOs;

fn var(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.to_owned())
}

fn podman(args: &[&str]) -> Result<String, String> {
    let out = Command::new("podman")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("podman: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "podman {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Run `script` in a fresh container with the worktree at `/w`; the wall
/// time of the whole run.
fn timed(image: &str, mount: &str, script: &str) -> Result<Duration, String> {
    let start = Instant::now();
    podman(&[
        "run",
        "--rm",
        "--network=none",
        "--security-opt=no-new-privileges",
        "--cap-drop=ALL",
        "--userns=keep-id",
        "-v",
        mount,
        "-w",
        "/w",
        "--entrypoint",
        "sh",
        image,
        "-c",
        script,
    ])?;
    Ok(start.elapsed())
}

fn median(mut v: Vec<Duration>) -> Duration {
    v.sort();
    v[v.len() / 2]
}

/// The corpus: `files` files of 2 KB in 200 folders, like a source tree
/// with its dependencies checked out.
fn corpus(at: &Path, files: usize) {
    let block = "x".repeat(2047) + "\n";
    for i in 0..files {
        let dir = at.join(format!("d{:03}", i % 200));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("f{i:06}.txt")), &block).unwrap();
    }
}

const WALK: &str = "find . -type f | wc -l >/dev/null";
const READ: &str = "tar -cf - . | wc -c >/dev/null";
const SMALL: &str =
    "mkdir -p t && i=0; while [ $i -lt 2000 ]; do echo $i > t/$i; i=$((i+1)); done; rm -rf t";
const COMMIT: &str = "git -c safe.directory='*' init -q 2>/dev/null; git -c safe.directory='*' add -A && git -c safe.directory='*' -c user.name=t -c user.email=t@example.test commit -qm base";
const STATUS: &str = "git -c safe.directory='*' status --porcelain >/dev/null";
const CHANGE: &str = "i=0; for f in $(find d000 -type f | head -50); do echo changed >> $f; done";
const EXPORT: &str = "git -c safe.directory='*' diff --binary HEAD | wc -c >/dev/null; git -c safe.directory='*' ls-files --others --exclude-standard -z | wc -c >/dev/null";

#[test]
#[ignore = "measures the engine; run by hand with --ignored --nocapture"]
fn measure_the_worktree_on_the_host_and_in_a_volume() {
    let files: usize = var("CHAPPA_SPEED_FILES", "20000").parse().unwrap();
    let rounds: usize = var("CHAPPA_SPEED_ROUNDS", "3").parse().unwrap();
    let image = var("CHAPPA_SPEED_IMAGE", "docker.io/alpine/git:latest");
    let base = std::env::var_os("CHAPPA_SPEED_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    if podman(&["image", "exists", &image]).is_err() {
        podman(&["pull", "-q", &image]).expect("the image pulls");
    }
    let tmp = tempfile::tempdir_in(&base).unwrap();
    let host_dir = tmp.path().join("wt");
    std::fs::create_dir_all(&host_dir).unwrap();
    let made = Instant::now();
    corpus(&host_dir, files);
    eprintln!("corpus: {files} files in {:?}", made.elapsed());
    let machine = cfg!(windows);
    let host_src = engine_source(HostOs::this(), machine, &host_dir).unwrap();
    let host_mount = format!("{host_src}:/w:rw");

    // The volume, filled from the host once (as the app would on start).
    let vol = format!("chappa-speed-{}", std::process::id());
    let _ = podman(&["volume", "rm", "-f", &vol]);
    podman(&["volume", "create", &vol]).unwrap();
    let tar = tmp.path().join("wt.tar");
    let packed = Instant::now();
    let st = Command::new("tar")
        .arg("-cf")
        .arg(&tar)
        .arg("-C")
        .arg(&host_dir)
        .arg(".")
        .status()
        .unwrap();
    assert!(st.success());
    let pack_time = packed.elapsed();
    let imported = Instant::now();
    podman(&["volume", "import", &vol, &tar.display().to_string()]).unwrap();
    // Owned by the container's user once (as the app would on fill); the
    // timed runs mount it plainly, so no run pays for a recursive chown.
    timed(&image, &format!("{vol}:/w:rw,U"), "true").unwrap();
    let import_time = imported.elapsed();
    let vol_mount = format!("{vol}:/w:rw");

    let baseline = median(
        (0..rounds)
            .map(|_| timed(&image, &vol_mount, "true").unwrap())
            .collect(),
    );
    let mut rows: Vec<(&str, Duration, Duration)> = Vec::new();
    for (name, script) in [
        ("walk (stat every file)", WALK),
        ("read every byte", READ),
        ("write+remove 2000 small files", SMALL),
        ("git add + commit", COMMIT),
        ("git status", STATUS),
        ("change 50 files", CHANGE),
        ("export the change (git diff)", EXPORT),
    ] {
        // A second commit would have nothing to commit: once.
        let n = if script == COMMIT { 1 } else { rounds };
        let on = |mount: &str| -> Duration {
            let runs: Vec<Duration> = (0..n)
                .map(|_| timed(&image, mount, script).unwrap())
                .collect();
            median(runs)
        };
        let h = on(&host_mount);
        let v = on(&vol_mount);
        rows.push((name, h, v));
    }

    // inotify: a watcher inside sees a change made from outside it.
    let watch = |mount: &str, poke: &dyn Fn()| -> bool {
        let name = format!("chappa-speed-watch-{}", std::process::id());
        let _ = podman(&["rm", "-f", "-t", "0", &name]);
        podman(&[
            "run",
            "-d",
            "--name",
            &name,
            "--network=none",
            "--userns=keep-id",
            "-v",
            mount,
            "--entrypoint",
            "sh",
            &image,
            "-c",
            "inotifyd - /w/d001:w > /tmp/events 2>&1 & sleep 1; touch /tmp/ready; sleep 30",
        ])
        .unwrap();
        std::thread::sleep(Duration::from_secs(2));
        poke();
        std::thread::sleep(Duration::from_secs(2));
        let seen = podman(&["exec", &name, "cat", "/tmp/events"])
            .map(|t| t.contains("f000001"))
            .unwrap_or(false);
        let _ = podman(&["rm", "-f", "-t", "0", &name]);
        seen
    };
    let host_file = host_dir.join("d001").join("f000001.txt");
    let host_seen = watch(&host_mount, &|| {
        std::fs::write(&host_file, "from the host\n").unwrap();
    });
    let vol_seen = watch(&vol_mount, &|| {
        // From another container on the same volume (a hot-reload
        // container next to the agent's).
        podman(&[
            "run",
            "--rm",
            "--network=none",
            "--userns=keep-id",
            "-v",
            &vol_mount,
            "--entrypoint",
            "sh",
            &image,
            "-c",
            "echo from a container >> /w/d001/f000001.txt",
        ])
        .unwrap();
    });
    let _ = podman(&["volume", "rm", "-f", &vol]);

    let ms = |d: Duration| format!("{:>8.0} ms", d.as_secs_f64() * 1000.0);
    let mut table = format!(
        "\nworktree speed: {files} files, {} host, image {image}, median of {rounds}, \
         each a whole container run (an empty one: {})\n\n| workload | host bind mount | podman volume | host/volume |\n|---|---:|---:|---:|\n",
        if machine { "podman machine" } else { "Linux" },
        ms(baseline).trim()
    );
    for (name, h, v) in &rows {
        let ratio = if v.as_secs_f64() > 0.0005 {
            format!("{:.1}x", h.as_secs_f64() / v.as_secs_f64())
        } else {
            "-".into()
        };
        table.push_str(&format!("| {name} | {} | {} | {ratio} |\n", ms(*h), ms(*v)));
    }
    table.push_str(&format!(
        "\nvolume fill: tar on the host {}, `podman volume import` + ownership {}\n\
         inotify inside sees a change from outside: host bind mount {host_seen}, volume {vol_seen}\n",
        ms(pack_time).trim(),
        ms(import_time).trim()
    ));
    eprintln!("{table}");
}
