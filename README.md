# Chappa'Ai

*A window to many worlds.* A desktop workspace for CLI coding agents and the
dev processes around them: one window, many terminals, scoped by project,
with notifications that tell you **which** agent in **which** project wants
attention.

**Status:** 0.1, under active development. Windows-first (ConPTY). The test
suite runs on Windows, Linux and macOS in CI; see [Platforms](#platforms) for
what has and has not been tried by hand.

<!-- screenshot: assets/screenshots/rail.png — The activity bar on the left, the Projects tab with its project tiles, the expanded project's sections and the ACTIVE area, and a selected terminal pane -->

## What it does

### The window

- **Activity bar.** A slim column on the far left with a tab for each
  cross-project view (**Work**, **Needs you** with its count, **PRs** with
  the number that need you, **Environment** with its alert dot) and one for
  **Projects**; Settings and the notification bell sit at its bottom.
  Ctrl+Shift+1 … Ctrl+Shift+5 select the tabs in that order (Cmd+1 … Cmd+5
  on macOS); plain Ctrl+digit still reaches the terminal. The arrow keys
  move along the bar once it has focus.
- **Projects tab.** Your projects as tiles in a row at the top (their
  initials and colour, **+** to add one), the project picker under them,
  then the selected project's commands, terminals, agents and scratchpads,
  and the workspace with the cross-project ACTIVE area. A tile click opens
  or selects that project; clicking the selected one again folds it away.
- **Every tab keeps its place.** A view's page fills the window right of
  the bar. Switch away from a page you drilled into (an item, a component,
  a source's page) and back, and you land on it again; only its back arrow
  moves up a level. The selected tab is remembered across restarts.
- **At launch** (Settings ▸ Terminal ▸ Start-up): **Nothing** (the
  default: no project opened or selected), **Select the last project** (its
  tile and sections show; nothing starts and no trust question is asked
  until you open it), or **Re-open the last project** (as a click on its
  tile, auto-start commands included once its `chappa.yml` is trusted).

### Terminals, projects and agents

- **Hybrid terminal renderer.** Rust owns the PTY, VT parsing
  (`alacritty_terminal`), grid state and damage tracking. The webview is a
  GPU renderer fed sequence-numbered row patches over a binary frame
  protocol with acknowledgement, backpressure and resync. Glyph atlas and
  WebGL, with a DOM renderer as a fallback.
- **Many terminals, one window.** A rail of panels backed by a registry,
  per-panel throttling, scrollback search, hyperlinks, prompt marks, a
  minimal kitty keyboard protocol, and mouse modes. Ctrl+click (Cmd+click
  on macOS) a file path in any output to open it in your editor at the line
  it names. Ctrl+arrow keys reach the program (word movement in a shell or
  editor); the app keeps Ctrl+Alt+↑/↓ (Cmd+Option+↑/↓ on macOS) for
  jumping between prompts. Scrollback scrolls with the wheel, the
  scrollbar on the right edge, or the keyboard: Shift+PgUp/PgDn a page,
  Shift+↑/↓ a line, Shift+Home/End to the top or bottom (Shift on macOS
  too). While a full-screen program (vim, htop, less) has the screen,
  those keys go to it instead; typing returns the view to the bottom.
- **Projects and processes.** A project is a directory. Its commands live in
  a `chappa.yml` beside the code, so they can be committed, reviewed and
  shared like anything else in the repository. A command is either a shell
  line (`command: npm run build && npm start`) or a list run directly with
  no shell in between (`command: [cargo, test, --no-fail-fast]`). Commands
  can auto-start, auto-restart, and restart on file changes.
- **A shared workspace file.** Commands that belong to no project (a status
  page, a source that feeds the views, a stack several repositories use)
  live in one workspace file per profile, chosen in Settings ▸ Workspace and
  named `chappa.workspace.yml`, so the folder's `chappa.yml` stays free for a
  project. It has the shape of `chappa.yml` limited to `name`, `processes`
  and `secretScan`, so it can sit in a repository and be shared. Its paths are relative to its
  own folder and must stay inside it (absolute paths and escapes, also
  through links, are refused). At launch its trusted auto-start commands
  start and its sources are connected (the app hands them an address and a
  token, as it does a project's), before the open project is restored. A
  project with no `stacks:` of its own uses the workspace file's stacks; a
  project stack with the same name wins for that project, and the project
  settings say which applies. Its stacks live in the `chappa.stack.yml`
  beside it (the stack runner serves a folder); a project in the same folder
  shares that file, and only one stack runner may serve a folder at a time.
  A workspace file still named `chappa.yml` keeps working, with `stacks:`
  inside it, and Settings offers a one-click rename to
  `chappa.workspace.yml` that moves its stacks into `chappa.stack.yml` (asking
  for trust again, since the content changed); adding that folder as a
  project offers the same rename. Commands kept only in the app stay in
  their own group.
- **Agents as first-class processes.** Registered agent tools spawn a CLI
  agent into a project, on the host or through `docker exec`, with identity
  environment variables, readiness-gated first prompts, busy limits, and
  verified teardown that reaches the process inside the container. An agent
  that spawns another agent nests under it in the rail.
- **Notifications that carry attribution.** Terminal notification escapes
  become in-app banners and a notification center entry naming the process
  and the project, with the focused pane suppressed and per-project and
  per-process levels.
- **A cross-project ACTIVE area.** Everything running or wanting attention,
  across every open project, in the workspace part of the Projects tab.

<!-- screenshot: assets/screenshots/agent-notification.png — An agent pane asking whether to go ahead with its plan, with the notification banner naming the agent and its project -->

### Records, resume, run summaries and the dashboard

- **Every row has a record.** Commands, agents and terminals keep a durable
  record across restarts: their last runs with status, times, exit code
  and the tail of their output. A pane that exited stays scrollable until
  you close it.
- **Resume.** An agent row whose session id is known offers **Resume last
  session**: the agent CLI continues its own saved conversation. Claude
  Code and OpenCode come with resume settings; any other CLI can be given
  its resume arguments and a way to report its session id (its JSON
  stream, a pattern over its output, or `OSC 777;session;<id>`). When the
  CLI refuses the session you see the refusal; the app never starts a
  fresh one in its place.
- **Run summaries.** A process can leave a short Markdown summary of what a
  run did (`OSC 777;summary;<text>`, or `set_summary` over MCP). The row
  shows it after the process is gone.
- **Dashboard.** Every row of the open projects as a card, grouped by
  project: last run, summary, session, live status, CPU and memory, with a
  filter and each card's run history.

<!-- screenshot: assets/screenshots/dashboard.png — The dashboard: cards grouped by project, each with its last run, its summary and a Start or Resume button -->

### Sources: Work, PRs, Needs you and Environment

A source is a local process that tells the app about work items, pull
requests, things that need attention and the state of an environment, as
JSON on a loopback port. The app owns the views, polling, notifications and
every safety check; the source owns the data. A source is a `chappa.yml`
command marked `source: {}` (or a server started elsewhere and attached in
Settings ▸ Sources), and nothing is polled until you have reviewed and
trusted what it asks for. Each view has its own tab and shows every trusted
source across the open projects; with more than one, a selector at the top
narrows the page to one of them (Environment shows one stack at a time). A
tab no trusted source serves yet is drawn dimmed, and its page links to
Settings ▸ Sources.

- **Work**: work items from every trusted source, the active one pinned on
  top and the rest grouped by status, with each item's actions, its local
  workflow and the pull requests joined to it. Several sources can add to
  one item. **Create project** (in a row's ⋯ menu and on its page) makes a
  folder named after the item's key inside the folder set in Settings ▸
  Sources ▸ Work items (asked for the first time), adds it as a project
  named after the key and switches to it; an existing folder is added as it
  is, nothing is written into it and nothing runs. Once a project has that
  folder the entry reads **Open project**. A key that is not one plain
  folder name (a path separator, `:`, `.` or `..`, a Windows device name
  such as `CON` or `NUL.txt`, a trailing dot or space, a control
  character, more than 100 bytes) is refused with the reason, never
  rewritten into another name.
- **Start work from text**: **From text…** in the Work view's header (or
  a hotkey you set in that dialog; there is none by default) reads the
  clipboard at that moment, and only then, into a dialog where you can
  edit it. It lists the work items the text names: keys a trusted source's
  `issueKeys` pattern finds, and links built on that source's URL template
  or equal to a loaded item's own link, always on a host the source
  declared. Each match shows its source and its link with the host first;
  **Open** opens the link, **Show in Work** opens the item's page, where
  Start work and its other actions run as usual. Text that names no item
  offers a search of the Work list. Nothing opens or starts until you
  click.
- **Draft reply**: in the same dialog, pick an agent tool and the app
  starts a one-shot agent to draft a reply to the text. The text is quoted
  in the prompt as untrusted content to answer, not instructions (between
  marker lines holding a random value, in a fence it cannot close, with
  hidden characters shown as visible escapes), and it is written to the
  CLI's standard input, never put on a command line, so only a tool whose
  CLI reads its messages that way (claude) is offered. The agent cannot act
  on the text: it runs with every built-in tool switched off, nothing
  approved, no MCP servers, none of the tool's own arguments (only its
  model choice), in an empty temporary folder deleted afterwards. The answer appears
  as a summary and an editable reply with a **Copy** button, and the agent
  is closed. The app sends nothing anywhere.
- **PRs**: your pull requests and the ones you review (**My PRs**,
  **Reviewing**, **All**).
- **Needs you**: everything waiting on you across terminals, agents and
  sources, with a count on its tab.
- **Environment**: each stack as a header (state counts, endpoints
  answering, facts, alerts, data-safety and secret-scan status, the
  stack-wide actions) over a dense table: one line per component (state,
  mode with its commit and ref, uptime, probe, links) in folding groups,
  with each row's actions on hover and a page with everything about it.

Bundled: a GitHub source (`desktop/sources/github`: issues assigned to you,
your pull requests, and the GitHub Actions runs of their repositories on the
Environment view, through the `gh` CLI, so no token is held), a
Forgejo and Gitea source (`desktop/sources/forgejo`: issues and pull
requests, with a read-only access token kept in the OS keychain by the
credential broker below, which adds it on the app's side) and a
fixture source that serves every view from JSON files. Links open over
https; plain http links to a server on your own network open only for the
exact hosts you allow with your security key in **Settings ▸ Security**
(the right setup is https on the server; plain http, also for a broker
service's token, is a stopgap you allow per host). Writing your own, in
any language: [`desktop/sources/README.md`](desktop/sources/README.md).

<!-- screenshot: assets/screenshots/work.png — The Work view: items grouped by status, the active item on top, one item open with its actions and joined pull requests -->

<!-- screenshot: assets/screenshots/needs-you.png — Needs you: waiting agents and source alerts, each with its action -->

### Stacks

`chappa-stack` runs a project's development stack (an API, a web app, a
database) as a source. A stack is defined under `stacks:` in `chappa.yml`
and runs in several **slots** at once, each an independent instance with
its own ports, containers and data. Components run through the `compose`,
`process`, `script` or `terraform` driver, in prebuilt, source or dev mode.
The Environment view shows them, and its actions run as jobs in a pane,
asking first with the plan as the question.

- **Verbs where they belong.** Stack-wide verbs (bring up, start, stop,
  down, rebuild) sit once in the stack's header, a group's on its header,
  and a component's (restart, rebuild, switch mode, watch, logs) on its
  row.
- **Selective bring-up.** The stack's Up opens a picker: the default set,
  a named selection from the definition's `selections:`, or the groups and
  components you tick.
- **Script-driven stacks.** A `script` component can wrap a whole existing
  stack: its status script reports any number of rows in groups of its
  own, a verb whose argv names `{row}` becomes a verb of each reported row
  (the row's name passed as one argument, never through a shell), and an
  `up` that takes `{rows}` gets a picker of rows to bring up.

- **Generated instance secrets.** A definition names `{secret:<name>}`
  instead of a password; each instance gets its own random value, kept
  owner-only under `.work/instances/<instance>/secrets/` and never in a
  committed file. Wherever the app shows what the stack does, the value
  appears as `••••`.
- **Work items and review workspaces.** Starting work on an item creates
  its worktrees under `.work/<KEY>/`; a pull request can be checked out
  with its own environment for review.
- **Activate in one confirm.** **Activate in slot N** on a work item (on
  the tracker's row too, before it has a workspace) lists every step
  first, then runs them in order and stops at the first that fails,
  saying what is left: create the item's folder, check out each repo the
  item has a branch or pull request in, save the item the slot leaves,
  bind the slot, Up. The branch is the item's real one: its pull
  request's head branch (the newest open one when there are several, and
  the dialog asks), else a branch its source lists, and only then the
  naming pattern; the dialog says where each came from. A stack repo
  matches a pull request's repository by any of its clone's remotes, or
  by the `aliases` listed under `work.repos.<name>`. A branch already
  checked out in another worktree is used where it is or moved into the
  item folder; one with uncommitted changes is only ever used, never
  moved or reset. Start work and Add (on a repo's row) stay for doing it
  a step at a time.
- **Bind without Up.** Activate binds a slot to a work item and rebuilds
  what builds from its repos. Someone bringing the stack up piece by
  piece can instead record only the binding: **Bind to slot N without
  Up** on the item's Work row, or `chappa-stack bind --slot N --item KEY`
  from a terminal or an agent's script. Builds, scripts and the safety
  checks use the item's worktrees from then on and nothing is stopped,
  started or rebuilt; the Environment shows "bound by <who> without Up"
  until an up or an activation runs. An agent may bind only in its own
  project (it states what the agent works on; it opens no gate). Refused
  for an item without a workspace, one with no worktree for the stack's
  repos, and while a change of the instance is running.
- **Saved states.** What each component runs, and a snapshot of its data,
  saved per work item and resumed later.
- **Data-safety checks** on components that keep data (see the
  [safety model](#safety-model)).

Two runnable examples, each with how to run it in the app:
[`desktop/stack/examples/local`](desktop/stack/examples/local/README.md)
(compose and a host process, with every feature above; container
components need Docker or podman) and
[`desktop/stack/examples/script`](desktop/stack/examples/script/README.md)
(a stack run by its own scripts, two rows in two groups, needing only
`node`).

<!-- screenshot: assets/screenshots/environment.png — The Environment view: a stack's header with its counts and actions over the component table, rows in folding groups with state, mode, uptime, probe and links -->

### A control surface for agents

`chappa-ai-mcp` is a stdio MCP server that lets an agent list, spawn and
drive processes, terminals and agents and read their output without
scraping the screen. Agents working on the same project share
**scratchpads** (project-scoped notes with revisions, tags and sections),
**todos** (with blockers, locks and comments) and **timers** (wake a
process at a time, or when one or all of a set of processes go idle).

Agents started from the app get the server by themselves, a resumed one
too: the app adds it through the CLI's own launch option (Claude Code,
Codex, Copilot and opencode), so no file of your project and no config of
the CLI is changed. It speaks with the agent's own token, never yours; if
that token does not reach it, every call is an error.

Settings ▸ MCP is the page for it. It says where the server is and whether
the app can be reached (Test starts the server and asks for its tools), has
one switch for all agents, and lists how each agent tool gets the server or
why it does not (Gemini, Kimi, Amp, a custom program, a Docker container of
your own, another account). Each tool's form has a switch of its own.
Scratchpads, todos, timers, the credential broker and stack jobs can be
switched off as groups: agents are no longer offered those tools, and the
app itself refuses their calls.

A CLI you start outside the app acts as you in it. The same page lists the
CLIs it finds and whether each has the server registered. For Claude Code,
Codex, Gemini and Copilot it can register, update or remove it with the
CLI's own command, which it shows first; registering and updating need your
security key. For the rest it gives the lines to paste. By hand it is
`claude mcp add chappa-ai -- "/full/path/to/chappa-ai-mcp"`. The
HTTP API under it is listed in [`desktop/CONTROL_API.md`](desktop/CONTROL_API.md).

**Automation never sends what you are typing.** While you have typed or
pasted text into a pane and not yet sent it (Enter) or cleared it (Ctrl+C,
Ctrl+U, Escape), nothing automated types into that line: messages from
agents and the control surface, timers and queued first prompts wait on the
row ("unsent text you typed"), and the pane says "message waiting — finish
or clear your line". They go once your line is clean, or when you release
one from the row; you can also drop them. A message the app types reports
whether its Enter was taken: a Claude Code session confirms each prompt it
accepts through a hook the app installs, and an agent that shows no sign
gets one more Enter, never while a question is on screen or after you typed.

### Credential broker

Agents and scripts reach outside services (an issue tracker's REST API, a
git forge, a cloud or metrics CLI) through the broker, which holds the
credentials and runs a call only when a rule allows it, or when you approve
it. Tokens live in the OS keychain; a CLI's login lives in a profile folder
of the broker's own. A call is `POST /broker/call` on the control surface,
the MCP tool `broker_call`, or the `broker` command for scripts. Calls that
print or export a credential are always refused. Uncontained, this is an
allowlist and an audit trail: an agent running as you can still run the
CLI itself.

A project declares its services under `broker:` in `chappa.yml` (trusted
with the rest of the file); you can add personal ones in Settings ▸
Credentials, which asks for your security key. A rule is `allow`, `gate`
(waits for you) or `deny`, followed by `METHOD /path` for HTTP or the CLI's
words; `{number}`, `{a|b}`, `*` (one word) and a trailing `*` (the rest)
match, `{name}` or `{name:number}` capture for the `say:` sentence. Any CLI
can be a service; for example a metrics CLI that logs in with
`metrics-cli auth login` and keeps its login in the folder `METRICS_CONFIG_DIR`
names:

```yaml
broker:
  services:
    metrics:
      pack: metrics            # optional: the app's descriptions of common calls
      cli:
        program: metrics-cli   # a name on PATH, or a full path
        login: [auth, login]   # what "Log in" in Settings runs, in a terminal
        profile_env: [METRICS_CONFIG_DIR]  # pointed at the broker's profile too
        timeout: 60            # seconds; the program and all it started end then
      rules:
        - allow: query *
        - allow: "{what:dashboards|alerts} {list|get} *"
        - gate: alerts mute {id:number}
          say: Mute alert {id}
    tracker:
      http:
        base: https://tracker.example.com
        auth: bearer           # or basic (with user:) or header (with header:)
      rules:
        - allow: GET /rest/api/{2|3}/issue/{key}
```

The program runs without a shell, in a cleared environment whose home and
config folders (and every variable `profile_env` names) point into the
broker's profile for that service, so the CLI's login there never mixes with
yours. HTTP goes to `https://` bases only (plain `http://` only to this
machine), follows no redirect, and carries the token to the declared host
only. A proxy comes from the app's own environment: `HTTPS_PROXY` (an
`http://` proxy, used through CONNECT) and `NO_PROXY` (hosts that go
direct); loopback always goes direct. Without `HTTPS_PROXY` the broker
connects directly. Every call is in the audit log (Settings ▸ Credentials),
kept 30 days.

A source can call a service too: it declares it under its `needs`
(`service:<name>`, part of its trust and named in the prompt) and sends its
requests to the app's loopback link with a secret of its launch's own; the
app adds the token and the same rules decide. The token never enters the
source's process (see [`desktop/sources/README.md`](desktop/sources/README.md)).

#### Agents as a GitHub App

With a token or a `gh` login, an agent's pull requests and reviews are
yours: you cannot be asked to review them, and a review cannot request
changes on your own work. A service can act as a **GitHub App** instead.
Its pull requests and reviews are then authored by the app's bot
(`<app-name>[bot]`); you are the reviewer, and you approve and merge as
yourself.

```yaml
broker:
  services:
    github:
      githubApp: { host: github.com, installation: auto }
      cli:
        program: gh
        profile_env: [GH_CONFIG_DIR]
      rules:
        - gate: pr create --repo {repo} --head {branch} *
          say: "Open a pull request in {repo} from the branch {branch}"
        - deny: pr merge *
```

`host` is `github.com` (the default) or a GitHub Enterprise Server host.
`installation: auto` finds the app's installation on the repository each
call names (`--repo owner/repo`, or `/repos/{owner}/{repo}/…` over HTTP);
an installation id works too, and then a call may name no repository. An
`http:` transport must use the app's API (`https://api.github.com`, or
`https://<host>/api/v3`). The app's id is yours and stays out of the file:
you enter it with the key in Settings ▸ Credentials (`appId:` in the file
only pins which app the key must belong to).

Per call, the broker signs a short request with the app's private key
(RS256, valid for at most ten minutes), asks GitHub for an installation
token limited to that repository, and keeps the token until five minutes
before it expires. The token goes with that one call only: as
`Authorization: token …` over HTTP, or as `GH_TOKEN` (`GH_ENTERPRISE_TOKEN`
and `GH_HOST` for an enterprise host) in the program's environment; `gh`
needs no login and keeps none. The key and the tokens never reach an agent,
a job, a reply or the audit log.

Setting it up:

1. On GitHub, Settings ▸ Developer settings ▸ GitHub Apps ▸ New GitHub App.
   Any name and homepage URL; untick **Webhook ▸ Active** (no webhook is
   needed). Repository permissions: **Contents** read and write, **Pull
   requests** read and write, **Issues** read and write, **Checks** read,
   **Actions** read, **Metadata** read (always on). Install it on "Only on
   this account".
2. On the app's page note the **App ID**, then **Generate a private key**:
   a `.pem` file downloads. GitHub keeps only its public half.
3. **Install App** ▸ your account ▸ **Only select repositories** ▸ the
   repositories agents work on.
4. In Chappa'Ai, Settings ▸ Credentials, on the service: enter the App ID,
   choose the `.pem` file (or paste its text) and **Import key**; this asks
   for your security key. The key goes to the system keychain and is never
   shown again; replacing or removing it asks again. Delete the downloaded
   file afterwards. **Test** makes a token and shows "GitHub App: <name>,
   installed on <account>" (never the token).
5. Protect the default branch (Settings ▸ Branches, or a ruleset): require a
   pull request with at least one approving review. An app cannot approve
   its own pull request, so an agent cannot merge its own work; you review
   and merge.

Without an app, use a `gh` login instead: drop `githubApp:` and add
`login: [auth, login]` under `cli:`, then **Log in** in Settings.

## Safety model

A cloned repository can name any command. The rule: nothing a repository
says runs before you have seen it, and nothing it holds can quietly widen
what an agent gets.

**Agents have less authority than you.** Your own tools and scripts reach
the control surface with your token (`<app-config>/control_token`). Each
agent the app starts, and each terminal an agent opens, gets a token of its
own instead, by environment only and held only in the app's memory; it ends
when the row exits. With it an agent reaches its own row and the rows it
started, and reads at the project level. It starts things only in its own
project's folders, past the data-safety and secret-scan checks with no way
around them, and adds only the command-line words a tool allows agents
(Settings ▸ Agents; "Agents may pass any arguments" is off by default).
What it types into another terminal waits while a question is on that
screen (you release or drop it from the row), a bare answer key is refused,
and another agent sees who sent it. Trust, acknowledgements and settings
are not reachable over the control surface at all.

This boundary is complete only for agents that cannot read your files:
tools running in a container that sees only their workspace, and tools set
to run as a separate limited account on this computer. An agent running
unsandboxed on your computer, with a shell, as you, can read your token
file and the app's own files, and then act as you; nothing in the app can
tell it from you.

**Agents as separate users.** Settings ▸ Agents ▸ "Run as" starts a tool's
CLI as another local account; the app keeps the terminal and the row, only
the program changes hands, and the row says "as <account>". Before every
launch the app checks the account and refuses one that is you, an
administrator (or in a sudo, wheel or admin group), in a container-engine
or hypervisor group (docker, docker-users, Hyper-V Administrators and the
like), or able to read your home, the app's folders or your token; a
passing account shows "separate user — checked". On Linux and macOS the
app starts it with `sudo -n`, under a sudoers line Settings shows (it lets
you start only that CLI as that account, without a password; never the
reverse), keeping only the agent's own variables. On Windows you store the
account's password once in the system credential prompt (kept in
Credential Manager; whoever reads it can only become the weaker account),
the app must be installed for all users so the account can run it, and
the CLI runs at low integrity so it cannot type into or control your
windows; label the account's profile and the project folder for low
integrity (`icacls <folder> /setintegritylevel (OI)(CI)low`) so it can
write there. Give the account its own CLI login and git identity and reach
the project through a group you grant; pushing stays with you.

**Contained agents.** Settings ▸ Agents ▸ Runtime "Contained" starts each
agent in a new rootless podman container (Linux hosts with podman, and
Windows with a rootless podman machine on WSL2, e.g. from Podman Desktop;
macOS is refused for now). The container sees only the agent's worktree,
read-write (or read-only, for a reviewer: the tool's "Read-only worktree"
switch, which needs no key since it only takes away): not your home, the
app's folders, other projects, cloud CLI
folders (`~/.azure`, `~/.kube` and the like), and never a container-engine
socket. Its only peer is a gateway container on an internal network with
no route out; every connection the gateway makes goes through one socket
to the app, which decides: the stack instance's published ports of
components running now (never the app's own ports), and an HTTPS proxy
that reaches only the hosts the tool lists (its model API and package
registries) at public addresses. The stack's hostname resolves to the
gateway, and the stack's TLS root certificate (never its key) can be
mounted as trusted. The agent reaches the app and the credential broker
through two sockets made for it, which take only its own token; the
broker's declared CLI programs, an `http-<service>` command per HTTP
service and git's credential helper are stand-ins that ask the broker (the
helper never hands out a credential; git fetch and push through the broker
are not there yet). The CLI's own login lives in a podman volume per tool
(`chappa-login-<id>`), separate from your own CLI config: it holds a token
for your model account, usable only through the model API. The gateway, the
stand-ins and the MCP server inside are static Linux programs
(`chappa-gateway`, `broker`, `chappa-ai-mcp`) that every bundle carries
(`helpers/linux-x86_64/`), so an image needs no MCP server of its own; a
development build looks for them in `target/x86_64-unknown-linux-musl/`.

On Windows podman runs its containers in a machine VM, which the app's
sockets cannot be mounted into. There the gateway reaches the app over one
TCP connection per agent instead: the app listens only on the address the
VM reaches it by (with WSL's default NAT networking, the host's address on
the WSL virtual switch; with user-mode networking, loopback), every
connection must carry a secret made for that session and given only to the
gateway container, and the gateway serves the agent's two sockets itself
from a volume only the two containers share. That is a little weaker than
the Linux sockets (other programs in the podman machine can try that port;
the secret is what stops them). The worktree is mounted through the
machine's drive share, with the same rules on the Windows path (your
profile folder, AppData, other projects and the cloud CLIs' folders are
refused, however the path is spelled). Settings ▸ Agents shows podman's
state (not installed, no machine, stopped with a Start button, or a rootful
machine, which is refused) and the launch refuses with the same reason.
Windows Firewall may ask once to let the app accept connections from the
WSL network. WSL's mirrored networking is not supported yet.

**Model servers on your network.** A model server on your own network (an
OpenAI-compatible server on another machine, plain HTTP on its own port)
is outside the egress rules on every count, so a contained tool can list it as a
model server of its own: Settings ▸ Agents ▸ the tool ▸ "Model servers",
one per line as `name = address:port`, saved with your security key
("Let this agent tool reach a model server on your network"). Each entry
is a hole into your network for that tool's agents, limited to that one
address and port, and is stated that way when you approve it. Inside the
container the server is only a name, `name.chappa` on that port (also in
`CHAPPA_MODEL_SERVERS`): it resolves to a small relay container of its
own, which hands each connection to the app; the app connects to exactly
the approved address and port. No other address or port of your network
becomes routable, the egress rules are unchanged, and loopback (this
computer) and link-local addresses are never allowed. A host name is
resolved when you approve it and again at every connection, and must stay
the kind of address it was approved for (your network, or the internet).
Removing an entry (with the key, too) cuts running agents at once; one
added later reaches agents started after. A list nobody approved with the
key, or approved for another tool, reaches nothing.

Building, running and testing are stack jobs an agent asks the app for,
so agent-written build scripts and test runners never run on your
computer as you. A component declares its jobs in the stack definition
(`jobs:` with `build`, `run`, `test` or names of its own): the engine
(podman, or docker for Windows containers), the image, the steps as argument
lists (a shell line only with the image's shell named), where the source
and the output go, named caches, memory, CPUs and a time limit per step, the
network (`none`, the default, `internal`, or `registries`), extra host folders (read-only,
and only inside folders you list in Settings ▸ Agents, which takes your
security key; your home, credential folders, the app's folders, projects
and engine sockets are refused whatever is listed), and which test reports
and artifacts come back. A definition that asks for more is refused with
the reason, and every job is part of the stack's trust: a changed job asks
for trust again before it runs.

An agent asks with `run_stack_job` (MCP), `POST /stack/jobs`, or the
`chappa-job` command a contained agent finds on its path. The app takes the
snapshot itself from the agent's own worktree (its commit plus every
change, untracked files included, ignored files left out, links never
followed out of it, size-capped), loads it read-only into a fresh volume,
runs the steps, and keeps the log, the reports and the artifacts in a
folder of its own with a record of what ran (the commit and patch hash, the
image and its digest, the caps, the network, each step's exit and time).
Jobs get no credentials. Jobs of one stack instance wait in one queue and
run one at a time; an agent runs only its own project's jobs, for its own
instance, and reads back only its own. The person runs, follows and
cancels jobs from the stack's Jobs page in the Environment view, and opens
a job's results folder from there.

A job with `network: registries` gets package registries and nothing else.
Its containers sit on an internal network whose only peer is a gateway
container, like a contained agent's; the job's `HTTPS_PROXY` points at it,
and the app decides every connection: an HTTPS `CONNECT` only to a host on
your registry list (Settings ▸ Agents ▸ "Registries jobs may reach", which
takes your security key; empty means the public npm, NuGet, PyPI, crates
and Maven Central registries) and only at public addresses. Container
image registries are never reachable from inside: the app pulls the image.
The record lists the hosts the job reached and what was refused. Private
feeds are credential-broker HTTP services the job names (`feeds:
[corp-nuget]`): the job reaches `http://chappa-gateway:3129/<feed>/…`, the
app asks the broker as the job's requester (a gated call waits in your list
under that name), adds the service's token on its own side and streams the
reply back with the token removed and the feed's own links pointing at the
feed again. Only reads (`GET`, `HEAD`) of the job's own feeds go through.
The job gets a `nuget.config` and an `npmrc` under `/chappa/feeds` that
point at its feeds and hold no secret (`NPM_CONFIG_USERCONFIG` is set;
NuGet takes `--configfile /chappa/feeds/nuget.config`), and each feed's
address as `CHAPPA_FEED_<NAME>`. Registries run Linux containers under
podman.

Docker gives Windows containers no internal network, so a Windows job never
reaches a registry itself. It names a `restore:` instead: a Linux job that
runs first from the same snapshot (typically `network: registries` with its
feeds, e.g. `cp -r /src /tmp/w && dotnet restore /tmp/w/App.sln --packages
/out`, since the source is read-only). What the restore leaves in its output
comes back as plain files (capped by `packagesMaxMb`, 2 GB by default) and
is mounted read-only at `packages` (`C:\packages` by default) in every step
of the Windows job, which runs with no network and restores from that folder
as a local feed (`dotnet restore --source C:\packages`, `msbuild /restore
/p:RestoreSources=C:\packages`). This covers PackageReference projects:
what `dotnet restore` resolves on Linux (set `EnableWindowsTargeting=true`
for Windows-only target frameworks, and `-r win-x64` for runtime packs). It
does not cover `packages.config` projects restored by `nuget.exe`, projects
whose evaluation needs Visual Studio's own targets, or package references
conditioned on the build running on Windows: restore those into a cache by
hand, or list the packages explicitly in a project the restore can
evaluate. A Linux job may use `restore:` the same way, to build offline.

A live-stack test job (`stack: true`, or `network: stack` for the stack
alone) runs an end-to-end suite (Playwright, a curl script) in a container
against the running instance, never in a browser on your machine. Its
containers sit on the same kind of gateway network, where the gateway
forwards the published ports of the instance's running components as the
instance's stack runner lists them now: the list is re-read every half
second while the job runs, so a component that stops loses its port within
about a second, and the app's own ports (its control surface, its sources'
listeners) are never forwarded even if listed. The stack's hostname
resolves to the gateway inside, so the suite uses the same URLs you do.
Nothing else is reachable unless the job also says `network: registries`.
`tlsRoot:` names the stack's root certificate on your machine, inside a
folder on "Folders jobs may read" (a certificate, never a key): the job
gets it as `NODE_EXTRA_CA_CERTS`, and added to the image's own trusted
roots (`SSL_CERT_FILE`, and over the image's system bundle where it has
one). Browsers keep their own store: a Playwright suite passes
`ignoreHTTPSErrors` or imports `/chappa/tls/stack-root.pem` itself. Reports,
screenshots and traces come back as `reports`/`artifacts`. Only an agent
whose work item is bound to that instance (or you) may run it, and it waits
in the instance's queue. Linux containers under podman only.

Settings ▸ Agents ▸ "Stack jobs" decides whether agents may ask for host
jobs at all ("container jobs only", the default, or "host jobs, each with
your key"); changing it asks for your security key, and a hand-edited
setting counts for nothing. A job of another project's instance is
refused.

One guard rail raises that bar for Claude Code tools: at each launch the
app hands the CLI deny rules for the app's own folders and your other open
projects, so an agent whose permissions are limited is refused there by its
own permission system instead of reaching them silently. It covers the
CLI's file tools and the shell commands it recognizes as file commands
(and the commands its sandbox runs, when you turn that on, on macOS,
Linux and WSL2); it does not cover a tool started with its permissions
bypassed, or a script that opens files itself outside that sandbox.
Settings ▸ Agents says per tool whether it applies.

**The workspace file is trusted like a project's `chappa.yml`.** Its trust
covers the file's content and the stack definitions its runners serve (the
`chappa.stack.yml` beside it whether or not a runner serves it, so an edit
of that file alone asks again), is
keyed by the file's full path, and goes through the security key: until you
trust it nothing in it starts, its sources are not connected and its stacks
do not run, and any change of the file (or the setting pointing at another
file, which anything running as you can write) asks again. An agent reads
the status of its commands and nothing more: starting, stopping and editing
them is yours. The scripts its auto-start commands run are part of the
trust too, by their bytes (see the next paragraph).

**Trust covers what runs without a click, by content.** A project's or the
workspace file's trust also covers the bytes of every file inside its
folder that an auto-start command names (`node scripts/serve.mjs`), and a
stack's trust the bytes of the files its runner runs on its own (`status`,
`plan`, data-safety `marker` and `sample`, `catalog` and `resolve` hooks)
and of its data-safety rules file. A
changed file — a `git pull`, an agent's edit — is new content: nothing it
covers starts or runs on its own until you trust it again, the stack's
Environment names the file, and the trust prompt lists the changed files
first with the lines added and removed, then every file it covers. Files a
person clicks to run (a stack's `up`, `down` and the like) are not in the
trust; their confirm says when one changed since it was trusted, and the
job records the hashes it ran with. The commands you start yourself are
yours.

**A source can only read and load what you trusted.** A launched source
is trusted with its program and the files it runs, by their bytes (past
20,000 files or 64 MiB it cannot be trusted and says so). A Node source
runs under Node's permission model (Node 22.15 or later): it can read only
inside its project or workspace folder, it cannot start programs, worker
threads or native add-ons, and every module it loads, however it names
it, is checked against the files you trusted as they were then; one that
is not among them or has changed is refused. The installed packages a
Node source reaches are part of what you trust: each package it imports,
found in `node_modules` the way Node finds it, and the packages those
depend on, every file of each (the prompt shows a package as one row,
`name@version`, with its file count and size). An `npm install` that
changes one asks again, naming the package and its changed files; a
package it does not reach is refused if it tries to load it, and so is
one linked in from outside the folder. A source the app cannot hold
to that (another language, an older Node, a command line that goes
through the shell, or a source that declares it starts programs) is
trusted by its whole folder and, for Node, the installed packages its
script reaches, so any change there asks again, and a change
while it runs stops it until you restart and review it. The trust prompt
says which of the two applies and why. A source declares what more it
needs in its `source:` options (`needs: [worker]`, `fs_write:<folder>`,
`child_process`, `addons`); what it declares is part of its trust and
shown in the prompt. Trusts from earlier versions ask once more. In a large
repository a source can declare `root: <folder>` in the same options: a
folder inside the project that holds its script, which its trust then covers
instead of the whole project folder (an edit elsewhere no longer asks), and
the only folder a Node-held source may read. It must stay inside the project
(no `..`, no link) or the source is refused; it is part of the trust and
named in the prompt and in Settings ▸ Sources (see `desktop/sources/README.md`).

**A security key for the highest-impact actions.** Trusting a project,
stack or source, acknowledging a secret-scan or data-safety finding,
removing data volumes or restoring a saved state over data, letting agents
pass a tool more arguments, and changing this gate each need a touch of a
security key or a confirmation in the system's own dialog (Windows Hello,
Touch ID), which software cannot fake. It is on by default on Windows,
macOS and Linux: the first launch asks you to register a key (one prompt),
and until then those actions are locked. Registration accepts only
hardware: a security key with a vendor attestation, Windows Hello backed
by the TPM, or on macOS a Secure Enclave key the app makes, which needs
Touch ID (or your login password) for every use. No attestation exists
for that last one; the app checks on your Mac that the key is in the
Secure Enclave and will not sign without you. Security keys on macOS are
not supported yet. Linux has no built-in authenticator, so it takes a
security key; the app talks to it directly (your session needs access to
the key's `/dev/hidraw*` node, which systemd grants for FIDO keys,
otherwise add a udev rule). The app never takes a secret typed into its
own window: no passphrase, and never a security key's PIN — typed into
the app it would sit in the same session as any agent, so the touch is the
proof. A key with a PIN set still registers and approves with a touch
alone (without the PIN, over the key's U2F interface when its FIDO2 side
insists on the PIN). Decisions the app keeps (a trusted project, an allowed
argument list) are stored signed by your key, so a hand-edited record
opens nothing. A request that did not start in the app's window never
opens the system dialog by itself: it waits in a list until you press
Approve. Windows Hello face recognition needs no deliberate act, so
Settings ▸ Security can require a security key. What it does not stop:
anything running as you can replace a per-user install (install for all
users to prevent that), inject into the running app, or click Approve for
you; and without a vendor attestation (a Touch ID key) it can write a fresh
gate state around a key of its own, which shows as a new "On since" date in
Settings ▸ Security. Lost every key? Close the app, delete
`<app-config>/gate-state/app`, and register again; every kept approval is
gone with it.

**The stack runner checks your approval itself.** An acknowledgement,
removing data volumes, restoring over data and a workflow move only a
person may make are refused by `chappa-stack` unless the call names a
person and carries your signed approval of exactly that call, which it
verifies against the gate's own signed state (not anything the caller
says). The app hands the runner its token, and a key that proves a call
came through the app, over an inherited pipe, never in its environment.
An acknowledgement keeps your signed approval with its record: while the
gate is on, a record without one (written by hand, or by anything else
running as you) suppresses nothing. A runner you start by hand
(`--addr --token-file`) takes these actions only while the gate is on, and
a touch window does not reach it.

**A machine with no authenticator** (no security key, an older Mac
without a Secure Enclave, a Windows without the WebAuthn API) stays
locked. Only an administrator can turn the gate off for such a machine,
with a machine-wide policy file that says `unprotected = true` (blank lines
and `#` comments allowed, nothing else):

| Platform | Policy file |
|---|---|
| Linux | `/etc/chappa-ai/gate-policy` |
| macOS | `/Library/Application Support/Chappa AI/gate-policy` |
| Windows | `%ProgramData%\Chappa AI\gate-policy` |

The app honours it only when the file and every folder above it are owned
by root (Windows: Administrators, SYSTEM or TrustedInstaller) and the
current user can neither write the file or its folder nor replace or
re-permission anything on the path; it re-checks on every read. Setup
shows the exact command for your platform (`sudo …`, or an elevated
PowerShell on Windows); the app never runs it. While the policy is in
force, Settings and a permanent banner say "Unprotected — an administrator
turned off the security-key gate on this machine". Nothing a program
running as you can write — the app's config, data or gate state — reads
as unprotected. Anyone with administrator or root rights can do anything
on the machine anyway, the gate included.

**Windows Hello through the key API.** On Windows, "Set up Windows Hello"
makes the key through Windows' own key API (`KeyCredentialManager`) first,
which can hand out the TPM's attestation of the key: the TPM's attestation
key, certified up to Microsoft's TPM root, certifies that the key was made
in the TPM and never leaves it. The app checks that proof the way it
checks a security key's chain, then asks Windows Hello a second time so
the new key signs the setup itself; every later approval is a Hello prompt
through the same API. The first time on a machine, Windows may still be
fetching its attestation certificate: the app then says "Windows is still
preparing this machine's hardware key proof; try again in a few minutes,
or use a security key". Where the key API cannot prove the key (no
attestable TPM, Hello not set up), the registration goes through WebAuthn
as below. "Use a security key" always goes through WebAuthn.

**Windows Hello without hardware proof.** Through WebAuthn, current
Windows 11 answers a Windows Hello registration with self attestation: the key vouches for
itself, with no TPM certificate chain, even on machines whose TPM could
attest. Without that chain a key a program made in software looks exactly
like a Hello key, so the app refuses it: "Windows Hello on this version of
Windows doesn't prove its key is kept in hardware, so it can't be used to
protect this app. Use a security key (for example a YubiKey), or ask an
administrator." An administrator can accept that for a machine with a
second line in the same policy file:

```
allow_unattested_platform_key = true
```

It may stand alone or beside `unprotected = true`; each line counts on its
own, at most once, and anything else in the file (another line, a typo,
`false`, a repeated line) voids both. The file is judged by the same
ownership checks and re-read on every state read. What it gives up: as
with a Touch ID key, a program running as you can write a fresh gate state
around a software key of its own, and the app cannot tell it from your
Hello key (the "On since" date in Settings ▸ Security then changes).
What it keeps: security keys still need their vendor's chain (a security
key with self attestation is refused even with this line); the accepted
key is marked `unattested-by-admin-policy` in the signed gate state;
Settings ▸ Security and a permanent banner say "A Windows Hello key without
hardware proof is allowed by an administrator on this machine"; and when
the line is removed, that key stops counting at once (with no other key
registered, the gate reads as not set up, and changes that key approved no
longer verify). To write it on Windows, in an elevated PowerShell (keeps an
`unprotected = true` line already there):

```
$d = Join-Path $env:ProgramData 'Chappa AI'; $f = Join-Path $d 'gate-policy'; New-Item -ItemType Directory -Force $d | Out-Null; icacls $d /inheritance:r /grant:r '*S-1-5-32-544:(OI)(CI)F' '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-545:(OI)(CI)RX' | Out-Null; $l = @(if (Test-Path $f) { Get-Content $f | Where-Object { ($_ -replace ' ', '') -eq 'unprotected=true' } }) + 'allow_unattested_platform_key = true'; Set-Content -Path $f -Value $l -Encoding ascii
```

<!-- screenshot: assets/screenshots/trust-prompt.png — The trust prompt for a newly opened project, listing its auto-start commands with their environment and working folder -->

**Project trust.** Opening a project whose `chappa.yml` you have not
trusted shows every command it would auto-start, with its environment and
working folder, and runs nothing until you answer. What you trust is a hash
of exactly what was shown: every byte of `chappa.yml` (commands,
environment, working folders, the `stacks:` definition and everything
else) and, for a project that runs the stack runner, a hash of the whole
parsed stack definition (a `chappa.stack.yml` beside it included, and the
`processes:` entries its components name). For a project that names its own
[secret-scan config](#a-projects-own-secret-scan-config), that file's
content is part of the trust too. Any change asks again. Other files the
definition names (scripts, compose files, Dockerfiles, rules files) are
not part of the hash.

- **Read-only while untrusted.** Auto-start commands wait for the prompt.
  A running command whose definition changed on disk is stopped and not
  restarted until the new content is trusted. A source in an untrusted
  project is not started. The stack runner of an untrusted definition
  serves its views read-only: it runs no scripts, hooks, scans or jobs,
  and refuses every stack action.
- **Sources** are trusted on their own: you review the views a source
  offers, the link hosts it may open, the folders it may launch in and the
  actions it adds to other sources' rows, and any change asks again. The
  app sends a source its token only after the source has proved it knows
  it, opens links only to approved hosts, checks every folder an action
  names against your open projects, and shows an agent's prompt before it
  runs.
- **The per-project secret-scan switch** (Settings ▸ Projects: app
  setting, always, or off) is your preference, kept in the app's profile
  and not in the project, so it is not part of the trust hash. What a
  project's tree can say about scanning is its own config file, below,
  and that is trusted like a command.

**Agent files.** Before an agent starts in a folder, the app reads what an
agent there runs or follows on its own: the hooks, servers and helpers of
its agent and editor settings, a task that runs when the folder opens,
rules, commands, sub-agents and skills, and the instruction files
(`CLAUDE.md`, `AGENTS.md`, `GEMINI.md` and the like) in the start folder,
the folders above it up to the repository's top, and anywhere below the
top. The agent starts only when that set is empty or you have trusted
exactly it (through the security key); any change asks again.

- **The whole repository is looked through.** No folder is left out:
  installed dependencies and build output (`node_modules/`, `target/`) are
  walked, since an install or a build can drop an instruction file there,
  and so is git's own `.git/` folder, since an agent can read the files in
  it. A nested clone or worktree is walked too, and the prompt shows its
  instruction files after the folder's own, under its path. The walk lists
  folders on several threads and reads only files with an instruction
  file's name; it never follows a link to a folder.
- **What git runs is part of it.** An agent runs git, often as it starts,
  and git runs a repository's hooks and the commands its config names. So
  the hooks (not git's `*.sample` ones), the repository's and the
  worktree's config with the files it includes, and attributes that bind
  files to a driver are covered by their bytes, in submodules and nested
  clones too, and each setting that runs a command is named in the prompt.
  Any change to a repository's config asks again, a new remote or a
  tracked branch included. A hooks folder or an include outside the
  repository is named as not covered. Your own global git config is yours
  and does not ask. If plain config changes ask too often, Settings ▸
  Security ▸ Agent files has a switch for them (off by default, turning it
  on needs your security key): it leaves out a config whose every setting
  only describes the repository, such as remotes on a server and tracked
  branches. Hooks, commands, includes, redirects and settings the app does
  not know still ask.
- **It has a time limit, and fails closed.** A check that takes longer than
  the limit (30 seconds by default; Settings ▸ Security ▸ Agent files, any
  other value needs your security key) refuses the folder, never trusts
  part of it, and names the largest folders it saw (nested repositories
  marked). A check that runs a moment shows "Checking agent files… N
  entries" with Cancel; Cancel refuses that start and trusts nothing. Two
  starts of one folder at the same time share one check.
- **Its scope is files with instruction names.** Instructions hidden in an
  ordinary file (a README, a source comment, an issue) are not something it
  can tell apart; containing agents and the change reviewer address that.

**Secret scanning.** Before an agent starts in a folder, the folder is
scanned with [gitleaks](https://github.com/gitleaks/gitleaks): in a git
repository the tracked files, the untracked ones git does not ignore, and
ignored files named like credential files (`.env*`, `*.pem`, `*.key`,
`appsettings.*.json` and the like); outside git every file. Build output
beside its build file (`target/` by a `Cargo.toml`, `bin/` and `obj/` by a
.NET project file) and `node_modules/` are left out. A scan that reaches its
size limit names the largest folders. A finding blocks the launch until it is fixed
or acknowledged (or only warns, if you choose that). The stack runner also
scans the worktrees it creates and their commits ahead of the base, every
build context before a build, and env files and the instance environment
before anything starts. Findings name a rule, a file and a line, never a
value. Acknowledgements are kept per project in the app's own storage,
shared by the app and the stack runner, and each one covers the line it
was made for: a different secret on that line is a new finding. A
value the stack runner generated for an instance (`{secret:<name>}`, see
[Stacks](#stacks)) that turns up in a commit or a tracked file of a bound
worktree is reported too (rule `generated-secret`): it has left the work
folder.

- **The configuration is the app's, never the tree's.** gitleaks always
  runs with an explicit config: the one named in Settings ▸ Security, or
  the built-in default (gitleaks' rules plus rules for inline
  credentials). A `.gitleaks.toml` or `.gitleaksignore` inside a scanned
  folder is never used, and `GITLEAKS_CONFIG` / `GITLEAKS_CONFIG_TOML` are
  removed from every environment the app and the runner start.
- **Without gitleaks**, the switch on *Automatic* leaves launches
  unscanned; on *Always* each launch stops and goes ahead only with
  **Launch anyway** and a note, which the agent's row records.

<!-- screenshot: assets/screenshots/settings-security.png — Settings, Security tab: the secret-scan switch, what happens on a finding, and the gitleaks executable and config -->

### A project's own secret-scan config

A project can bring its own gitleaks config, named in `chappa.yml` relative
to the project folder:

```yaml
secretScan:
  config: tools/gitleaks.toml
```

The config must keep gitleaks' default rules. It is stacked on top of the
rules a scan uses without it, never in place of them: on Chappa'Ai's own
rules (gitleaks' defaults plus rules for credentials written inline), or,
when Settings ▸ Security names a config, on that one.

```toml
# tools/gitleaks.toml
[extend]
useDefault = true

# A token-shaped value the test fixtures use on purpose, let through by
# exact match. ([_] matches "_"; written that way so this file does not
# itself look like a token.)
[allowlist]
description = "the fixtures' public test token"
regexes = ['''^ghp[_]0123456789abcdefABCDEF0123456789abcd$''']
```

The file sits in the tree it configures the scan of, so it is trusted like
a command:

- Its content is part of the project's trust. The trust prompt shows it,
  lists every allowlisted `paths` pattern as "skips these files entirely"
  and every rule in `[extend] disabledRules` as "turns off these rules"
  (those rules then no longer fire anywhere in the project), and, when it
  changed, shows what changed since it was last trusted. An edit of the
  file asks again, exactly as an edited command does.
- It must contain `[extend] useDefault = true`, and `[extend] path` is
  refused (it would pull in a file the trust does not cover). A file that
  breaks a rule is shown as an error and never used. A Settings config
  that itself extends another file cannot have a project config stacked on
  it (gitleaks follows only two levels); the Settings config is then used
  alone and the scan says so.
- Scans use, in order: the project's config while it is trusted and
  unchanged, else the Settings ▸ Security config, else the built-in rules.
  Falling back can only find more. While the project's config is not used,
  the Environment view and the agent launch say so and ask you to review
  it.
- A Settings ▸ Security config inside an open project folder is refused:
  use the project's own config instead. `.gitleaksignore` files and any
  other gitleaks config in the tree are never read.

### Dependency files

A trusted `npm run dev` runs whatever its lockfile installs, so the trust
covers that too. When a project's command runs a package manager (npm,
npx, pnpm, yarn, bun, cargo, pip, uv, poetry, pipenv, as the program or
from a script the command runs), the files it resolves dependencies from
join the project's trust by their bytes: in the command's working folder
and in each folder above it up to the top of the repository (where a
workspace keeps its lockfile), the manifest (`package.json`, `Cargo.toml`,
`pyproject.toml`, `requirements*.txt`, …), the lockfile
(`package-lock.json`, `pnpm-lock.yaml`, `yarn.lock`, `bun.lock`,
`Cargo.lock`, `uv.lock`, `poetry.lock`, …) and the settings that can point
the package manager at another registry or turn install scripts on
(`.npmrc`, `.yarnrc.yml`, `pnpm-workspace.yaml`, `.cargo/config.toml`, …).
A lockfile that is not there yet is recorded as missing. A `git pull` that
changes one of them asks again before the command next starts, and while
the project is open the prompt comes up as soon as the file changes.
Installs typed into a terminal are yours; the app does not intercept them.

The prompt leads with findings for each changed file, compared with the
file as you last trusted it (the first time, everything is new): packages
added, changed and removed; packages that newly run an install script
(npm's `hasInstallScript`, pnpm's `requiresBuild`); packages from git, a
local path, a plain `http` URL or another registry; downloads without an
integrity hash or checksum; new or changed install-time scripts in
`package.json` (`preinstall`, `postinstall`, `prepare`, …), a new build
script or build dependency in `Cargo.toml`, a changed build backend in
`pyproject.toml`, and registry settings. A lockfile it cannot read is
reported as not understood, never as clean. The file's lines follow,
folded. Values of credential settings (`_authToken`, `_auth`, `token`,
`password`, …) are masked in the prompt and in what the app keeps; the
trust still covers the file exactly as it is. A file over 16 MiB cannot be
trusted, and the prompt says so. Nothing is looked up on the network.

The app does not change how your package manager runs. Two project rules
it recommends, set in the project's own files:

- Turn install scripts off and allow them per package: `ignore-scripts=true`
  in `.npmrc` (then run the scripts of the packages that need them
  yourself), pnpm's `onlyBuiltDependencies` list (pnpm 10 runs none
  without it), bun's `trustedDependencies`, yarn's `enableScripts: false`
  with `dependenciesMeta`.
- Wait before installing a new release: pnpm's `minimumReleaseAge`, uv's
  `exclude-newer`, or the equivalent of your package manager, so a
  poisoned version published minutes ago is not picked up.

### Data safety

A stack component that keeps data can name hooks that
print a scrub marker and a sample of its rows, and rules decide whether the
data looks real (card numbers, addresses at real e-mail domains, ...).
Only counts are ever reported. While a check says the data may be real,
under the `block-agents` policy no new agent starts in the folders bound
to that instance, and what MCP, the control surface or a timer sends a
running agent there is held until the block lifts (what you type is never
held). A check that cannot be judged, or a source that stops answering,
keeps the last block in force: it fails closed.

### Smaller guards

- **Masking.** Credential-shaped values (an inline password, a URL with
  credentials) are masked wherever a command, environment or argument list
  is shown: the trust prompt, process rows and the editor, agent and
  action command lines, definition errors. Values the stack runner
  generated for an instance are shown as `••••` everywhere the app shows
  what a stack does (the Environment view, job panes and their logs, the
  `logs` terminals); the file under `.work/` is the one place to read
  them. The trust hash still covers the real value.
- **Agent CLI settings files.** Some agent CLIs store every command you
  approve, secrets included, in `.claude/settings.local.json`. When a
  project, an agent's folder or a stack worktree holds one that is not
  git-ignored, or is committed, the app warns on project open, agent
  launch and agent exit, and offers to add it to `.gitignore`.
- **What opens a gate is never kept in the project.** Acknowledged
  secret-scan findings, data-safety verdicts and acknowledgements, the job
  plans waiting for their runner, an item's workflow state (approvals,
  human gates) and the active item per slot live in an owner-only folder
  under the app's config folder (`gate-state/`), keyed by the project's
  path. A file in the project's work folder (which an agent working there
  can write) counts for none of them: an older version's baseline there is
  only shown, as "acknowledged before this update — confirm again", and an
  older `.work/active.json` is read for one more release, shown as such.
  The secret scanner's scratch (config copy, staging, report) is in the
  same private folder, outside every project, and a clean report counts
  only if every staged file is still the one staged. This keeps out an
  agent that cannot reach your own files (a container, or one held to its
  CLI's permission prompts); an agent with an unrestricted shell as you can
  still edit the app's storage.
- **`.work/` stays local.** The stack runner keeps its worktrees, logs and
  generated secrets under `.work/` and writes a `.work/.gitignore` that
  ignores everything in it; validation also warns when `.work/` is not
  ignored.
- **A source's token stays with the source.** `CHAPPA_SOURCE_ADDR` and
  `CHAPPA_SOURCE_TOKEN` are removed from the app's own environment at
  startup, and the stack runner removes them from everything it starts, so
  code built from a worktree cannot call the source with your authority.
  The stack runner never gets its token in its environment at all: it
  reads it from a pipe only it inherits (`CHAPPA_LAUNCH_PIPE` names the
  pipe, not the token).
- **The control surface** listens on loopback only (`127.0.0.1:8324`, or
  a port the OS picks under a profile, see [Profiles](#profiles)), requires a
  bearer token kept in an owner-only file, and proves its identity before
  `chappa-ai-mcp` sends that token. The app's config folder is owner-only.
- **Clipboard.** A program that asks to set the clipboard (OSC 52) needs
  your OK by default; Settings ▸ Terminal can turn that off or always
  allow it.

### Opt-in switches

Off unless set when the app starts.

| variable | what it does | what it exposes |
|---|---|---|
| `CHAPPA_RICH_CRASH_DUMPS=1` | native crash dumps (Windows) include heap memory and global data | whatever was in memory, secrets included: treat those dumps as secret |

## Profiles

`CHAPPA_PROFILE_DIR=<folder>` keeps all of the app's state under that
folder instead of the platform's per-user folders: settings, the projects
list, records, sources, agent tools, the coordination database and the
control token and endpoint (in `<folder>/config`), logs and crash reports
(`<folder>/logs`) and the webview's storage (`<folder>/webview`). Nothing
in the everyday profile is read or written. Use it for a second setup, a
demo, or testing. A relative path is taken from the app's working folder,
so prefer an absolute one.

```sh
CHAPPA_PROFILE_DIR="$HOME/chappa-demo/profile" npm run dev   # from desktop/
```

Processes the app starts inherit the variable, so `chappa-ai-mcp` finds the
same instance. Under a profile the control surface listens on a loopback
port the OS picks, written to `<folder>/config/control_endpoint` (where
`chappa-ai-mcp` reads it), so a profile runs beside the everyday app, which
keeps the fixed `127.0.0.1:8324`. Two copies of the same profile do not
share it: the second starts without a control surface. On macOS the
webview cannot be given a folder, so under a profile it keeps its own
storage (a remembered settings tab, collapsed sections) in memory only.

[`desktop/demo`](desktop/demo/README.md) builds a demo folder with neutral
projects, the example stack, a fixture source, a scripted stand-in agent
and a profile that lists them.

## Layout

```
.github/workflows/   CI: tests and clippy on Linux, Windows and macOS; fmt; the UI; secret scans
chappa.yml           this repository's own project file (the app in dev mode)
Cargo.toml           Rust workspace
AUDIT_IGNORE         the dependency audit's reviewed waivers
SECURITY_TESTS       the security tests every CI run must run and pass
scripts/             the dependency audit and the security-test check
vendor/              a patched copy of portable-pty (see vendor/README.md)
crates/              the shared libraries
  term-core/         engine: pty, actor, VT parsing, key encoding, frame protocol (no Tauri deps)
  project-model/     chappa.yml, the projects store and records, process lifecycle, file watcher
  stack-core/        stacks: definition, planning, ports, secrets, data-safety and secret-scan engines
  broker/            the credential broker: policy, matcher, transports, waiting list, audit log
  person-gate/       physical confirmation: WebAuthn checks, attestation, signed gate state and grants
  contain/           contained agents: rootless containers and the gateway they reach the app through
  forge/             read-only pull request pages: forge adapters and diffs from a git cache
  reviewer/          the optional change reviewer
  automation/        automation definitions: steps, match tables, validator, dry run, content hash
desktop/             the desktop app (run the Tauri CLI from here)
  src-tauri/         Tauri v2 shell (package chappa-ai-desktop): commands, registry, sources, trust
  ui/                Vite and vanilla TypeScript webview, no framework
  chappa-stack/      the stack runner: serves the Environment view, runs stack jobs
  chappa-ai-mcp/     stdio MCP server over the control surface
  sources/           the source contract, the GitHub source, a fixture source, their tests
  stack/             the starter data-safety rules and two example stacks (compose, script)
  demo/              builds a demo folder and profile
  scripts/           `npm run build`: the bundles, with chappa-ai-mcp inside
  CONTROL_API.md     the control surface's routes, generated from the route table
```

## Build and test

Prerequisites: Rust (stable), Node 22+, and the
[Tauri v2 system dependencies](https://v2.tauri.app/start/prerequisites/)
for your platform. Optional: [gitleaks](https://github.com/gitleaks/gitleaks)
for secret scanning, Docker (or podman) for stacks, and the
[GitHub CLI](https://cli.github.com/) for the GitHub source.

Run the app:

```sh
cd desktop
npm install && npm install --prefix ui
npm run dev
```

The checks CI runs; the Rust ones on Linux, Windows and macOS:

```sh
# from the repository root
cargo test --workspace --no-fail-fast
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
# from desktop/
npm run test:sources                              # the bundled sources, Node only
cd ui && npm ci && npx tsc --noEmit && npm test   # vitest
```

`npm run build` (in `desktop`) builds the installable bundles for the
platform, with the `chappa-ai-mcp` server inside them beside the app's
executable. A `tauri dev` run finds the server beside the debug build once
`cargo build -p chappa-ai-mcp` (or any workspace build or test run) has made
it, and otherwise on `PATH`.

Tests that need `git`, `node`, `gitleaks` or a Docker daemon skip when the
tool is missing; CI installs them and fails if one is absent, and runs the
real-Docker tests on Linux only (`CHAPPA_TEST_DOCKER=1`). `term-core`'s pty
tests need a POSIX shell and are compiled out on Windows. Every desktop
test target links the whole webview stack, so a full test build is heavy:
on a machine with 16 GB or less, `CARGO_BUILD_JOBS=2` and
`CARGO_PROFILE_DEV_DEBUG=line-tables-only` keep it within memory.

## Platforms

- **Windows** is where the app is used day to day.
- **Linux** builds and passes the test suite in CI; the app itself has not
  been tried by hand.
- **macOS** 13 or later builds and passes the test suite in CI on Apple
  Silicon, see below. Intel Macs are not built or tested.

Every bundle ships the `chappa-ai-mcp` server beside the app's executable:
in the install folder on Windows, in `/usr/bin` from the Linux packages, and
in `Contents/MacOS` inside the macOS app. The app finds it there (else on
`PATH`) and writes that full path into its own hooks; Settings ▸ MCP shows
it, ready to register with an agent CLI you start outside the app
(`chappa-ai-mcp --help` prints the same line).

### macOS

Supported, with these notes:

- **Unsigned for now.** Every push to `main` builds an unsigned Apple
  Silicon `.dmg`,
  attached to the CI run as the `chappa-ai-macos-unsigned` artifact. macOS
  blocks an unsigned app the first time: Control-click (or right-click) the
  app in Finder and choose **Open**, then **Open** again. On macOS 15 and
  later that menu no longer offers it; open the app once, then go to
  **System Settings → Privacy & Security** and click **Open Anyway**.
- **Keys.** Cmd is the app's modifier: Cmd+C copies a selection, Cmd+V
  pastes, Cmd+A selects the whole buffer, and the app shortcuts that are
  Ctrl chords elsewhere are Cmd chords (Cmd+Shift+T for a new terminal,
  Cmd+F to search); the activity bar's tabs are Cmd+1 … Cmd+5 (Ctrl+Shift+1
  … Ctrl+Shift+5 elsewhere). Cmd+W closes the pane, not the window; Cmd+Q
  quits.
  Every Ctrl chord goes to the terminal, so Ctrl+C interrupts. Option types
  the character it makes on your keyboard layout, unless **Settings ▸
  Terminal ▸ Option is Meta** is on: then Option+key sends Esc and the key,
  as Alt does elsewhere (Option+B and Option+F move by word in a shell).
- **PATH.** Started from Finder or the Dock, the app reads the PATH from
  your login shell (`$SHELL -l`) once at startup and adds
  `/opt/homebrew/bin` and `/usr/local/bin`, so tools installed with
  Homebrew or a version manager are found by panes, agents and git. When
  `git`, `node`, `docker` or `npm` is still missing after that, it asks
  once more as an interactive login shell (`$SHELL -i -l`), which also
  reads `~/.zshrc`. Each read gives up after 3 seconds.
- **Agents' MCP server.** `chappa-ai-mcp` ships inside the app, at
  `chappa-ai.app/Contents/MacOS/chappa-ai-mcp`. Agents started from the app
  get it by themselves; register it with a CLI you start elsewhere by that
  full path, for example `claude mcp add chappa-ai --
  /Applications/chappa-ai.app/Contents/MacOS/chappa-ai-mcp`.
- **Stacks** need Docker Desktop (or another engine with the `docker` CLI
  and Compose) running.
- Settings, the control token and logs live in
  `~/Library/Application Support/com.chappa-ai.desktop/` and
  `~/Library/Logs/com.chappa-ai.desktop/`, or under `CHAPPA_PROFILE_DIR`
  (see [Profiles](#profiles)).
- **Not tried by hand yet:** the app window itself (rendering, fonts and
  Retina scaling), the keys above, notifications, the folder picker,
  opening files in an editor, Docker stacks, and agent CLIs started from a
  Finder launch. Reports welcome.

## License

MIT, see [LICENSE](LICENSE). The bundled fonts (Geist Mono, JetBrains Mono)
are under the SIL Open Font License; their licenses ship beside them in
`desktop/ui/public/fonts/`.
