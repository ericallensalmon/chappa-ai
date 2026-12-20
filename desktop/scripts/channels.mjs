// Test builds beside the installed app, and promoting a tested build to the
// installed one. Run through `channel.ps1` (Windows) or `channel.sh`
// (Linux, macOS), or directly: `node scripts/channels.mjs <command>`.
//
//   build-test [--bundles <kind>] [--install]
//       Builds the same checkout twice: as the test channel ("chappa-ai-test",
//       its own identifier, state folder, start-menu entry and tinted icon)
//       and as the installed app. Both installers are kept together under
//       the channels folder, with the commit they came from, so the build
//       that is promoted is the build that was tested.
//   install-test [--build <id>]
//       Installs the test channel's build (the newest one by default).
//   copy-state-to-test [--force]
//       Stages a copy of the installed app's state for the test channel. It
//       replaces the test channel's state wholesale the next time the test
//       build starts. Nothing ever flows back to the installed app.
//   promote [--tested | --build <id> | --installer <file>] [--bundles <kind>]
//           [--keep <n>] [--allow-dirty] [--timeout <seconds>] [--launch]
//       One run, nothing asked: builds the checked-out tree as the installed
//       app (CARGO_BUILD_JOBS=2 unless set), or takes the installed-channel
//       build made with the newest tested one (--tested), a named build, or
//       an installer already built. Then waits for every running copy of the
//       app to close (installed and development runs; it never stops one),
//       backs up the installed app's state folders (timestamped, the newest
//       <n> kept, 5 by default, under the platform's local data folder),
//       keeps the installer beside the backups (the newest <n>), installs it
//       silently and, with --launch, starts it. The first start of the new
//       version upgrades the state.
//   rollback [--state-only]
//       Reinstalls the installer that was in place before the last
//       promotion and restores the backup taken just before it.
//   status
//       Prints the folders, the builds, the backups and the history.
//
// Promotion is local and manual: nothing is downloaded or checked online.
// The folders mirror the app's own resolution (chappa-ai-mcp's profile
// module); the copy leaves out the same things the in-app copy does.

import { spawn, spawnSync } from "node:child_process";
import {
  chmodSync,
  copyFileSync,
  cpSync,
  existsSync,
  lstatSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  renameSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { basename, dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

export const INSTALLED_ID = "com.chappa-ai.desktop";
export const TEST_ID = "com.chappa-ai.desktop.test";
export const CHANNELS_ID = "com.chappa-ai.desktop.channels";
export const DEFAULT_KEEP = 5;

/** Left out of a copy of the config folder (paths relative to it): the
 *  running installed app's endpoint (the test build writes its own) and the
 *  sign-in browsers' profiles the credential broker keeps (the test build
 *  signs in again). */
export const NEVER_COPIED_CONFIG = ["control_endpoint", "broker/profiles"];
/** Left out of a backup (paths relative to each folder backed up): the
 *  sign-in browsers' profiles, whose caches are locked while a browser
 *  runs; signing in again restores them. */
export const NEVER_BACKED_UP_PATHS = ["broker/profiles"];
/** Left out at the top of a data folder: the installed app's logs. */
export const NEVER_COPIED_DATA = ["logs"];
/** Left out of a backup anywhere: the webview's caches, rebuilt on use. */
export const NEVER_BACKED_UP = ["Cache", "Code Cache", "GPUCache", "ShaderCache"];

export const INCOMING_SUFFIX = ".incoming";
export const COMPLETE_FILE = ".split-complete";
export const RECORD_FILE = "split.json";

const desktop = join(dirname(fileURLToPath(import.meta.url)), "..");

// --- folders --------------------------------------------------------------

function pathApi(platform) {
  return platform === "win32"
    ? { join: (...p) => p.join("\\").replace(/\\+/g, "\\") }
    : { join: (...p) => p.join("/").replace(/\/+/g, "/") };
}

function bases(platform, env) {
  const { join: j } = pathApi(platform);
  const home = env.HOME ?? env.USERPROFILE ?? "";
  if (platform === "win32") {
    const roaming = env.APPDATA ?? "";
    const local = env.LOCALAPPDATA ?? "";
    return { config: roaming, data: roaming, localData: local, logs: local, j };
  }
  if (platform === "darwin") {
    const support = j(home, "Library", "Application Support");
    return { config: support, data: support, localData: support, logs: j(home, "Library", "Logs"), j };
  }
  const config = env.XDG_CONFIG_HOME || j(home, ".config");
  const data = env.XDG_DATA_HOME || j(home, ".local", "share");
  return { config, data, localData: data, logs: data, j };
}

/** The installed app's platform folders, as the app names them. */
export function installedDirs(platform = process.platform, env = process.env) {
  const b = bases(platform, env);
  const id = INSTALLED_ID;
  return {
    config: b.j(b.config, id),
    data: b.j(b.data, id),
    localData: b.j(b.localData, id),
    logs: platform === "darwin" ? b.j(b.logs, id) : b.j(b.logs, id, "logs"),
  };
}

/** Every distinct installed folder. */
export function allDirs(dirs) {
  return [...new Set([dirs.config, dirs.data, dirs.localData, dirs.logs])];
}

/** The test channel's state folder (a profile root). */
export function testRoot(platform = process.platform, env = process.env) {
  const b = bases(platform, env);
  return b.j(b.localData, TEST_ID);
}

/** Where builds, backups, installers and the history are kept. */
export function channelsHome(platform = process.platform, env = process.env) {
  if (env.CHAPPA_CHANNELS_HOME) return env.CHAPPA_CHANNELS_HOME;
  const b = bases(platform, env);
  return b.j(b.localData, CHANNELS_ID);
}

function comparable(p, platform) {
  const norm = platform === "win32" ? p.replace(/\//g, "\\").toLowerCase() : p;
  const s = platform === "win32" ? "\\" : "/";
  const parts = [];
  for (const part of norm.split(s)) {
    if (part === "" && parts.length) continue;
    if (part === ".") continue;
    if (part === "..") parts.pop();
    else parts.push(part);
  }
  return parts;
}

/** Whether one folder holds the other (or they are the same). */
export function overlaps(a, b, platform = process.platform) {
  if (!a || !b) return false;
  const x = comparable(a, platform);
  const y = comparable(b, platform);
  const n = Math.min(x.length, y.length);
  for (let i = 0; i < n; i++) if (x[i] !== y[i]) return false;
  return true;
}

// --- copying --------------------------------------------------------------

function ensurePrivateDir(dir) {
  mkdirSync(dir, { recursive: true, mode: 0o700 });
  if (process.platform !== "win32") chmodSync(dir, 0o700);
}

/** Copy `from` into `to`: plain files and folders only (a link is never
 *  followed), files owner-only on Unix. `skip` lists paths relative to
 *  `from` (`/` separated) left out, `skipAny` names left out anywhere. Any
 *  error stops the copy. Answers {files, bytes, skipped}. */
export function copyTree(from, to, { skip = [], skipAny = [] } = {}, rel = "", report = { files: 0, bytes: 0, skipped: [] }) {
  ensurePrivateDir(to);
  for (const name of readdirSync(from)) {
    const relPath = rel ? `${rel}/${name}` : name;
    if (skip.includes(relPath)) continue;
    if (skipAny.includes(name)) continue;
    const src = join(from, name);
    const dst = join(to, name);
    const st = lstatSync(src);
    if (st.isDirectory()) {
      copyTree(src, dst, { skip, skipAny }, relPath, report);
    } else if (st.isFile()) {
      copyFileSync(src, dst);
      if (process.platform !== "win32") chmodSync(dst, 0o600);
      report.files += 1;
      report.bytes += st.size;
    } else {
      report.skipped.push(relPath);
    }
  }
  return report;
}

/** The parts a split copies, as the app takes them. */
export function splitParts(dirs) {
  const parts = [{ source: dirs.config, into: "config", skip: NEVER_COPIED_CONFIG }];
  if (dirs.data !== dirs.config && existsSync(dirs.data)) {
    parts.push({ source: dirs.data, into: "data", skip: NEVER_COPIED_DATA });
  }
  return parts;
}

/** Stage a copy of `parts` beside `root`; the test build puts it in place
 *  when it next starts. Refuses any overlap with the folders copied from or
 *  `forbidden`; those are only read. */
export function stageSplit({ parts, root, forbidden = [], platform = process.platform, now = Date.now() }) {
  const staged = root + INCOMING_SUFFIX;
  for (const target of [root, staged]) {
    for (const dir of [...parts.map((p) => p.source), ...forbidden]) {
      if (overlaps(target, dir, platform)) {
        throw new Error(`${target} overlaps ${dir}: a split never writes into the state it copies`);
      }
    }
  }
  for (const p of parts) {
    if (!existsSync(p.source) || !statSync(p.source).isDirectory()) throw new Error(`${p.source} is not a folder`);
  }
  rmSync(staged, { recursive: true, force: true });
  ensurePrivateDir(staged);
  const report = { files: 0, bytes: 0, skipped: [] };
  for (const p of parts) copyTree(p.source, join(staged, p.into), { skip: p.skip }, "", report);
  writeFileSync(
    join(staged, RECORD_FILE),
    JSON.stringify({ from: parts.map((p) => p.source), atSecs: Math.floor(now / 1000), files: report.files, skipped: report.skipped }, null, 2),
    { mode: 0o600 },
  );
  writeFileSync(join(staged, COMPLETE_FILE), "{}", { mode: 0o600 });
  return report;
}

// --- backups and installers ----------------------------------------------

function stamp(now) {
  return new Date(now).toISOString().replace(/[-:]/g, "").replace(/\.\d+Z$/, "Z");
}

function listSorted(dir) {
  if (!existsSync(dir)) return [];
  return readdirSync(dir).filter((n) => !n.startsWith(".")).sort();
}

/** Keep the newest `keep` entries of `dir` (names sort by time). */
export function prune(dir, keep) {
  const names = listSorted(dir);
  const drop = names.slice(0, Math.max(0, names.length - Math.max(1, keep)));
  for (const n of drop) rmSync(join(dir, n), { recursive: true, force: true });
  return drop;
}

/** Back up every existing folder in `folders` into a new, timestamped
 *  folder under `root`, then keep the newest `keep`. */
export function backup({ folders, root, keep = DEFAULT_KEEP, label = "backup", now = Date.now() }) {
  const name = `${stamp(now)}-${label}`;
  const dir = join(root, name);
  if (existsSync(dir)) throw new Error(`${dir} already exists`);
  ensurePrivateDir(dir);
  const entries = [];
  const distinct = [...new Set(folders)].filter((f) => existsSync(f));
  // A folder inside another one listed is already in that one's copy.
  const outer = distinct.filter(
    (f) => !distinct.some((g) => g !== f && (f.startsWith(g + "/") || f.startsWith(g + "\\"))),
  );
  try {
    outer.forEach((source, i) => {
      const folder = `${i}-${basename(source)}`;
      copyTree(source, join(dir, folder), { skip: NEVER_BACKED_UP_PATHS, skipAny: NEVER_BACKED_UP });
      entries.push({ source, folder });
    });
  } catch (err) {
    // Fail closed: no half backup is left to be taken for a whole one, and
    // the caller installs nothing.
    rmSync(dir, { recursive: true, force: true });
    throw new Error(`the backup failed, nothing was installed: ${err.message}`);
  }
  writeFileSync(join(dir, "backup.json"), JSON.stringify({ label, at: new Date(now).toISOString(), entries }, null, 2), { mode: 0o600 });
  prune(root, keep);
  return dir;
}

/** Put a backup's folders back in place of the current ones. */
export function restore(backupDir) {
  const manifest = JSON.parse(readFileSync(join(backupDir, "backup.json"), "utf8"));
  for (const { source, folder } of manifest.entries) {
    const aside = `${source}.restoring`;
    rmSync(aside, { recursive: true, force: true });
    if (existsSync(source)) renameSync(source, aside);
    try {
      copyTree(join(backupDir, folder), source);
      // What a backup leaves out stays as it is now.
      for (const p of NEVER_BACKED_UP_PATHS) {
        const kept = join(aside, ...p.split("/"));
        const back = join(source, ...p.split("/"));
        if (existsSync(kept) && !existsSync(back)) {
          mkdirSync(dirname(back), { recursive: true });
          renameSync(kept, back);
        }
      }
    } catch (err) {
      rmSync(source, { recursive: true, force: true });
      if (existsSync(aside)) renameSync(aside, source);
      throw err;
    }
    rmSync(aside, { recursive: true, force: true });
  }
  return manifest;
}

/** Keep `installer` (a file, or a macOS .app folder) under `root`; the
 *  newest `keep` stay. */
export function keepInstaller({ installer, root, keep = DEFAULT_KEEP, now = Date.now() }) {
  const dir = join(root, stamp(now));
  ensurePrivateDir(dir);
  const dest = join(dir, basename(installer));
  cpSync(installer, dest, { recursive: true, verbatimSymlinks: true });
  prune(root, keep);
  return dest;
}

// --- running apps ---------------------------------------------------------

/** The pid in a config folder's endpoint file, when that process is alive. */
export function runningPid(configDir) {
  let pid;
  try {
    pid = JSON.parse(readFileSync(join(configDir, "control_endpoint"), "utf8")).pid;
  } catch {
    return null;
  }
  if (!Number.isInteger(pid) || pid <= 0) return null;
  try {
    process.kill(pid, 0);
    return pid;
  } catch (err) {
    return err.code === "EPERM" ? pid : null;
  }
}

// --- history --------------------------------------------------------------

function readJson(file, fallback) {
  try {
    return JSON.parse(readFileSync(file, "utf8"));
  } catch {
    return fallback;
  }
}

function historyFile(home) {
  return join(home, "history.json");
}

export function readHistory(home) {
  return readJson(historyFile(home), { promotions: [] });
}

function writeHistory(home, history) {
  ensurePrivateDir(home);
  writeFileSync(historyFile(home), JSON.stringify(history, null, 2), { mode: 0o600 });
}

// --- builds ---------------------------------------------------------------

export function builds(home) {
  const root = join(home, "builds");
  return listSorted(root).map((id) => ({ id, dir: join(root, id), ...readJson(join(root, id, "build.json"), {}) }));
}

export function findBuild(home, id) {
  const all = builds(home);
  const b = id ? all.find((x) => x.id === id) : all[all.length - 1];
  if (!b) throw new Error(id ? `no build ${id} under ${join(home, "builds")}` : "no builds yet: run build-test first");
  return b;
}

/** The installer in a build's channel folder. */
export function installerIn(dir) {
  const names = existsSync(dir) ? readdirSync(dir) : [];
  const pick = names.find((n) => /\.(exe|msi|AppImage|app|dmg)$/.test(n));
  if (!pick) throw new Error(`no installer in ${dir}`);
  return join(dir, pick);
}

const DEFAULT_BUNDLES = { win32: "nsis", darwin: "app", linux: "appimage" };
const BUNDLE_DIRS = { nsis: ["nsis", /\.exe$/], msi: ["msi", /\.msi$/], appimage: ["appimage", /\.AppImage$/], app: ["macos", /\.app$/], dmg: ["dmg", /\.dmg$/] };

function git(args) {
  const r = spawnSync("git", args, { cwd: desktop, encoding: "utf8" });
  return r.status === 0 ? r.stdout.trim() : null;
}

function runBundle(channel, extra, bundles) {
  console.log(`\n== building the ${channel} channel ==`);
  const args = [join(desktop, "scripts", "bundle.mjs"), "--bundles", bundles, ...extra];
  const r = spawnSync(process.execPath, args, {
    cwd: desktop,
    stdio: "inherit",
    env: { ...process.env, CHAPPA_CHANNEL: channel },
  });
  if (r.status !== 0) throw new Error(`the ${channel} build failed`);
}

function collect(bundles, into, pattern) {
  const [sub, re] = BUNDLE_DIRS[bundles] ?? [];
  if (!sub) throw new Error(`unknown bundle kind ${bundles}`);
  const dir = join(desktop, "target", "release", "bundle", sub);
  const found = (existsSync(dir) ? readdirSync(dir) : []).filter((n) => re.test(n) && pattern.test(n));
  if (!found.length) throw new Error(`no ${bundles} bundle in ${dir}`);
  ensurePrivateDir(into);
  for (const n of found) cpSync(join(dir, n), join(into, n), { recursive: true, verbatimSymlinks: true });
}

export function buildTest({ home, bundles = DEFAULT_BUNDLES[process.platform] ?? "appimage", now = Date.now() }) {
  const commit = git(["rev-parse", "--short=12", "HEAD"]) ?? "unknown";
  const dirty = (git(["status", "--porcelain"]) ?? "") !== "";
  const id = `${stamp(now)}-${commit}${dirty ? "-dirty" : ""}`;
  const dir = join(home, "builds", id);
  runBundle("test", ["--config", join("src-tauri", "tauri.test.conf.json")], bundles);
  collect(bundles, join(dir, "test"), /chappa-ai-test/);
  runBundle("installed", [], bundles);
  collect(bundles, join(dir, "installed"), /^chappa-ai(?!-test)/);
  writeFileSync(join(dir, "build.json"), JSON.stringify({ commit, dirty, bundles, at: new Date(now).toISOString() }, null, 2));
  prune(join(home, "builds"), DEFAULT_KEEP);
  console.log(`\nbuilt ${id}\n  test:      ${installerIn(join(dir, "test"))}\n  installed: ${installerIn(join(dir, "installed"))}`);
  return id;
}

/** Install `installer` for this user. */
export function runInstaller(installer, { platform = process.platform, env = process.env } = {}) {
  const name = basename(installer);
  if (/\.exe$/i.test(name)) return check(spawnSync(installer, ["/S"], { stdio: "inherit" }), name);
  if (/\.msi$/i.test(name)) return check(spawnSync("msiexec", ["/i", installer, "/passive"], { stdio: "inherit" }), name);
  if (/\.AppImage$/.test(name)) {
    const dir = env.CHAPPA_INSTALL_DIR || join(env.HOME ?? "", ".local", "bin");
    mkdirSync(dir, { recursive: true });
    const dest = join(dir, name.replace(/_[^_]+_[^_]+\.AppImage$/, ".AppImage"));
    copyFileSync(installer, dest);
    chmodSync(dest, 0o755);
    console.log(`installed ${dest}`);
    return dest;
  }
  if (/\.app$/.test(name) && platform === "darwin") {
    const dir = env.CHAPPA_INSTALL_DIR || join(env.HOME ?? "", "Applications");
    const dest = join(dir, name);
    rmSync(dest, { recursive: true, force: true });
    mkdirSync(dir, { recursive: true });
    cpSync(installer, dest, { recursive: true, verbatimSymlinks: true });
    console.log(`installed ${dest}`);
    return dest;
  }
  throw new Error(`${name}: install it by hand (this script installs .exe, .msi, .AppImage and .app bundles)`);
}

function check(r, name) {
  if (r.error) throw r.error;
  if (r.status !== 0) throw new Error(`${name} exited with ${r.status}`);
  return name;
}

// --- commands -------------------------------------------------------------

function refuseWhileRunning(dirs, what) {
  const pid = runningPid(dirs.config);
  if (pid) throw new Error(`${what} is running (pid ${pid}); quit it first`);
}

export function copyStateToTest({ dirs, root, force = false, platform = process.platform }) {
  if (!existsSync(dirs.config)) throw new Error(`the installed app has no settings on this computer yet (${dirs.config})`);
  if (!force) refuseWhileRunning(dirs, "the installed app");
  for (const dir of allDirs(dirs)) {
    if (overlaps(root, dir, platform)) throw new Error(`the test channel's folder ${root} overlaps the installed app's ${dir}`);
  }
  return stageSplit({ parts: splitParts(dirs), root, forbidden: allDirs(dirs), platform });
}

/** The names a running copy of the installed app (or a development run of
 *  it) has; a test channel install is apart and never waited for. */
export const APP_PROCESS_NAMES = ["chappa-ai", "chappa-ai-desktop"];

/** Running processes' names, lowercased, without `.exe`. */
export function processNames(platform = process.platform) {
  const r =
    platform === "win32"
      ? spawnSync("tasklist", ["/FO", "CSV", "/NH"], { encoding: "utf8" })
      : spawnSync("ps", ["-A", "-o", "comm="], { encoding: "utf8" });
  if (r.status !== 0 || !r.stdout) return [];
  return r.stdout
    .split(/\r?\n/)
    .map((line) => (platform === "win32" ? (line.split('","')[0] ?? "").replace(/^"/, "") : basename(line.trim())))
    .filter(Boolean)
    .map((n) => n.toLowerCase().replace(/\.exe$/, ""));
}

/** What is running that an install must wait for: a copy of the app by
 *  process name, or a live pid in an endpoint file of `configDirs`. */
export function runningCopies({ configDirs, names = processNames }) {
  const found = [];
  const running = names();
  for (const n of APP_PROCESS_NAMES) if (running.includes(n)) found.push(n);
  for (const dir of configDirs) {
    const pid = runningPid(dir);
    if (pid) found.push(`pid ${pid} (${dir})`);
  }
  return found;
}

function sleep(ms) {
  Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, ms);
}

/** Wait until no copy of the app runs: never stops one. `timeoutMs` bounds
 *  the wait (default: as long as it takes). */
export function waitForClose({ configDirs, names = processNames, timeoutMs = Infinity, pollMs = 2000, now = Date.now }) {
  const until = now() + timeoutMs;
  let told = false;
  for (;;) {
    const found = runningCopies({ configDirs, names });
    if (!found.length) return;
    if (now() >= until) throw new Error(`still running: ${found.join(", ")}; quit it and run this again`);
    if (!told) {
      console.log(`waiting for the app to close (${found.join(", ")}); it is never stopped for you`);
      told = true;
    }
    sleep(Math.min(pollMs, Math.max(0, until - now())));
  }
}

/** Build the checked-out tree as the installed app; answers the build id. */
export function buildInstalled({ home, bundles = DEFAULT_BUNDLES[process.platform] ?? "appimage", now = Date.now() }) {
  const commit = git(["rev-parse", "--short=12", "HEAD"]) ?? "unknown";
  const dirty = (git(["status", "--porcelain"]) ?? "") !== "";
  const id = `${stamp(now)}-${commit}${dirty ? "-dirty" : ""}`;
  const dir = join(home, "builds", id);
  runBundle("installed", [], bundles);
  collect(bundles, join(dir, "installed"), /^chappa-ai(?!-test)/);
  writeFileSync(join(dir, "build.json"), JSON.stringify({ commit, dirty, bundles, at: new Date(now).toISOString() }, null, 2));
  prune(join(home, "builds"), DEFAULT_KEEP);
  return id;
}

/** Where the installed app's program is after an install, to launch it. */
export function installedProgram(installedAt, { platform = process.platform, env = process.env } = {}) {
  if (platform === "win32") return join(env.LOCALAPPDATA ?? "", "chappa-ai", "chappa-ai.exe");
  return installedAt;
}

export function launch(program, platform = process.platform) {
  if (!program || !existsSync(program)) {
    console.log(`not launched: ${program ?? "the installed program"} was not found`);
    return;
  }
  const [cmd, args] = platform === "darwin" ? ["open", [program]] : [program, []];
  spawn(cmd, args, { detached: true, stdio: "ignore" }).unref();
  console.log(`launched ${program}`);
}

/** Install a build as the installed app, in one run: the installer is
 *  `installer` when given, else build `build` from build-test, else the
 *  checked-out tree is built now. Waits for every running copy of the app
 *  to close (never stops one), backs up the installed state (bounded),
 *  keeps the installer beside the backups (bounded), installs silently. */
export function promote({
  home,
  dirs,
  build,
  installer,
  buildNow = !build && !installer,
  bundles,
  keep = DEFAULT_KEEP,
  allowDirty = false,
  install = runInstaller,
  waitConfigs = [dirs.config],
  names = processNames,
  timeoutMs = Infinity,
  now = Date.now(),
}) {
  let id;
  let file;
  if (installer) {
    if (!existsSync(installer)) throw new Error(`${installer} does not exist`);
    id = `${stamp(now)}-${basename(installer)}`;
    file = installer;
  } else {
    if (buildNow) build = buildInstalled({ home, bundles, now });
    const b = findBuild(home, build);
    if (b.dirty && !allowDirty) {
      throw new Error(`build ${b.id} was made from a checkout with uncommitted changes; pass --allow-dirty to promote it anyway`);
    }
    id = b.id;
    file = installerIn(join(b.dir, "installed"));
  }
  waitForClose({ configDirs: waitConfigs, names, timeoutMs });
  const backupDir = backup({ folders: allDirs(dirs), root: join(home, "backups"), keep, label: `before-${id}`, now });
  const kept = keepInstaller({ installer: file, root: join(home, "installers"), keep, now });
  const installedAt = install(kept);
  const history = readHistory(home);
  history.promotions.push({ at: new Date(now).toISOString(), build: id, installer: kept, backup: backupDir });
  history.promotions = history.promotions.slice(-Math.max(1, keep));
  writeHistory(home, history);
  console.log(`promoted ${id}; the state before it is in ${backupDir}`);
  return { backup: backupDir, installer: kept, installedAt };
}

export function rollback({ home, dirs, stateOnly = false, keep = DEFAULT_KEEP, install = runInstaller, now = Date.now() }) {
  const history = readHistory(home);
  const last = history.promotions[history.promotions.length - 1];
  if (!last) throw new Error("nothing has been promoted yet");
  if (!existsSync(last.backup)) throw new Error(`the backup taken before ${last.build} is gone (${last.backup})`);
  const before = history.promotions[history.promotions.length - 2];
  if (!stateOnly) {
    if (!before || !existsSync(before.installer)) {
      throw new Error("no earlier installer is kept; pass --state-only to restore the state alone");
    }
  }
  refuseWhileRunning(dirs, "the installed app");
  // The state being replaced is kept too, as one more bounded backup.
  backup({ folders: allDirs(dirs), root: join(home, "backups"), keep: keep + 1, label: "before-rollback", now });
  if (!stateOnly) install(before.installer);
  restore(last.backup);
  history.promotions.pop();
  history.rollbacks = [...(history.rollbacks ?? []), { at: new Date(now).toISOString(), from: last.build }].slice(-keep);
  writeHistory(home, history);
  console.log(`rolled back ${last.build}; restored ${last.backup}`);
  return { restored: last.backup, installer: stateOnly ? null : before.installer };
}

function status(home, dirs, root) {
  console.log(`installed app's folders:\n  ${allDirs(dirs).join("\n  ")}`);
  console.log(`test channel's folder:\n  ${root}`);
  console.log(`channels folder:\n  ${home}`);
  console.log(`builds:\n  ${builds(home).map((b) => b.id).join("\n  ") || "(none)"}`);
  console.log(`backups:\n  ${listSorted(join(home, "backups")).join("\n  ") || "(none)"}`);
  const h = readHistory(home);
  console.log(`promotions:\n  ${h.promotions.map((p) => `${p.at} ${p.build}`).join("\n  ") || "(none)"}`);
}

function option(args, name) {
  const i = args.indexOf(name);
  return i >= 0 ? args[i + 1] : undefined;
}

export function main(argv = process.argv.slice(2)) {
  const [cmd, ...args] = argv;
  const home = channelsHome();
  const dirs = installedDirs();
  const root = testRoot();
  const keep = Number(option(args, "--keep") ?? DEFAULT_KEEP);
  if (!Number.isInteger(keep) || keep < 1) throw new Error("--keep takes a whole number of at least 1");
  switch (cmd) {
    case "build-test": {
      const id = buildTest({ home, bundles: option(args, "--bundles") });
      if (args.includes("--install")) runInstaller(installerIn(join(findBuild(home, id).dir, "test")));
      return;
    }
    case "install-test":
      runInstaller(installerIn(join(findBuild(home, option(args, "--build")).dir, "test")));
      return;
    case "copy-state-to-test": {
      const r = copyStateToTest({ dirs, root, force: args.includes("--force") });
      console.log(`staged ${r.files} files for ${root}; the test build uses them from its next start`);
      if (r.skipped.length) console.log(`left out (links and other special files): ${r.skipped.join(", ")}`);
      return;
    }
    case "promote": {
      if (!process.env.CARGO_BUILD_JOBS) process.env.CARGO_BUILD_JOBS = "2";
      const timeout = option(args, "--timeout");
      const r = promote({
        home,
        dirs,
        build: args.includes("--tested") ? findBuild(home).id : option(args, "--build"),
        installer: option(args, "--installer"),
        bundles: option(args, "--bundles"),
        keep,
        allowDirty: args.includes("--allow-dirty"),
        // A development run keeps its state in the test channel's folder.
        waitConfigs: [dirs.config, join(root, "config")],
        timeoutMs: timeout === undefined ? Infinity : Number(timeout) * 1000,
      });
      if (args.includes("--launch")) launch(installedProgram(r.installedAt));
      return;
    }
    case "rollback":
      rollback({ home, dirs, stateOnly: args.includes("--state-only"), keep });
      return;
    case "status":
      status(home, dirs, root);
      return;
    default:
      console.error("usage: channels.mjs build-test|install-test|copy-state-to-test|promote|rollback|status [options]");
      process.exitCode = 2;
  }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    main();
  } catch (err) {
    console.error(`error: ${err.message}`);
    process.exitCode = 1;
  }
}

