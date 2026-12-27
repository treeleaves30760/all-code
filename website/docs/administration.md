---
id: administration
title: Deploying alc in an organisation
sidebar_label: Administration
sidebar_position: 8
description: Pin an alc release, prepare an offline bundle, configure proxies and per-user state, and collect diagnostics.
---

# Deploying alc in an organisation

Choose a [target and agent versions](./compatibility.md) for each machine.
Keep the executable and its adjacent `.alc` directory together. Give each
user a separate configuration directory and agent logins. Review the
[security overview](./security.md) before enabling shared sessions.

## Install and pin a release

| Channel | How to deploy |
| --- | --- |
| Installer | Use `install.sh` on macOS or Linux (including WSL), `install.ps1` on Windows. The scripts fetch the latest GitHub release unless you specify a version. |
| Release archive | Get the matching tar.gz or zip and `checksums.txt` from the [same release](https://github.com/treeleaves30760/all-code/releases). Verify the archive's SHA-256 against an approved digest before extracting `alc` or `alc.exe`. From 3.9.1, `gh attestation verify ARCHIVE --repo treeleaves30760/all-code` also checks that a workflow in this repository built it ([stricter checks](./security.md#updates-and-release-provenance)). Keep the licence notices with your distribution. |
| Source | Check out the reviewed tag and use `cargo build --release --locked` with Rust 1.88 or newer. The result is `target/release/alc` (`alc.exe` on Windows). The bridge is built in. |

For a managed install, take the script from the approved tag as well as
pinning the download. Inspect it before running it. These examples assume
you have saved [install.sh](https://github.com/treeleaves30760/all-code/blob/v3.23.12/install.sh)
or [install.ps1](https://github.com/treeleaves30760/all-code/blob/v3.23.12/install.ps1)
locally and manage PATH and pairmux yourself.

```sh
ALC_VERSION=v3.23.12 ALC_NO_PATH_UPDATE=1 ALC_NO_PAIRMUX_INSTALL=1 sh ./install.sh
```

```powershell
$env:ALC_VERSION = 'v3.23.12'
$env:ALC_NO_PATH_UPDATE = '1'
$env:ALC_NO_PAIRMUX_INSTALL = '1'
.\install.ps1
```

The PowerShell variables last for the session. Both scripts verify the
archive checksum and check the binary's version before installing it. They
also remove a legacy `claude-codex` helper in the destination. A version pin
applies **only to the installer**. A subsequent `alc update` asks for the
latest release. To hold a version, manage writes to the installation and
distribute only approved bundles. Use a separate directory to install an
older release alongside a newer one.

| Platform | Default directory | If missing from PATH |
| --- | --- | --- |
| macOS and Linux | `~/.local/bin` | For the default install only, the script can append a PATH line to `.zshrc`, `.bashrc` or `.profile`. Open a new terminal. |
| Windows | `%USERPROFILE%\.local\bin` | PowerShell can update the user and session PATH, including for a custom directory. |

### Pairmux is a separate install

Unless opted out, both installers check the first `pairmux` on PATH and
leave a compatible one alone. Otherwise, when `uv` is available they run
`uv tool install --upgrade pairmux` against its configured package index
(PyPI by default). This is a separate, unpinned download. If uv is missing
or setup fails, alc stays installed and the script warns. It doesn't install
uv or the agent CLIs. Set `ALC_NO_PAIRMUX_INSTALL=1` to supply an approved
pairmux yourself. `ALC_NO_PATH_UPDATE=1` alone still allows that download.

Plain sharing works without pairmux. `--share --mux` uses a private
built-in pairmux server per session, with `--no-log` and its own
`XDG_CONFIG_HOME`. **Your normal pairmux approval policy does not apply to
that launch.** Enforce the required controls in the agent and OS as well.

## Offline installation and updates

1. On a connected machine running the target OS and CPU architecture, use
   an existing alc to prepare a new or empty directory. Repeat per platform.

   ```sh
   alc update --download-only "$HOME/alc-bundle"
   ```

2. Check the version before approving the bundle. This fetches the latest
   release even if already installed and leaves the installation alone.
   Transfer the **whole directory** through a trusted channel. It contains
   the platform archive, `checksums.txt`, `release.json` and `bundle.json`.
   Protect all four together. The files carry no independent signature.

3. On an existing installation, run the entry point on the destination
   with the copied directory. `--from` verifies the platform, metadata,
   checksums, binary digest and version locally. It makes no GitHub request.

   ```sh
   alc update --from "$HOME/alc-bundle" --offline
   alc --version
   ```

4. For a **first install** on an offline machine, supply a trusted bootstrap
   executable separately or extract it from the approved, verified archive.
   Place it under its normal name in the final directory and run it there.
   `--force` lets the same version create the generation layout.

   ```sh
   ./alc update --from "$HOME/alc-bundle" --offline --force
   ```

   ```powershell
   .\alc.exe update --from "$HOME\alc-bundle" --offline --force
   ```

Add the directory to PATH yourself. Provision the agents and optional
pairmux separately. `--offline` here applies to the update. A later agent
launch can still contact its provider.

### Activation and rollback

`alc update --check` checks online. `alc update` verifies and stages a
generation in `.alc/generations/<digest>/`, then `.alc/active.json` selects it.
Existing sessions, hubs and bridges can keep running the old generation.
An update won't downgrade, even with `--force`. To return to a retained,
healthy generation, use `alc update --rollback previous --offline` or specify
its digest or short ID. Config, credentials and usage records stay in place.

Repair a damaged generation with the same or a newer release before rolling
back. An older Unix entry point may require the installer. See
[update and recovery](./getting-started.md#update) for pending activations.

## Corporate networks

CA bundles and automatic loopback proxy exclusions require alc 3.9.0 or newer.

### Trust a company CA

If a proxy inspects HTTPS and signs new certificates, you can either let alc
trust the operating system's certificate store or point it at a PEM file from IT.

If device management already installs the company's root CA into the OS store,
set `ALC_SYSTEM_CA=1` (also accepts `true`, `on`, `yes`; `0`, `false`, `off`,
`no` or empty turns it off; any other value fails):

```sh
export ALC_SYSTEM_CA=1
ALC_SYSTEM_CA=1 alc doctor --plain
```

In PowerShell, use `$env:ALC_SYSTEM_CA = '1'`. Trusting the OS store is **off
by default**: alc carries API keys and subscription tokens to model providers,
so trusting a certificate store that device management can add to should be a
deliberate choice. `ALC_SYSTEM_CA=1` adds the machine's certificates to alc's
built-in WebPKI roots — it does not replace them — and works alongside a PEM
bundle. If `SSL_CERT_FILE` or `SSL_CERT_DIR` is set in the process environment,
certificates are read from there and nowhere else. On macOS and Windows that
means the Keychain or the Windows certificate store is **not** read, and
`alc doctor` says so; unset the variable for alc if you want the platform
store. On Linux these variables are the usual way to say where the system's
certificates are. alc reads the store once per process, so a running hub or
background bridge host keeps the store it first read: restart it after the OS
store changes. For shared sessions, the hub applies each session's own
`ALC_SYSTEM_CA` variable (so a new session started from a shell with
`ALC_SYSTEM_CA=1` gets it without restarting the hub); a running background
bridge host and the hub's own requests keep the environment they started with.

If you have an approved PEM bundle from IT instead (or in addition), keep the
file in a location only a trusted administrator or the intended user can change,
and use an absolute path so the same file works from every project:

```sh
export ALC_CA_BUNDLE="$HOME/certs/company.pem"
export HTTPS_PROXY=http://proxy.example.com:8080
export HTTP_PROXY="$HTTPS_PROXY"
alc doctor --plain
alc update --check
```

In PowerShell, use `$env:ALC_CA_BUNDLE = 'C:\certs\company.pem'` and set the
proxy variables the same way. Leave either proxy unset if it isn't needed.

alc reads **one** PEM bundle file, first `ALC_CA_BUNDLE`, otherwise
`SSL_CERT_FILE`. With neither a bundle nor `ALC_SYSTEM_CA=1`, alc uses only its
bundled WebPKI roots. Adding a bundle or enabling the system store extends
those roots and still checks the server name and certificate chain. A configured
bundle file must be readable, at most 4 MiB and contain at least one valid PEM
certificate. An invalid file or an unrecognised `ALC_SYSTEM_CA` value fails the
client setup. Unset an unwanted variable instead of assigning an empty path.

The Network section of `alc doctor` shows the `CA bundle` row (selected
variable, path and certificate count, or `none`) and the `System store` row
(`not used (set ALC_SYSTEM_CA=1 to trust it)` when off, or `N certificates added`,
any `, M skipped` unparsable entries, and whether `SSL_CERT_FILE` or
`SSL_CERT_DIR` was read instead of the OS store). It also lists active proxy
variables and their `host:port` without credentials, shows the loopback
exemption and explains when `REQUEST_METHOD` disables proxies. The check reads
certificates locally; `alc update --check` tests the release API connection.

### Proxies and local connections

alc uses `HTTPS_PROXY` for HTTPS and `HTTP_PROXY` for HTTP, then `ALL_PROXY`
for either missing setting. Lowercase spellings work too. The first non-empty
value wins, uppercase first. Use an HTTP or HTTPS proxy URL. A proxy can accept
HTTP connections and tunnel HTTPS. If `REQUEST_METHOD` is set, alc ignores
proxy variables to guard against a CGI request supplying a proxy header.

alc combines comma-separated `NO_PROXY` and `no_proxy` entries in that order.
Use hostnames, domain suffixes, IP addresses or CIDR ranges. `*` bypasses all
proxies. Loopback always goes direct, including local model probes and bridge
control. The bridge, token refresh, Code Assist relay, `--metrics` upstream,
catalog, quota, price list, web packages and updates use the same proxy and
CA settings for external requests.

For an agent connecting to a bridge, local provider or metrics listener,
alc sets **both** exclusion variables in the child. It keeps the first copy
of each entry and appends any missing `127.0.0.1`, `localhost` and `::1`.
This also applies to `--share` and `--mux`, even without a proxy in the shell,
because agents can configure a proxy independently. The parent shell stays
unchanged.

For these Claude Code launches, alc also merges any exclusions from your
`--settings` and saves both spellings in the session's settings file. This
keeps bridge requests local when Claude Code restarts a background session.
alc doesn't copy proxy URLs from the shell into that file.

A long-running background bridge and the hub's own requests use the
environment they started with. After changing settings, let active
sessions finish and restart affected hosts from the configured shell.

### Agent connections

Agents can contact providers, login services and tools directly. alc passes
through CA variables such as `SSL_CERT_FILE`, `NODE_EXTRA_CA_CERTS` and
`REQUESTS_CA_BUNDLE`. It leaves `NODE_EXTRA_CA_CERTS` to the runtimes that
use it, so a Node-specific trust decision doesn't extend to alc updates.
For example, to give Claude Code the same PEM file, set
`export NODE_EXTRA_CA_CERTS="$ALC_CA_BUNDLE"` before launching.

| Agent | What to check in the agent's own configuration |
| --- | --- |
| [Claude Code](https://code.claude.com/docs/en/network-config) | Supports HTTP(S) proxy variables and `NO_PROXY`. The documented automatic loopback bypass covers WebSockets. Use `NODE_EXTRA_CA_CERTS` when the agent doesn't already trust the root. |
| [Codex](https://github.com/openai/codex/blob/main/codex-rs/http-client/src/custom_ca.rs) | Its HTTP client checks `CODEX_CA_CERTIFICATE` before `SSL_CERT_FILE`. Confirm proxy and loopback handling for the installed transport. |
| [OpenCode](https://opencode.ai/docs/network/) | Supports HTTP(S) proxy variables and `NODE_EXTRA_CA_CERTS`. The CLI adds loopback exclusions. Configure and restart a separate background service too. |
| [Kilo CLI](https://github.com/Kilo-Org/kilocode) | Fork of OpenCode; supports HTTP(S) proxy variables and `NODE_EXTRA_CA_CERTS`. alc always sets `KILO_NO_DAEMON=1` so the session does not attach to a separately started daemon. |
| [Aider](https://aider.chat/docs/config/options.html) | Python/LiteLLM client; supports HTTP(S) proxy variables and `SSL_CERT_FILE` / `REQUESTS_CA_BUNDLE`. |
| [Gemini CLI](https://github.com/google-gemini/gemini-cli) | Node client; supports HTTP(S) proxy variables and `NODE_EXTRA_CA_CERTS`. `alc gemini` supports `google` profiles on Google's own address only and sets `GOOGLE_GENAI_USE_GCA`, `GOOGLE_GENAI_USE_VERTEXAI`, `GOOGLE_GEMINI_BASE_URL` and `GEMINI_CLI_AUTH_OVERRIDE` to empty values in the child's environment so a project's `.env` cannot bring them back. Gemini sends usage statistics to Google (`play.googleapis.com`) on its own unless turned off in Gemini. |
| [Crush](./agents.md#crush) | alc sets `CRUSH_CLIENT_SERVER=false` so the local process gets the launch environment. Check proxy and CA settings for that process. |
| [OpenHands CLI](./agents.md#openhands-cli) | Startup also contacts GitHub. LiteLLM fetches prices from `raw.githubusercontent.com` and OpenHands runs `git clone` for public skills. When these requests were blocked, startup continued with log messages and bundled prices. |
| [Mistral Vibe](./agents.md#mistral-vibe) | With `MISTRAL_API_KEY` present, Vibe tried to reach Mistral services and `pypi.org` even on another provider. See [outbound connections](./security.md) before restricting access. Set `VIBE_ENABLE_TELEMETRY=false` to disable telemetry. |
| [Cline CLI](./agents.md#cline-cli) | Allow for connections to `data.cline.bot` and, in the interactive screen, `api.cline.bot` and `models.dev`. Cline CLI also connects to `otel.cline.bot` directly, ignoring the proxy variables. In testing, `CLINE_TELEMETRY_DISABLED=1` did not stop any of them. |
| [Hermes Agent](./agents.md#hermes-agent) | A fresh home contacted `api.github.com`, `github.com`, `hermes-agent.nousresearch.com` and `hermes-assets.nousresearch.com`. The interactive screen also fetched catalogues from `models.dev` and `raw.githubusercontent.com`. With provider keys in the environment it also listed models at `api.openai.com` and `api.anthropic.com`. Anthropic Messages needs the optional `anthropic` package. Hermes may try to install it. |
| [Grok Build](./agents.md#grok-build) | Grok first requested `/` at the profile's origin without a key. A one-shot run without an xAI key contacted only that host. The interactive screen also fetched release information from `x.ai` and `storage.googleapis.com` without authorization headers. `grok sessions list` also contacted `cli-chat-proxy.grok.com` without an authorization header. |
| [Junie CLI](./agents.md#junie-cli) | Without a login, Junie contacted `junie.jetbrains.com` for updates and `ingrazzio-cloud-prod.labs.jb.gg` for feature flags. `--skip-update-check` stops only the update check. |
| [Antigravity CLI (agy)](https://antigravity.google/docs/cli/reference/) | Check the CLI's login and direct Google access. The editor's proxy and CA settings aren't a verified CLI configuration. |
| [Pi](https://github.com/earendil-works/pi/blob/main/packages/coding-agent/docs/settings.md) | The agent-directory `httpProxy` setting supplies `HTTP_PROXY` and `HTTPS_PROXY` for Pi-managed clients. Check CA trust and loopback handling for the selected provider. |
| [Copilot CLI](https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-config-dir-reference) | HTTP(S) proxy variables override `proxyUrl`. Check sandbox CA and destination rules separately. A sandbox proxy can still filter local requests. |
| [Goose](https://github.com/aaif-goose/goose/blob/main/documentation/docs/guides/environment-variables.md) | Supports `HTTP_PROXY`, `HTTPS_PROXY` and `NO_PROXY`. Confirm CA trust and local exclusions with the provider in use. |
| [Qwen Code](https://qwenlm.github.io/qwen-code-docs/en/users/support/troubleshooting/) | Documents `--proxy`, the `proxy` setting and `NODE_EXTRA_CA_CERTS`. Check that any explicit proxy permits local traffic. |
| [Kimi Code CLI](https://moonshotai.github.io/kimi-code/en/configuration/env-vars.html) | Documents HTTP(S) proxy variables, `ALL_PROXY`, `NO_PROXY` and automatic loopback bypass. Verify CA trust separately. |

These are upstream settings. Check the installed versions and any separately
started services. Installers, curl, wget, PowerShell and uv each have their
own proxy and trust settings.

### Updates and internal mirrors

Allow the [release API, downloads and redirect destinations](./security.md)
through the proxy. `alc update --check` reads the latest release metadata.
An online update follows the `browser_download_url` for `checksums.txt` and
the platform archive, compares the archive's SHA-256 with the checksum and
runs the extracted executable with `--version` to check the release tag.

**Released binaries ignore `ALC_UPDATE_API_URL`.** In debug builds it changes
only the metadata URL. A test mirror must return GitHub-style release JSON
with `tag_name`, `html_url` and `assets` containing `name` and
`browser_download_url`. Point both assets at the mirror to keep downloads
internal. No asset URL is rewritten.

For a production mirror, publish the [complete offline bundle](#offline-installation-and-updates)
made with `alc update --download-only DIR`. Copy it to a local directory
and use `alc update --from DIR --offline`. Even without `--offline`, `--from`
makes no network requests. It checks the target, manifest, release metadata,
archive checksum, executable SHA-256 and version. Protect the mirror and
verify an approved digest independently. Someone who can replace both an
archive and its checksums can supply an executable of their own. From 3.9.1,
run [`gh attestation verify`](./security.md#updates-and-release-provenance) on
the archive before it goes on the mirror.

## Configuration and state

`alc config path` prints both file paths. `alc config show` displays the
configuration. With no `config.toml`, alc uses built-in defaults. Use
`alc config init` to write them. See [configuration](./configuration.md)
for profile examples.

| Choice | Order, highest first |
| --- | --- |
| Config directory | `--config-dir DIR`, `ALC_CONFIG_DIR`, platform default |
| Provider | One `--provider NAME` or shortcut such as `--codex`, the agent's `[defaults]` entry, built-in default. An exact profile wins. A kind must resolve unambiguously. |
| Key | Non-empty variable named by `api_key_env`, then that profile's non-empty entry in `credentials.toml` |
| Codex login for the bridge | Profile `codex_home/auth.json`, `CCP_CODEX_AUTH_FILE`, `$CODEX_HOME/auth.json`, `~/.codex/auth.json` |
| Claude login directory | Profile `claude_config_dir`, `CLAUDE_CONFIG_DIR`, `~/.claude` |
| Claude on Codex | Per-run model and effort, profile, `<codex_home>/<profile>.config.toml` when named, then `<codex_home>/config.toml` and defaults. Context uses the run, profile or standard window. |
| Sharing | `--no-share` opts out. Explicit sharing needs a terminal and sharing enabled. Otherwise `remote.toml` controls `auto_share`, off by default. |

### Where to put each user's files

| Platform | Default configuration | Default usage cache |
| --- | --- | --- |
| macOS | `$XDG_CONFIG_HOME/alc` or `~/.config/alc` | `~/Library/Caches/alc/cache` |
| Linux | `$XDG_CONFIG_HOME/alc` or `~/.config/alc` | `$XDG_CACHE_HOME/alc/cache` or `~/.cache/alc/cache` |
| Windows | `%APPDATA%\alc` or `%USERPROFILE%\AppData\Roaming\alc` | `%LOCALAPPDATA%\alc\cache` or `%USERPROFILE%\AppData\Local\alc\cache` |

The config directory also holds `remote.toml`, `web/`, `usage.jsonl`,
`failover.jsonl`, optional `pricing.toml`, catalog and price caches, and
`run/g/<shortid>/` (legacy `run/`). Standalone builds can pin executables
under `runtime/.alc/`. `--runtime <id|legacy>` selects an owner for management.

To relocate, prepare a private absolute path, finish sessions using the old
path and stop their hosts. Copy only reviewed settings and required data.
Regenerate runtime state on the destination. Background helpers can retain
absolute paths. With a different config directory, the usage cache moves
to its `cache/` subdirectory. Agent homes and the install directory are
independent. alc updates Pi's `models.json` under `PI_CODING_AGENT_DIR` or
`~/.pi/agent`. When a bridged session ends, alc restores the previous defaults
in `settings.json` if the session's provider is still the default. Kimi Code
CLI is configured for the run through `KIMI_MODEL_*` environment variables and
leaves `~/.kimi-code/config.toml` untouched. OpenHands CLI keeps using
`~/.openhands` or your `OPENHANDS_PERSISTENCE_DIR`. alc changes neither
the directory nor the saved `agent_settings.json`.
Mistral Vibe keeps its own `~/.vibe` or `VIBE_HOME` directory. alc leaves
`VIBE_HOME` and `VIBE_DEFAULT_AGENT` unchanged. Without `--workdir`, alc uses
`VIBE_CWD` if set when checking Vibe's project agent files.

Cline CLI keeps per-profile history, sessions, settings and logs under
`cline/data-<hash>/` in the alc config directory. Include these in your
retention policy. alc passes `--data-dir` and leaves `CLINE_TRUST_WORKSPACE`
alone. Cline still reads trusted folders from the user's `~/.cline`.

Each Hermes profile has two directories under the alc config directory.
Hermes stores memory, skills, sessions and settings in `hermes/data-<hash>/`.
alc rewrites `hermes/managed-<hash>/config.yaml` for each session. Include
both in your retention policy. If your organization manages Hermes through
`HERMES_MANAGED_DIR` or a Unix `/etc/hermes` directory, run `hermes` directly.
alc refuses to replace that policy.

Grok Build stores each profile's settings, sessions, logs and login files
in `grok/data-<hash>/` under the alc config directory. Include this home
in the retention policy. On Unix, alc refuses to start Grok if
`/etc/grok/requirements.toml` exists. An administrator can pin the model.
Use `grok` directly in that environment.

Junie keeps its own home and trust settings. alc rewrites
`junie/data-<hash>/alc-<hash>.json` under its config directory on each
session launch. The file holds a full endpoint and model ID. It references
the key variable for keyed profiles.

```sh
alc --config-dir "$HOME/private/alc" config path
```

With `--config-dir`, alc loads configuration directly from that directory.
It skips both `ALC_CONFIG_DIR` and the platform default. This works for a
service account without a home directory. Without the flag, alc checks
`ALC_CONFIG_DIR` first, then `XDG_CONFIG_HOME` or `HOME` on Unix and
`APPDATA` or `USERPROFILE` on Windows. Agents may still need their own homes.

On shared machines, pre-create each configuration directory as `0700` and
use a restrictive umask such as `077`. On Windows restrict the ACL and check
roaming and backup policies. Keep executable directories writable only by
the intended maintainer. Other accounts can reach loopback listeners, but
the [session adapter](./security.md#per-session-adapter) requires a secret
for model requests. Give each user a separate OS account. Processes running
as the same user may read the agent's environment.

Pairmux state goes under the runtime's `mux-state/<id>/`. Its socket
directory normally starts at `mux/`. If the path is too long, alc uses
`/tmp/alc-<uid>-mux` on Unix or `alc-mux` under the Windows temporary directory.

## Environment variables

### Installers and released binaries

| Variable | Use |
| --- | --- |
| `ALC_VERSION` | Installer release, e.g. `3.23.12` or `v3.23.12`. Default `latest`. |
| `ALC_INSTALL_DIR` | Destination directory for the installer. |
| `ALC_NO_PATH_UPDATE` | Set to `1` to skip installer PATH changes. |
| `ALC_NO_PAIRMUX_INSTALL`, `ALC_NO_TMUX_INSTALL` | Either set to `1` skips pairmux setup. The second is the legacy spelling. |
| `ALC_SYSTEM_CA` | Opt-in switch (`1`/`true`/`on`/`yes`; default off) to also trust the OS certificate store. Reads `SSL_CERT_FILE`/`SSL_CERT_DIR` instead of the OS store when set. Store contents are read once per process; restart a running hub or background host after the store changes. |
| `ALC_CA_BUNDLE`, `SSL_CERT_FILE` | Extra PEM roots for alc. The first variable set wins. Maximum 4 MiB. |
| `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY` | HTTP and HTTPS proxy URLs and the fallback. Lowercase forms also work. |
| `NO_PROXY`, `no_proxy` | Comma-separated exclusions. alc combines both lists and always exempts loopback. |
| `NODE_EXTRA_CA_CERTS`, `REQUESTS_CA_BUNDLE`, `CODEX_CA_CERTIFICATE` | Passed to child agents. alc doesn't use these for its own connections. |
| `ALC_CONFIG_DIR` | Config root when no `--config-dir` is supplied. |
| `ALC_SHARE` | Boolean input for `--share`. Use `true` to request sharing explicitly. |
| `ALC_REMOTE_CTL` | Override the local control token (`ctl.token`). |
| `ALC_REMOTE_OPERATOR` | Override the page's operator token (`operator.token`). |
| `ALC_REMOTE_VIEWER` | Override the view-only token (`viewer.token`). |
| `ALC_PAIRMUX` | Override the pairmux executable at runtime. If the override cannot be found, the launch fails. |
| `ALC_CLAUDE_BIN`, `ALC_CODEX_BIN`, `ALC_OPENCODE_BIN` | Override `claude`, `codex` and `opencode` respectively. |
| `ALC_PI_BIN`, `ALC_COPILOT_BIN`, `ALC_GOOSE_BIN` | Override `pi`, `copilot` and `goose`. |
| `ALC_QWEN_BIN`, `ALC_KIMI_BIN`, `ALC_AGY_BIN`, `ALC_KILO_BIN`, `ALC_AIDER_BIN`, `ALC_GEMINI_BIN`, `ALC_CRUSH_BIN` | Override `qwen`, `kimi`, `agy`, `kilo`, `aider`, `gemini` and `crush`. |
| `ALC_OPENHANDS_BIN` | Override the `openhands` executable. |
| `ALC_VIBE_BIN` | Override the `vibe` executable. |
| `ALC_CLINE_BIN` | Override the `cline` executable. |
| `ALC_HERMES_BIN` | Override the `hermes` executable. |
| `ALC_GROK_BIN` | Override the `grok` executable. Use the path to xAI’s Grok Build. |
| `ALC_JUNIE_BIN` | Override the `junie` executable. |
| `ALC_NO_TUI` | If present, disables interactive doctor, usage and tps reports. |
| `ALC_ASCII` | If present, selects ASCII for doctor and suppresses terminal QR drawing. |

For the three `ALC_REMOTE_*` hub overrides, use distinct random, URL-safe
values (at least 16 bytes after trimming). Non-empty values override the
token files. Legacy uses the supplied value. Each generation derives its
own token from the value and runtime identity. Use the same settings for
the hub and local management commands. Shared agents (including `--mux`)
and tunnel programs do not inherit these variables.

If a file-backed hub token leaks, [rotate it in each affected runtime](./security.md#if-a-link-or-control-token-leaks)
and check the result. Stop the hub to disconnect attached terminal relays.

`alc remote token --rotate` refuses hub overrides.
Replace exposed overrides in both the service and CLI environments and
restart affected hubs. To switch to files, stop the hub with its current
credentials, remove the overrides from both environments and rotate before
restarting.

### Set by alc for the agent

Leave these variables to alc. If a [session bridge secret](./security.md#per-session-adapter)
leaks, end that session and launch a new one. Hub token rotation leaves
bridge credentials unchanged.

| Variable | Use |
| --- | --- |
| `ALC_PROVIDER_API_KEY` | Provider key for direct Codex, OpenCode, Kilo and Pi profiles. Configure the profile's key source instead. |
| `ALC_BRIDGE_API_KEY` | Per-session secret for bridged Codex CLI, OpenCode and Kilo. |
| `ALC_CRUSH_API_KEY` | Provider key for direct Crush launches or the session secret for the Codex bridge. |
| `LLM_API_KEY`, `LLM_BASE_URL`, `LLM_MODEL` | alc sets all three with `--override-with-envs` for OpenHands CLI. The child receives the profile key or bridge secret (`alc` for a keyless profile), base URL and prefixed model ID. |
| `VIBE_PROVIDERS`, `VIBE_MODELS`, `VIBE_ACTIVE_MODEL`, `VIBE_UTILITY_MODELS` | alc defines the provider and model, selects the `alc` alias and routes title, smart approval and prompt suggestion requests to the active model. |
| `ALC_VIBE_API_KEY` | Mistral Vibe reads the profile key or Codex bridge secret from this variable. For a keyless profile the value is `alc`. |
| `OPENAI_API_KEY`, `ANTHROPIC_API_KEY` | For Cline CLI, alc sets the variable for the selected API to the profile key or `alc` for a keyless profile. On Codex, `OPENAI_API_KEY` holds the bridge session secret. For `alc cline history` alc also sets `CLINE_DATA_DIR`, `CLINE_DB_DATA_DIR` and `CLINE_SESSION_DATA_DIR` to the profile's data directory. |
| `HERMES_HOME`, `HERMES_MANAGED_DIR` | alc replaces the inherited home and sets the managed directory. A nonempty inherited `HERMES_MANAGED_DIR` blocks launch. |
| `ALC_HERMES_KEY_<hash>` | Session launches with authentication pass the key here. The 16 uppercase hex digits come from the first eight bytes of SHA-256 over the base URL, a newline and the key. |
| `GROK_HOME` | alc replaces the inherited value with `grok/data-<hash>/`. It merges the model settings into `config.toml` before each session. |
| `ALC_GROK_API_KEY` | Carries the profile's key to Grok Build, or `alc` for a keyless profile. |
| `XAI_API_KEY`, `GROK_CODE_XAI_API_KEY`, `GROK_DEFAULT_MODEL`, `GROK_CONFIG`, `GROK_CONFIG_PATH` | alc removes these from the child after resolving the profile. |
| `GROK_AUTH_PATH`, `GROK_DEPLOYMENT_KEY`, `GROK_WEB_SEARCH_MODEL` | alc removes these as a precaution. See the [test limits](./agents.md#grok-build). |
| `ALC_JUNIE_API_KEY` | The Junie model file references this variable for keyed profiles. alc removes it for keyless profiles and maintenance commands. |
| `JUNIE_HOME`, `JUNIE_PROJECT` | alc checks for a conflicting model file at these locations and leaves the variables unchanged. |
| `JUNIE_MODEL`, `JUNIE_MODEL_LOCATIONS`, `JUNIE_MODEL_DEFAULT_LOCATIONS`, `JUNIE_MODEL_CONFIG`, `JUNIE_SLOW_MODEL` | alc removes these model settings from the child. |
| `JUNIE_LLM_PROVIDER`, `JUNIE_PROXY_CONFIG`, `JUNIE_LITELLM_URL`, `JUNIE_TBE_BEDROCK_BASE_URL`, `JUNIE_STAGING`, `JUNIE_LOCAL_MODEL_TEST_MODE` | alc removes these provider and connection settings from the child. |
| `JUNIE_API_KEY`, `JUNIE_OPENAI_API_KEY`, `JUNIE_ANTHROPIC_API_KEY`, `JUNIE_GOOGLE_API_KEY`, `JUNIE_GROK_API_KEY`, `JUNIE_META_API_KEY`, `JUNIE_OPENROUTER_API_KEY`, `JUNIE_LITELLM_API_KEY` | alc reads the profile key first, then removes these variables from the child. |
| `JUNIE_SERVICE_ACCOUNT_ID`, `JUNIE_SERVICE_ACCOUNT_SECRET`, `JUNIE_WORKSPACE_ID`, `JUNIE_SECRETS_JSON` | alc removes these login settings from the child. |
| `ALC_BRIDGE_API_KEY_<port>` | Pi's per-session secret. The suffix is the adapter's port, matching `alc-codex-<port>` in `models.json`. |
| `ALC_CLAUDE_BRIDGE_TOKEN` | Per-session secret read by Claude Code's `apiKeyHelper` for translated API profiles. |

### Build, debug and test names

Keep these out of deployment profiles. Some names appear only in test
programs or comments, and debug endpoint overrides can redirect credentials.

| Variable | Use |
| --- | --- |
| `ALC_UPDATE_API_URL`, `ALC_VERSION_TIMEOUT_SECS` | Debug builds can replace the release API and the packaged version probe timeout. |
| `ALC_CODEX_API_BASE`, `ALC_USAGE_API_BASE` | Debug builds can redirect Codex model discovery and quota calls respectively. |
| `ALC_CODE_ASSIST_UPSTREAM` | Debug builds only. Redirects agy's Code Assist relay, including the Google authorization header. Release builds ignore it. |
| `ALC_LITELLM_URL`, `ALC_WEB_ARCHIVE_BASE` | Debug overrides for the price list and web package archives. |
| `ALC_DISPATCH_TRACE`, `ALC_DISPATCH_PAUSE`, `ALC_DISPATCH_FILE_SYSTEM` | Debug dispatch tracing, pause and Windows filesystem simulation. |
| `ALC_PUBLISH_CRASH`, `ALC_RELINK_FAIL` | Debug fault injection during publication and Windows entry point replacement. |
| `ALC_RUNTIME_ORIGIN`, `ALC_RUNTIME_SELECTOR`, `ALC_RUNTIME_SCOPE`, `ALC_RUNTIME_GENERATION`, `ALC_RUNTIME_ID`, `ALC_RUNTIME_INSTALL` | Historical selectors cleared for verification and dispatch. Use `--runtime`. |
| `ALC_BUILD_ID` | Set by `build.rs` at compile time for cache identity. |
| `ALC_REQUIRE_PAIRMUX`, `ALC_REQUIRE_SYSTEM_CA`, `ALC_TEST_OTHER_BINARY` | CI requires live pairmux tests and the real system-store test. On Unix it also builds a second binary of the same version to test two generations running together. |
| `ALC_TEST_RELEASE_DIR`, `ALC_PAIRMUX_FIXTURE`, `ALC_REAP_PAIRS` | Windows installer fixtures and test process cleanup. |
| `ALC_TEST_REFRESH_AUTH`, `ALC_TEST_REFRESH_ENDPOINT` | Test files and endpoint for Codex token refresh. |
| `ALC_MUX_TIMING`, `ALC_MUX_PROBE_OUT`, `ALC_MUX_PROBE_VALUE`, `ALC_TEST_CODEX_LIKE_STUB` | Session timing, pairmux environment probes and a simulated Codex session in tests. |
| `ALC_TEST`, `ALC_MARKER`, `ALC_TEST_KEY`, `ALC_TEST_KEY_<pid>` | Launch, environment and secret masking fixtures. |
| `ALC_FAKE_ARGS`, `ALC_FAKE_ENV`, `ALC_FAKE_DONE` | Test agents' argument, environment and completion files. |
| `ALC_AGY_NO_KEYRING`, `ALC_AGY_CREDENTIAL_FILE` | Left in test and benchmark environments. The current CLI has no agy credential reader for them. |
| `ALC_BENCH_STUB_LOG`, `ALC_BENCH_STUB_MODE`, `ALC_BENCH_TICKS`, `ALC_BENCH_TICK_MS` | Benchmark harness log, simulated agent mode and timing. |
| `ALC_BRIDGE`, `ALC_MUX`, `ALC_TRACE` | Mentions in comments only. Use the actual `--mux` flag for pairmux. |

`ALC_OWNED_FLAGS` is a Rust constant. `ALC_REMOTE_` is a prefix used in
benchmark cleanup. Neither names a setting.

## Diagnostics

Run these as the affected user with their config directory and PATH.

```sh
alc --version
alc config path
alc doctor --plain
alc hub status
alc bridge status
pairmux version
```

`alc doctor` opens an interactive report on a terminal. It checks the
installation, profiles, keys, binaries, login state and sharing settings.
Expect subprocesses and probes of enabled model servers. For `--mux`
failures, match the runtime and time to `hub.log` and `hub.log.1` in that
runtime's run directory. These record failed starts and step timings,
with UTC times and process IDs. The next write after reaching 512 KiB
rotates the file. See [troubleshooting](./troubleshooting.md).

Before filing a ticket, remove full links (including `#k=`), QR codes,
tokens, agy's secret URL path, private URLs, account IDs, user paths and
source text. A parser error can quote a bad line of TOML. Never attach
`credentials.toml`, a login file, the whole run directory or a dump of
the environment.

### Check many machines

`alc doctor --json` runs the same checks and prints the result for a script.
Run it as each user, for example from your device management tool, and collect
the output:

```sh
alc doctor --json > "alc-doctor-$(hostname).json"
```

The exit code is 0 when `ok` is true. To list what needs attention across the
collected files:

```sh
jq -r '.issues[] | "\(input_filename): \(.subject): \(.problem)"' alc-doctor-*.json
```

The file contains user paths, profile names and local server addresses, but no
key or token. See [the fields](./troubleshooting.md).

## Uninstall

1. Record the config paths and check every runtime. Let sessions and
   background jobs finish, close tunnels and stop unused hosts with
   `alc --runtime <id> hub stop` and `alc --runtime <id> bridge stop`.
   `hub stop --all` ends sessions. A bridge stop can interrupt requests.
2. When no helper or session needs the installation, remove the `alc` or
   `alc.exe` entry point and its adjacent `.alc` directory. Undo only PATH
   changes no other program relies on.
3. To erase local data, remove the user's alc config directory and any
   separate alc cache after checking retention requirements. This deletes
   saved keys, settings and usage records. Agent accounts, native histories,
   Pi entries and a separate pairmux installation have their own lifecycle.
