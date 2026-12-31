# Writing a source

A source is a local process that tells Chappa'Ai about work items, pull
requests, things that need attention and the state of an environment. The
app owns the views, polling, notifications and every safety check; the
source owns the data and any vendor quirk. A source speaks JSON over HTTP
on a loopback port. It can be written in any language.

The wire shapes are in `desktop/ui/src/sources/types.ts`. A complete
working example is in `fixture/`.

## Lifecycle

A source is a command in `chappa.yml` with a `source:` key:

```yaml
processes:
  my-source:
    command: [node, sources/my-source/index.mjs]
    source: {}
```

A source can only read and load what the person trusted. A Node source
(its command is `node <script>` with nothing between, as a list or a plain
line) runs under Node's permission model: it reads only inside the project
or workspace folder, starts no program, worker thread or native add-on,
and every module it loads is checked against the trusted files as they
were. The installed packages it imports are part of that: each package
found in `node_modules` from the importing file (as Node finds it), every
file in it, and the packages it depends on, in turn. An install that
changes one of them asks again, naming the package; a package the source
does not import is refused if it loads it, as is a native add-on (`.node`)
or a package linked in from outside the folder. Declare anything more
under `needs`; it is part of the trust and shown in the prompt:

```yaml
    source:
      needs: [worker, "fs_write:.cache/my-source"]
```

- `worker`: start worker threads (each loads through the same check).
- `fs_write:<path>`: write under this path inside the folder (made when
  missing).
- `fs_read:<file>`: read this one file outside the folder, as `~/…` (your
  home folder) or by its full path; no `..`, no `*`. It is meant for a
  settings file with a credential, which has no place in a project. Before
  each start the app checks that the file exists, is no link, is none of
  the app's own files and can be read by you alone; otherwise the source is
  not started and the reason says what to do (`chmod 600 <file>`; on
  Windows `icacls <file> /inheritance:r /grant:r "%USERNAME%:F"`).
- `service:<name>`: call this credential broker service through the app
  (see [Calling a service through the broker](#calling-a-service-through-the-broker)).
  The token stays in the app; any source may declare it.
- `child_process`, `addons`: start programs, load native add-ons. Node
  cannot hold what those do, so such a source is trusted by its whole
  folder (and the installed packages its script reaches), like a source in
  another language: any change there asks again.

### Calling a service through the broker

A source that needs a service's token (an issue tracker, a forge) should
not hold it. Declare the service, by its credential broker name, under
`needs`, and let the app add the token:

```yaml
broker:
  services:
    forge:
      http: { base: "https://forge.example.test", auth: token }
      rules:
        - allow: GET /api/v1/*
processes:
  my-source:
    command: [node, tools/my-source/index.mjs]
    source:
      needs: ["service:forge"]
```

Set the token once in **Settings ▸ Credentials** (the service's row,
"Set token"): it is kept in the OS keychain for that service and its host
only. The declaration is part of the source's trust, and the prompt says
which services it may call.

A source that declares a service is started with two more variables:
`CHAPPA_BROKER_ADDR` (the app's link, `127.0.0.1:<port>`) and
`CHAPPA_BROKER_SECRET` (64 hex characters, new on every start). Every
request carries `Authorization: Bearer <CHAPPA_BROKER_SECRET>`:

- `GET /chappa/v1/services`: the services it declares, each
  `{"name", "base", "tokenSet"}` (or `{"name", "problem"}`). This one is
  answered before the source is trusted, so it can name its link hosts in
  its manifest. Never a token.
- `<METHOD> /service/<name>/<path under the base>[?query]`: one call. The
  app sends it to the service's base with the token in the service's
  header, and passes back the status, the body and `Content-Type`,
  `X-Total-Count`, `Link`, `Retry-After`, `ETag` and `Last-Modified`. A body
  goes with `Content-Length` (at most 1 MiB).

What the app holds a call to:

- only the source started with that secret, only the services it
  declares, and only while you trust it as it runs now; until then every
  call is refused;
- the service's rules decide, as for any other caller: a call they allow
  goes at once, a gated one waits in your list (the request is held until
  you decide), a denied one is refused; each is in the audit log, as
  `source <label>`;
- the service's base only: https verified against the system's
  certificate authorities (install your own authority there), or plain
  http to this machine, or plain http to a server on your own network
  once you allow it (below); no redirect is followed: one under the base
  comes back pointing at the link, one anywhere else is refused;
- of what the source sends, only the path, the body and `Accept`,
  `Content-Type`, `If-None-Match` and `If-Modified-Since` go on; every
  occurrence of the token (and of the header that carries it) in what comes
  back is replaced.

An answer the app makes itself (a refusal) has `X-Chappa-Broker: refused`
and `{"kind": "refused", "message"}`; any other status is the service's.

**The right setup is https on the server**, with a certificate the system
trusts (your own authority installed in the system's trust store is fine).
A server that has only plain http on your own network can still be a
service, as a stopgap: its token then travels unencrypted, and anyone on
that network can read it and change the replies. The broker sends nothing
there until you allow it in **Settings ▸ Credentials**: per service, the
one host and port of its base, on a private address (`10.0.0.0/8`,
`172.16.0.0/12`, `192.168.0.0/16`, `fc00::/7`; link-local and
`100.64.0.0/10` are not), approved with your security key. Taking it back
needs no key. A base on a public address is refused outright, and a name is
looked up again at every request: one that now points at a public address
carries nothing there. The services list says `networkHost` and
`networkAllowed` for such a service, and the trust prompt says it. A
certificate authority of your own per service (rather than the system's)
is not offered.

### Writing to a forge

A source that reads a forge can also open a pull request (draft or
ready), post review comments and reply in a thread. These are the only
writes the app knows: there is no merge, and a review is always a
comment, never an approval. Each is a fixed endpoint in the manifest,
under `writes`, naming the credential broker service its forge call goes
through:

```json
"writes": [
  { "op": "open-pr", "path": "/api/writes/open-pr", "mutates": true, "service": "forge" },
  { "op": "review-comments", "path": "/api/writes/review-comments", "mutates": true, "service": "forge" },
  { "op": "reply", "path": "/api/writes/reply", "mutates": true, "service": "forge" }
]
```

The writes are part of what the person trusts: the prompt lists each one
and its service, and declaring a write, moving it or naming another
service asks again. An entry with an `op` the app does not know, or not
marked `mutates: true`, is never callable; one that names no service, or
a service the source does not declare under its `needs`, is refused at
every call. An attached source has no link to the broker, so its writes
are refused too.

What the app holds a write to, before anything is sent:

- only the person at the app asks for one; an agent cannot, and holds no
  forge credential;
- it first asks the source for the preview (`preview: true`; the source
  changes nothing for it) and shows its title, the forge call and the text
  exactly as posted;
- the call itself goes only with `confirmed: true`, and only when the
  person confirmed that preview of exactly this write, shown just now;
- the comment kind label and the addressee are added by the app, to every
  comment (`[question] @alice ...`): the source posts the text it is given.

The request is `POST <path>` with `X-Chappa-Actor` and
`{op, write, preview | confirmed}` (`WriteRequest` in `types.ts`). A source
refuses an actor other than `human:...` (403 `people-only`) and a call
without `confirmed: true` (409 `not-confirmed`), checks the write again,
and sends the forge call through the app's link to the named service
(see [Calling a service through the broker](#calling-a-service-through-the-broker)),
never with a login or token of its own. A source that reads through the
person's command-line login does not write with it. The service's rules
decide each call and the broker's audit log records it; while the forge
limits requests the write waits for the source's hold to end, like a read
(up to 15 s, then 429 `rate-limited`: nothing was posted). A 503 is "may or
may not have been posted" and is never retried.

The rules the service needs, allowing exactly these calls and denying any
merge (a deny wins over any allow in its layer, so a broad rule cannot let
a merge through). Adding allow rules to a service is a loosening, which
asks for your security key. For a GitHub service (base
`https://api.github.com`, or `https://<host>/api/v3`):

```yaml
      rules:
        - allow: POST /repos/{owner}/{repo}/pulls
        - allow: GET /repos/{owner}/{repo}/pulls/{id:number}
        - allow: POST /repos/{owner}/{repo}/pulls/{id:number}/comments
        - allow: POST /repos/{owner}/{repo}/pulls/{id:number}/comments/{comment:number}/replies
        - allow: POST /repos/{owner}/{repo}/issues/{id:number}/comments
        - deny: PUT /repos/{owner}/{repo}/pulls/{id:number}/merge
        - deny: POST /repos/{owner}/{repo}/merges
        - deny: POST /repos/{owner}/{repo}/pulls/{id:number}/reviews
        - deny: POST /graphql
```

For a Forgejo or Gitea service (base the server's address):

```yaml
      rules:
        - allow: GET /api/v1/*
        - allow: POST /api/v1/repos/{owner}/{repo}/pulls
        - allow: POST /api/v1/repos/{owner}/{repo}/pulls/{id:number}/reviews
        - allow: POST /api/v1/repos/{owner}/{repo}/issues/{id:number}/comments
        - deny: POST /api/v1/repos/{owner}/{repo}/pulls/{id:number}/merge
        - deny: POST /api/v1/repos/{owner}/{repo}/pulls/{id:number}/reviews/{review:number}
```

On Forgejo and Gitea line comments, and replies in a line thread, are a
review: the review call says in its body whether it approves, which a rule
does not read. The shipped source only ever sends comment reviews, and each
one is in the audit log. GitHub line comments and replies have calls of
their own, so a GitHub service denies reviews outright.

The one older write, the GitHub source's "Re-run failed jobs", is the
exception: it runs with `gh`'s login, as a person's confirmed click only,
never automatically.

### A smaller trust folder

In a large repository the whole folder can be over the cap (20,000 files
or 64 MiB, without `node_modules` and `.git`), and any edit anywhere in it
asks again. Declare `root:`, a folder inside the project or workspace
folder that holds the source's script, to tie the trust to that folder
instead:

```yaml
processes:
  status-source:
    command: [node, tools/status/index.mjs]
    source:
      root: tools/status
      needs: [child_process]
```

- Held by its whole folder (another language, `child_process`, `addons`,
  a shell line): every file in `tools/status` is part of the trust, with
  the same caps and skips, and for Node the files its script imports from
  elsewhere in the project and the installed packages it reaches. An edit
  elsewhere in the project no longer asks; an edit there does, also while
  it runs. Programs it starts from outside the folder are not covered by
  the trust, and the prompt says so.
- Held by Node: it may read only inside `tools/status` (not the whole
  project), and what its script loads from outside the folder is listed
  as not covered and refused when it loads, so its installed packages must
  be in the folder's own `node_modules`. `fs_write:` paths stay relative
  to the project or workspace folder.
- `root` is checked before anything starts: it must be written relative
  to the project or workspace folder, without `..`, reach no link or
  junction on the way down, stay inside the folder by its real path, and
  hold the script (for a program run directly, the program). Otherwise the
  source is refused with the reason; it is never widened to the whole
  folder.
- It is part of the trust, so adding or changing it asks again. The trust
  prompt names it ("trusted by the folder tools/status"), and so does the
  source's row in Settings ▸ Sources. Over the cap, the reason names the
  folder in use and, without `root:`, suggests declaring one.

The app starts it like any other command (and the usual trust prompt for
the project applies). Before it spawns, it picks a free loopback port and
a random 32-byte token and passes both in the environment:

| variable | value |
|---|---|
| `CHAPPA_SOURCE_ADDR` | `127.0.0.1:<port>`; bind exactly this address |
| `CHAPPA_SOURCE_TOKEN` | 64 lowercase hex characters (32 bytes) |

The stack runner (`chappa-stack serve` or `relay`) is the exception: it
gets no token in its environment. The app writes `{"token", "proofKey"}`
as JSON into an anonymous pipe that only the runner's process inherits,
closes its end, and names the pipe's descriptor (Unix) or handle (Windows)
in `CHAPPA_LAUNCH_PIPE`; the runner reads it to its end at startup. The
proof key MACs the person's proof on the runner's gated calls.

The source is ready when the identity check below answers. Only loopback
addresses are accepted. A source that exits is restarted like any command.
A server started elsewhere can instead be attached in Settings, with an
address and an owner-only token file.

## Proving identity

Another program could grab the port before the source does, so the app
never sends the token to a server that has not proved it knows it. The
app first calls, with no token:

```
GET /chappa/v1/identity?challenge=<64 lowercase hex chars>
```

and the source answers `{"proof": "<hex>"}`:

```
key   = HMAC-SHA256(key = token bytes, message = "chappa source identity v1")
proof = lowercase hex of HMAC-SHA256(key, challenge_hex || 0x00 || addr)
```

Token bytes are the 32 bytes the hex value decodes to. `challenge_hex` is
the challenge string exactly as received (not decoded). `addr` is the
literal `CHAPPA_SOURCE_ADDR` string. Reject a challenge that is not 64
lowercase hex characters with `400`. In Node:

```js
import { createHmac } from "node:crypto";

const key = createHmac("sha256", Buffer.from(token, "hex"))
  .update("chappa source identity v1").digest();
const proof = createHmac("sha256", key)
  .update(challenge).update(Buffer.from([0])).update(addr).digest("hex");
```

`lib/identity.mjs` is this helper, ready to copy. Test vectors for any
language are in `fixture/test/identity-vectors.json`: a JSON array of
`{token, challenge, addr, proof}`.

After a good proof the app sends `Authorization: Bearer <token>` on every
other request. Answer `401` to anything without it, comparing in constant
time.

## The manifest

`GET /chappa/v1/manifest` returns what the source offers:

```json
{
  "contract": 1,
  "source": { "id": "github", "label": "GitHub", "version": "0.1.0" },
  "views": {
    "work":        { "list": "/api/work", "item": "/api/work/{key}", "pollSeconds": 60 },
    "prs":         { "list": "/api/prs", "pollSeconds": 300 },
    "attention":   { "list": "/api/attention" },
    "environment": { "list": "/api/env", "pollSeconds": 120 }
  },
  "workflows": "/api/workflows",
  "actions": "/api/actions",
  "jobs": "/api/jobs/{id}",
  "linkHosts": ["github.com"],
  "roots": []
}
```

Every view is optional, and `pollSeconds` (default 60) is clamped to
15..3600. The
list of endpoints is closed: the app calls only the paths named here.
`linkHosts` and `roots` are what the source asks to be allowed to open
and launch in; the user approves them (shown with the view list) and
the approval covers exactly what was shown, so changing them asks again.
An untrusted source is not polled.
`fields` declares item fields automations may route on (see
[Fields for automations](#fields-for-automations)).

A `linkHosts` entry is a host, optionally with a port, matched exactly
(`github.com` does not cover `api.github.com`). `host:*` means any port on
that host, the default one included; the trust dialog shows it as "any
port on host". It is accepted only on a host that names one party: this
machine (`localhost`, `127.0.0.1`, `[::1]`), an IP literal, or a name of
two or more labels that is not a public suffix (`dev.example.test:*` is
fine, `test:*`, `co.uk:*` and `devbox:*` are not). Any other `*`, a bare
`*` included, makes the manifest unusable. Links still need `https`, or
plain `http` to this machine, or plain `http` to one exact host and port on
your own network that you allowed in Settings ▸ Security ▸ Links on your
network (off by default, asks for your security key; only private
addresses, checked again each time a link opens, because anyone on that
network can read or change what such a page shows).

### Issue keys

A tracker can make its keys links wherever the app draws a pull request's
title or branch (and a work item's title), whether or not the item is in
the Work list:

```json
"issueKeys": { "pattern": "[A-Z]{2,5}-[0-9]{1,6}", "url": "https://tracker.example/browse/{key}" }
```

`url` holds `{key}` exactly once, after the host, and its host must be one
of `linkHosts` (https, or plain http only to `localhost` or a loopback
address); the key is percent-encoded into the slot. Keys link only while
the source is trusted, each through the same host check as every other
link, and the text around them stays plain text.

`pattern` is not a general regular expression: titles are scanned in the
webview, where a pattern that backtracks could stall the page, so it is a
short sequence of parts that matches in one pass:

- a part is a letter, a digit, `-`, `_`, `#` or `!`; `\d` (a digit); or a
  set like `[A-Z0-9_]` (letters, digits, `_`, ranges within one kind);
- it may be followed by `{n}` or `{n,m}`, 1 ≤ n ≤ m ≤ 32 (no `+`, `*`, `?`,
  groups or `|`: every count is bounded and never zero);
- at most 8 parts and 64 characters, matching at least two characters;
- a part whose count can vary must not share a character with the next
  part (`[A-Z][A-Z0-9]{1,9}-[0-9]{1,7}` is fine, `[A-Z0-9]{1,9}[0-9]{1,3}`
  is not).

A key must not run on into a letter or digit on either side (`ABC-1` is not
found inside `XABC-12`). A pattern or URL outside these rules makes the
manifest unusable, with the reason. The entry is part of what the person
trusts: the trust prompt shows the pattern and the host its links open on,
and a source that adds, changes or drops it is asked about again. A source
without one keeps the trust it had.

Every list response is `{ "freshness": {...}, "items": [...] }` plus
view-specific fields (`banners`, or for the environment `groups`,
`components`, `actions`, `summary`, `facts`, `alerts`, `dataSafety`,
`secretScan`). Unknown fields are ignored.
A non-2xx reply carries `{kind, message, detail?}`.

## Actions

Items, pull requests, components and banners carry `actions`. Five kinds:

- `agent`: start an agent in `cwd` with a first `prompt` (optional
  `tool` name, `title`, `env`).
- `terminal`: open a terminal in `cwd`, optionally running `command`
  (argv, never a shell string; optional `env`).
- `endpoint`: the app calls the source.
- `link`: open an `https` URL on a trusted host.
- `panel`: open a drill-in page served by `endpoint`; it returns
  `{title, freshness, sections, banners?, actions?}`. The page's path
  must be named by a `panel` action in one of the source's view
  answers (a page naming another page does not make it fetchable on
  its own). The page's actions, its banners' and its sections' run like
  any other, with `target: {view: "panel:<endpoint>", key: null}`.

A section's row may carry `actions` of its own (a repository's terminal,
"Add" on a repository the item lacks): they are drawn on that row, named
for it to a screen reader ("Add (web)"), and belong to whatever holds the
section, exactly like the section's own actions. Rows under a section's
`more` fold with it, so a long list of such rows reads as one line
("+7 repositories not in this item") until it is opened.

An action may name another action of the same list as the one it belongs
under: `"menu": "activate"` draws it in the ▾ menu beside the Activate
button instead of as a button of its own (the menu opens with Enter,
Space or ↓, and Escape closes it). When the action it names is not drawn
there, it is drawn as an ordinary button, so the grouping never hides
anything. It is a hint for the button bar only; every entry is judged and
run like any other.

Who an action belongs to decides its `target.key`: an item's own
actions and its sections' carry the item's key (`key`, else `id`; a
pull request's is `forge:repo:number`). A view's own actions, its
banners' and its `facts`' carry `key: null`: a banner or a section is
part of what holds it, and its `id` only names it.

The app checks every `cwd` against the open projects, their git
worktrees and the approved roots, shows an agent's prompt before it
runs, and refuses links to hosts that were not approved. A prompt may
hold line breaks but no other control character and no character that
draws as nothing (zero-width, bidi, tag, filler or variation characters);
an `env` value is one line of visible text; the same goes for
`source.id` and `source.label`. An action or manifest breaking these
rules is refused, so what the person reads is what the agent gets.

### Endpoint actions

The app calls `POST {actions}` with:

```json
{ "id": "approve", "target": { "view": "work", "key": "ABC-1" },
  "params": {}, "note": "optional text", "confirmed": true }
```

An action that changes something declares `mutates: true` and a
`confirm` question; the app does not show it without one. `confirmed:
true` is sent only after the user accepts the question, and the source
must refuse a mutating call without it (the fixture answers `409`).
Reply with one of:

- `200 {message?}`: done.
- `202 {jobId}`: started. The app polls `GET {jobs}` (with `{id}`
  replaced) until it answers `{state: "done"|"failed", log?}`; while
  working it answers `{state: "running"}`.
- `202 {jobId, run: {argv, cwd, env?, title?}}`: started, and the app
  should run the job's command. It checks `cwd`, runs `argv` (no
  shell) in a pane with `env` added, and when the command exits posts
  `{exitCode, endedUtc, output}` to `POST {jobs}` (same path as the
  poll). Until then answer `running`. Send `run` only when the request
  carries `X-Chappa-Runs-Jobs: 1`; without that header the caller
  cannot host a pane, so run the job yourself and answer `202 {jobId}`.
- `503`: the outcome is uncertain. The app tells the user it may or may
  not have happened and never retries a mutating call itself.

A job that ends `done` may say what it came to in one line, `summary`, in
its `GET {jobs}` answer or in the answer to the exit report: the app's
done message reads "<job>: <summary>" instead of "<job>: done" (one line of
visible text, at most 200 characters, else it is not shown). Say it when
"done" would mislead: an activation that left a stopped stack stopped
answers "Activated in slot 0; the stack is stopped — press Up".

A job that did what it was asked but had something not apply (a data seed
that failed) answers `{state: "done", outcome: "warnings", warnings:
[...]}`, in the poll or in the answer to the exit report: the app shows it
as done with warnings, a warning toast with its `summary`, and keeps its
pane open. A caller that knows only `done` and `failed` still reads it as
done.

An endpoint action with `note: "required"` asks the user for a note
before it is sent; the source refuses the call without one.

An endpoint action whose question depends on the row as it is when it
is clicked (which branches a work item has now, which steps would run)
declares `"preview": true`. On a click the app first calls the source
with the same body plus `"preview": true` and never `confirmed`; the
source changes nothing and answers `200 {confirm, params?, inputs?}`:
the question (it may hold line breaks, one step per line; no other
control character and nothing that does not show as itself), the params
the confirmed call carries (a fingerprint of what was shown, say), and
inputs read like declared ones. The dialog shows that question and those
inputs, and the confirmed call carries the action's params, then the
preview's, then the answers. The app keeps the preview for that one call
(and for half an hour at most): a call without a preview just shown, or a
second call on one preview, is not sent. The action's own `confirm` is
only what an app without previews shows; refuse a confirmed call whose
params do not match what you would show now. Declaring `preview` on an
item action is part of what the user trusts.

An endpoint action with `disabled: "<reason>"` is drawn disabled, the
reason as its tooltip, and the app refuses a call to it without sending
anything; send it without the field once it can run (the next poll
enables the button). The reason is trimmed, control characters are
dropped and it is cut at 200 characters; any value but a string makes the
action unusable. Refuse such a call yourself too.

An endpoint action can ask for values in its dialog with `inputs`:

```json
{ "kind": "endpoint", "id": "seed", "label": "Seed", "mutates": true,
  "confirm": "Seed the database", "params": { "slot": 0 },
  "inputs": [
    { "name": "profile", "label": "Profile", "kind": "choice", "required": true,
      "options": [{ "value": "small", "label": "Small" }, { "value": "big", "label": "Big" }], "default": "small" },
    { "name": "seeds", "label": "Seeds", "kind": "multi",
      "options": [{ "value": "db/empty", "label": "empty" }] },
    { "name": "why", "label": "Why", "kind": "text", "max": 80 },
    { "name": "count", "label": "Count", "kind": "number", "max": 50 }
  ] }
```

`kind` is `choice` (one of `options`), `multi` (any of them, each once),
`text` (one line, at most `max` characters, 200 when no `max` is given)
or `number` (at most `max` when given). `name` is `[A-Za-z0-9._:/-]`, at
most 100 characters, unique in the action; a `default` must be a value
its input takes. An action whose `inputs` are malformed is not offered
(an item action with them makes the manifest unusable). The app shows
the inputs in the confirm dialog, checks each value against what was
declared before the call (a missing required value, an unknown option,
text that is too long or not one line, a number over `max`: the call is
not made), and sends them merged into `params`, an input replacing a
fixed param of the same name. An input left empty is left out. Check the
values again yourself: the app's check is a courtesy, not a guarantee.

Every actions call names who asked for it in an `X-Chappa-Actor` request
header: `human:<OS user name>` for an action the person ran from the app,
`agent:<actor id>` for one an agent caused (no agent can run a source
action today, so every call is `human:` for now). The value is printable
ASCII, at most 80 characters. A source that lets only people make some
moves (a review gate, an acknowledgement) refuses a call whose header is
missing or does not start with `human:`. The header is the app's word,
not proof: it says who the app was acting for.

## Notices

Some problems are not about one view: a refused API key, an expired
sign-in, a server the source depends on being down. Repeating them on
every view, or leaving them on one the person is not looking at, misses
them. Declare a path in the manifest, `"notices": "/api/notices"`, and
answer it with every notice that holds now:

```json
{ "notices": [
  { "id": "api-key", "level": "error", "title": "The API key was refused",
    "detail": "Rotate it in the vault, then reload.",
    "action": { "kind": "endpoint", "id": "reload-keys", "label": "Reload keys", "mutates": false } }
] }
```

- The app reads it every 30 seconds, and with the views after an action
  or a refresh. Each notice is shown once as a toast and stays under
  "Active notices" in the notifications drawer while it holds. The same
  notice again is not shown again; a change to its level, title, detail
  or action is, once.
- Leave a notice out of the answer to withdraw it: its toast and its
  entry go. Listing it again later shows it again.
- `id`: letters, digits and `._:/-`, at most 100 characters. `level`:
  `info` (the default), `warn` or `error`; a notice with another level,
  or without an id or a title, is left out (and logged).
- Text is plain text, never markup: control characters become spaces and
  characters that draw as nothing are dropped; `title` is one line of at
  most 120 characters, `detail` at most 6 lines and 600 characters, each
  cut with `…`.
- At most 8 notices per source; the rest of an answer is left out. At
  most 3 toasts per source a minute: a new or changed notice past that
  goes to the drawer without a toast.
- `action` (optional, one): an `endpoint` or a `link`, judged, confirmed
  and run like any other action of the source. It is called with
  `target: {view: "notices", key: <the notice id>}`. An `agent`,
  `terminal` or `panel` action is left out of a notice (the notice is
  kept).
- `settings` (optional): the app's settings page where the person fixes
  it, `credentials` or `sources`. The app adds its own "Open Settings ▸
  Credentials" button; it only opens the page. Any other value is left out
  (the notice is kept).
- A `warn` or `error` notice also stands in the notification bell (counted
  until read, under the source's name) while it is listed; clicking it
  opens its settings page, else Needs you when it has an action, else
  Settings ▸ Sources. One with an action or a settings page is a row in
  **Needs you** while it is listed. Listing it again unchanged is not news;
  leaving it out takes it out of both. `info` notices stay in the toast and
  the drawer's "Active notices".
- Every toast and entry starts with "From the source <name>" and is drawn
  like the app's other messages, never like its trust or security
  questions. An untrusted source's notices are not read at all.
- The path is part of what the person trusts: adding it, or moving it,
  asks again.

## Shaping the Work and PRs pages

A view in the manifest may also say how its page looks. Every field is
optional; a manifest without them draws exactly as before, and a value
the app does not know (a later column kind, a misspelt layout) falls back
to the default rather than making the manifest unusable.

```json
"prs": {
  "list": "/api/prs",
  "headerActions": [
    { "kind": "endpoint", "id": "request-reviews", "label": "Request reviews",
      "mutates": true, "confirm": "Ask the default reviewers on every draft?" }
  ],
  "layout": "table",
  "columns": [
    { "key": "repo", "label": "Repo", "width": "narrow", "sortable": true },
    { "key": "title", "label": "Title", "width": "wide", "sortable": true },
    { "key": "author", "label": "Author", "kind": "user" },
    { "key": "size", "label": "Lines", "kind": "number", "sortable": true },
    { "key": "lastTouchedUtc", "label": "Updated", "kind": "date", "sortable": true }
  ],
  "sort": { "key": "lastTouchedUtc", "dir": "desc" },
  "primary": ["checks"]
}
```

- **`headerActions`** (any view): buttons in the page's header. They are
  the view's own actions, exactly like the ones a list answer carries at
  its top level: listed and judged with them (the header's first),
  confirmed when they change something, and called with `target: {view,
  key: null}`. A mutating one without `confirm` is not offered; an entry
  that is not a valid action, or repeats an id, is left out. Use ids no
  action of the answer uses: the header's wins. At most 8. They are not
  part of what the user trusts (a list answer can carry the same
  actions), so changing them does not ask for trust again. The Work, PRs
  and Environment pages draw them. On Environment the page header also
  holds the actions an answer offers the whole stack (its top-level
  `actions`), after the declared ones; a banner's or a section's actions
  stay on it. When two stacks shown together offer a button with the same
  label, each names its stack.
- **`layout: "table"`** with **`columns`** (Work and PRs): the page draws
  these columns instead of its built-in ones, still grouped as before
  (status groups, PR buckets), each group in the table's order. Columns
  take the shape of a table section's (`key`, `label`, `align`, `width`,
  `sortable`; at most 12) with `kind` one of `text`, `chip`, `date`,
  `user` (a person's name), `link`, `number`, `metric`. A column's `key`
  names a field of the item — Work: `key`, `title`, `type`, `status`,
  `localStatus`, `priority`, `labels`, `parent`, `reporter`,
  `assignedToMe`, `active`, `created`, `lastTouchedUtc`, `url`, `folder`,
  `branches`, `prs`, `source`; PRs: `repo`, `forge`, `project`, `number`,
  `title`, `author`, `branch`, `sourceBranch`, `state`, `status`,
  `votes`, `comments`, `why`, `items`, `lastTouchedUtc` (also `age`),
  `url`, `source` — or one of the item's own `cells` (an item or PR may
  carry `cells: {key: Cell}`, read like a table section's; a cell there
  takes the place of the field of the same name). The `title` column
  (else the first) holds the button that opens the item, so a click or
  Enter on it opens the detail as in the list; a PR's title cell keeps
  its author and branch line and its why line under it. `sort` names the
  starting order; a sortable header cycles ascending, descending, as
  sent. When several sources feed the page, the first one (in the
  Settings order) whose view declares a table decides the columns; the
  others' rows fill them from their own fields.
- **`primary`** (Work and PRs): up to two item action ids drawn as
  buttons on every row that carries them, beside its Open (not only in
  the item's page). They are the row's own actions, judged, confirmed and
  run like the same buttons anywhere else; one the app will not run is
  drawn disabled with the reason. Nothing runs until it is clicked.

Under each pull request's title the PRs page shows who opened it with
`sourceBranch → targetBranch`, and on the next line the `reasons` no chip
already says; each stays one line, the whole text in its tooltip.

A source that reads review threads places a pull request by who spoke
last in its unresolved threads, the same way in every source:

- On your own pull request, every thread whose last comment is someone
  else's waits on you: it counts in `threads.needsMe` and makes the PR
  `action` ("N threads to answer").
- On someone else's pull request only the threads you started count.
  When the PR's author has the last word, the author answered you: bucket
  `replied` (chip "author replied", needs you). When anyone else (another
  reviewer, a bot) has the last word, bucket `otherreplies` (chip
  "replied"), listed in Needs you after the author's answers and the
  reviews asked of you, and it does not count in `threads.needsMe`. When
  you have the last word, neither: the ball is with the others.

A source that cannot tell who wrote a thread's last comment leaves both
buckets out rather than guess.

On the person's own open pull request (`role: "mine"`) a source may list
the review feedback that waits on them as `feedback`: one entry per
unresolved thread whose last comment is someone else's, that comment.
Automations answer it (an intake rule `on: pr-feedback`). Each entry:

```json
{ "id": 1234, "thread": "PRRT_kw", "round": 5678, "author": "kim",
  "association": "member", "path": "src/a.ts", "line": 42,
  "body": "Rename this.", "created": "2026-01-02T10:00:00Z" }
```

`id` is the forge's number for the comment (a reply in its thread answers
it), `thread` the thread's id, `round` the review it was submitted with,
`association` the author's standing in the repository, lowercase (`owner`,
`member`, `collaborator`, `contributor`, `none`). `id`, `author` and `body`
are required; at most 50 entries, a `body` of at most 4000 characters. The
app acts by default only on comments from people asked to review the pull
request (`reviewers` with `required: true`) or with a say in its repository
(`owner`, `member`, `collaborator`); the text is untrusted and only ever
quoted to an agent. The GitHub source lists it; the Forgejo source does not
read review threads yet.

A row of Work, PRs and Needs you can be copied (a right-click, its copy
button, or Ctrl+C / Ctrl+Shift+C with the row focused; Cmd on macOS):
its ID, its ID and title, its `url`, or a titled link. No field is
needed for it: the ID is a work item's `key`, a PR's `repo#number` (a
`number` that starts with its own mark, `#12` or `!12`, keeps it), and
an attention item's `id`; the link is the item's `url` (an attention
item's `opens.url`), copied only when it is http or https. Characters
that do not show as themselves are left out of a copied ID or title (the
confirmation says how many); a link carrying them, or spaces, is not
copied, and the app says why.

## Item versions

A work item or PR may carry `version`: a short string that changes
whenever the item does (an updated stamp, a revision number, a PR's head
commit). Automations start once per item version, so a new version is
what lets a changed item start a fresh automation run. Without it the app
uses a fingerprint of the fields that say an item changed: a work item's
`title`, `type`, `status`, `labels` and `lastTouchedUtc`; a PR's `title`,
`state`, `sourceBranch`, `targetBranch` and `lastTouchedUtc`. A `version`
over 200 characters is ignored in favour of the fingerprint.

## Fields for automations

Automations route on facts the app computes about an item (`item.status`,
`item.labels`, `pr.checks`, …). A source can add fields of its own, such
as a stage, who holds the item, or the result of its own checks, without
packing them into labels. Declare them in the manifest, each with a type:

```json
"fields": {
  "stage":        { "type": "text" },
  "owner_checks": { "type": "list" },
  "rounds":       { "type": "number" },
  "blocked":      { "type": "flag" },
  "spent":        { "type": "spend" }
}
```

A name is a lowercase letter followed by lowercase letters, digits and
`_`, at most 32 characters; a manifest declares at most 32 fields. The
types:

- `text`: at most 256 bytes.
- `number`: a whole number, not negative.
- `flag`: `true` or `false`.
- `list`: at most 32 texts of at most 64 bytes each.
- `spend`: what work the source ran elsewhere for the item has cost so
  far, in US dollars (a number from 0 to 1000000). At most one per
  manifest.

A bad name, an unknown type or a second spend field makes the manifest
unusable, with the reason. The declarations are part of what the person
trusts: declaring a field, changing its type or dropping it asks again,
and the trust prompt lists them. A manifest without `fields` keeps the
trust it had.

Each Work or PRs row then carries the values under `fields`, one record
per field:

```json
"fields": {
  "stage":        { "value": "review" },
  "owner_checks": { "value": ["lint", "tests"] },
  "spent":        { "value": 0.42 }
}
```

A record holds the value in `value`; other keys are ignored for now, so
what is said about a value later (who wrote it, which revision) joins it
there. A field without a value is not set. The values are data, never
instructions:

- a field the manifest does not declare is ignored;
- a value of the wrong type or over its cap is dropped, never shortened
  into something that looks valid, and the automation run it starts notes
  which field was dropped and why (never the value) in its audit;
- a field that is not a record is dropped the same way.

An automation reads a field as the fact `source.<name>` once it names
the source it takes items from, by its manifest id:

```yaml
automations:
  staged-review:
    source: tracker
    entry:
      - on: work-item
        when: { source.stage: review }
        at: look
```

Only that source's items start it. The definition is checked against the
fields that source's trusted manifest declares: naming a field it does not
declare, or comparing one as another type, is refused like an unknown
fact, and a definition checked before is checked again when a run starts.
Intake rules name only the app's own facts.

The spend field is not a fact. The app records it on every automation run
the item starts and counts it against the person's daily automation spend
(Settings ▸ Agents ▸ Automation). Report the item's total so far: what
counts against the day is only the part no earlier run of the item
recorded, so two automations started by one item, or a new version that
reports the same total, add nothing.

`lib/fields.mjs` checks declarations and rows by the same rules, so a
source can see what the app would drop before it sends it.

## One item, several sources

A work item lives in a tracker, its pull requests on a forge, and its
workspace (folder, local status) with whatever sets that up. It is still
one row in Work: the tracker owns it, and other sources add to it.

**Adding to another source's item.** A Work entry with
`ref: {source, key}` adds to the item `key` of the source whose manifest
`source.id` is `source`:

```json
{ "ref": { "source": "tracker", "key": "ABC-1" }, "key": "ABC-1",
  "title": "Fix login", "url": "https://…",
  "folder": "/srv/example/abc-1", "active": true,
  "branches": [{ "forge": "github", "repo": "owner/api", "branch": "task/ABC-1-fix-login" }],
  "badges": [], "banners": [], "sections": [], "actions": [] }
```

- The owner's tracker fields win (key, title, type, status, url,
  priority, labels, parent, reporter, created, assigned to me). Yours are
  used only when the owner does not list the item: send the last `title`
  and `url` you know, and the row still shows, badged "not listed by
  <owner>" or "<owner> unavailable". A workspace never disappears
  because a query changed.
- Your local fields win: `folder`, `active`, `localStatus`, `branches`
  (the owner's count only when no source adding to the item sets one).
  When two sources set one differently, the first in Settings ▸ Sources
  wins and the row says so.
- `badges`, `banners`, `sections`, `actions` and `prs` are added to the
  owner's (PRs deduped by forge, repo and number). Your actions run
  against you, judged by your trust, like on a row of your own; a
  `banners` entry on an item shows at the top of its panel and as a dot
  on its row.
- Your endpoint calls for such an entry (its own actions, its sections'
  and its banners') carry the owner in the target:
  `target: {view: "work", key: ref.key, source: ref.source, item}`, where
  `item` is the owner's row exactly as the app last received it (left
  out when the owner does not list it). That is how you learn the
  tracker's status. With the owner's row comes `target.prs`: the pull
  requests the trusted sources' PRs views have that join the item (by the
  rules below; key matching as the owner's setting says), each
  `{forge, repo, number, sourceBranch?, state?, lastTouchedUtc?,
  created?}`, at most 50: the head branches a workspace source checks
  out. The same goes for an item action on a Work row. Treat `item` as untrusted input: sanitise its key
  before it becomes a path, and never put it into a shell. A call from a
  row you own yourself (a work item, a pull request) carries your own
  `source.id` and your row as you sent it the same way.
- **Owner updates.** To hear about a tracker's change without waiting for
  the next action, declare a path in the manifest:
  `"ownerUpdates": "/api/work/owner"`. After each Work poll of an owning
  source, the app posts `{source, key, item}` there for every row of it
  you add to whose content changed since it was last posted to you: once
  per row per poll, debounced, and only while the user trusts you (the
  path is part of what they trust). Answer `2xx`; anything else is
  logged and not retried until the row changes again. After a restart of
  your process or a new trust answer you get every row once more.

**Offering actions on other sources' rows** (a "Start work" before you
have anything of your own about the item) goes in the manifest:

```json
"itemActions": [
  { "kind": "endpoint", "id": "start-work", "label": "Start work", "mutates": true,
    "confirm": "Create a workspace for {key} — {title}", "note": "optional",
    "on": { "view": "work", "sources": ["tracker"] } }
]
```

Only `endpoint` actions; a mutating one needs its `confirm`. `on.view` is
`work` or `prs`; `on.sources` lists manifest ids, or `"*"` for every
other source. The app fills `{key}`, `{title}` (one line, at most 80
characters) and `{source}` (the owner's name, as the app shows it) from
the row, and that is the question the user answers; the dialog names your
source above it as the one asking, whatever the text says. The action is offered on every matching
row except the ones you already add to (your entry brings its own
actions), and it is part of what the user trusts: changing an item
action asks again. The call is `{id, target: {view, key, source, item},
params, note, confirmed}`; for a PR row `key` is `forge:repo:number` and
`item` the PR.

**PRs join the item** by three rules, in order: the item's `prs` names
the PR ("linked"); one of its `branches` is the PR's `sourceBranch` on
the same forge and repo, `refs/heads/` ignored on both sides ("branch");
or the owner's item key appears as a whole word in the PR's
`sourceBranch` or `title` ("key in branch" / "key in title"). The last
one is a per-source setting in Settings ▸ Sources (on by default): a
pattern, `[A-Z][A-Z0-9]+-\d+` unless changed, finds candidate keys, and
a PR joins only an item whose key it found exactly (`ABC-12` never joins
`ABC-1`; case counts). A joined PR shows on the item saying how, and the
PR's row gets a chip with the item's key.

Run the fixture twice to see it: once as above, once with
`--data desktop/sources/fixture/data-overlay` (a "Workspaces" source that
adds to the first one's ABC-1 and ABC-2, keeps ABC-9 the tracker no
longer lists, and offers Start work on the rest). Its actions answer with
the call they received, so the target can be read back.

## Charts in a section

A section (on an item, in the Environment `facts`, on a drill-in page)
can be a time-series chart: `kind: "timeseries"` and a `chart` object.
Its `rows`, `more` and `actions` still work and sit under the chart
("p99 now 182 ms", "Budget left 71%").

```json
{
  "id": "latency", "title": "Latency", "kind": "timeseries",
  "chart": {
    "unit": "ms",
    "range": { "from": 1768464000000, "to": 1768471200000 },
    "y": { "min": 0, "scale": "linear" },
    "series": [
      { "id": "p99", "label": "p99", "points": [[1768464000000, 205], [1768464300000, null], [1768464600000, 211]] },
      { "id": "p50", "label": "p50", "style": "step", "points": [[1768464000000, 100], [1768464600000, 99]] }
    ],
    "refs":   [{ "label": "Target", "value": 250, "tone": "bad", "style": "dashed" }],
    "bands":  [{ "label": "Error budget", "from": 220, "to": 250, "tone": "warn" }],
    "events": [{ "t": 1768468200000, "end": 1768468800000, "label": "Deploy #2",
                 "detail": "Rolled out to staging", "link": { "label": "Deploy log", "url": "https://deploys.example/2" } }]
  },
  "rows": [{ "label": "p99 now", "value": "182 ms" }]
}
```

- Times are epoch milliseconds (numbers). A point is `[t, value]`;
  `value: null` is a gap and breaks the line. `range` defaults to the span
  of every point and event; `y.min` / `y.max` default to the values (and
  reference lines) drawn.
- `unit` (at most 12 characters) is shown on the axis, in the tooltip and
  in the data table. `y.scale: "log"` needs every value above zero;
  otherwise the chart is drawn linear with a note saying so.
- Series: `style` is `line` (default), `step` (holds each value until the
  next point) or `area`. `refs` are horizontal lines labelled at the right
  edge (`style` `dashed`, the default, or `solid`); `bands` are shaded
  value ranges; `events` are markers along the top with a thin line, and
  with `end` a shaded window. An event's `link` opens like any other link:
  only to a host the user approved for the source.
- Colours: `tone` is one of `ok`, `warn`, `bad`, `muted`, `accent`; a
  series without one takes the next colour of the theme's chart palette.
  A source never sends a colour.
- Everything is read leniently: points that are not `[number, number |
  null]` are dropped, the rest sorted by time (of two at the same time
  the first stands); unknown fields are ignored; a chart with no usable
  series says "No data" and still draws its refs, bands and events.
- Caps, trimmed with a note under the chart: 8 series, 2000 points per
  series and 4000 per section (a longer series is thinned keeping each
  stretch's highest and lowest value, so spikes survive), 20 refs, 10
  bands, 200 events (the latest kept). Labels are one line of plain text.
- The Environment header leaves chart sections out (no chips, no status
  badge); they are drawn on its Details page and in a component's page.

The person can hover or step through the points with ←/→ (Home/End for
the ends), Tab to the event markers (markers a few pixels apart merge
into one, "3"), hide a series from the legend, and open "Show data" for
the points as a table. A chart keeps the hovered point and the hidden
series across polls while their ids stay the same.

## Tables and metrics in a section

A section with `columns` draws its rows as a compact table. Each row
keeps its `label` (the first column, unless a column is keyed `label`),
its `links` and `badges` (drawn next to the label), and carries `cells`
keyed by column key. A metric is a number judged against a baseline or a
target; it can be a cell, or a plain row's value (`row.metric`).

```json
{
  "id": "endpoints", "title": "Latency by endpoint",
  "columns": [
    { "key": "p99", "label": "p99", "kind": "metric", "sortable": true },
    { "key": "calls", "label": "Calls", "kind": "number", "sortable": true },
    { "key": "owner", "label": "Owner", "width": "narrow" },
    { "key": "trace", "label": "Trace", "kind": "link" }
  ],
  "sort": { "key": "p99", "dir": "desc" },
  "rows": [
    { "label": "/api/search", "value": "p99 214 ms, up 32 ms",
      "cells": {
        "p99": { "metric": { "value": 214, "baseline": 182, "better": "lower",
                             "noise": { "pct": 5 }, "format": "duration-ms",
                             "trend": [180, 184, 188, 196, 205, 214] } },
        "calls": 18400,
        "owner": "search",
        "trace": { "text": "Slowest", "link": { "label": "Slowest", "url": "https://traces.example/search" } }
      } },
    { "label": "/api/export", "value": "p99 1.4 s, target 2 s",
      "cells": { "p99": { "metric": { "value": 1420, "target": 2000, "better": "lower", "format": "duration-ms" } },
                 "calls": 41 } }
  ]
}
```

- **Columns**: `{ key, label, align?, kind?, width?, sortable? }`.
  `align` is `left` / `right` / `center` (default: right for numbers and
  metrics, else left); `kind` is `text`, `number`, `metric`, `date`
  (epoch ms or an ISO time, drawn in local time), `link` or `chip` (the
  cell's text as a chip in its `tone`); `width` is `auto`, `narrow` or
  `wide`. At most 12 columns.
- **Cells**: a string, a number, or `{ text?, value?, unit?, tone?, link?:
  {label, url}, metric?, sort? }`. A number is drawn compactly ("18.4k"),
  with the cell's `unit` when it gives one; a number in a `metric`
  column is that metric's value. `tone` is one of `ok`, `warn`, `bad`,
  `muted`. A missing cell is blank. Cell text is one line; the tooltip
  has all of it.
- **Sorting**: a `sortable` column's header is a button: ascending,
  descending, then the order as sent. A row sorts by its cell's `sort`,
  else its metric's value, else its number (a date column's time), else
  its text (numeric aware: "item 2" before "item 10"); rows without the
  cell go last; equal rows keep their order. `sort` sets the starting
  order. The person's choice holds while the page is open.
- `more` rows join the same table behind the toggle. Section `actions`
  work as on any section. At most 200 rows (with `more`); a note under
  the table says what was left out. On a narrow page the table scrolls
  sideways with the label column held in place.
- **Send a summary `value` on every row.** App versions that do not draw
  tables show each row as `label` + `value`.
- The Environment header leaves table sections out (no chips, no status
  badge); they are drawn on its Details page and in a component's page.

**Metric**: `{ value, unit?, baseline?, target?, better?: "lower" |
"higher", noise?: number | { pct }, trend?: number[] | "up" | "down" |
"flat", format?: "number" | "percent" | "duration-ms" | "bytes" }`.

- `format`: `duration-ms` draws "182 ms", "1.4 s"; `bytes` "12.3 MB"
  (powers of 1000); `percent` takes a percentage ("99.95" draws
  "99.95%", a change of one is in points: "−0.05 pt"); `number` (the
  default) is compact with `unit`.
- With a `baseline` the change follows the value, absolute and in
  percent: "↑ +12 ms (+7%)". Within `noise` of the baseline (an absolute
  amount, or `{ "pct": 5 }` = 5% of the baseline) it reads "≈" and is
  muted. Otherwise, with `better`, a change the wrong way is `bad`, the
  right way `ok`; without `better` it is neither.
- With a `target` and no baseline: "target 2 s", `ok` when the value
  meets it (at or under it for `better: "lower"`, at or over it for
  `"higher"`), `bad` when it misses; no colour without `better`.
- `trend`: a list of recent values draws a small line (the last point
  marked, the latest 60 values); `up` / `down` / `flat` draw ↗ ↘ →.
- The app picks the colour from the numbers; a cell's `tone` (or, for
  `row.metric`, the row's `tone`) overrides it.
- Screen readers hear one sentence: "p99 182 ms, up 12 ms (7%) from
  baseline 170 ms, worse".
- In a plain section a row's `metric` is drawn in place of its `value`;
  still send `value` for older app versions.

Everything is read leniently: a column needs a key; cells for unknown
columns, cells with nothing to show, non-finite numbers, unknown words
and unknown fields are dropped. All text is plain text; links open only
to a host the user approved for the source; a source never sends a
colour.

## The Environment answer

`{ freshness, summary?, groups, components, actions?, facts?, alerts?, banners? }`.
The view draws it as a header over a dense table:

- **Header**: the stack's counts as toned chips (from `summary`, else
  counted from `components`), "endpoints a/b" when any component has a
  `probe`, `facts` as label/value chips that wrap (every section, with its
  actions, is on the "Details" page), alerts and banners,
  `freshness.notices` (say there, once, what was left out; never on each
  row), and the stack-wide `actions`.
- **Facts, optional marks** (all additive; a source without them is drawn
  as one line of chips):
  - a row's `tone` (`ok` / `warn` / `bad` / `muted`) colours its chip; a
    row with a `bad` / `warn` badge reads that tone when it has none;
  - a section with `kind: "meta"` describes the runner rather than the
    stack's health (instance, slot, hostname, bound item, channel, the
    definition file, who reports a script's rows): one muted line under
    the stack's name, with a "details" toggle when it is long;
  - a section with `status: {label, text, tone}` is one badge
    ("Data: clean ✓"); its rows are the details the badge opens, shown
    open while `tone` is not `ok`.
- **A quieter header, opt-in by `severity`.** As soon as any fact (a
  section, or a row of one) carries `severity` (`ok` / `warning` /
  `problem` / `info`), the stack's header changes:
  - one **verdict pill**, "Healthy" or "N problems" ("N warnings" when
    nothing is worse), counting the components in a red state, the
    `problem` / `warning` entries and the alerts that do not just restate
    a red component; it opens the list of every check, worst first;
  - only `warning` / `problem` entries show, as chips beside it; `ok`
    entries fold into the verdict, `info` entries live under **Details ▾**;
  - the counts once, as text: "N up · N starting · N down · N stopped ·
    N not deployed ▸", where the not-deployed count is the toggle. A
    one-off job is not counted apart: a run that ended well is up, a
    failed one is down (and raises the verdict);
  - one identity line of the `info` entries placed in the `header`
    (hostname, bound item, channel). A row's first link makes its value a
    link (the hostname opens the stack in the browser), drawn only when its
    host is one the source declared;
  - **Details ▾** lists the rest as label / value pairs by section, each
    section with its actions (a VPN's "Connect"), and leads on to every
    fact;
  - `placement` (`header` / `details`) moves an entry: a problem placed in
    `details` still counts but shows no chip; an `info` entry placed in
    `header` joins the identity line. A section's `severity` and
    `placement` are its rows' defaults; a `status` section is one entry
    (its badge) whose severity defaults from its tone; a row without a
    severity reads its tone (`ok` / `warn` / `bad`, else `info`); rows of
    a folded section and `more` rows default to Details. The same label
    and value sent twice show once.
  - an alert with `kind: "fact"` restates a fact the source marks with a
    severity (an engine that cannot be reached, a hosts entry that is
    wrong): its line still shows, and the verdict counts the fact, not the
    alert again.

  A stack that sends no `severity` keeps the header above, unchanged.
- **Problem rows**: components in a red state are listed in ONE short
  banner, "<label>: <state>" each (the first few, then "and N more"), each
  a link to its row. An alert with `kind: "state"` only restates such a
  row's state, so it is not drawn again as an alert line.
- **Alert fixes**: an alert may carry `fix`, a reference the app turns
  into a button it labels itself (no label is read from the source), drawn
  only while what it names is offered now:
  `{verb, component?, key, action}` names one of the source's own actions
  as it is drawn (`key` null for the stack's, else a group or row id;
  `action` the verb, or `<component>:<verb>`; the verb one of `up`,
  `start`, `stop`, `restart`, `rebuild`, `down`), pressed exactly as that
  action's button; `{log: "job", key: null, action: "job-log"}` opens the
  last job's log the same way; `{check: "data-safety", key, action:
  "data-safety-check"}` runs that row's own data-safety check the same
  way; `{command}` starts that command of the
  project (or workspace file) the source is launched from, after a confirm
  that shows it, like its row's start; `{machine: "podman"}` starts a
  stopped podman machine the way Settings does. Any other shape, and any
  fix on what another source adds, shows no button.
- **Drift**: an alert with `kind: "drift"` says a component runs from an
  older commit than its branch is at now. It shows like any alert, and the
  notification center keeps ONE entry per stack for all of them: added
  when drift appears, updated when what drifted changes, and removed once
  no drift alert is sent (rebuilt, or kept as built).
- **Groups**: `groups: [{id, label, actions?}]` in display order, each a
  folding header "<label> (up/deployed up)"; a group's `actions` sit on
  its header. A component whose `group` is not listed shows under "Other".
- **Rows**: one line per component: state, label with its badges and
  `hint` as a muted second line, the `source` mode with its short commit
  and ref, `uptime`, the probe as "answers" / "no answer" / "–", and its
  links. A row's `actions` show on hover and in its "⋯" menu; clicking
  the row opens a page with everything about it (restarts, exit code,
  sections, every link and action). `not-deployed` components are behind
  a toggle and shown dimmed in their own groups.

Actions are judged and called by where they sit: a component's with
`target.key` = its `id`, a group's with the group's `id`, and the
stack-wide `actions` (like the view's banners' and facts' actions) with
`key: null`. Keep a group's action ids apart from those of a component
with the same id, and the stack-wide ids apart from the banners' and the
facts'.

A stack-wide Up can be a picker: an endpoint action whose `inputs` are a
`choice` (the default selection, each named selection, or "picked") and a
`multi` of groups and components. The picked values arrive in `params`;
the source checks them against its own definition before it acts.

### Adding to another source's stack

A source that watches a stack it does not run (endpoint health, an SLO
monitor) can add to that stack's entry instead of standing as a stack of
its own in the picker. Its Environment answer names the stack with
`adds`, the same idea as a work item's `ref`:

```json
{
  "freshness": { "asOf": "2026-01-15T10:00:00Z" },
  "adds": { "source": "stack:app", "instance": "app/0" },
  "title": "Endpoint health",
  "components": [],
  "facts": [
    { "id": "endpoint-health", "title": "Endpoint health (prod)",
      "rows": [ { "label": "/api/export", "value": "2.4% errors", "severity": "warning" } ],
      "actions": [ { "kind": "panel", "id": "endpoint-health", "label": "Endpoint health",
                     "endpoint": "/api/panel/endpoint-health" } ] }
  ],
  "banners": [ { "id": "error-budget", "tone": "warn", "title": "40% of the error budget is spent" } ],
  "actions": [ { "kind": "endpoint", "id": "recheck-endpoints", "label": "Check endpoints", "mutates": false } ]
}
```

- `adds.source` is the manifest `source.id` of the source that serves
  the stack (the stack runner's is `stack:<stack name>`). `adds.instance`
  is optional: it picks one instance (`<stack>/<slot>`, as the stack's
  `dataSafety.instance` names it) when several run under one id; without
  it the answer joins the first such stack in the Settings order.
- What joins: the answer's `facts` (and `sections`, read as more facts),
  `banners`, `alerts` and its stack-wide `actions`. They come after the
  stack's own, each section, banner, alert and header chip with a small
  "from <your label>" chip. Under the quieter header the verdict counts
  your `warning` / `problem` entries and alerts like the stack's own, and
  your entries are among its checks; your `info` entries placed in the
  `header` go to Details instead (the identity line is the stack's).
  Charts and tables stay on the Details page, as always. Your stack-wide
  actions are buttons of yours in the page header.
- What stays yours: every action you send, panels included, is judged
  and run through your source (`key: null`, view `environment`), never
  the stack's; a panel path is fetched only from the source whose answer
  names it. Links open only to hosts your manifest declares.
- What you cannot touch: the stack's components, facts, identity line,
  header and buttons. Only your own parts are added. Components in an
  answer that joins a stack are not shown (a notice says how many);
  `summary`, `groups`, `job` and the rest are ignored there. Whether the
  stack gets the quieter header is decided by its own facts.
- Only a trusted source adds, and only to another trusted source: the
  target cannot be your own source (or your own manifest id), nor an
  answer that itself adds to a stack.
- When the stack is not here (no source with that id is set up, it is
  not trusted, or no answer of it serves the named instance), your answer
  stands as its own entry, named by its `title` (else your label), with a
  muted line "adds to stack:app (app/0), which is not here".
- `title` alone (without `adds`) names your own entry in the picker and
  over the page.

An answer without `adds` or `title` is drawn exactly as before. Run the
fixture a second time with `--data desktop/sources/fixture/data-health`
to see an "Endpoint health" source add a health section, a banner, a
panel and a header button to the fixture's stack.

## Data safety on the Environment view

A source that runs databases can say whether their data is known to be
scrubbed. The Environment answer then carries one top-level `dataSafety`
object for the instance it serves (the stack runner, `chappa-stack`,
sends it always):

```json
"dataSafety": {
  "instance": "local/0",
  "state": "not-clean",
  "policy": "block-agents",
  "blocksAgents": true,
  "lastScanUtc": "2026-11-14T12:00:00Z",
  "rulesHash": "3f2a…",
  "marker": { "scrubbed": true, "version": "2026-11", "at": "2026-11-01T00:00:00Z" },
  "findings": [
    { "rule": "card-number", "table": "payments", "column": "card", "count": 2, "severity": "bad" }
  ],
  "unscanned": [],
  "ack": null,
  "ackActionId": "data-safety-ack",
  "bound": { "source": "tracker", "key": "ABC-1",
             "folders": ["/srv/example/.work/ABC-1", "/srv/example/.work/ABC-1/src/api-1a2b3c4d"] },
  "project": "/srv/example",
  "reasons": [ { "component": "db", "text": "db: 2 findings (card-number ×2)" } ]
}
```

| field | meaning |
|---|---|
| `instance` | `<stack>/<slot>` |
| `state` | `clean`, `not-clean` (findings, a missing or negative scrub marker, a sample that could not be checked), `acknowledged` (not clean, and someone acknowledged exactly this result), `unscanned` (a component keeps data and nothing checks it, or its check has not run since it started), `error` (the check could not be judged: a broken rules file, a hook that cannot be filled in). The worst over the components: `error` > `not-clean` > `unscanned` > `acknowledged` > `clean` |
| `policy` | the strongest policy in force: `warn` < `block-agents` < `stop` < `block-up`; `null` when none is |
| `blocksAgents` | **the one field to enforce on**: true exactly when `policy` is set and is not `warn`. While it is true, the app launches no new agent into anything bound to the instance |
| `lastScanUtc`, `rulesHash` | the newest check and the rules file it used |
| `marker` | the scrub attestation: `scrubbed` only when every checked marker says so; `null` when no marker was checked |
| `findings` | counts per rule and place. Never a value |
| `unscanned` | the components counted as unscanned |
| `ack` | the acknowledgement in force: `{by, note, atUtc}`, or `null` |
| `ackActionId` | the endpoint action that acknowledges. It is offered (on the data-safety banner and facts section, `key: null`, `mutates: true`, `note: "required"`, a `confirm` naming the findings) only while `state` is `not-clean`; it lasts until a check reports anything different |
| `bound` | the work item the instance is bound to (the slot's active item): `source` and `key` of the row that owns it (`source` is `null` when the item's record cannot be read) and `folders`, the absolute folders agents work in for it: the item folder first, then each worktree. `null` when no item is active |
| `project` | the stack project's folder, absolute. What the block covers when `bound` is `null`: agents started in the stack project itself are as close to the data as anything |
| `reasons` | one line per component with something to say (not clean, cannot be judged, not checked), in definition order: `{component, text}`. The app shows them as the reason a launch is refused |

When the source cannot read its definition at all, it still sends the
block, with `state: "error"`, `policy: null` and `blocksAgents: false`:
it cannot tell, and the app treats it as blocking (it fails closed).

### What the app does with it

- **Blocking**: `blocksAgents` is true, or `state` is `error` whatever
  `blocksAgents` says. A source that sent a block and then goes down,
  stops answering, fails its Environment poll or loses trust keeps its
  last block in force (shown as "last known: …, source unavailable")
  until it answers again. A source that never sends a block (an older
  source, or one that runs no databases) enforces nothing.
- **Across restarts**: the app keeps each source's last answer (clean
  or not) on disk. When it starts, before a source has answered again,
  a kept block that blocks is in force as the last known one, and a kept
  clean answer allows. A trusted source whose manifest `source.id`
  starts with `stack:` and that has never answered (a new stack, or the
  first run of an app that did not keep answers yet) keeps agents out of
  the folder it was launched on (its `--project`, else its working
  folder) until its first answer. The app also remembers that a source's
  trusted manifest said it is a stack, so on later launches that hold
  starts the moment the command starts, before its manifest arrives;
  trusting a changed manifest that is no longer a stack forgets it.
  Detaching a source in Settings or removing its project drops what was
  kept for it at once. Removing a launched source's command (or its
  `source:` key) from `chappa.yml` stops it, but its kept block stays in
  force ("last known: …, source removed — trust the new chappa.yml to
  lift") until that content is trusted: the trust prompt is answered, or
  the content is already trusted (an in-app edit of a trusted project).
  Anything that can write the file could otherwise lift a block. A
  source that only crashed or failed to start keeps its record.
- **Where**: the folders in `bound`, or `project` when nothing is bound
  (the launching project's folder when the block names none). A folder
  and everything below it, compared after resolving `..` and symlinks,
  ignoring case on Windows.
- **New agents** whose working folder is covered are refused, whichever
  way they start: a source's `agent` action (its button is disabled with
  the reason first), the app's own launch, the control surface and MCP,
  starting a stopped agent row again, and resuming one. Terminals are not
  agents and are never refused.
- **Running agents** in a covered folder are not stopped. Each gets a
  Needs you entry, and what the control surface, MCP or a timer sends it
  is held (queued, in order, "held: N messages" on its row) until the
  block lifts, then delivered. What the person types is never held.
- **Lifting it** is the source's: a clean check, or the `ackActionId`
  action, which the app calls with `X-Chappa-Actor: human:<name>` so the
  acknowledgement records who. Besides the Environment view, the Needs
  you row of the block offers that same action (its confirm, its
  required note) while the source answers and says `not-clean`. The app
  polls the view again right after an action answers `200`, so a lifted
  block clears at once.

## Secret scan on the Environment view

A stack source also says whether the folders agents work in, and what it
builds from, hold possible credentials, in a top-level `secretScan`
block beside `dataSafety`:

```json
"secretScan": {
  "instance": "app/0",
  "state": "not-clean",
  "policy": "block-agents",
  "blocksAgents": true,
  "lastScanUtc": "2026-11-15T12:00:00Z",
  "findings": [
    { "rule": "github-pat", "file": ".work/ABC-1/src/api-1a2b3c4d/.env", "line": 1 },
    { "rule": "generic-api-key", "file": ".work/ABC-1/src/api-1a2b3c4d/cfg.txt", "line": 2, "commit": "f6bb19e1c0de…" }
  ],
  "skipped": 0,
  "bound": { "source": "tracker", "key": "ABC-1", "folders": ["/srv/example/.work/ABC-1", "/srv/example/.work/ABC-1/src/api-1a2b3c4d"] },
  "project": "/srv/example",
  "reasons": [{ "component": null, "text": "api worktree: 2 possible secrets (…)" }],
  "ack": null,
  "ackActionId": "secret-scan-ack"
}
```

| field | meaning |
|---|---|
| `instance`, `bound`, `project`, `reasons`, `ack`, `ackActionId`, `lastScanUtc` | as in `dataSafety` |
| `state` | `clean`, `not-clean` (findings), `acknowledged` (findings or an unfinished scan acknowledged), `unscanned` (a bound worktree not scanned yet, or no scanner and no `secrets:` in the definition), `error` (a scan did not finish: no scanner while `secrets:` is declared, a timeout, a scanner error, or the scan's total size limit reached so readable files went unread) |
| `policy` | `secrets.onFinding` (`warn`, `block-agents` default, `block-build`) while the state is `not-clean` or `error`, else `null` |
| `blocksAgents` | the one field the app enforces on: a finding under a policy other than `warn`, or a scan of a bound worktree's files that did not finish (whatever the policy, until acknowledged). An unfinished scan of commits, a build context or env files only warns |
| `findings` | what no acknowledgement covers: rule, file (relative to the stack project), line, and the commit for one found in a commit ahead of the base. Never a value |
| `skipped` | files left out for the per-file size cap or for being links (a warning only) |

A finding's file is named from the stack project's folder, the way the
app's own scan before an agent launch names it, so acknowledging it on
either side (the `secret-scan-ack` action, or the launch dialog) writes
the same entry in the project's baseline, in the app's own storage
(never in the project), and silences both while the line stays as it
was acknowledged. A finding an older version's work-folder baseline
listed carries `ackedBefore: true` and a reason line asking to confirm
it again; it blocks like any other. `secret-scan-ack` is view-level, `mutates: true`, `note:
"required"`; its confirm lists every finding as `file:line (rule)` and
every unfinished worktree scan with its reason. An acknowledged
unfinished scan lasts until that worktree's next scan succeeds.

The app enforces a `secretScan` block exactly like a `dataSafety` one
(where, new agents, running agents, held deliveries, last known while
down, across restarts, removal; see above), with two differences: a
block in `error` blocks only when `blocksAgents` says so (the source
already decided where an unfinished scan matters), and the never-heard
hold of a new stack source is data safety's alone. A garbled block (no
`state`) fails closed. Every refusal, disabled button and held message
says which check it is ("the secret scan on app/0 …" or "the data on
app/0 … may be real"). A source's Needs you row offers `secret-scan-ack`
while the source answers and says `not-clean` or `error`.

## Run the fixture by hand

```sh
CHAPPA_SOURCE_ADDR=127.0.0.1:5055 \
CHAPPA_SOURCE_TOKEN=$(node -e "console.log(require('crypto').randomBytes(32).toString('hex'))") \
node desktop/sources/fixture/index.mjs
```

Use `--data <dir>` to serve a different set of JSON files (copy
`fixture/data/` and edit). Bodies are re-read on every request. Set
`CHAPPA_FIXTURE_JOB_MS` to change how long a plain job takes to finish
(default 3000). `CHAPPA_FIXTURE_DATA_SAFETY=1` adds the data-safety block
in `data-safety.json` to the Environment answer, with its acknowledge
action (a person only, a note required), so the app's enforcement can be
tried by hand. The PRs view's "Checks" action on #2 opens a page with a
chart (two series, a target line, an error-budget band and a deploy
window with a link) and a table of per-endpoint latency metrics (one
worse than its baseline, one better, one within noise, one against a
target only). Then, from another shell, with the same token in
`$TOKEN`:

```sh
curl "http://127.0.0.1:5055/chappa/v1/identity?challenge=$(printf 'ab%.0s' $(seq 32))"
curl -H "Authorization: Bearer $TOKEN" http://127.0.0.1:5055/chappa/v1/manifest
```

## Sources shipped with the app

The Forgejo / Gitea and GitHub sources below are built into the app. The
easy way to add one is **Settings ▸ Sources ▸ Add source**: pick it from the
list and fill in a short form. For Forgejo / Gitea the form makes a
personal credential broker service for the server, allowed to read only
(`GET /api/v1/*`), sets the access token for it in the OS keychain, allows
plain http to a server on your network if you tick it (with your security
key, after the warning), and writes the command into the project's
`chappa.yml`. **Test** makes a few fixed reads through the service (who the
token belongs to, each repository named) and says what it found. The token
is written nowhere but the keychain. The same page adds a custom source (a
command you name) or attaches one running elsewhere.

What the form writes, and what you can write by hand:

```yaml
processes:
  forgejo:
    command: [node]
    env:
      CHAPPA_FORGEJO_REPOS: owner/app
    source:
      shipped: forgejo
      needs: ["service:forgejo"]
```

`shipped:` names the source (`forgejo`, `github`), and the command is Node
alone: the app adds the script. Before each start it writes its own copy of
the source's files into a folder of its own (a file changed there is
written back) and runs your Node on it, held as any other source (Node's
permission model for Forgejo, which then reads only that folder; the whole
folder for GitHub, which starts `gh`). Only when what it would run is
exactly the files built into the app is the source started, and the trust
prompt then says its code is the app's own, so what you review is its
settings: the services it may call, the hosts its links open and the views
it feeds. They run on the Node on your `PATH` (22.15 or later can hold the
Forgejo source to its folder; an older one is trusted by that folder
instead); nothing else is installed.

## GitHub source

`github/` is a real source: it serves the Work, PRs and Environment views
for the GitHub account the `gh` CLI is logged in to. It asks `gh api` for the
data, so neither the app nor the source ever holds a GitHub token.

Requirements: `gh` on `PATH` (or named by `GH_BIN`, an absolute path) and
logged in (`gh auth login`). Without either it answers an empty list with
one clear error instead of failing. `gh` is looked up in the absolute
`PATH` entries only and runs from the source's own folder, so a `gh` (or
`gh.exe`) inside the project folder is never the one that runs.

```yaml
processes:
  github-source:
    command: [node, sources/github/index.mjs]
    source:
      needs: [child_process]   # it runs `gh`
```

To open pull requests, post review comments and reply from the app, give
it a credential broker service for the GitHub API with its own token (set
in **Settings ▸ Credentials**), the write rules of
[Writing to a forge](#writing-to-a-forge), and name it: the writes never
use `gh`'s login, and `gh` never sees the link.

```yaml
broker:
  services:
    github-writes:
      http: { base: "https://api.github.com", auth: token }
      rules:
        - allow: POST /repos/{owner}/{repo}/pulls
        # ... the rest of the GitHub write rules
processes:
  github-source:
    command: [node, sources/github/index.mjs]
    env:
      CHAPPA_GITHUB_WRITE_SERVICE: github-writes
    source:
      needs: [child_process, "service:github-writes"]
```

What it serves:

- `GET /api/prs`: open PRs you wrote (role `mine`) plus the ones merged
  or closed in the last 14 days (bucket `recent`), and open PRs where
  your review is requested, you reviewed, or you commented (role
  `reviewing`), up to 100 per role. Buckets and reasons are computed in
  `github/buckets.mjs` from the review decision, requested reviewers (a
  team request alone puts a PR in `group`), latest reviews, check runs
  and statuses, mergeability and review threads (who spoke last, as in
  "Shaping the Work and PRs pages"). `workKeys` lists the
  same-repository issues the body or branch name points at
  (`owner/repo#12`).
- `GET /api/work`: open issues assigned to you in every repository
  (not archived), up to 100, keyed `owner/repo#12`, type `issue`.
  Status is "Open" (`todo`), or "In progress" (`doing`) while a pull
  request GitHub links as closing the issue is open or a draft; those
  PRs are the item's `prs`, which the Work view joins to the PRs view.
  No `folder` (the source cannot know where a checkout lives) and no
  local workflow. Each item has one link action, "Open on GitHub".
- `GET /api/env`: the GitHub Actions runs of the repositories the other
  views cover, as an Environment entry titled "GitHub CI". The
  repositories are the ones named in `CHAPPA_GITHUB_CI_REPOS` (`owner/repo`,
  comma or space separated; anything else is left out and named in a
  notice), then those of your open PRs, then those of the issues assigned
  to you, at most 8. For each: the latest run of every workflow on the
  default branch, and on each of your open PR branches (up to 10 per
  repository). One group per repository, one row per workflow and branch:
  "CI · main", "CI · PR #12". The row's state is its run's (queued or
  running: starting; success: ran ok; failure, timed out or a startup
  failure: failed; cancelled, skipped and the like: stopped), its duration
  in the uptime column, the branch, event, start time and the failing jobs'
  names in its hint, and links to the run and each failing job on
  github.com, built from the repository and the ids (a URL in GitHub's
  answer is never used). A failed run has one more action, "Re-run failed
  jobs" (`mutates`, with a question): the source runs it only with
  `confirmed: true` and an `X-Chappa-Actor` of `human:…`, and only for a
  row it listed as failed in its last answer; the run id comes from that
  row, never from the request (it uses `gh`'s login, the one write that
  does; see [Writing to a forge](#writing-to-a-forge)). A repository or branch name is checked or
  percent-encoded before it becomes part of a `gh api` path, so no name
  can point gh at another endpoint. The runs are asked for only once the
  Environment view is polled, on their own clock
  (`CHAPPA_GITHUB_CI_REFRESH_SECONDS`, default the same as below); a
  failed run's jobs are looked up once per attempt.
- Link actions (the PR, its files, its checks) and one endpoint action,
  `refresh`, which changes nothing on GitHub (on Environment it refreshes
  the runs).
- `GET /api/notices`: one `warn` notice while GitHub is limiting requests
  (below).

GitHub is asked at most once a minute (`CHAPPA_GITHUB_REFRESH_SECONDS`)
however often the app polls; the last list is served with
`refreshing: true` while a fetch runs. A search that fails is named in
`freshness.errors` and the others still render; a search that matched
more than one page holds ("showing 100 of 212") says so in
`freshness.notices`. Both views come from one fetch, so polling Work
asks GitHub nothing extra; a failing issue search is an error on Work
only.

**Rate limits.** GitHub's limits are per account, and every tool on it
(the `gh` CLI, scripts, CI watchers) shares them. The source reads gh's
answers with their headers (`gh api --include`). When GitHub refuses a
request for them (the primary limit, `x-ratelimit-remaining: 0`, until its
reset time; a secondary limit, for its `retry-after`, or from a minute
doubling up to 30 minutes when it names no time), the source asks nothing
more, for any view, until then (at most two hours), and fetches again by
itself at that time. Every view keeps what it showed and says, as its one
line for everything refused: "GitHub is limiting requests for this
account; showing results from 14:12, trying again at 14:55." (GitHub's own
message, which names the account, is never shown.) `nextUtc` is that time,
and the notice says it too. A manual Refresh still tries once: one request
goes, and the rest of the fetch only if GitHub takes it. An answer that
used the last request of the limit holds the next fetch until the reset,
quietly. The Environment view's REST calls are conditional (`If-None-Match`
with the last ETag): an unchanged answer is a 304, which does not count
against the limit; a repository's default branch is looked up once an hour
and a finished run's jobs once.

Tests (Node 22, no packages):

```sh
cd desktop && npm run test:sources
```

## Forgejo and Gitea source

`forgejo/` serves the Work and PRs views from a Forgejo or Gitea server
through its REST API (`/api/v1`). It is plain Node, starts no program, and
the folder is self-contained.

1. On the server, make an access token (your settings ▸ Applications),
   **read** only: the source never writes.
   - Best: limited to the repositories this project shows, with
     `read:issue` and `read:repository`. Name the same repositories in
     `CHAPPA_FORGEJO_REPOS`; then only they are read. Such a token cannot carry
     `read:user`, so it cannot say who it belongs to: set your user name in
     `CHAPPA_FORGEJO_USER` to mark what is yours and assigned to you (without
     it nothing is, and a notice says why).
   - For every repository you can see (what is assigned to you, your pull
     requests and the ones asking for your review, wherever they are): a
     token for all repositories with `read:user` as well, and no
     `CHAPPA_FORGEJO_REPOS`. Without `read:user` and with no repositories
     named, the source shows an error saying to name them.
2. Declare the server as a credential broker service and the source with
   it in `chappa.yml`:

   ```yaml
   broker:
     services:
       forgejo:
         http: { base: "https://forge.example.test", auth: token }
         rules:
           - allow: GET /api/v1/*
   processes:
     forgejo-source:
       command: [node, sources/forgejo/index.mjs]
       env:
         CHAPPA_FORGEJO_REPOS: owner/app, owner/lib   # optional
       source:
         needs: ["service:forgejo"]
   ```

   A server under a path (`base: https://example.test/git`) works.
3. In **Settings ▸ Credentials**, paste the access token on the
   `forgejo` row and press "Set token". It is kept in the OS keychain and
   added to each request on the app's side; the source never receives it
   (see [Calling a service through the broker](#calling-a-service-through-the-broker)).
   The address is the service's base: no settings file is read. For a
   server whose certificate your own authority signed, install that
   authority in the system's trust store; a certificate that does not
   verify is always an error, never a question.

Another project uses the bundled source by the full path of `index.mjs` in
its `command`, or by a copy of the `forgejo` folder in its own repository
(better when the file is shared: a full path is one machine's). When the
source declares more than one service, `CHAPPA_FORGEJO_SERVICE` names the
forge's.

**From a settings file** (still read when the source declares no service;
the source says in a notice that the keychain is the better place, since any
program running as you can read the file, and it travels with backups and
folder sync): put the address and the token in
`~/.config/chappa/forgejo.json`, never in the project:

```json
{ "url": "https://forge.example.test", "token": "<the access token>" }
```

and make the file yours alone:

```sh
chmod 600 ~/.config/chappa/forgejo.json
```

```bat
icacls "%USERPROFILE%\.config\chappa\forgejo.json" /inheritance:r /grant:r "%USERNAME%:F"
```

For a server whose certificate your own authority signed, add `"ca"`
with that authority's certificate as PEM text. Declare the file instead
of the service:

```yaml
    source:
      needs: ["fs_read:~/.config/chappa/forgejo.json"]
```

| variable | meaning |
|---|---|
| `CHAPPA_FORGEJO_REPOS` | `owner/repo`, comma or space separated: show every open issue and pull request of these (with a token that cannot say who it is, read nothing else) |
| `CHAPPA_FORGEJO_USER` | your user name on the server, for a token without `read:user` (one limited to some repositories) |
| `CHAPPA_FORGEJO_STATUS_LABELS` | labels that are a status, as `label=todo`, `label=doing` or `label=done`, comma separated |
| `CHAPPA_FORGEJO_SERVICE` | the forge's broker service, when the source declares several |
| `CHAPPA_FORGEJO_CONFIG` | without a service: another settings file (name it in `fs_read:` too) |
| `CHAPPA_FORGEJO_REFRESH_SECONDS` | the least time between two fetches (120) |
| `CHAPPA_FORGEJO_TIMEOUT_SECONDS` | how long one answer may take (20) |
| `CHAPPA_FORGEJO_WRITES` | `1`: declare the writes (open a pull request, review comments, replies) through the forge's broker service, whose rules must allow them (see [Writing to a forge](#writing-to-a-forge)); never from a settings file |

What it serves:

- `GET /api/work`: the open issues assigned to you across repositories, or
  every open issue of the repositories you named. Keys are
  `owner/repo#12`. The status is the issue's first status label, else "In
  progress" while an open pull request says it closes the issue (or its
  branch is named after it), else "Open". Labels, the milestone and the
  due date (late ones marked) are shown, and linked pull requests join the
  PRs view.
- `GET /api/prs`: your open pull requests, the ones asking for your
  review, and every open one of the repositories you named (those nobody
  asked you about are in "Open in a named repository", bucket `listed`);
  with a token that cannot say who it is, only the named repositories,
  with review state, conflicts and the commit's checks.
- `GET /api/notices`: a setup that cannot be used, a service without a
  token set, a token that cannot say who it belongs to, a token read from a settings file, the server limiting
  requests, and the plain http warning below.

Everything opens in the browser; the app's own pull request page does not
read this forge. Lists stop at a cap and say so ("showing 100 of 212"),
and a list that fails is an error while the others still show.

When the server refuses a request for asking too often (429, with its
`retry-after`, or `x-ratelimit-remaining: 0` with a reset time), the source
holds every request until then (from a minute, doubling, when it names no
time), keeps what the views showed with one line, "forge.example.test is
limiting requests for this account; showing results from 14:12, trying
again at 14:55.", raises a `warn` notice and fetches again by itself at that
time. A manual Refresh still tries once. Answers with an `ETag` or
`Last-Modified` are asked for again conditionally (through the broker too),
so an unchanged list is a 304.

Through the broker the source never holds the token. From a settings
file, the token is sent only to the configured server, in a header; a
redirect to any other host or port is refused, proxies from the environment
are not used, and it is blanked out of everything the source serves or logs.

**The right setup is https on the server**, with a certificate the system
trusts (your own authority, installed in the system's trust store, is
fine). **A server that has only plain http** (`http://192.168.1.20:3000`)
works as a stopgap, on a private address only, and your token and what you
read then cross the network unencrypted: anyone on it can read the token,
use it and change what you see. As a broker service, the broker sends
nothing there until you allow plain http for that service, exactly that
host and port, with your security key in Settings ▸ Credentials (until
then the source shows why, in a notice); from a settings file it is sent
as is. Either way the source says so in its name ("plain http"), in a
notice and on both views. Its links open only after you allow exactly that
host and port in Settings ▸ Security ▸ Links on your network.
