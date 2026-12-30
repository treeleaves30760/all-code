---
id: getting-started
title: Getting started
sidebar_label: Getting started
sidebar_position: 2
description: Install alc, run Claude Code on your Codex login, point any agent but agy at another provider, forward arguments, preview a launch, and update.
keywords:
  - alc install
  - alc update
  - launch claude code
  - switch llm provider
---

# Getting started

Install, log in to Codex once, launch. Everything else on this page is optional.

## Install

### Windows PowerShell

```powershell
irm https://raw.githubusercontent.com/treeleaves30760/all-code/main/install.ps1 | iex
```

### macOS

```sh
curl -fsSL https://raw.githubusercontent.com/treeleaves30760/all-code/main/install.sh | sh
```

### Linux / WSL

```sh
curl -fsSL https://raw.githubusercontent.com/treeleaves30760/all-code/main/install.sh | sh
```

The installer puts `alc` in `~/.local/bin` (Windows: `%USERPROFILE%\.local\bin`)
and adds that directory to your user PATH when it can; when it cannot, it
prints the directory to add. On macOS/Linux, restart the terminal or source the
profile it names; PowerShell updates both User PATH and the current session.
`ALC_INSTALL_DIR` chooses another directory: custom directories are not added
to PATH on macOS/Linux, but are added on Windows. Windows PowerShell 5.1 and
PowerShell 7 are supported, including 32-bit PowerShell on 64-bit Windows.

The installer verifies the payload and runs alc's internal install transaction.
`alc` stays a full-binary stable entry point; adjacent `.alc/active.json` selects
`.alc/generations/<digest>/alc` (`alc.exe` on Windows). After initial migration,
future activation changes the manifest, not a locked Windows front (which the
active generation later moves aside and replaces with its own copy; see
[Update](#update)). Keep the adjacent `.alc` directory with the entry point.

### Optional pairmux setup

After alc is downloaded, SHA-256 verified, and installed, the installer checks
`pairmux version` for **1.10.0 or newer**. A compatible version is left alone.
Otherwise, if `uv` is on PATH, it runs `uv tool install --upgrade pairmux`; if
not, it prints the commands to run yourself. uv itself is never installed.

**Only `--mux` needs pairmux; ordinary alc and plain `--share` do not.** A
missing uv, a failed install, or an old PATH entry hiding the new version
produce a warning and manual instructions, without failing the alc
installation. The version is checked again rather than assuming the install
worked. If pairmux is still missing, open a new terminal (uv's tool directory
may need `uv tool update-shell` to be on PATH) and check `pairmux version` and
`alc doctor`. Manual setup:

```sh
uv tool install pairmux                                  # or: uv tool upgrade pairmux
brew install --cask treeleaves30760/pairmux/pairmux      # macOS, alternatively
```

or the installer at [pairmux.treeleaves30760.com](https://pairmux.treeleaves30760.com).
To use a pairmux that is not on PATH, set `ALC_PAIRMUX` to the binary.

### Installer opt-outs

`ALC_NO_PAIRMUX_INSTALL=1` skips automatic pairmux setup (the older
`ALC_NO_TMUX_INSTALL=1` is still honoured). Independently,
`ALC_NO_PATH_UPDATE=1` disables **alc's own** PATH edits and session PATH refresh.
Set **both** to avoid dependency-install side effects as well as installer PATH
edits:

```sh
curl -fsSL https://raw.githubusercontent.com/treeleaves30760/all-code/main/install.sh | ALC_NO_PAIRMUX_INSTALL=1 ALC_NO_PATH_UPDATE=1 sh
```

```powershell
$env:ALC_NO_PAIRMUX_INSTALL = '1'
$env:ALC_NO_PATH_UPDATE = '1'
irm https://raw.githubusercontent.com/treeleaves30760/all-code/main/install.ps1 | iex
# Optional: clear these overrides for future installs in this session.
Remove-Item Env:ALC_NO_PAIRMUX_INSTALL, Env:ALC_NO_PATH_UPDATE
```

From source, with Rust 1.88 or newer: `cargo build --release --locked`. The
Codex bridge is part of the binary, so nothing else is needed for the bridge.
Install pairmux separately if you want `--mux` with a source build.

## First run

```sh
codex login
alc --codex claude
```

There is no configuration step. The starter configuration is compiled in, and
`alc --codex claude` reads it in memory. It needs the `auth.json` that
`codex login` writes and `claude` on PATH, and says which one is missing:

```text
error: Codex credentials were not found at ~/.codex/auth.json; run `codex login` and retry
error: 'claude' is not installed or not on PATH; install it from https://code.claude.com/docs/en/setup, then retry `alc claude`
```

Claude Code starts on `gpt-6.3-astra` at `medium` effort — or on whatever your
own `~/.codex/config.toml` names — on the model's real Codex context window,
with every GPT model in its `/model` picker.
[Codex bridge](./codex-to-claude.md) has the models, the effort tiers, and the
other agents on that login. The Antigravity CLI also runs on a login of its
own: `alc agy` ([Antigravity CLI](./agents.md#antigravity-cli-agy)), and
`alc --codex agy` adds the Codex models to it, at your own risk. That Google
login is agy's alone; `alc claude --with-agy` lets Claude Code hand tasks to agy
instead ([Antigravity](./providers.md#antigravity)).

## Other providers

```sh
alc config                 # keys and per-agent defaults
alc claude                 # each agent on its configured default
alc --openrouter codex
alc --deepseek pi
alc --ollama claude
alc --llamacpp claude
alc -p local-vllm opencode
```

`--provider` (`-p`) takes a profile name, or a kind when only one profile of
that kind exists; `--anthropic`, `--openai`, `--openrouter`, `--codex`,
`--ollama`, `--vllm`, `--llamacpp`, `--deepseek`, `--moonshot`, `--zai`,
`--minimax`, `--groq`, `--xai`, `--google`, `--mistral`, `--alibaba`,
`--cerebras`, `--together`, `--fireworks`, `--deepinfra`, `--nvidia`,
`--huggingface`, `--sambanova`, and `--agy` (for `alc agy` only)
are shortcuts. Keys are saved locally or read
from environment variables; the environment wins. See
[Providers](./providers.md) for what each kind speaks and
[Configuration](./configuration.md) for the files.

## Forwarding arguments

Arguments after the agent name go to the agent unchanged, except Claude's
alc-specific `--model`, `--effort`, `--context`, and `--save`:

```sh
alc --codex codex exec "review this repository"
alc --openrouter claude --print "summarize the diff"
alc claude -- --model sonnet      # `--` hands even those names to Claude
```

alc's own flags — `--metrics`, `--runtime`, `--share`, `--no-share`, `--bind-lan`,
`--name`, `--permission`, `--mux`, `-t` — go before the agent name. After it, alc stops
rather than passing them to the agent, unless you put `--` straight after the
agent name, which says you meant the agent's flag:

```text
error: `--share` is alc's own flag but it came after the agent's arguments, where it would be passed to claude instead; put it before the agent name, or put the agent's own flags after `--`, as in `alc claude -- <args>`
```

## Preview and check

```sh
alc --codex --dry-run claude   # the resolved command, secrets redacted; says when a launch would be refused
alc doctor                     # binaries, credentials, compatibility, defaults, bridge, remote state
```

`alc doctor` exits non-zero when it finds an issue and names the fix for each.
On a terminal it opens an interactive view, Summary first; `--plain` prints the
text report ([Interactive views](./usage.md#interactive-views)).
[Troubleshooting](./troubleshooting.md) has the error messages.

## Update

```sh
alc update --check
alc update
alc update --download-only "$HOME/alc-bundle"
alc update --from "$HOME/alc-bundle" --offline
alc update --rollback previous --offline
```

`alc update` selects the release for this OS and CPU, verifies the published
SHA-256 and packaged binary version, publishes an immutable generation, then
atomically activates it. The full-binary stable front reads adjacent
`.alc/active.json` and dispatches new invocations to
`.alc/generations/<digest>/alc[.exe]`. A running generation never follows the
new active selection. Helpers and daemons use hash-pinned executable paths.

On Windows, where starting a process is expensive, the front is kept a copy of
the active generation and `.alc/front.json` records which one; such a front runs
the command itself, as that generation, instead of starting a second process.
After an update or rollback the first command still goes through the old front;
the newly active generation then replaces the front with its own copy, moving a
front that is still running into `.alc/trash`, which later commands empty once
nothing runs from it. If the front cannot be replaced (a scanner holding it, for
example), commands keep working through the second process and the replacement
is retried a day later. A generation older than this behaviour never replaces the
front, so after a rollback to one, commands take two processes again. macOS and
Linux already run one process per command (the front `exec`s the generation);
there the front file is replaced by updates instead (see below), and an ordinary
command never reads or checks it.

Every command checks the selected executable against its SHA-256 digest. The
result is recorded in `.alc/verified.json` against the file's size, write time,
identity and, on Windows, its NTFS change time (which ordinary tools cannot set
back), and later commands trust it until one of those changes or the record is
a day old, when the file is hashed in full again; a process that stays up for
days, such as the hub, follows the same rule. `alc update`, `--rollback`, and
`alc doctor` always hash in full, and `doctor` reports a mismatch as a failing
row with what to do. The record is a guard against damage and careless
rewrites, not against a program that can already write to the install
directory: one that also restores every time stamp is caught by the next full
hash, within a day, rather than by the next command.

:::note
What follows about a damaged install ships in 3.6.0. In 3.5.0 and earlier, a
damaged install stops with `generation executable checksum mismatch`; run the
installer again to repair it. Replacing the front on macOS and Linux ships in
3.11.0; in 3.10.1 and earlier the front there stays the binary the first
installation put there.
:::

On macOS and Linux, an update made by 3.11.0 or a later release (`alc update`,
`--from`, or its installer) replaces the front with a copy of the generation it
activates. The update is made by the installed alc, so updating *to* 3.11.0
with `alc update` does not replace the front yet; the next update does, and so
does running the 3.11.0 installer. The copy is staged in the front's
own folder and renamed over it, so a command already running from the old front
is not disturbed, and then `.alc/front.json` is updated. Only a front that is
still the copy `front.json` records is replaced; a front that does not match is
refused as before (`stable front checksum mismatch`). If the `alc` on your `PATH`
is a symbolic link, the file it points to is the front (the `.alc` folder is
beside it) and is the one replaced; the link stays. If the front cannot be
replaced (a read-only folder, for example), the update still completes and says
in one line that the front was left as it was; the next update tries again. A
rollback leaves the front as it is: it starts whichever generation is active.

If the active generation is damaged (its executable changed, truncated or gone;
its manifest gone, unreadable or disagreeing with the executable), running the
installer again repairs it on every platform. What the `alc` command itself does
depends on its front, the `alc` file on your `PATH`:

- **Windows:** the front is kept a copy of the active generation, so it has this
  behaviour as soon as you have updated to 3.6.0 or later. Other
  commands refuse to start and say to run `alc update` (or the installer); `alc
  update` and `alc doctor` still run, from the front. `alc update --check` reports
  the damage too, and says what `alc update` would then do.
- **macOS and Linux:** the front is replaced by each update made by 3.11.0 or
  later (see above). An install whose front has been replaced that way once, or
  that was first installed with 3.6.0 or later, acts as on Windows. An install
  first made with 3.5.0 or earlier, and damaged before any update made by
  3.11.0 or later, still has the front its first installation put there: it stops
  with the bare error (`generation executable checksum mismatch`) and cannot run
  `alc update` for you; run the installer again, which repairs the install and
  replaces the front.

Installing the same release (or a newer one) replaces a generation that fails its
check with a complete, verified copy: the copy is staged beside it in full, then
the damaged folder is renamed aside and the copy renamed into its place. A newer
release sets the damaged generation aside instead and keeps the generation
before it for `--rollback`. A generation that passes its check is never touched,
and the download is verified exactly as for any update. A process still running
the damaged executable (a hub, a session) is not disturbed; the copy set aside is
removed once nothing runs it, by that update or a later one. An update never
downgrades: if the latest release is older than the damaged one, install that
release with its installer or `alc update --from <its bundle> --offline`.
`--rollback` does not move away from a damaged installation; repair it first.

Existing foreground/background/shared sessions and old hosts are not restarted
or drained. New launches use their generation's hub/bridge. Runtime files are
namespaced under `<config>/run/g/<shortid>`; legacy keeps `<config>/run`.
Real provider configuration, credentials, sharing policy, and the usage ledger
stay shared. Old generations remain available; there is no automatic garbage
collection. Do not delete one that a session or helper still uses.

| Option | What it does |
| --- | --- |
| `--check` | Check online without applying. |
| `--force` | Reinstall the selected release even when its version is current. |
| `--download-only BUNDLE_DIR` | Save a verified bundle without applying, even if the latest version is already installed. |
| `--from BUNDLE_DIR --offline` | Verify and apply the complete local bundle with **no GitHub/network lookup**; check bounded metadata, archive checksum, platform, and packaged binary version before activation. |
| `--rollback previous` or `--rollback <digest>` | Activate a retained generation, without reverting config, credentials, or usage records. `--offline` is allowed. |

Download-only never activates; its destination must be new or empty. Keep each
bundle in its own directory. Bundle/verification failures do not switch the
active generation. Rollback keeps the other generations and does not restart
hosts. Self-update changes only alc: **`alc --codex update` is still alc
self-update, not a Codex CLI update**. No agent, pairmux, or PATH update is performed.
External package updates or shared-auth rotation are outside this guarantee;
older hosts and external Codex do not cooperate with the new alc refresh lock.

### Managing older owners

`alc sessions` aggregates legacy and generation owners, with a browser URL per
owner. `attach`, `kill`, and `rename` find the actual owner across them; ambiguous
ID prefixes are refused. `--runtime <id|legacy>` is a global owner selector:

```sh
alc sessions
alc attach 7QK2
alc --runtime legacy bridge stop
alc --runtime legacy hub stop --drain
```

When multiple owners run, `hub stop` and `bridge stop` require an explicit
runtime target. A bridge stop can interrupt long requests; a hub drain ends
that owner's sessions. Neither is a zero-downtime operation or an update step.
Each owner's page lists only its own sessions, not an aggregate browser view.

### One-time migration from older alc

An old 2.0.0 updater, particularly its Windows exit-time finalizer, cannot be
retroactively fixed by a downloaded 2.0.1 payload. Use a 2.0.1-or-newer installer to
bootstrap the stable front. On Unix that one-time operation can atomically
replace the old front. If Windows has it locked, the new transaction exits with
an error and retains the verified payload for retry; it does not activate, kill
user processes, or schedule a new finalizer. Subsequent manifest activation
does not overwrite the front; on Windows the activated generation replaces it
afterwards by moving it aside, as described under [Update](#update).

Wait for old processes to exit naturally and retry, or set a different
`ALC_INSTALL_DIR` for a side-by-side installation and invoke that path explicitly.
Pending is not complete; do not stop active work merely to satisfy an update.

## Uninstall

After sessions/helpers using retained generations are done, delete `alc` and
its adjacent `.alc` install directory. `alc config path` names the configuration
directory; removing it also deletes locally saved API keys, and cannot be
undone.

## Build from source

Rust 1.88 or newer:

```sh
cargo build --release --locked
```

The Codex bridge is alc's own code (`src/bridge/`), compiled into the binary, so
a source build is a complete one — `alc --codex <agent>` works with nothing else
installed. Release archives ship one binary, `alc`, for the same reason, with the
license notices (`LICENSE`, `THIRD_PARTY.md`, `THIRD_PARTY_LICENSES/`) beside it.

Useful development checks:

```sh
cargo fmt -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-targets
```

## Command reference

| Command | What it does |
| --- | --- |
| `alc claude`, `codex`, `opencode`, `pi`, `copilot`, `goose`, `qwen`, `kimi`, `agy`, `kilo`, `aider`, `gemini`, `crush`, `openhands`, `vibe`, `cline`, `hermes`, `grok`, `junie` | Launch that agent on its configured provider |
| `alc config` | The configuration TUI; also `init`, `show`, `path`, `upsert`, `key`, `set-default`, `remove` ([Configuration](./configuration.md)) |
| `alc doctor` | Binaries, credentials, compatibility, defaults, bridge and remote state; interactive on a terminal, `--plain` ([What `alc doctor` checks](./troubleshooting.md#what-alc-doctor-checks)) |
| `alc models` | The GPT models the Codex bridge offers, or with `--agy` the Antigravity CLI's; `--refresh`, `--json` |
| `alc mcp agy` | A stdio MCP server whose one tool hands a task to `agy --print` ([Handing tasks to agy](./providers.md#handing-tasks-to-agy)); `alc claude --with-agy` wires it into Claude Code |
| `alc usage [weekly\|monthly\|yearly]` | Accounts/quota, the compatibility ledger, and daily token/cost statistics; a tabbed dashboard on a terminal; `--timezone`, `--chart[=PATH]`, `--wrapped[=PATH]`, `--daily`, `--monthly`, `--details`, `--offline`, `--pricing-file`, `--no-tui` (`-nt`), `--json` ([Usage](./usage.md)) |
| `alc tps` | Client-observed TTFT and estimated/E2E tokens per second; a dashboard on a terminal; latest 20 timed requests by default (200 in the dashboard), `--include-unmeasured`, `--limit`, `--no-tui` (`-nt`), `--json` |
| `alc update` | Verify and activate an immutable alc generation; `--check`, `--force`, `--download-only`, `--from ... --offline`, `--rollback` ([Update](#update)) |
| `alc share <agent>` | Launch with the session mirrored to a browser page ([Remote control](./remote-control.md)) |
| `alc sessions` | Shared sessions across generations and legacy, with each owner's page link |
| `alc attach <id>` | Put this terminal back on a shared session |
| `alc rename <id> <name>` | Rename a session's card on the page |
| `alc kill <id>` | Stop a shared session |
| `alc hub` | `status`, `start`, `stop --drain`, `stop -a`/`--all` (every owner and its sessions); otherwise multiple owners require `--runtime <id\|legacy>` to stop |
| `alc bridge` | Durable Claude Codex/metrics host; `status`, `stop`; multiple owners require `--runtime <id\|legacy>` to stop ([Background sessions](./background-sessions.md)) |
| `alc remote` | `status`, `url`, `on`/`off`, `auto-share`, `allow-host`, `token --rotate`, `web` |
| `alc confirm <ticket>` | Approve a permission change a shared session asked for |

`alc <command> --help` has the flags for each.

Besides `--model`, `--effort`, `--context` and `--save`, `--with-agy` is also
Claude's alc-specific flag that is not forwarded. A `--settings` you pass to
Claude Code is merged into alc's, yours winning, because Claude Code reads only
one. Other forwarding examples:

```sh
alc --ollama opencode run "fix the failing test"
alc --codex claude -- -p "fix the flaky test"
alc --codex claude -- --bg --name nightly "run the slow suite"
```

The `--` goes straight after the agent's name, before all of its flags; later
in the line it reaches the agent as an argument of its own.

`claude -p "a prompt"` therefore becomes `alc claude -- -p "a prompt"`: without
the `--`, `-p` chooses alc's provider. Vibe, Junie, Cline, Hermes and Grok are
the exceptions. After their names, `-p` goes to the agent.

`alc --codex --dry-run claude` prints the resolved agent and provider, the
command with secrets redacted, a line for the built-in adapter when the launch
uses one, and every file it would write. With `--share` the command carries the
permission flag a real share would add, on every agent, and a mistyped
`--permission` fails the dry run as it would the launch. A dry run starts no
listener and writes nothing, including with `--metrics`.
