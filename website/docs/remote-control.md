---
id: remote-control
title: Remote control
sidebar_label: Remote control
sidebar_position: 5
description: Mirror any coding-agent session to its owner's web page and drive it from a phone, with permission modes, pairmux sizing, cross-generation session discovery, and a link-as-credential security model.
keywords:
  - claude code on phone
  - remote coding agent
  - share terminal session
  - pairmux
  - tailscale cloudflare tunnel
---

# Remote control

Mirror a running session to its owner's web page and drive it from another
device — the same interface for every agent and provider, with a separate page
per runtime owner. Your terminal keeps working; sharing mirrors the session
rather than taking it away.

```sh
alc --share claude
alc share opencode -- --mini
```

```text
alc session claude-7QK2M9XB4T (claude@all-code)
  open  http://127.0.0.1:8787/#k=…
  hub   127.0.0.1:8787 · loopback only (pid 48213) · this link grants input; keep it to yourself
  phone loopback-only; `alc remote tunnel tailscale|cloudflare` or `--bind-lan` reaches it from a phone
  keys  ctrl-\ then d detaches; the session keeps running
  again `alc remote url` prints the link once the agent covers these lines
```

Remote control works on Windows 10 and 11 as it does on macOS and Linux,
`--mux` included.

![The remote page with a session open: the session rail, the terminal, the key bar and the composer](/img/remote/session.png)

## The page

The page has tabs — **Sessions**, **Usage**, **Studio**, **Settings**, and any a
[mod](#mods) adds. They sit in the header on a wide screen and become a bottom
bar on a phone, where an open session takes the whole screen.

- **Sessions** is the list, and beside it the open session: terminal, key bar
  (Esc, Tab, ⇧Tab, sticky Ctrl, arrows), a composer for long prompts, the
  [permission](#permission-modes) bar and the read-only file panel. A phone
  also gets large Confirm, Cancel and Interrupt buttons and, where the browser
  supports it, dictation — see [On the phone](#reaching-it-from-a-phone).
- **Usage** is a dashboard of what the agents on this machine have spent — see
  [Usage on the page](#usage-on-the-page).
- **Studio** arranges the page: layouts (a whole look at a time, and
  Default to come back), where each mod's widgets go, backgrounds, floating
  windows and panel widths — see
  [Mods and themes](./mods.md#the-studio).
- **Settings** is the page's look and the terminal's, saved on the hub — see
  [Settings and themes](#settings-and-themes).

`⌘K` on a Mac, or `Ctrl+K` anywhere outside the terminal, opens a command
palette: jump to a session or tab, switch theme or density, toggle the file
panel, or run a mod's command. The search button in the header opens it too.

![The command palette](/img/remote/palette.png)

![On a phone: the session list, usage, and an open session](/img/remote/phone.png)

## Usage on the page

![The Usage tab: tiles, the daily chart, hours, and models](/img/remote/usage.png)

The Usage tab draws the statistics `alc usage` prints, over the last 7, 30 or
90 days in your browser's timezone:

- tiles for tokens, estimated cost, output, cache-hit share and sessions, with
  a sparkline for the first two;
- a stacked daily chart of input, cache read, cache write and output — or cost
  — with the figures for a day on hover or tap;
- the hours of the day you work in, and models, agents and providers ranked;
- below them, each login's quota windows and the launch ledger, as before. A
  window's "resets in" counts down every second while the tab is on screen.

The hub reads alc's own `usage.jsonl` plus the Claude Code and Codex histories
on its machine, prices them offline from the bundled and cached price maps,
and keeps each answer for a minute. See [Usage](./usage.md#on-the-remote-control-page)
for what a view-only link sees.

## Settings and themes

![The Settings tab: theme cards, accent and density](/img/remote/settings.png)

Settings are saved to `web/settings.json` in the config directory, so every
device that opens the page gets the same look. A view-only link shows them
read-only.

- **Theme** — System (follows the device), Light, Dark, five built-ins
  (Midnight, Daylight, Fjord, Ember, Paper), or any file in `web/themes/`.
  A theme also recolours the terminal.
- **Accent** and **density** (comfortable or compact).
- **Terminal** — font size (or automatic by screen), font, line height,
  cursor style and blink, scrollback, with a live preview.

![The Fjord theme](/img/remote/theme-fjord.png)

A theme file lays colour tokens over the light or dark base and may set the
terminal's palette:

```json
{
  "name": "Tidepool",
  "mode": "dark",
  "tokens": { "--bg": "#081214", "--surface": "#0d1b1e", "--accent": "#2dd4bf" },
  "terminal": { "background": "#061012", "foreground": "#d6f1ec", "cursor": "#2dd4bf" }
}
```

`web/AGENTS.md` lists every token. Values are colours and lengths only — no
`url()`, quotes or semicolons — and alc drops anything else.

## Mods

![Mods in the Settings tab](/img/remote/mods.png)

A mod adds to the page: a tab, commands in the palette, buttons on the key bar,
chips on session cards, or styles. The idea is herdr-app's: the page's
behaviour is plain files an agent can write, next to a reference written for
the agent.

```text
<config dir>/web/
├── AGENTS.md          the reference; alc rewrites it to match the running version
├── settings.json
├── themes/<id>.json
├── mods/<id>/
│   ├── mod.json       {"name", "description", "version", "author"}
│   ├── mod.js         optional
│   └── mod.css        optional
└── examples/          never loaded; copy from here
```

[Mods and themes](./mods.md) is the full guide: writing one, the API,
publishing a mod as a GitHub repository, and installing someone else's:

```sh
alc remote web install someone/alc-mod-standup   # arrives off; read it, then:
alc remote web enable standup
```

The installer stages the whole bundle and saves the disabled list before any
new mod is visible. If installation fails, it rolls back the bundle, including
files replaced with `--force`. An existing symlink, even a dangling one,
requires `--force`. This replaces the link itself and leaves its target alone.
Use `--enable` only for code you already trust.

`alc remote web` prints the folder. The quickest way to a mod is to ask the
agent you are already running — the Mods section of Settings has a prompt to
copy that starts "Read …/AGENTS.md, then make me an alc page mod that". Or copy
an example:

```sh
cp -R "$(alc remote web)/examples/mods/scratchpad" "$(alc remote web)/mods/"
alc remote web check
```

| Example | What it adds |
| --- | --- |
| `quick-prompts` | Continue, Run tests, Summarise and `/compact` on the key bar and in the palette |
| `scratchpad` | a **Notes** tab saved on the hub, with a button to send the notes to the open session |
| `session-age` | an hours chip on sessions running for over an hour |
| `themes/tidepool.json` | a teal dark theme |

A mod's script wraps itself in `alc.define`:

```js
alc.define('hello', (mod) => {
  mod.addPage({
    id: 'today',
    title: 'Today',
    icon: 'clock',
    render(root) {
      const running = alc.sessions().filter((card) => !card.exit).length;
      root.append(alc.h('div', { class: 'panel' }, `${running} sessions running`));
    },
  });
  mod.addKey({ label: 'Continue', run: () => alc.submit('continue') });
  mod.addSessionChip((card) => (card.viewers > 1 ? { text: 'shared', tone: 'accent' } : null));
});
```

![A mod's tab: the scratchpad example](/img/remote/mod-page.png)

`alc` also gives a mod `on(event)` for sessions, attach, detach, page, usage
and settings; `api('/api/…')` for the page's own JSON routes; `toast`, `type`,
`key`, `open`, `settings`, `theme`; and `mod.save(state)` to keep state in
`settings.json`. `web/AGENTS.md` is the full reference.

The page notices a saved file at once: the hub watches the folder while a page
is open and tells every open page when it changes, a change made in Settings or
the studio within milliseconds and one saved by hand typically within a fraction of a
second. Settings, themes and stylesheets apply in place, and a changed script
brings up a **Reload** button, because a script only runs under the hash the
hub computed when it served the page. Turning a mod on or off in Settings works
the same way. A tab in the background asks for nothing and catches up when you
come back to it. Where the page cannot hold its connection to the hub open (a
proxy that refuses WebSockets, or an older hub), it looks every four seconds
instead, as it always did. A mod that throws is marked **Error** in Settings
with its message, and the rest of the page carries on.

## Reaching it from a phone

The default binds to loopback. Nothing is exposed until you say so.

**One command** — `alc remote tunnel` runs a tunnel in the foreground against
this runtime's hub, whatever port it got, prints the link with a QR code for
the phone's camera, and closes the tunnel on Ctrl-C:

```sh
alc --share claude               # in one terminal
alc remote tunnel tailscale      # in another: HTTPS, your tailnet only
alc remote tunnel cloudflare     # or a public quick tunnel, reachable from anywhere
```

```text
  open  https://quiet-river-blue-lamp.trycloudflare.com/#k=…
  (a QR code of that link)
  this link is on the public internet: anyone who has it can type into your sessions,
  with your permissions on this machine. Keep it to yourself.
  to replace this link, run `alc --runtime 3ab45de67890 remote token --rotate` and check the result.
  ctrl-c closes the tunnel; your sessions keep running.
```

- It needs `cloudflared` or `tailscale` installed, and says how to install
  the one that is missing. With no hub running it starts one; with hubs from
  more than one runtime running, pick one with `--runtime <id|legacy>`.
- The tunnel temporarily adds its exact hostname to the hub's existing list.
  It adds no wildcard and writes nothing to `remote.toml`. When it closes,
  another tunnel or a configured rule may still allow that name. The command
  refuses a hub too old to accept a temporary hostname.
- **Tailscale** runs `tailscale serve`: only devices in your tailnet reach it,
  with HTTPS and no third party in the middle. Its first run may ask you to
  enable HTTPS on the tailnet; alc passes its messages through.
- **Cloudflare** runs a quick tunnel: reachable from anywhere, including
  cellular, with a new random hostname each run. Cloudflare terminates the
  TLS and gives quick tunnels no uptime guarantee; for anything lasting, run
  a named tunnel with Access in front of it and allow its name yourself.
- alc prints the link locally. The tunnel command needs only the local address.
  alc strips token overrides from the tunnel program's environment. The browser
  sends the token through the tunnel, where the service terminating TLS can
  see it. Anyone with the operator link or QR code can type.

`alc remote tunnel` exits 0 when you close it with Ctrl-C. Stopping alc any
other way closes the tunnel too: on `kill`, a stop from a service manager or a
closed session (SIGTERM or SIGHUP), alc asks the tunnel program to stop, kills
it if it is still running 10 seconds later, releases the hostname hold and
exits 0. If the tunnel program ends by itself, alc releases the hostname hold,
reports the failure on stderr and exits 1. A service manager such as systemd
can therefore tell a stop it asked for (0) from a tunnel that died (1), and
restart only the second.

If alc is ended in a way it cannot react to, the tunnel ends with it on Linux
(`kill -9`, a crash) and on Windows (`taskkill /F`, Task Manager). macOS has no
way to arrange that: after `kill -9` on alc there, stop `cloudflared` or
`tailscale serve` yourself.

**Your own Wi-Fi** — nothing to install, but plain HTTP, so the token crosses
the network in clear. Fine at home; use a tunnel on café Wi-Fi. Dictation on
the page also needs HTTPS, so it works through a tunnel and not here.

```sh
alc --share --bind-lan claude
```

Either `--bind-lan` or `bind = "lan"` in `remote.toml` opens a new hub to the
network. A running hub keeps its original bind. If it is on loopback,
`--bind-lan` reports that the flag did not apply.

**QR codes** — whenever alc prints a link another device can open (a LAN
address or a tunnel's name) to a terminal, it draws it underneath as a QR
code, about 43 columns wide. A loopback link gets no code: it says a phone
cannot open it and lists the ways to get one that can. A narrower terminal is
told the width it needs, a console that cannot draw colour gets no code, and
piped output stays exactly the plain text it always was.

```sh
alc remote qr        # the running hub's links, with a code for each reachable one
```

**By hand** — the tunnel is still yours to run if you prefer. Use the port
from the intended owner's page URL rather than assuming 8787.
`alc remote allow-host` saves the name and asks running hubs to accept it
without ending their sessions. Older or unreachable hubs pick up the name
when they next start.

```sh
alc remote allow-host box.tail1a2b.ts.net && tailscale serve 8787
alc remote allow-host '*.trycloudflare.com' && cloudflared tunnel --url http://127.0.0.1:8787
```

**On the phone** — on a narrow or touch screen the page adds three large
buttons above the composer: **Confirm** (Enter), **Cancel** (Esc) and
**Interrupt** (Ctrl-C). They are plain key presses, whatever the agent, and a
double tap counts once — a second Enter would answer the next prompt unread,
and a second Ctrl-C quits Claude Code; press again after a moment to mean it.
A desktop never shows the row, and a view-only link never gets it. Where the
browser has speech recognition, a microphone beside **Send** dictates into the
composer for you to read before sending. It uses the browser's own speech
service, which may send the audio to the browser's vendor, and it needs an
HTTPS page: over the plain-HTTP LAN link it explains that instead.

alc answers only to names you allowed: it checks the `Host` header against a
list and allows an `Origin` whose host is on the same list. An attacker's page
can point `evil.com` at `127.0.0.1` and have your own browser drive your agent,
and the name the browser thinks it is talking to is the part it cannot forge.

```sh
alc remote allow-host box.tail1a2b.ts.net   # exact
alc remote allow-host '*.trycloudflare.com' # any subdomain
alc remote status                           # saved host rules
```

## Finding the link again

The link scrolls away as soon as the agent draws its interface.

```sh
alc remote url        # links for the hubs alc finds
alc remote qr         # the same, with a QR code for each link a phone can reach
alc sessions          # all owners, their links, then their sessions; or `alc ls`
```

```text
page  http://192.168.1.42:8787/#k=…
      https://box.tail1a2b.ts.net/#k=…

claude-7QK2M9XB4T      claude   running   ask        ~/src/all-code
codex-68B8XMJ6F5       codex    running   plan       ~/src/api
```

These links grant operator access. Use `--runtime <id|legacy>` to select one
owner. Otherwise `remote url` and `remote qr` list all discoverable hubs.
Wildcard rules have no single link to print. If a running hub's page token
cannot be read, `remote url` and `remote qr` warn on stderr with the
`alc --runtime <id|legacy> remote token --rotate` command for that runtime, and
exit non-zero when no link could be printed.

### Replacing a link

If a link leaks, close the tunnel and run `alc remote token --rotate` for
each affected runtime. The command targets only the current runtime unless
you specify one from `alc sessions`, for example
`alc --runtime legacy remote token --rotate`.

- **Exit 0.** A running hub immediately rejects the old control, operator and
  viewer tokens and disconnects open page WebSockets. Sessions and other
  runtimes keep running. Get new links with `alc remote url` or `alc remote qr`.
  With no hub running, alc replaces all three stored tokens.
- **Old or unreachable hub.** If alc can only replace the two page token
  files, it warns and exits 1. **Old links stay valid until the hub restarts.**
  The new links won't work yet. alc keeps the control token so you can stop
  that hub. Once its sessions finish, stop it and rotate again with that
  runtime's executable before restarting.
- **Write failure.** alc restores the previous files and exits 1. If that
  also fails, the error names the tokens that didn't rotate. A hub handling
  the rotation adopts the new page tokens, drops page connections and disables
  any unchanged viewer token. Fix the file error and rotate again before restarting.

If a running hub doesn't confirm rotation, treat the old tokens as valid.
`ALC_REMOTE_CTL`, `ALC_REMOTE_OPERATOR` and `ALC_REMOTE_VIEWER` override the
files and prevent rotation. Replace exposed overrides separately and restart
the hub. To switch to files, stop the hub with its current credentials, unset
the overrides for both the CLI and the hub, then rotate before restarting.

The old control token no longer works for new requests after a successful
rotation. **An attached terminal relay keeps working.** Stop the affected hub
to cut it off. With live sessions, `alc --runtime <id|legacy> hub stop --drain`
also ends those sessions. See the [security overview](./security.md).

## Sharing by default

```sh
alc remote auto-share on     # `alc claude` now behaves like `alc --share claude`
alc --no-share claude        # opt one launch out
```

It is also on the **Sharing & remote** screen of `alc config`. A scripted run —
one with redirected input or output — never shares whatever this is set to, so
a standing preference cannot make a cron job start failing. An explicit
`--share` there still fails loudly.

## What the link grants

A page that types into a coding agent is remote code execution on your machine.

- **Treat the link like a password.** The `#k=…` fragment stays out of the
  initial HTTP request. The page then sends the token in an HTTP Bearer
  header or the first WebSocket message. An operator can type. A viewer
  has read-only access.
- The hub checks `Host` and any `Origin` against the same allowlist.
  WebSocket upgrades require `Origin`. Exact entries include the port
  when specified. Wildcards match subdomains on any port.
- **A shared session is screen sharing.** alc masks the API keys it put into
  the environment, in every view including your own terminal (under `--mux`,
  every view but your own terminal; see below). It recognises a key the agent
  printed in one piece, however the screen wraps it; one the agent itself
  splits up - a full-screen agent laying it out across rows - is not
  recognised. Anything else the agent prints, a viewer sees.
- **The file panel stays in the session's folder.** A link that can type can
  read files under the folder the agent started in — paths that climb out of it
  or symlinks that point out of it are refused, `.git` is not listed, files are
  capped at 512 KB, and the API keys alc injected are masked there too. A
  view-only link gets no files at all.
- **Mods are trusted code.** A mod runs in the page with the page's link, not
  in a sandbox — read one before you turn it on. The page runs only the exact
  bytes of each enabled `mod.js`: the hub hashes them into the
  content-security policy when it serves the page. A view-only link runs the
  same mods but cannot save or type through them, and downloads them too, so
  never put a secret in one.
- **alc never answers a clipboard read**, so a hostile file an agent prints
  cannot pull what you last copied into the model's context.
- **alc reads no sharing settings from the working repository**, so a checked-in
  file can never turn sharing on.

## Permission modes

The nineteen agents disagree about what a permission mode is, what the modes are
called, and whether one can change after launch. The page renders what the
agent in front of it can actually do: a dropdown where a mode can be set
outright, the current mode as a chip with a **Cycle** button where it can
only be cycled (tap the chip for the order the cycle goes in), and a mode
chip with no control where it is fixed at launch or the agent has no such
concept, with the reason beside it. It shows alc's rung
and the agent's own word for it, because a shared label misleads — `auto` is
the most permissive setting Goose has and a mid-tier one for Claude Code.

| Agent | Flag alc passes | Changing it mid-session |
| --- | --- | --- |
| claude | `--permission-mode plan\|manual\|acceptEdits\|auto\|bypassPermissions` | Shift+Tab cycling only, so the page offers "cycle" |
| codex | `-s read-only\|workspace-write\|danger-full-access` and `-a on-request\|never` | `/permissions` opens Codex's own picker |
| opencode | `default_agent` plan\|build (inline config), `--auto` | Tab toggles build ↔ plan |
| goose | `GOOSE_MODE=chat\|approve\|smart_approve\|auto` | `/mode <name>` |
| qwen | `--approval-mode plan\|default\|auto-edit\|auto\|yolo` | `/approval-mode <name>` |
| kimi | `--plan`, `--yolo` (Ask when needed), `--auto` (Never ask) | relaunch only |
| copilot | `--mode plan\|interactive`, `--allow-all-tools` | `/permissions` opens its picker |
| pi | — | not supported: Pi has no permission modes or sandbox, by design |
| agy | `--mode plan`, `--mode accept-edits`, `--sandbox --dangerously-skip-permissions`, `--dangerously-skip-permissions` | relaunch only |
| kilo | `default_agent` plan\|code (inline config), `--auto` | relaunch only |
| aider | — | not supported: Aider has no permission modes alc can map with confidence |
| gemini | `--approval-mode plan\|default\|auto_edit\|yolo` | relaunch only |
| crush | `--normal` (ask), `-y`/`--yolo` (auto), `--sysadmin` (full) | restart only |
| openhands | default (ask), `--llm-approve` (auto), `--always-approve` / `--yolo` (full) | restart only |
| vibe | `--approval-policy` with `ask` (ask), `accept-edits` (auto-edit), `smart-approve` (auto) or `auto-approve` (full) | restart only |
| cline | `--plan` (plan), `--auto-approve false` (ask), `--auto-approve true` (full) | restart only |
| hermes | `ask` (no flag), `--yolo` (full) | restart only |
| grok | `--permission-mode` with `plan`, `default`, `acceptEdits`, `auto` or `bypassPermissions` (full) | restart only, unverified |
| junie | — | No permission modes were tested. alc leaves them to Junie. |

[Grok Build](./agents.md#grok-build) keeps its own settings unless you choose
a mode. `bypassPermissions` is an escalation. If you pass `--permission-mode`,
`--always-approve` (also called `--yolo` in Grok's manual) or `--no-plan`,
alc adds no permission flag and leaves the mode unset on the page.
Live remote control was not tested.

[Hermes Agent](./agents.md#hermes-agent) gets no extra argument for `ask`.
For full access alc puts `--yolo` first. This is an escalation. If you supply
`--yolo` yourself, alc adds nothing and leaves the mode unset on the page.
Live remote control was not tested.

[Cline CLI](./agents.md#cline-cli) approves all actions by default, including
in a shared session. Request `--permission ask` to start with auto-approval
off. alc adds the requested flag after `--data-dir <dir>`. If you supply
`-p`/`--plan`, `--act`, `-y`/`--yolo` or `--auto-approve`, alc adds no flag
and leaves the mode unset on the page. Full approval is an escalation.
Mode changes require a restart. Live remote control was not tested.

[Mistral Vibe](./agents.md#mistral-vibe) uses your `default_approval_policy`
unless you select a policy. alc passes `--approval-policy` only for an explicit
`--permission`. With `smart-approve` a classifier still checks for risky
actions. Only `auto-approve` counts as an escalation. If you supply
`--approval-policy`, `--auto-approve`, `--smart-approve` or `--agent`, alc adds
no flag and leaves the mode unset on the page. `--agent <policy>` can also
select a policy. Changes require a restart. Live remote control was not tested.

[OpenHands CLI](./agents.md#openhands-cli) asks before each action by default.
There is no flag to force this, so `--permission ask` adds nothing.
`--llm-approve` asks only when the model rates an action high risk.
`--always-approve`, `--yolo` and `--headless` approve everything. Headless mode
requires `-t` or `-f`. If you supply any of these four flags, alc leaves the
mode unset on the page and adds no permission flag. Remote changes require
a restart. Live remote control was not tested.

For interactive [Crush](./agents.md#crush), alc adds a flag only with an explicit
`--permission` and leaves your own mode flags alone. In [Crush 1.1.0](https://github.com/charmbracelet/crush/blob/v1.1.0/internal/cmd/root.go),
`--yolo` skips prompts but keeps the dangerous-command blocklist. `--sysadmin`
(`-yy`) also disables that list. The non-interactive [`crush run`](https://github.com/charmbracelet/crush/blob/v1.1.0/internal/cmd/run.go)
auto-approves tool requests, so alc leaves its mode unset on the page.

alc injects a permission flag only for agents it has confirmed against a real
`--help`; for the rest it changes nothing unless you ask with `--permission`.
agy is confirmed, but its own default already asks, so its `ask` rung adds no
flag: a shared agy with no `--permission` starts exactly as a bare `agy` would.
A shared `--dry-run` prints the flag a real share would add, on every agent.
Each card says how much alc knows about the mode it shows. A mode the agent's
own status line names is the current one, shown plain. A mode alc only passed
at launch is shown with an **at launch** flag (`alc sessions --json` gives
it as `"confidence": "launched"`): it is what the agent started in, and for most agents nothing
on screen says whether it is still so - Shift+Tab or a `/mode` command typed
in a terminal, which under `--mux` never passes through alc, changes it
unseen. A `?` marks a guess. As soon as the status line names a mode, the chip
shows that one, and an open page redraws it at once. When a mode name the
status line showed disappears - Claude Code shows none at all in its default
mode, so this is what cycling back to `ask` looks like - the chip keeps the
last mode it saw with a `?` rather than go on stating it. The same goes for
the model: when Claude Code or Codex says on screen that `/model` switched it,
the page's header and the session list show the new model without a reload.

`max_permission` in `remote.toml` sets the ceiling for the page's permission
control. The hub reads it at startup. An omitted value defaults to `auto-edit`.
An invalid name selects **`plan`**, the strictest rung. `alc remote status`,
`alc remote --dry-run` and `alc doctor` show the invalid value and the fallback.
Doctor reports an issue and exits 1. Restart the hub to apply a change.

Each request for a mode above the ceiling or marked as an escalation
requires a ticket.

```text
$ alc confirm 7QK2M9XB4T
granted: auto for qwen-68B8XMJ6F5
the page can apply it once, within the next minute.
```

Run `alc confirm` in the session's runtime within five minutes. It checks
that standard input is a terminal. A pseudo-terminal qualifies. The page
then has one minute to use the grant once for that exact session and rung.
Only one concurrent attempt can succeed.

Older hubs issue tickets that specify only a rung. The CLI warns when you
confirm one. Upgrade and restart the hub to bind grants to sessions and
prevent double use. Updated hubs reject grants without a session.

**The ceiling applies only to the page's mode control.** An operator can
still type directly, cycle modes or use the agent's own picker. Give a
viewer link to anyone who should only watch.

## Sessions and the hub

Shared sessions belong to a **hub** in their runtime generation. A hub starts
when that generation first shares a session, which lets the session outlive the
terminal it started in. Each owner serves its own page; `alc sessions` aggregates
legacy and generation owners and prints each page URL.

```sh
alc --share claude            # starts this generation's hub if needed
# ctrl-\ then d              # detach; the session keeps running
alc sessions                 # all owners and their sessions
alc attach 7QK2              # back on it, from any terminal
alc kill 7QK2                # stop one at its actual owner
alc rename 7QK2 review       # rename its card at its owner
alc hub status
alc --runtime legacy hub stop --drain # explicitly end that owner's sessions
alc hub stop --all           # stop every owner and all of their sessions (-a)
```

Ids look like `claude-7QK2M9XB4T`; any unambiguous prefix or the tail alone
works, case-insensitively. `attach`, `kill`, and `rename` locate the actual owner
across namespaces. A prefix matching several owners is refused; use a full ID
or global `--runtime <id|legacy>` to target an owner.

Many agents clear the screen as they start, and the link goes with it. `alc
remote url` prints it again at any time, `alc remote qr` adds a code for a
phone, and detaching prints it too:

```text
detached; the session is still running.
  back  `alc attach claude-7QK2M9XB4T`
  page  http://127.0.0.1:8787/#k=…
```

Detaching also switches off the mouse, focus and keyboard modes the agent had
switched on, so the shell gets the terminal back as it was. `alc attach` scrolls
what the terminal shows into its scrollback, then draws the session's screen. A
terminal that falls behind, as one on a slow connection can, skips to the
session's current screen.

New runtime files live under `<config>/run/g/<shortid>`; legacy keeps
`<config>/run`. Configuration, credentials, usage records, and `remote.toml`
sharing policy remain shared. Existing listeners keep their bound address/port;
new generations can choose an available port, so use the link for the intended
owner rather than assuming every page uses 8787. Updates do not restart or drain
old hubs. With several owners running, `hub stop` and `bridge stop` require an
explicit runtime target, or `--all` (`-a`), which stops every owner and ends
all of their sessions. `hub stop` refuses live sessions unless `--drain`;
a drain ends those sessions, and a bridge stop can interrupt in-flight requests.
Neither stop is a zero-downtime operation or an update prerequisite.

Shared agents inherit the launching shell's working directory and environment.
alc strips `ALC_REMOTE_CTL`, `ALC_REMOTE_OPERATOR` and `ALC_REMOTE_VIEWER` from
the environment of shared agents (including `--mux`) and tunnel programs.

If a hub is killed, agents can remain detached. Its replacement takes the
owner lock and cleans up only its own namespace. It leaves other generations'
sessions alone.

The hub logs failed session starts and the timing of `--mux` startup steps
in `hub.log` in the runtime's private run directory. At 512 KiB the next
write rolls it over to `hub.log.1`. See [troubleshooting](./troubleshooting.md).
If the hub won't start, run `alc hub start --foreground` to see its errors.

## Who owns the size

Whoever acted on a session's size last holds it — the page, by fitting it, or
your terminal, by being resized. A plain session starts at the size of the
terminal you launched from, so the page does not resize the agent until you ask:
it draws the real grid as large as it fits, centred, with black where the ratio
does not match, and follows your terminal as it is resized.

On a screen 900px or wider with a session open, the **Hide sessions** button
beside Back folds the session list away so the terminal gets the page's full
width, and **Show sessions** brings it back. A session the page holds the size
of — a `--mux` one (below) by default — actually gets the extra columns; any
other is drawn larger. The browser remembers the choice. There is no keyboard shortcut for
it on purpose: every key belongs to the terminal, and `ctrl-b` is pairmux's
prefix. A phone already shows one pane at a time, so nothing changes there.

When that grid has to shrink to fit — a 120-column terminal on a phone, or a
narrow space beside the file panel — the page says so above the terminal and
offers two ways out: **Fit to this page**, which lets this page resize the
session (the button beside the file panel's does the same, and *Plain sessions*
in Settings or the Studio makes it the default), or the command
`alc share --mux <agent>`, to copy. A fitted session goes back to its
terminal's size as soon as that terminal is resized, or when the page lets go
(**Give the size back**) or closes. Hide the note with its ×.

![A plain session on a phone, with the note that offers --mux](/img/remote/size-note.png)

`--mux` is for when the page is the side you will actually use. It runs the
agent inside [pairmux](https://pairmux.treeleaves30760.com), a terminal
multiplexer, so your terminal and the hub each attach as their own client — and
this time the page takes the agent's size as it opens. Resize your
terminal, or `alc attach` one, and it takes the size back; the page then shows
the grid framed and offers **Fit to this page** to take it again. Closing the
page leaves the size where it is. With two pages open, the last to take the size
holds it.

```sh
alc --share --mux --codex claude    # or -t
```

`--tmux` is the old name of `--mux` and still works.

| | Without `--mux` | With `--mux` |
| --- | --- | --- |
| Size | Your terminal's until the page fits it | The page's until your terminal is resized |
| Detach | `ctrl-\` then `d` | `ctrl-b` then `d` (`ctrl-b ctrl-b` sends a literal `ctrl-b`) |
| Your terminal's view | Mirrored through the hub, keys masked | A direct pairmux client, unmasked |

That last row matters: with `--mux` your terminal shows what the agent
actually printed, including a key it echoes. The browser still sees those
masked: the hub is sent the agent's output exactly as the agent wrote it, from
its very first byte, and never a redrawn copy of the screen - not as the
session starts, not when it is resized - so a key is masked as it would be
without `--mux`. On Windows the console (ConPTY) redraws the agent's output
before pairmux sees it, so there a long key can arrive split across rows and
reach the page unmasked.

As without `--mux`, the page keeps scrollback for an agent that draws on the
normal screen, and after a resize the page shows what the agent repaints at the
new size, rather than a copy pairmux redrew.

Needs pairmux 1.10.0 or newer and applies only to a shared session. Install it
with `uv tool install pairmux` (on macOS also
`brew install --cask treeleaves30760/pairmux/pairmux`), or with the installer
at [pairmux.treeleaves30760.com](https://pairmux.treeleaves30760.com); the alc
installer offers to set it up (see
[installation and opt-outs](./getting-started.md#optional-pairmux-setup)). alc
uses the `pairmux` on PATH, or the binary `ALC_PAIRMUX` names. The pairmux row
of `alc doctor` says what it found, and `alc --dry-run --share --mux <agent>`
prints a `mux:` line saying whether it would work.

alc starts a private pairmux server per session — its own socket and
directories under alc's run directory, the built-in backend, none of your
pairmux configuration — so your own pairmux is never touched and the session
does not appear in your `pairmux ls`. The hub holds the client that feeds the
browser (`pairmux attach --stream`, which is sent the agent's output rather
than redrawn copies of the screen), and it is the only client that sets the
agent's terminal size; the agent's output waits for it to attach
(`pairmux new --hold-output`), so nothing the agent prints first is lost. Your
terminal attaches as a second client that never sets the size
(`pairmux attach --ignore-size`), and cannot start the agent's output early.
The agent gets the same working folder and environment as in a plain `--share`
session. Its environment travels over stdin and stays out of the argument
list, files and pairmux's own environment. Starting with 1.12.0, pairmux
can add per-run flags to Claude Code, Codex and agy so the session list can
show when the agent is working, idle or waiting for approval. All the flags
alc passed stay intact. For Claude Code, pairmux adds `--plugin-dir` and
leaves `--settings` pointing to the file its background sessions can read
again later. pairmux writes nothing the agent prints to disk.

Keystrokes from the page go straight to the agent (`pairmux send --hex`), so a
viewer typing `ctrl-b` cannot detach or control anything; your own terminal is
a full client and can. pairmux is a boundary between the browser and the agent,
not between alc and the agent: an agent that can run shell commands could find
the socket in alc's run directory.

The session card's exit status or signal comes from pairmux. `alc kill`, or the
page's stop button, sends the agent a hangup (the card shows `signal hup`), then
stops it by force if it ignores that; a forced stop records no exit status, and
Windows, which has no hangup signal, always stops it that way. On teardown the
session's private pairmux server is stopped - no process, socket or lock file
is left behind - and its pairmux state is removed. If a hub dies with `--mux`
sessions still open, the next hub to start in that runtime removes what is
left of the ones whose agent has ended, and leaves a still-running agent alone.

## What this does not do

- **Approval prompts arrive as terminal text**, not as mobile dialogs. The
  Confirm, Cancel and Interrupt buttons press keys; they do not read the
  prompt, so read it before you press.
- **Every operator link can type at once.** There is no take-control
  arbitration; hand out viewer links for anything you are not driving.
- **Sessions do not survive a reboot**, and alc cannot attach to a session it
  did not start.
- **Permission state is believed, not known, for most agents.** The confidence
  marker on each card says which case you are looking at.
- **Full-screen agents have no browser scrollback.** `codex --no-alt-screen`
  and `opencode --mini` are dramatically better on a phone, and the page says
  so.

## Commands

```sh
alc --share <agent>          # mirror this session
alc --share --mux <agent>    # ...and let the page take the agent's size
alc share <agent> -- <args>  # the unambiguous form
alc share <agent> --name x   # name the card (after `--` it is the agent's own)
alc --no-share <agent>       # never mirror, whatever the settings say

alc remote status
alc remote on | off
alc remote token --rotate    # rotate this runtime's tokens and check the result
alc remote url
alc remote qr                # the link as a QR code, for a link a phone can reach
alc remote tunnel tailscale|cloudflare   # tunnel + link + QR code until Ctrl-C
alc remote auto-share on
alc remote allow-host <host>
alc remote web               # the page's settings, themes and mods folder
alc remote web check         # validate it
alc remote web list          # mods (on/off) and themes
alc remote web catalog       # official mods, layouts, themes and templates
alc remote web add <id>      # install an official one
alc remote web new <id> --template widget        # start a mod from a template
alc remote web layout [list | apply <id> [--enable-mods] | reset | remove <id>]
alc remote web install <owner/repo|url|folder>   # mods arrive off
alc remote web enable|disable|remove <id>

alc --share --permission plan <agent>
alc confirm <ticket>
```

`--share` is alc's own flag, so it comes before the agent's arguments; put it
after and alc says so rather than passing it on.

## Settings

`remote.toml` lives beside `config.toml`. `alc remote status` prints the path.
An explicit `--config-dir` works even when the default directory cannot be resolved.
It is a separate file because `config.toml` refuses keys it does not recognise.

| Key | Default | What it does |
| --- | --- | --- |
| `enabled` | `true` | `alc remote off` blocks new shares and tunnels. Existing sessions and links keep working. |
| `auto_share` | `false` | Share every session without `--share`. |
| `bind` | `"loopback"` | `loopback` or `lan`. |
| `port` | `8787` | `0` picks an ephemeral port; a busy one falls back. |
| `allowed_hosts` | `[]` | Names to answer to besides this machine's own. |
| `max_permission` | `"auto-edit"` | Ceiling for the page's permission control. Invalid names use `plan`. |
| `scrollback_bytes` | `1048576` | How far back a reconnecting viewer is caught up. |
| `max_connections` | `64` | Connections served at once. The pages' session-list sockets are counted apart, against a limit of the same size. |

The page's own look and mods live apart from `remote.toml`, in `web/` beside
it — see [Settings and themes](#settings-and-themes) and [Mods](#mods).

## Permission rungs

alc has five rungs, loosest last: `plan` (reads and plans, writes nothing), `ask`
(asks before anything that changes the world), `auto-edit` (edits files without
asking, still asks for commands), `auto` (acts inside whatever sandbox the agent
has), and `full` (no gate). `--permission <rung>` sets where a session starts.

A shared session with no `--permission` starts at **ask** on the six agents
whose flags alc verified against the real program — Claude Code, Codex,
OpenCode, Kilo CLI, and agy and Kimi Code CLI, whose own default already asks,
so alc adds no flag to them — so a link opened on a phone is not looking at an
autonomous agent there. Pi, Copilot CLI, Goose, Qwen Code, Aider, Gemini CLI, Crush, OpenHands CLI, Mistral Vibe, Cline CLI, Hermes Agent, Grok Build and Junie CLI launch exactly
as they would on their own, because
guessing an unverified flag name into argv produces a session that will not
start rather than a tightened one; name the rung with `--permission` to have alc
pass the documented flag anyway, except on Pi, Aider and Junie CLI. alc has no mapped
modes for these three agents. The page can request a change while the session runs. Set the ceiling
for changes without confirmation (default `auto-edit`) on the
**Sharing & remote** screen of `alc config`.

See [Permission modes](#permission-modes) for confirmation deadlines and the
limits of the ceiling.

For each agent alc records whether it verified the flags against a real
`--help`, whether the mode can be changed mid-session at all (Kimi, agy, Kilo, Gemini CLI, Crush, OpenHands CLI, Mistral Vibe, Cline CLI, Hermes Agent and Grok Build are
relaunch-only; Pi and Aider have no mapped permission modes and no sandbox), and whether the
current mode was set at launch, read back off the screen, or merely assumed. The
page shows the agent's own word beside alc's rung — `auto-edit · Accept edits`.
A shared `alc --codex claude` runs on the same background bridge as an unshared
one.

## More on the threat model

- The browser's HTTP plane and the channel that creates processes are different
  sockets with different credentials — on Unix the control channel is a `0600`
  unix socket in a `0700` directory, so a browser token cannot reach session
  creation.
- alc requires an `Origin` on the WebSocket upgrade. That, with the `Host`
  check, is what stops a page at some other origin from driving your agent
  through your browser.
- `--share` needs a real terminal on both ends and refuses when input or output
  is redirected, so a scripted `alc claude -p … > out.txt` keeps behaving
  exactly as it does without sharing.

## More on the page and pairmux

The button at the right end of the header opens the read-only file panel on the
session's folder: walk its folders, and pick a file to read it beside the
terminal; picking another swaps it, and the open file reloads while it changes.

A shared session without `--mux` is one terminal with two viewers, and a
terminal has one size: it starts as the size of the terminal you launched from,
which is still sitting there drawing at it, so the page leaves it alone until
you fit it.

With `--mux`, while the page holds the size a narrower or shorter terminal
shows the top-left corner of the screen, clipped, and a larger one shows it
padded. There is no panning: to see everything, resize the terminal, which takes
the size back. A phone going to sleep leaves the size where it is; with no
browser attached it stays where it launched. pairmux owns the keyboard too:
`ctrl-b` then `d` detaches, `ctrl-b ctrl-b` sends a literal `ctrl-b`, and there
is no command prompt. `alc doctor` says which pairmux you have, and `--mux` only
applies to a shared session — it says so if you pass it without one.
