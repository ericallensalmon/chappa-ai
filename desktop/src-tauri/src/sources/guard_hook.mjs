// Loaded by Node before a source's own code (`--import` in NODE_OPTIONS,
// so worker threads load it too). Every module the source loads, in any
// thread and by any route (a static import, `import()` with a computed
// name, `require`, a worker's entry), is checked against the files the
// source was trusted with: a module that is not one of them, or whose bytes
// changed since, is refused with an error instead of running. The list of
// trusted files is named in this module's own URL (`?list=`), written by
// the app before the launch, in the app's own folder.
import { readFileSync } from "node:fs";
import { createHash } from "node:crypto";
import { registerHooks, syncBuiltinESMExports } from "node:module";
import { fileURLToPath } from "node:url";
import workerThreads from "node:worker_threads";

const listPath = new URL(import.meta.url).searchParams.get("list");
if (!listPath) throw new Error("the source guard was loaded without its list of trusted files");
const list = JSON.parse(readFileSync(listPath, "utf8"));
// Windows paths compare without case, as the file system does.
const fold = process.platform === "win32" ? (p) => p.toLowerCase() : (p) => p;
const trusted = new Map(Object.entries(list.files).map(([path, sha256]) => [fold(path), sha256]));
const ownOptions = process.env.NODE_OPTIONS;

function refuse(url, why) {
  const error = new Error(`${url} was not loaded: ${why}`);
  error.code = "ERR_CHAPPA_UNTRUSTED_MODULE";
  throw error;
}

function sha256(source) {
  const bytes = typeof source === "string" ? Buffer.from(source, "utf8") : Buffer.from(source.buffer, source.byteOffset, source.byteLength);
  return createHash("sha256").update(bytes).digest("hex");
}

registerHooks({
  load(url, context, nextLoad) {
    if (url.startsWith("node:")) return nextLoad(url, context);
    if (!url.startsWith("file:")) refuse(url, "a source loads only the files it was trusted with");
    const path = fileURLToPath(url);
    const want = trusted.get(fold(path));
    if (!want) refuse(url, "it is not one of the files this source was trusted with");
    const result = nextLoad(url, context);
    // The bytes checked are the bytes that run: what Node read, or, when
    // it hands the reading on, what is read here and handed back.
    const source = result.source ?? readFileSync(path);
    if (sha256(source) !== want) {
      refuse(url, "it changed since this source was trusted; restart the source to review it");
    }
    return { ...result, source };
  },
});

// A worker started with its own environment or options would start
// without this module. Every worker gets this guard's NODE_OPTIONS, and a
// worker made from code text (nothing on disk to check) is refused.
const Original = workerThreads.Worker;
class Worker extends Original {
  constructor(filename, options = {}) {
    if (options?.eval) refuse("a worker from code text", "only files this source was trusted with run");
    const env = options?.env;
    if (env === undefined || env === workerThreads.SHARE_ENV) {
      process.env.NODE_OPTIONS = ownOptions;
      super(filename, options);
    } else {
      super(filename, { ...options, env: { ...env, NODE_OPTIONS: ownOptions } });
    }
  }
}
workerThreads.Worker = Worker;
syncBuiltinESMExports();
