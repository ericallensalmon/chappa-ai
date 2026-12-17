// `npm run build`: the installable bundles, with the `chappa-ai-mcp` server
// inside them beside the app's own executable, where the app looks for it
// (agents reach the app through it).
//
// It builds the server first, then runs `tauri build` with the arguments
// given here (`npm run build -- --bundles dmg`) plus a config naming the
// built server for this platform's bundles:
// - macOS: Contents/MacOS/chappa-ai-mcp in the .app (and so in the .dmg);
// - Linux: /usr/bin/chappa-ai-mcp in the .deb, .rpm and AppImage;
// - Windows: chappa-ai-mcp.exe in the install folder (an installer resource).
//
// Not a Tauri sidecar (`bundle.externalBin`): a sidecar is copied into
// `target/<profile>/` under its bundled name, which is the name of the
// workspace's own `chappa-ai-mcp` binary there, and every cargo build of the
// app would need the target-suffixed copy to exist first.
//
// Contained agents mount static Linux builds of the gateway, the broker
// command and the MCP server into their containers, on every OS (on Windows
// and macOS the containers run in podman's machine VM). They are built
// elsewhere (cross-compiled for Linux, musl) and named here by
// CHAPPA_LINUX_HELPERS: a folder with `linux-x86_64/` (and optionally
// `linux-aarch64/`) holding the three programs. They become resources at
// `helpers/<arch>/<program>`, where the app looks for them. Without the
// variable the bundle is built without them and says so; contained launches
// from it then refuse with the reason.

import { execFileSync, spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const desktop = join(dirname(fileURLToPath(import.meta.url)), "..");
const NAME = "chappa-ai-mcp";
const args = process.argv.slice(2);

/** The value after `--target`/`-t` (or `--target=`), else null. */
function targetArg(list) {
  for (let i = 0; i < list.length; i++) {
    const a = list[i];
    if (a === "--target" || a === "-t") return list[i + 1] ?? null;
    if (a.startsWith("--target=")) return a.slice("--target=".length);
  }
  return null;
}

function hostTriple() {
  const info = execFileSync("rustc", ["-vV"], { encoding: "utf8" });
  const line = info.split(/\r?\n/).find((l) => l.startsWith("host: "));
  if (!line) throw new Error("rustc -vV printed no host triple");
  return line.slice("host: ".length).trim();
}

const target = targetArg(args);
const triple = target ?? hostTriple();
if (triple.startsWith("universal-")) {
  throw new Error(`${triple}: build the server per architecture first; not supported here`);
}
const debug = args.includes("--debug") || args.includes("-d");

// Cargo's progress goes to stderr; stdout carries one JSON message per line,
// among them the artifact naming the built executable.
const cargo = ["build", "-p", NAME, "--bin", NAME, "--message-format=json-render-diagnostics"];
if (!debug) cargo.push("--release");
if (target) cargo.push("--target", target);
const out = execFileSync("cargo", cargo, {
  cwd: desktop,
  encoding: "utf8",
  stdio: ["ignore", "pipe", "inherit"],
  maxBuffer: 64 * 1024 * 1024,
});
let server = null;
for (const line of out.split(/\r?\n/)) {
  if (!line.startsWith("{")) continue;
  const msg = JSON.parse(line);
  if (msg.reason === "compiler-artifact" && msg.target?.name === NAME && msg.executable) {
    server = msg.executable;
  }
}
if (!server) throw new Error(`cargo reported no ${NAME} executable`);

let bundle;
if (triple.includes("apple-darwin")) {
  bundle = { macOS: { files: { [`MacOS/${NAME}`]: server } } };
} else if (triple.includes("windows")) {
  bundle = { resources: { [server]: `${NAME}.exe` } };
} else {
  const files = { [`/usr/bin/${NAME}`]: server };
  bundle = { linux: { deb: { files }, rpm: { files }, appimage: { files } } };
}
console.log(`bundling ${server}`);

const HELPERS = ["chappa-gateway", "broker", "chappa-ai-mcp"];
const helperRoot = process.env.CHAPPA_LINUX_HELPERS;
if (helperRoot) {
  const resources = { ...(bundle.resources ?? {}) };
  let found = 0;
  for (const arch of ["linux-x86_64", "linux-aarch64"]) {
    const dir = join(helperRoot, arch);
    if (!existsSync(dir)) continue;
    for (const name of HELPERS) {
      const file = join(dir, name);
      if (!existsSync(file)) throw new Error(`${file} is missing (CHAPPA_LINUX_HELPERS)`);
      resources[file] = `helpers/${arch}/${name}`;
      found++;
    }
  }
  if (!found) throw new Error(`${helperRoot} holds no linux-x86_64/ or linux-aarch64/ helpers`);
  bundle.resources = resources;
  console.log(`bundling ${found} contained-agent helpers from ${helperRoot}`);
} else {
  console.warn("CHAPPA_LINUX_HELPERS is not set: the bundle has no contained-agent helpers");
}

const cli = join(desktop, "node_modules", "@tauri-apps", "cli", "tauri.js");
const run = spawnSync(
  process.execPath,
  [cli, "build", "--config", JSON.stringify({ bundle }), ...args],
  { cwd: desktop, stdio: "inherit" },
);
if (run.error) throw run.error;
process.exit(run.status ?? 1);
