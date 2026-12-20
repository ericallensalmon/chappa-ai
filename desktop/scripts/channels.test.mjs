import { test } from "node:test";
import assert from "node:assert/strict";
import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  statSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

import {
  COMPLETE_FILE,
  INCOMING_SUFFIX,
  allDirs,
  backup,
  copyStateToTest,
  installedDirs,
  keepInstaller,
  overlaps,
  promote,
  readHistory,
  restore,
  rollback,
  stageSplit,
  splitParts,
  testRoot,
} from "./channels.mjs";

const desktop = join(dirname(fileURLToPath(import.meta.url)), "..");

function scratch() {
  return mkdtempSync(join(tmpdir(), "channels-"));
}

/** Every file under `dir`, relative path → content. */
function tree(dir) {
  const out = {};
  const walk = (d, rel) => {
    for (const n of readdirSync(d)) {
      const p = join(d, n);
      const r = rel ? `${rel}/${n}` : n;
      if (statSync(p).isDirectory()) walk(p, r);
      else out[r] = readFileSync(p, "utf8");
    }
  };
  if (existsSync(dir)) walk(dir, "");
  return out;
}

function write(file, text) {
  mkdirSync(dirname(file), { recursive: true });
  writeFileSync(file, text);
}

/** Installed-app folders under `base`, shaped like this platform's. */
function fakeInstalled(base) {
  const env = { APPDATA: join(base, "Roaming"), LOCALAPPDATA: join(base, "Local"), HOME: join(base, "home") };
  const dirs = installedDirs(process.platform, env);
  write(join(dirs.config, "control_token"), "secret-token");
  write(join(dirs.config, "control_endpoint"), JSON.stringify({ addr: "127.0.0.1:8324", pid: 999999999 }));
  write(join(dirs.config, "projects.json"), '[{"id":1}]');
  write(join(dirs.config, "gate", "state.json"), "signed");
  return { env, dirs };
}

const ENVS = {
  win32: { APPDATA: "C:\\u\\AppData\\Roaming", LOCALAPPDATA: "C:\\u\\AppData\\Local" },
  darwin: { HOME: "/Users/u" },
  linux: { HOME: "/home/u" },
};

test("a test channel's folder lies outside every installed folder on every platform", () => {
  for (const [platform, env] of Object.entries(ENVS)) {
    const root = testRoot(platform, env);
    const dirs = installedDirs(platform, env);
    for (const dir of allDirs(dirs)) {
      assert.equal(overlaps(root, dir, platform), false, `${platform}: ${root} vs ${dir}`);
    }
    assert.ok(root.endsWith("com.chappa-ai.desktop.test"), root);
  }
  // The same rules the app uses: Windows paths compare without case.
  assert.equal(overlaps("C:\\A\\b", "c:\\a\\B\\c", "win32"), true);
  assert.equal(overlaps("/a/b", "/a/b/../b/c", "linux"), true);
  assert.equal(overlaps("/a/b", "/a/bc", "linux"), false);
});

test("copying state produces a working test state and leaves the source untouched", () => {
  const base = scratch();
  try {
    const { dirs } = fakeInstalled(base);
    const before = tree(dirs.config);
    const root = join(base, "test-root");
    const report = copyStateToTest({ dirs, root });
    assert.equal(report.files, 3);
    assert.deepEqual(tree(dirs.config), before);
    const staged = root + INCOMING_SUFFIX;
    assert.ok(existsSync(join(staged, COMPLETE_FILE)));
    assert.equal(readFileSync(join(staged, "config", "control_token"), "utf8"), "secret-token");
    assert.equal(readFileSync(join(staged, "config", "gate", "state.json"), "utf8"), "signed");
  } finally {
    rmSync(base, { recursive: true, force: true });
  }
});

test("a script split never copies the installed app's control endpoint", () => {
  const base = scratch();
  try {
    const { dirs } = fakeInstalled(base);
    const root = join(base, "test-root");
    copyStateToTest({ dirs, root });
    assert.ok(existsSync(join(dirs.config, "control_endpoint")));
    assert.equal(existsSync(join(root + INCOMING_SUFFIX, "config", "control_endpoint")), false);
  } finally {
    rmSync(base, { recursive: true, force: true });
  }
});

test("a script split never writes into or around the installed state", () => {
  const base = scratch();
  try {
    const { dirs } = fakeInstalled(base);
    const before = tree(dirs.config);
    for (const root of [dirs.config, join(dirs.config, "inside"), dirname(dirs.config)]) {
      assert.throws(() => copyStateToTest({ dirs, root }), /overlaps/, root);
    }
    assert.deepEqual(tree(dirs.config), before);
  } finally {
    rmSync(base, { recursive: true, force: true });
  }
});

test("a script split refuses while the installed app is running", () => {
  const base = scratch();
  try {
    const { dirs } = fakeInstalled(base);
    write(join(dirs.config, "control_endpoint"), JSON.stringify({ addr: "x", pid: process.pid }));
    assert.throws(() => copyStateToTest({ dirs, root: join(base, "t") }), /running/);
    copyStateToTest({ dirs, root: join(base, "t"), force: true });
  } finally {
    rmSync(base, { recursive: true, force: true });
  }
});

test("a script split never follows a link out of the installed state", { skip: process.platform === "win32" }, () => {
  const base = scratch();
  try {
    const { dirs } = fakeInstalled(base);
    write(join(base, "outside", "private.txt"), "not app state");
    symlinkSync(join(base, "outside"), join(dirs.config, "linked-dir"));
    symlinkSync(join(base, "outside", "private.txt"), join(dirs.config, "linked-file"));
    const root = join(base, "test-root");
    const report = stageSplit({ parts: splitParts(dirs), root, forbidden: [] });
    assert.deepEqual([...report.skipped].sort(), ["linked-dir", "linked-file"]);
    const staged = join(root + INCOMING_SUFFIX, "config");
    assert.equal(existsSync(join(staged, "linked-dir")), false);
    assert.equal(existsSync(join(staged, "linked-file")), false);
    assert.equal((statSync(join(staged, "control_token")).mode & 0o777).toString(8), "600");
  } finally {
    rmSync(base, { recursive: true, force: true });
  }
});

test("the pre-promotion backup is taken and bounded, and restoring it brings back the previous state", () => {
  const base = scratch();
  try {
    const { dirs } = fakeInstalled(base);
    const root = join(base, "backups");
    let first;
    for (let i = 0; i < 5; i++) {
      write(join(dirs.config, "settings.json"), `{"n":${i}}`);
      const dir = backup({ folders: allDirs(dirs), root, keep: 3, now: Date.UTC(2026, 0, 1, 0, 0, i) });
      if (i === 2) first = dir;
    }
    const kept = readdirSync(root).sort();
    assert.equal(kept.length, 3);
    assert.ok(kept[0].startsWith("20260101T000002Z"), kept.join());
    write(join(dirs.config, "settings.json"), '{"n":"new"}');
    write(join(dirs.config, "added-later.json"), "{}");
    restore(first);
    assert.equal(readFileSync(join(dirs.config, "settings.json"), "utf8"), '{"n":2}');
    assert.equal(existsSync(join(dirs.config, "added-later.json")), false);
    assert.equal(readFileSync(join(dirs.config, "control_token"), "utf8"), "secret-token");
  } finally {
    rmSync(base, { recursive: true, force: true });
  }
});

test("the sign-in browsers' profiles are left out of backups and state copies, and a restore keeps the current ones", () => {
  const base = scratch();
  try {
    const { dirs } = fakeInstalled(base);
    write(join(dirs.config, "broker", "profiles", "github", "Cookies"), "sign-in");
    write(join(dirs.config, "broker", "audit.json"), "[]");
    const dir = backup({ folders: allDirs(dirs), root: join(base, "backups"), now: Date.UTC(2026, 0, 1) });
    const files = Object.keys(tree(dir));
    assert.ok(files.some((f) => f.endsWith("broker/audit.json")), files.join());
    assert.ok(!files.some((f) => f.includes("profiles")), files.join());
    write(join(dirs.config, "broker", "profiles", "github", "Cookies"), "newer sign-in");
    restore(dir);
    assert.equal(readFileSync(join(dirs.config, "broker", "profiles", "github", "Cookies"), "utf8"), "newer sign-in");
    const root = join(base, "test-root");
    copyStateToTest({ dirs, root });
    assert.equal(existsSync(join(root + INCOMING_SUFFIX, "config", "broker", "profiles")), false);
    assert.ok(existsSync(join(root + INCOMING_SUFFIX, "config", "broker", "audit.json")));
  } finally {
    rmSync(base, { recursive: true, force: true });
  }
});

test("a backup that cannot copy a file fails closed and installs nothing", { skip: process.platform === "win32" || process.getuid?.() === 0 }, () => {
  const base = scratch();
  try {
    const { dirs } = fakeInstalled(base);
    write(join(dirs.config, "control_endpoint"), "{}");
    write(join(dirs.config, "locked.db"), "x");
    chmodSync(join(dirs.config, "locked.db"), 0);
    const home = join(base, "channels");
    fakeBuild(home, "20260101-a");
    assert.throws(
      () => promote({ home, dirs, build: "20260101-a", install: () => assert.fail("installed"), names: () => [] }),
      /backup failed, nothing was installed/,
    );
    assert.deepEqual(readdirSync(join(home, "backups")), []);
    assert.equal(existsSync(join(home, "installers")), false);
  } finally {
    rmSync(base, { recursive: true, force: true });
  }
});

test("installers kept beside the backups are bounded", () => {
  const base = scratch();
  try {
    const file = join(base, "chappa-ai_0.1.0_x64-setup.exe");
    write(file, "installer");
    for (let i = 0; i < 4; i++) keepInstaller({ installer: file, root: join(base, "installers"), keep: 2, now: Date.UTC(2026, 0, 1, 0, i) });
    assert.equal(readdirSync(join(base, "installers")).length, 2);
  } finally {
    rmSync(base, { recursive: true, force: true });
  }
});

const none = () => [];

function fakeBuild(home, id, dirty = false) {
  const dir = join(home, "builds", id);
  write(join(dir, "installed", `chappa-ai_${id}_x64-setup.exe`), `installer ${id}`);
  write(join(dir, "test", `chappa-ai-test_${id}_x64-setup.exe`), `test installer ${id}`);
  write(join(dir, "build.json"), JSON.stringify({ commit: id, dirty }));
}

test("promote backs up before installing, and rollback reinstalls the previous build and restores its state", () => {
  const base = scratch();
  try {
    const { dirs } = fakeInstalled(base);
    const home = join(base, "channels");
    const installed = [];
    const install = (file) => {
      // The state is already saved when the installer runs.
      assert.equal(readdirSync(join(home, "backups")).length, installed.length + 1);
      installed.push(readFileSync(file, "utf8"));
    };
    write(join(dirs.config, "settings.json"), '{"v":"a"}');
    fakeBuild(home, "20260101-a");
    promote({ home, dirs, build: "20260101-a", install, names: none, now: Date.UTC(2026, 0, 1) });
    // The new version upgrades its state when it first starts.
    write(join(dirs.config, "settings.json"), '{"v":"b"}');
    fakeBuild(home, "20260102-b");
    promote({ home, dirs, build: "20260102-b", install, names: none, now: Date.UTC(2026, 0, 2) });
    write(join(dirs.config, "settings.json"), '{"v":"b-upgraded"}');
    assert.deepEqual(installed, ["installer 20260101-a", "installer 20260102-b"]);
    assert.equal(readHistory(home).promotions.length, 2);

    rollback({ home, dirs, install, now: Date.UTC(2026, 0, 3) });
    assert.equal(installed[2], "installer 20260101-a");
    assert.equal(readFileSync(join(dirs.config, "settings.json"), "utf8"), '{"v":"b"}');
    assert.equal(readHistory(home).promotions.length, 1);
  } finally {
    rmSync(base, { recursive: true, force: true });
  }
});

test("promote refuses a build from uncommitted changes and waits for every running copy of the app", () => {
  const base = scratch();
  try {
    const { dirs } = fakeInstalled(base);
    const home = join(base, "channels");
    const install = () => assert.fail("installed");
    fakeBuild(home, "20260101-dirty", true);
    assert.throws(() => promote({ home, dirs, build: "20260101-dirty", install, names: none }), /uncommitted/);
    fakeBuild(home, "20260102-clean");
    write(join(dirs.config, "control_endpoint"), JSON.stringify({ addr: "x", pid: process.pid }));
    assert.throws(() => promote({ home, dirs, build: "20260102-clean", install, names: none, timeoutMs: 0 }), /still running/);
    write(join(dirs.config, "control_endpoint"), "{}");
    // A development run is found by its program's name.
    const dev = () => ["explorer", "chappa-ai-desktop"];
    assert.throws(() => promote({ home, dirs, build: "20260102-clean", install, names: dev, timeoutMs: 0 }), /chappa-ai-desktop/);
    assert.equal(existsSync(join(home, "backups")), false);
  } finally {
    rmSync(base, { recursive: true, force: true });
  }
});

test("promote installs an installer it is given, once the app has closed", () => {
  const base = scratch();
  try {
    const { dirs } = fakeInstalled(base);
    write(join(dirs.config, "control_endpoint"), "{}");
    const home = join(base, "channels");
    const file = join(base, "chappa-ai_0.2.0_x64-setup.exe");
    write(file, "given installer");
    let polls = 0;
    const names = () => (polls++ < 2 ? ["chappa-ai"] : []);
    const got = [];
    const r = promote({ home, dirs, installer: file, install: (f) => got.push(readFileSync(f, "utf8")), names, timeoutMs: 60000 });
    assert.ok(polls >= 3);
    assert.deepEqual(got, ["given installer"]);
    assert.ok(existsSync(join(r.backup, "backup.json")));
  } finally {
    rmSync(base, { recursive: true, force: true });
  }
});

test("the test channel's build config gives it its own name, identifier, title and icons", () => {
  const base = JSON.parse(readFileSync(join(desktop, "src-tauri", "tauri.conf.json"), "utf8"));
  const test = JSON.parse(readFileSync(join(desktop, "src-tauri", "tauri.test.conf.json"), "utf8"));
  assert.notEqual(test.identifier, base.identifier);
  assert.equal(test.identifier, "com.chappa-ai.desktop.test");
  assert.notEqual(test.productName, base.productName);
  assert.match(test.app.windows[0].title, / Test$/);
  for (const icon of test.bundle.icon) {
    assert.ok(existsSync(join(desktop, "src-tauri", icon)), icon);
    assert.ok(!base.bundle.icon.includes(icon), icon);
  }
  // Nothing machine-wide that two channels would fight over: no file
  // associations, deep links, autostart or single-instance plugin.
  for (const conf of [base, test]) {
    assert.equal(conf.bundle.fileAssociations, undefined);
    assert.equal(conf.plugins, undefined);
  }
  const cargo = readFileSync(join(desktop, "src-tauri", "Cargo.toml"), "utf8");
  for (const plugin of ["single-instance", "autostart", "deep-link"]) {
    assert.ok(!cargo.includes(`tauri-plugin-${plugin}`), plugin);
  }
});
