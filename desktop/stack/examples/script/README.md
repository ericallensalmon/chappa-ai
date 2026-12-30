# Example: a stack run by its own scripts

A small project whose `chappa.yml` defines one stack, `scripted`, with two
slots and a single component, `app`, of the `script` driver. `app` stands
for a whole existing stack: its scripts bring up two pretend services,
`api` and `web`, and its status script reports both, so the Environment
shows them as two rows (`app/api`, `app/web`), in the groups the status
script names ("Back end", "Front end").

The scripts are small `node` programs that keep the services' state in a
file under `.work/fake/<instance>.json` instead of starting anything, so
the example needs only `node` on the PATH: no docker, no podman.

```
chappa.yml           the `stack` source process + the `stacks:` definition
scripts/state.js     the pretend state file, shared by the scripts
scripts/up.js        deploy and start both services (safe to run again)
scripts/stop.js      stop both, web first
scripts/start.js     start what is deployed (fails when nothing is)
scripts/down.js      remove both
scripts/restart.js   restart one service, named by the row
scripts/status.js    print the status JSON
scripts/plan.js      `plan <verb>`: say what <verb> would do
.gitignore           .work/ and .chappa/stack-state/ stay local
```

| verb | script | confirm shows |
|---|---|---|
| Up | `node scripts/up.js` | what `plan up` prints ("api: start on port 15000" …) |
| Start | `node scripts/start.js` | `plan start` |
| Stop | `node scripts/stop.js` | `plan stop` |
| Down | `node scripts/down.js` | `plan down` |
| Restart (per row) | `node scripts/restart.js <row>` | the resolved argv |

The status script fills every column of a row: `group`, `detail` (the
second line), `since` or `uptime`, `restarts`, `source` (`{mode, ref,
commit}`) and `probe` (`{url, rule, status}`; the runner judges it by the
rule, and no `status` is "no answer"). This example pretends its services
answer while they run.

`app` stands for the whole stack, so its Up, Start, Stop and Down are drawn
once, at the top of the Environment, not on every row. Restart's argv names
`{row}`, so it is a verb of each row instead: the app fills in the row's
reported name (`api`, `web`) as one argument, and only for a name the last
status report listed. `rebuild` has no script here, so it is not offered.

## Ports

`app` takes two ports per slot (`ports: 2`): slot 0 has 15000 (api) and
15001 (web), slot 1 has 15100 and 15101. The scripts read them from
`CHAPPA_STACK_APP_PORT` and `CHAPPA_STACK_APP_PORT_1`; `env:` also passes
them as `APP_API_URL` / `APP_WEB_URL`.

## Running it in the app

1. Build the stack runner once (`cargo build -p chappa-stack` from the
   repository root): the source command uses `cargo run -q`, and a cold build
   takes longer than the app waits for a source to come up.
2. Open this folder as a project and trust its `chappa.yml`. The `stack`
   process starts and the app offers its source; trust it in Settings ▸
   Sources.
3. Environment: `app/api` and `app/web` show as not deployed (behind the
   "not deployed" toggle) with a "status not read yet" badge for the first
   few seconds, while the status script runs in the background.
4. Up, at the top of the view: the confirm is "Run the `up` script for
   App." and the lines `plan up` printed. Accept, and a pane runs
   `node scripts/up.js` with its output; the next poll shows both rows `up`
   with uptime and an "Open api" / "Open web" link. The view says once,
   under its header, that App reports these rows and runs their actions.
5. Restart on the `api` row (hover it, or its "⋯" menu): the confirm shows
   `node scripts/restart.js api`, and api's uptime starts again.
6. Stop: both rows go `stopped-idle` (gray). Delete `.work/fake/` by hand
   instead, and the rows turn `not-deployed`; edit the state file to say
   `"running": false` while the stack still wants them running, and they
   show red, `stopped-problem`, because the stack's intent says running.
7. Down: both rows go back to not deployed.

## Wrapping an existing PowerShell stack script

A stack that already has a bring-up script keeps it; the definition only
names it per verb. PowerShell files never run on their own, so the argv
names the interpreter:

```yaml
stacks:
  app:
    components:
      stack:
        driver: script
        up:      [powershell, -NoProfile, -ExecutionPolicy, Bypass, -File, scripts/Up-Stack.ps1, -Slot, "{slot}"]
        stop:    [powershell, -NoProfile, -File, scripts/Stop-Stack.ps1, -Slot, "{slot}"]
        down:    [powershell, -NoProfile, -File, scripts/Remove-Stack.ps1, -Slot, "{slot}"]
        status:  [powershell, -NoProfile, -File, scripts/Get-StackStatus.ps1, -Slot, "{slot}", -Json]
        plan:    [powershell, -NoProfile, -File, scripts/Up-Stack.ps1, -Slot, "{slot}", -WhatIf, -Verb]
        repos:   [../api, ../web]          # so a work item gets worktrees of these clones
        timeouts: { up: 45m, status: 30s }
    statusSlowAfter: 1m                  # rows say "status is slow" past this (default 30s)
```

What the script has to provide:

- **Arguments, not a shell line.** Each word is passed as is; nothing is
  expanded. Use `{slot}`, `{instance}`, `{port:<component>}` and, for the
  bound work item, `{item}`, `{branch:<repo>}`, `{worktree:<repo>}`.
- **The environment it builds from.** Every script gets
  `CHAPPA_STACK_INSTANCE`, `CHAPPA_STACK_SLOT`, `CHAPPA_STACK_ITEM` (empty
  when no item is bound) and one `CHAPPA_STACK_WORKTREE_<REPO>` per
  worktree of the bound item (`CHAPPA_STACK_WORKTREE_API`). A script that
  reads those instead of a fixed checkout builds the active item's code.
- **An exit code.** 0 is success; anything else fails the job, and without
  a status script the component then shows the failed state.
- **Status JSON on stdout**, nothing else there (write progress to
  stderr): `{"components": [{"name", "state", "since"?, "exitCode"?,
  "detail"?, "links"?}], "facts": [{"label", "value"}], "alerts": [{"tone",
  "text", "fix"?}]}`, at most 1 MiB, within the status limit (20 s by
  default).
  `state` is one of `up`, `starting`, `unhealthy`, `crashloop`,
  `stopped-problem`, `stopped-idle`, `oneshot-ok`, `oneshot-failed`,
  `not-deployed`. Links show only when they point at the stack's own host
  name (or loopback when the stack has none), on any port. Facts and
  alerts may also say how they read: see "Facts that say how they read"
  below.
- **A plan form** (optional): the `plan` argv is run with the verb
  appended (`… -Verb up`) and should print, without changing anything, what
  that verb would do; the first 20 lines become the confirm. Until it has
  answered, the verb's button is disabled ("Its plan is still being worked
  out") and enables itself on a later poll.
- **Batch files** (`.cmd`, `.bat`) run through `cmd /C`, and no argument
  may then contain `& | < > ^ % "`.

Saved states record a script component only as "not restorable beyond
re-running `up`": resuming one runs its `up` script again, with the
resumed item's worktrees in its environment.

## Facts that say how they read

A plain fact (`{"label", "value"}`) is information: all of a script's
plain facts show as one section named after the component, under the
Environment's Details. A fact may add, each optional:

| field | values | what it does |
|---|---|---|
| `tone` | `ok`, `warn`, `bad`, `muted` | colours its row |
| `severity` | `ok`, `warning`, `problem`, `info` | makes it a check that passes, a warning, a problem, or keeps it information; from `tone` when left out, else `info` |
| `placement` | `header`, `details` | `header` puts an information fact on the header's identity line; `details` keeps it under Details |
| `section` | a title, or `{"title", "meta": true}` | the section it shows in; `meta` says the section describes the scripts' own machinery, not the stack's health |

A word outside these lists, or a value of another type, is ignored as if
it were left out, so a script written for a newer version still shows.

Facts naming the same `section` form one section, in the order first
named; facts without one stay in the component's own section. A section
that holds checks shows as **one status badge** ("Network: ok", "Network:
1 problem") as loud as its worst check, and opens its rows, each with its
own tone; while every check passes it folds into the header's "Healthy".
A section of information only stays under Details.

An alert may name the fact it restates with `"fact": "<label>"`. When that
fact is a check at least as loud as the alert (a `bad` alert needs a
`problem`, a `warn` one a `warning` or `problem`), the header counts the
cause once, as the fact; the alert line still shows and says why. Naming a
fact that passes, or none at all, leaves the alert a cause of its own.

A script whose facts carry none of these fields shows exactly as before.

## Alerts that offer their fix

An alert may name what fixes it, `"fix"`, as a reference to something the
app already offers for this stack. The alert then shows a button next to
its text:

| `fix` | the button | runs |
|---|---|---|
| `{"verb": "start"}` | Start | the stack's own Start |
| `{"verb": "restart", "component": "api"}` | Restart api | api's Restart (a component of the definition, or a row this script reports) |
| `{"command": "allow-relay"}` | Run allow-relay | the command `allow-relay` of the same project's `chappa.yml` (the workspace file's, for the workspace's stack) |
| `{"action": "pull"}` | Pull images (the action's own label) | the stack's custom action `pull` (see [Custom actions](#custom-actions)) |
| `{"action": "reindex", "component": "api"}` | Reindex | api's custom action `reindex` |

- `verb` is one of `up`, `start`, `stop`, `restart`, `rebuild`, `down`.
  `status` and `plan` only report, so they are never a fix.
- Exactly one of `verb`, `command` or `action`. `action` names a custom
  action the stack definition declares, matched exactly by name; one it
  does not declare reads as no fix.
- The button's label is the app's, made from the verb and the component's
  name or the command's, or for an `action` the label the definition gives
  it: there is no label field, so a script cannot make one action look
  like another.
- Pressing it goes exactly the way the button it stands for goes: the same
  confirm with the exact command (a plan script's preview included),
  trust, one change to the stack at a time, the job record. A command asks
  first with its command line, then starts like its row's start (an
  untrusted project asks for trust first).
- The button shows only while what the fix names is offered: the verb on
  that component or the stack (a component with no `restart` script has
  no Restart), the component reported or defined, the command in the file
  and not already running. Otherwise, and for a fix of the wrong shape,
  the alert shows without a button and the runner prints why once on its
  output. A fix never fails the status report.
- Agents do not press fix buttons; they keep their own gated ways to the
  same verbs.

```json
"alerts": [
  { "tone": "bad", "text": "auth keeps crashing", "fix": { "verb": "restart", "component": "auth" } },
  { "tone": "warn", "text": "The relay's firewall rule is missing", "fix": { "command": "allow-relay" } }
]
```

For example, a network section of three checks where the bridge is down:

```json
{
  "components": [{ "name": "api", "state": "up" }],
  "facts": [
    { "label": "Built from", "value": "main @ 1a2b3c4d", "placement": "header" },
    { "label": "Hosts entry", "value": "app.localhost resolves to 127.0.0.1", "tone": "ok", "severity": "ok", "section": "Network" },
    { "label": "Bridge", "value": "not running", "tone": "bad", "severity": "problem", "section": "Network" },
    { "label": "VPN", "value": "connected", "tone": "ok", "severity": "ok", "section": "Network" }
  ],
  "alerts": [
    { "tone": "bad", "text": "The bridge is not running: start it with bridge.ps1", "fact": "Bridge" }
  ]
}
```

The header reads "1 problem" with a "Network: 1 problem" badge beside it
(Hosts entry, Bridge, VPN inside), "Built from main @ 1a2b3c4d" on the
identity line and the alert line below. With the bridge running (`"value":
"running", "tone": "ok", "severity": "ok"`, no alert) the section is
"Network: ok" and the header reads "Healthy". An optional VPN that is off
is information, not a failed check: `"value": "off", "tone": "muted"`
(no `severity`) keeps it a row of the section without changing its
verdict.

This example's `status.js` reports one such section, "Ports", a check per
service that the instance gave it a port.

## Custom actions

Besides its verbs, a stack may offer actions of its own: for the whole
stack under the stack's `actions:`, or for one component under that
component's `actions:`.

```yaml
stacks:
  app:
    actions:
      pull:
        label: Pull images
        say: Pull fresh images from the chosen environment's registry
        run: [node, scripts/pull.js, "{param:env}"]
        params:
          env: { choices: [qa, staging], default: qa, label: Environment }
        timeout: 30m          # default 15m
    components:
      app:
        driver: script
        up: [node, scripts/up.js]
        actions:
          reindex:
            label: Reindex
            run: [node, scripts/reindex.js, "{slot}"]
            agents: true
```

- `run` is an argv, never a shell line, with the usual placeholders
  (`{slot}`, `{instance}`, `{port:<c>}`, `{item}`, `{worktree:<repo>}` …;
  `{row}` and `{rows}` belong to a script's own verbs). It runs in the
  project folder, or in the component's `cwd`, with the instance's
  environment (and a script component's `env:`).
- `label` is the button's text (else the action's name); `say` is the one
  sentence its confirm starts with.
- A parameter has a fixed list of `choices` (at most 20) and may name a
  `default` among them; there is no free text. It appears in `run` only as
  a whole word, `"{param:<name>}"`, and the value chosen replaces that word
  as one argv element: never inside a longer word, never split at a space,
  never read for placeholders. A value that is not one of the choices is
  refused. An action has at most 12 ways to run (its parameters' choices
  multiplied), so its confirm can list each exact command.
- The actions are part of the definition, so the stack's trust covers
  them: a changed action (its argv, its choices, its default, `agents`) is
  a changed definition, and nothing runs until the person trusts it again.
  The files an action runs are checked like a verb's: when it is clicked,
  or, for an action agents may ask for, pinned with the definition.
- Each run asks first with its confirm (the exact command, for each way it
  may run), then runs as a job with a record and a streamed log, like a
  verb. It is a change of the instance: one at a time, refused while
  another change runs.
- The stack's own actions are in its **Actions ▾** menu on the
  Environment, and on the page of the work item the slot runs; a
  component's are in its row's ⋯ menu.
- Agents may not run an action unless it says `agents: true`; each run an
  agent asks for (`POST /stack/actions` on the app's control surface)
  waits for the person's approval with their security key.
- A status alert may offer one as its fix: `"fix": {"action": "pull"}`, or
  `{"action": "reindex", "component": "app"}` for a component's (see
  [Alerts that offer their fix](#alerts-that-offer-their-fix)).

## Data seeds a work item chooses

A script component may offer seeds: named sets of data its own `seed`
script puts in, each with one line saying what it is.

```yaml
      app:
        driver: script
        up: [node, scripts/up.js]
        seed: [node, scripts/seed.js]
        seeds:
          demo: A demo user and two orders
          empty: Only the schema
```

- A work item's page lists the seeds every component offers under
  **State seeds**, each with its line; the person picks the ones the item
  wants (the item's `dataSeeds`). Only a name the definition offers is
  accepted.
- After an up, a resume or a rebuild of the component, while the item is
  the slot's, the app runs the `seed` script with the chosen names
  appended, one argv word each, in the item's order:
  `node scripts/seed.js demo empty`. A name the item holds that the
  definition does not offer (an older definition, an edited file) is never
  passed on. Its default limit is 15 minutes (`timeouts: { seed: 5m }`).
- A seed script that fails is a warning, not a failed job: the stack it
  followed stays up and the job ends **done with warnings** (exit code 0,
  status `done-with-warnings`), marked amber in the Environment's last-job
  line and alert, on the job's pane (which stays open, with a warning
  toast) and on its run record (a summary that lists the warnings). The
  job's answer to agents (`GET /api/jobs/{id}`) is `done` with
  `outcome: "warnings"` and the `warnings` list.
- The item raises an alert: an amber "app: seeds failed" badge and a
  banner naming each failed seed and why, with **Seed log** (the job's
  log) and, while the item is the slot's, **Run seeds again**. That runs
  only the seeds that failed (confirmed like other runs, one change of the
  stack at a time), through the same `seed` script, with only names the
  definition offers and the item still chooses. One that works is shown
  on the item too.
- A saved state records the seeds the script last applied for the item
  (`seeds`) and the ones that failed (`seedsFailed`) apart.
- `seeds:` without a `seed` script is an error; names follow the row-name
  rule (letters, digits, `.`, `_`, `-`, not starting with `-`), the line
  is one line of at most 200 characters.

## The relay for a stack no project defines

When the stack is a machine-wide service run by its own scripts and shared
by every repo, there is no `stacks:` definition to hang `relay:` on. The
relay then runs on its own, as a source of its own:

```yaml
processes:
  relay:
    command: [chappa-stack, relay, --engine, docker, --ports, "14000-14099"]
    source: {}
    auto_start: true
```

It can go in any project's `chappa.yml`, or be started by hand and attached
in Settings ▸ Sources (`chappa-stack relay --engine docker --ports
14000-14099 --addr 127.0.0.1:<port> --token-file <file>`, the same way as
`serve`). `--ports` takes single ports and ranges, comma separated
(`14000,14010-14020`, at most 1024 ports), and both `--ports` and `--engine`
repeat; an engine may name a context (`docker@remote`).

It follows the same rules as a stack's relay (see the local example's
README): it listens only on each engine's gateway address, never on a
wildcard, serves only peers from the gateway's own network, follows the
gateway when it moves (looked at every few seconds, asked of the engine at
most once a minute), and on Windows checks the firewall and offers the
same Allow, Allow-and-block and Remove actions and **Test from a
container**. Unlike a stack's relay it listens on every given port from the
start: it does not know what runs behind it, and a connection to a port
nothing serves on loopback is closed. Its Environment view is one block,
the Relay section with its banners and alerts.

## Running it by hand

From this folder, with `CHAPPA_STACK_INSTANCE=scripted-0`,
`CHAPPA_STACK_APP_PORT=15000` and `CHAPPA_STACK_APP_PORT_1=15001` set:

```
node scripts/status.js
node scripts/plan.js up
node scripts/up.js
node scripts/stop.js
node scripts/down.js
```
