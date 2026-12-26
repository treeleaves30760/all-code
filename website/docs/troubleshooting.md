---
id: troubleshooting
title: Troubleshooting
sidebar_label: Troubleshooting
sidebar_position: 8
description: The errors alc prints, and what clears each one — missing agents, incompatible providers, Codex logins, Ollama timeouts, and a GPT model left in Claude Code's settings.
keywords:
  - alc doctor
  - claude code error
  - codex login
  - ollama timeout
  - model not found
---

# Troubleshooting

Start with `alc doctor`. It reports every agent binary, credential status,
provider profiles with a per-agent compatibility column, the resolved defaults,
the Codex login state, and the Antigravity CLI's binary and profile.

On a terminal it opens an interactive view: a sidebar of sections, each marked
`✓`, `!` or `✗` by the worst thing it found, with the Summary — every issue and
the command that fixes it — first. Sections fill in as each check finishes; `r`
runs the checks again and `?` lists the keys ([Interactive
views](./usage.md#interactive-views)). A pipe, a redirect, `--plain` or
`ALC_NO_TUI=1` prints the text report instead, and the exit code is the same
either way: non-zero when there is an issue.

For a script, or to check many machines, use `--json`:

```sh
alc doctor --json | jq '.ok, .issues'
```

`ok` is true when there is nothing to fix. Each entry in `issues` has a
`subject`, a `problem` and, when alc knows one, a `fix`. `agents` lists the
program and the profile each agent would start with, or `null` when it has none.
`profiles` says where each key comes from (`env`, `saved`, `missing`), never the
key itself. If `config.toml` cannot be read, there is no JSON: the error goes to
stderr and the exit code is 1.

The profiles that come with alc are not an issue while nothing uses them. A
missing key, or an Ollama server that is not running, counts once you change
the profile, make it a default or a fallback, or install an agent that starts
on it.

## The agent starts but never answers

Many agents retry a refused key, a wrong address or an unknown model without
showing the error. Ask the provider directly:

```sh
alc config test <profile>
```

It prints the error the provider gives. See [Test a
profile](./configuration.md#test-a-profile).

## TLS certificate has an unknown issuer

If your company inspects HTTPS and its root CA is already installed on this
machine, set `ALC_SYSTEM_CA=1` so alc also trusts the operating system's
certificate store (it is off by default because alc carries API keys and
subscription tokens to model providers, so trusting an OS store that device
management can add to is opt-in). Check it with `ALC_SYSTEM_CA=1 alc doctor --plain`:
the `System store` row shows how many certificates were added (and any skipped
or read from `SSL_CERT_FILE` / `SSL_CERT_DIR` instead of the OS store).

If you have a PEM file from IT instead — or the OS store does not hold the
issuing CA — point `ALC_CA_BUNDLE` or `SSL_CERT_FILE` at the file and run
`alc doctor --plain` to check the path and certificate count. Both options add
to alc's built-in roots and work together.

alc reads the system store once per process, so a running hub or background
bridge host keeps the store it first read: restart it after sessions finish
whenever the OS store changes. For shared sessions, the hub reads
`ALC_SYSTEM_CA` from the launching shell's environment (so new sessions pick it
up without restarting the hub), while a running background bridge host keeps
the environment it started with. If only the agent fails, check its own CA
settings, such as `NODE_EXTRA_CA_CERTS` for Claude Code. See
[Corporate networks](./administration.md#corporate-networks).

## `'claude' is not installed or not on PATH`

alc launches agents that already exist. Install the agent, or point alc at a
binary with the [override variables](./agents.md#binary-overrides).

## `provider '…' cannot be used with claude; Claude Code needs Anthropic Messages`

Claude Code reaches an OpenAI-shaped profile through alc's bridge
([Any provider, any agent](./providers.md#any-provider-any-agent)), so this
means the profile offers nothing to translate to: it has no base URL, or it is
turned off. `alc config show` shows which; [Provider
compatibility](./providers.md) has the matrix.

## `provider '…' is turned off`

The profile exists but is disabled — the starter `vllm` template ships that
way. Turn it on with `alc config upsert <profile> --enable`, adding
`--model <id>` if it has no model yet.

## `provider '…' has no API key`

Save one with `alc config key <profile>`, or set the variable named in the
profile's `api_key_env`.

## Session bridge 401

If the message starts with `alc's session bridge requires a valid credential.`,
the [local adapter](./security.md#per-session-adapter) rejected a missing or
incorrect session secret before contacting the provider. Start a fresh session
through alc without extra agent flags. If that works, check which setting or
wrapper replaced the credential. Leave the secret out of shell profiles,
config files and bug reports.

| Agent | What to check |
| --- | --- |
| Claude Code | For translated API profiles, keep the generated `--settings` and let the helper inherit `ALC_CLAUDE_BRIDGE_TOKEN`. alc overrides `apiKeyHelper`, `ANTHROPIC_AUTH_TOKEN` and `ANTHROPIC_API_KEY` in user and project settings. You can leave those settings in place. `alc --codex claude` uses a separate background host. |
| Codex CLI | Check `-c model_providers.alc_bridge.…` or `--config` arguments and `[model_providers.alc_bridge]` in `config.toml` for a different `env_key`, bearer token or authorization header. The generated `env_key` is `ALC_BRIDGE_API_KEY`. |
| OpenCode | Retry without `--attach`. An existing server may lack this launch's `OPENCODE_CONFIG_CONTENT` and `ALC_BRIDGE_API_KEY`. |
| Kilo CLI | Keep `KILO_NO_DAEMON=1`, `KILO_CONFIG_CONTENT` and `ALC_BRIDGE_API_KEY` in the agent environment. A running Kilo daemon ignores this launch's environment. |
| Aider | Check whether a `.env` in the project sets `OPENAI_API_KEY` or `ANTHROPIC_API_KEY`: it replaces the profile's key, and the endpoint then refuses it. The endpoint itself comes from the profile whatever the project's files say; `alc --dry-run aider` shows it. |
| Gemini CLI | `alc gemini` refuses to start if Gemini's user, workspace or system settings select or enforce a sign-in other than `gemini-api-key`. Set `security.auth.selectedType` (or `enforcedType`) to `"gemini-api-key"` or run `gemini` directly. |
| Crush | Run `alc --dry-run crush` in the same directory with the same `-c` and `-D` flags. Check the named file for a model selection or a `providers.alc` entry. Remove the conflict or launch Crush directly. See [Crush](./agents.md#crush). |
| [OpenHands CLI](./agents.md#openhands-cli) | Run `alc --dry-run openhands`. Keep `--override-with-envs` and all three `LLM_` variables. Check saved extra headers and fallback models, which can still use their own credentials. |
| [Mistral Vibe](./agents.md#mistral-vibe) | Run `alc --dry-run vibe` with the same `--workdir` and `--add-dir` options. Check `VIBE_ACTIVE_MODEL=alc` and the API style in `VIBE_PROVIDERS`. A `--model` alias or a personal agent can select a different provider. |
| [Cline CLI](./agents.md#cline-cli) | Run `alc --dry-run cline` and check `--data-dir` and the path to `settings/providers.json`. Use `alc cline history` with the same profile to see its runs. |
| [Hermes Agent](./agents.md#hermes-agent) | Check the two private directories and the redacted key variable with `alc --dry-run hermes`. After a key or address change, [stop the previous gateway](#hermes-agent). |
| [Grok Build](./agents.md#grok-build) | Use `alc --dry-run grok` to check the private home, model entry and removed variables. See [Grok Build](#grok-build) for a refused launch. |
| [Junie CLI](./agents.md#junie-cli) | `alc --dry-run junie` shows the full model endpoint and, for a profile with a key, the key reference. See [Junie CLI](#junie-cli) for same-named files and task arguments. |
| Pi | Omit any `--provider` override so alc selects this session's `alc-codex-<port>`. Check that the `apiKey` in `models.json` refers to the environment variable `ALC_BRIDGE_API_KEY_<port>` with the same port. |
| Copilot CLI | Check whether a wrapper replaces `COPILOT_PROVIDER_API_KEY`. alc already removes inherited `COPILOT_PROVIDER_BEARER_TOKEN` and `COPILOT_PROVIDER_API_KEY_COMMAND`. |
| Goose | Keep the launcher's `OPENAI_API_KEY`. Check for a wrapper adding an authorization header after alc clears `OPENAI_CUSTOM_HEADERS`. |
| Qwen Code | Drop a custom `--auth-type` so alc can select `openai` and supply the session's `OPENAI_API_KEY`. |
| Kimi Code CLI | Omit `-m`/`--model` (it picks an alias from `~/.kimi-code/config.toml` and bypasses the alc profile) and make sure you are running Kimi Code CLI (`@moonshot-ai/kimi-code`), not the archived `kimi-cli`. |
| Antigravity CLI (`agy`) | Preserve the first path segment of `CLOUD_CODE_URL`. A header cannot replace it. Redact the path before sharing agy's logs. |

## OpenCode

- **`defines provider.<id>`** — Remove that provider entry from the named
  project file. Even a per-model address can override the profile's address.
- **`references <key variable>`** — Remove the `{env:...}` reference to the
  variable named in the message. Another provider can use it for a title or
  for a conversation.
- **`references {file:/proc/...}`** — Remove that file reference. Files under
  `/proc/` can expose process environment variables.
- **`cannot check a non-UTF-8 OpenCode directory in --dir`** — Pass the path
  as a separate argument, `--dir <path>`.

OpenCode reads settings even above the Git repository. Check the full path
in the message. To use the project's settings without alc, run `opencode`
directly in a project you trust.

## Qwen Code

**`defines modelProviders`** — Remove the `modelProviders` entries in the
working folder's `.qwen/settings.json` or run `qwen` directly in a project
you trust. A different model selected by `fastModel` can also receive the
key. Passing `--openai-base-url` did not override the project entry in
Qwen Code 0.31.0.

**`has a modelProviders entry for <model>`** — Your own Qwen settings
define the model Qwen Code would start on, so Qwen Code would use that
entry's address instead of the profile's. Rename the entry, pass a model
the entry does not name, or run `qwen` directly.

**`has a modelProviders entry that fastModel selects`** — `fastModel`, in
your settings or the project's, sends fast-model requests to one of your
entries, and that entry has no key of its own. Qwen Code 0.31.0 then sent
the profile's key to that entry's address. Give the entry an `envKey`
variable that holds its own key, remove `fastModel`, or run `qwen`
directly. A variable that holds the profile's key does not count.

## alc cannot check an OpenCode or Qwen Code file

**`cannot resolve`** — Check that the working folder and any project
directory you passed still exist and are accessible.

**`cannot check <path>`** — Make sure the named file is a readable, regular
file with valid JSON. Both checks accept comments. Only the OpenCode check
accepts trailing commas. Retry with `alc --dry-run opencode` or
`alc --dry-run qwen` in the same directory with the same profile and arguments.

## Pi

If your provider returns HTTP 401 with alc 3.16.0 or earlier and Pi older
than 0.77.0, upgrade alc. With those versions, Pi sends the literal text
`$ALC_PROVIDER_API_KEY` in place of your key.

## Junie CLI

**`… would replace the model profile alc supplies`.** Junie gives a
same-named model in its home or a trusted project priority over alc's
file. The key could go to that file's address. Remove the file named in
the error or run `junie` directly. alc checks even untrusted projects.

**cannot pass `@file` through `alc junie`.** Junie reads more options
from that file. To pass a task starting with `@`, use `alc junie -- @text`
or `alc junie --task=@text`.

**`Environment variable … is not set`.** Junie reports this for a missing
variable in a custom model. alc sets `ALC_JUNIE_API_KEY` whenever its
model references it. You do not need to export it yourself.

**`The model returned an unexpected response format`.** The model
answered without a tool call. Choose a model that supports tool calls.
Junie ends the task by calling `submit`.

## Grok Build

**The wrong `grok` starts.** The npm package `@vibe-kit/grok-cli` uses
the same binary name. Set `ALC_GROK_BIN` to the path to xAI's Grok Build.
Use `alc -p lab grok -p "hello"` to select profile `lab` and send one prompt.

**Launch refused.** If alc names an invalid `config.toml`, fix the TOML
at that path. alc leaves it untouched. On Unix, `/etc/grok/requirements.toml`
can pin the model. Run `grok` directly to follow that policy or to use a
[refused option or command](./agents.md#grok-build). For the Codex login,
choose another agent. Grok needs a profile with its own address.

## Hermes Agent

**The background process still holds the previous settings.** After a
profile change, alc found `gateway.pid` and a different saved `config.yaml`.
Close the other `alc hermes` sessions using that profile. Replace `lab`
below with its name, stop the gateway and retry.

```sh
alc --provider lab hermes gateway status
alc --provider lab hermes gateway stop
alc --provider lab hermes
```

The same stop command clears a leftover PID file after a crash. alc never
kills the process itself.

**A flag was refused.** `alc hermes --provider lab` selects an alc profile.
In `alc hermes chat --provider lab` the flag belongs to Hermes. Move the
selector before `hermes`. Use `alc -p lab hermes` for the short form.
Run `hermes` directly for its own `--profile`, `--base-url`, `--api-key` or
[other refused options](./agents.md#hermes-agent). A shortened option such as
`--base` or `--mod` is refused too. Write the name in full.

**“Managed by your administrator.”** In the private home with alc's
`HERMES_MANAGED_DIR`, this refers to the settings alc writes. If your
organization already sets `HERMES_MANAGED_DIR` or has a Unix `/etc/hermes`
directory, alc refuses to replace that management layer. Run `hermes`
directly to keep your organization's settings.

## Cline CLI

**The folder is untrusted.** Cline still reads
`~/.cline/data/settings/trusted-workspaces.json` when alc supplies a data
directory. If you trust the project, run `cline` there in a terminal to
review the trust prompt, then retry the one-shot task. alc does not set
`CLINE_TRUST_WORKSPACE=1`.

**alc refuses a flag.** Put alc's `-p <profile>` or `--provider <profile>`
before `cline`. After it, `-p` means plan and `-t` sets a timeout in seconds.
`-P`/`--provider` and `-k`/`--key` would override the profile. A second
`--data-dir` would move the settings file. Run `cline` directly if you need
one of those options or [another refused command](./agents.md#cline-cli).

**Anthropic returns a path error.** Cline appends only `/messages`. Check
that `baseUrl` in the generated `anthropic` entry ends in a single `/v1`.
alc adds it when missing. Fix the profile, since alc replaces the file on
the next launch.

**A task keeps making requests.** The model may be answering in plain text
without calling Cline's completion tool. Limit the run with `-t 60` or
`--timeout 60` for a 60-second timeout.

## Mistral Vibe

**alc names a project agent file.** Check the indicated `.vibe/agents/*.toml`
file in the working directory or an added directory. Fix read or TOML errors,
or remove the top-level `active_model`, `models` or `providers` setting if the
agent should use the profile. The file can also sit in a folder that the
project's `.vibe/config.toml` lists under `agent_paths`. Omitting `--trust`
does not skip the check. Vibe can load the file if you trust the folder
during the session.

**alc says `.vibe/config.toml` names `ALC_VIBE_API_KEY`.** A provider defined
in the project would receive the profile's key. Remove that name from the
project's config, or give the project's provider a key variable of its own.

**The request fails.** Vibe 3.2.7 returned 2 for a failed model request, 1
for a configuration error and 0 on success. Check that the endpoint serves
the selected API. The Responses style is `openai-responses`. For Anthropic,
expect a model lookup at `/v1/models/<model>` before `/v1/messages`.

## OpenHands CLI

**Missing `authlib`.** On 2026-12-22, a fresh macOS install of OpenHands CLI
1.16.0 with `uv tool install openhands --python 3.12` failed at startup with
`ModuleNotFoundError: No module named 'authlib'`. This install worked.

```sh
uv tool install openhands --python 3.12 --with authlib
```

**A failed request with exit status 0.** OpenHands CLI 1.16.0 returned 0 in
`--headless` mode even when the model endpoint returned HTTP 400. Check the
output for a model error before treating a scripted run as successful.

**The endpoint rejects the API.** OpenHands picks Chat Completions or Responses
from the `openai/` model name. For example, `o3` used `/chat/completions` and
`GPT-5.2` used `/responses`. If your endpoint only serves the other API, you
get its error. Check `LLM_MODEL` and `LLM_BASE_URL` in `alc --dry-run openhands`
and choose a compatible model and endpoint. Changing the profile between
`openai-chat` and `openai-responses` cannot force OpenHands to switch APIs.

## `Codex credentials were not found`

Run `codex login`, then retry. If the profile sets `codex_home`, sign in with
`CODEX_HOME` set to that folder. [`alc usage`](./usage.md) and `alc doctor` show
which logins are current.

## `provider profile or kind 'antigravity' was not found for agy`

Your `config.toml` was written by an alc that predates the Antigravity CLI, so
it has no `antigravity` profile. Add it, and `alc agy` runs:

```sh
alc config upsert antigravity --kind antigravity
```

`alc doctor` shows the same hint, as a warning, and so does the Agent defaults
screen of `alc config`, until you do.

## `is not compatible with agy`

agy runs natively on the `antigravity` kind, and on any other provider with an
API through alc's bridge ([Any provider, any
agent](./providers.md#any-provider-any-agent)). This means the profile offers
nothing to translate to — no base URL, or turned off. `alc config show` shows
which.

If a profile of your own is already named `antigravity`, leave it alone:
`alc config upsert antigravity` would rewrite it for the new kind, base URL and
model gone, which is why alc does not suggest it then. Add the login under
another name and make that agy's default:

```sh
alc config upsert google-agy --kind antigravity
alc config set-default agy google-agy
```

## `provider 'antigravity' is agy's own Google login, which only the Antigravity CLI may use`

You launched an agent other than agy on the `antigravity` profile —
`alc --agy claude`, `alc --agy opencode`, `alc -p antigravity pi`, or a
`[defaults]` entry an older alc saved. Antigravity's
[terms](https://antigravity.google/terms) forbid other tools from signing in
with agy's Google login, so alc no longer routes any other agent through it
([Antigravity](./providers.md#antigravity)). Run agy itself with `alc agy`, or
keep the agent on another provider and hand tasks to agy:

```sh
alc claude --with-agy                  # Claude Code, with agy as an MCP tool
claude mcp add agy -- alc mcp agy      # or add the server to any MCP client
```

To stop a saved default from pointing there, pick another provider for that
agent, for example `alc config set-default claude codex`.

## `agy was denied: Bash`

A tool result from `alc mcp agy` ended with "agy was denied: Bash. Headless agy
cannot ask for permission; the user can allow it under permissions.allow in
agy's settings.json". agy runs headless there (`agy --print`), so it cannot ask
before a shell command and denies it. Allow the commands you want agy to run
under `permissions.allow` in agy's own `settings.json`; alc never passes
`--dangerously-skip-permissions`.

## `--with-agy hands tasks to the Antigravity CLI, but 'agy' is not installed`

`alc claude --with-agy` needs `agy` on `PATH`. Install the Antigravity CLI and
sign in by running `agy` once. The `agy` tool of `alc mcp agy` returns the same
advice as an error when agy is missing.

## A background session on Antigravity is refused

Background bridge routes an older alc wrote for the Antigravity login no longer
parse, so a session left on one is refused. Start the session again on another
provider.

## Auto mode says server-side checks are unavailable

Upgrade alc and start a new session. No extra flag is needed; running background
sessions keep their launch settings. On every provider but the `anthropic` kind,
alc runs Claude Code's local classifier on the profile's model, so auto mode
remains available and its classifier calls use that provider's quota — Codex
quota on the bridge. If the message remains, check whether your own
`--settings` overrides alc's defaults, for example by setting
`ANTHROPIC_DEFAULT_SONNET_MODEL` or `CLAUDE_CODE_AUTO_MODE_SERVER`. [Auto mode
on every provider](./providers.md#auto-mode-on-every-provider) and [Auto mode
and prompt caching](./codex-to-claude.md#auto-mode-and-prompt-caching) explain
the fallback.

## `CACHED` is zero or `—`

`0` is a real upstream count; `—` means alc cannot determine the value. Cache
reuse is automatic but best-effort, so misses are normal when the reusable prompt
prefix changes or expires. See [Usage](./usage.md#usage-by-provider-and-agent)
and [Auto mode and prompt caching](./codex-to-claude.md#auto-mode-and-prompt-caching).

## `API Error: Request timed out` (or `500`) with an Ollama profile

The model did not get through Claude Code's 25k–40k-token first request before
it gave up. alc sets `API_FORCE_IDLE_TIMEOUT=0`, `API_TIMEOUT_MS=1800000` and
`CLAUDE_STREAM_IDLE_TIMEOUT_MS=1800000` for Ollama, llama.cpp and vLLM profiles
so it waits; retries resume from Ollama's prompt cache, so
the session usually starts on the second attempt either way.

To make the first turn quick rather than merely survivable, see [Local
models](./local-models.md). Check the **Ollama** section of `alc doctor` first:
the model must be pulled, able to call tools, and have at least a 64k context.

## `500 System message must be at the beginning` from llama.cpp or vLLM

The model's chat template refused a system message that was not the first
one, which Claude Code sends to a model it does not recognise. alc turns that
off for `llamacpp` and `vllm` profiles; this appears when Claude Code runs on
such a server some other way, or on a `custom` profile. Use a `llamacpp` or
`vllm` profile, or set
`CLAUDE_CODE_MODEL_CAPABILITIES=-mid_conv_system,-mid_conv_tool_change` yourself.
[Local models](./local-models.md#why-two-more-settings) has the details.

## `404 model 'claude-…' not found` from Ollama

Claude Code asked the server for one of its own model IDs, usually through the
`haiku` alias it uses for background work. alc pins every alias to the
profile's model for Ollama profiles; set the profile's `small_model` to a model
you have actually pulled.

## The model list looks out of date

The catalog syncs from your ChatGPT account once a day, and again as soon as
Codex is upgraded. Sync it now:

```sh
alc models --refresh
```

`alc models` says where the list it printed came from. A line reading
`fallback:` means the account could not be asked and the installed Codex CLI
answered instead — an older Codex is shown fewer models than your account can
actually drive, so that is the line to read first. A model marked as coming
`from the catalog alc ships` is one the answering source did not report and alc
put back: the models alc bundles are a floor, so a source that answers short
costs freshness and never a model.

## `the model may not exist or you may not have access to it`

Two things cause this.

**A GPT model left in Claude Code's settings.** The model a session settles on
is saved to `~/.claude/settings.json` as your default for new sessions, and a
plain `claude` afterwards has no adapter in front of it. alc puts that key back
when a bridged session exits, and when one was killed outright, the next `alc`
command puts back the value you had before it. One you still find is a value
set by hand, one left by an alc older than 1.8.0, or one from a session that
ran under a different `--config-dir`.

```sh
alc doctor            # repairs a killed session's leftover and says so; names any other
alc --codex claude    # clears it on exit; alc passes the model itself
```

**A hub still running an older build.** A hub outlives terminals by design, so
it also outlives an upgrade, and alc refuses to hand a bridged session to a hub
of another version. `alc doctor` names one that is behind:

```sh
alc hub stop
```

## Your apiKeyHelper script is failing

Claude Code says this when `alc claude-credential`, the helper in the
generated settings, exits without printing a credential.

- **Missing session secret.** For a translated API profile, relaunch Claude
  Code through alc. The helper needs the original agent environment.
- **No Codex login.** Run `codex login` and retry.
- **A key only one shell knew.** A profile whose key lives in an environment
  variable is readable by the sessions started from that shell and by nothing
  else, so a background session started later asks and gets nothing. Save it
  with `alc config key <profile>`.
- **The bridge will not start.** `alc bridge serve` runs it in this terminal
  and prints why it would not come up.
- **A route that is gone.** The bridge's record of that Codex profile was
  removed; one `alc --codex claude` writes it again.

`alc doctor` reports the login, the saved keys and the bridge in one pass. The
helper never falls back to your Claude login: a session alc set up either
reaches the provider you asked for or says it could not.

## A background session cannot connect after the bridge moved

A generation bridge's remembered port is part of its frozen settings/origin.
If an unrelated program occupies it while the host is down, alc fails rather
than rotating the token or rewriting that origin. Resolve the conflicting
listener; do not stop another active alc generation just to update. Initial
allocation can use an ephemeral port, and `alc sessions` shows separate owners
and their links.

Legacy keeps its older port-migration behavior. If a legacy bridge returns on a
new port, only its affected legacy sessions need to pick it up:

```sh
claude respawn <id>
```

An alc update itself neither moves old sessions nor requires their restart.

## Sessions I dispatched answer from Anthropic, not Codex

Agent view belongs to the Claude Code you opened it from. Dispatch from a plain
`claude agents` and you get plain Claude Code sessions on your Anthropic login,
whatever alc is doing in another terminal. Open agent view through alc instead:

```sh
alc --codex claude agents
```

Those sessions carry the settings file alc wrote, and keep it every time Claude
Code restarts them. [Background sessions](./background-sessions.md) has the
rest.

## Two notices on every Codex or local-server run

Every print-mode run on a Codex profile, or on an Ollama, llama.cpp or vLLM
one, writes two lines to stderr: one saying
`CLAUDE_CODE_DISABLE_1M_CONTEXT is set, but the 200K limit isn't enforced for <model>`,
and one reading `[claude-code:unrecognized_model]`. Both are Claude Code telling
you it does not recognise the model id alc gave it, which is the point: the
model is a Codex or local model. They are diagnostics, not errors; the session is
working.

Two documented cures exist and alc uses neither. A `modelOverrides` entry would
make Claude Code treat the Codex id as a Claude model for context budgeting,
undoing the real Codex window alc passes it as
`CLAUDE_CODE_MAX_CONTEXT_TOKENS`. `CLAUDE_CODE_AUTO_COMPACT_WINDOW` would
silence the first line by pinning the session to 200K, and then the status
line's percentage stops meaning anything.

## `/model` says `ANTHROPIC_MODEL` overrides my choice

Picking a model in an alc session answers with two lines, the second of them a
warning:

```text
Set model to GPT-6-Astra and saved as your default for new sessions
ANTHROPIC_MODEL is set to GPT-5.6-Sol — new sessions use that while it is set
```

Both are true. Your pick applies to the session you are in, and alc pins the
model for every session it starts, so a later `alc --codex claude` starts on
alc's model again rather than the one you chose. Change what alc starts on:

```sh
alc --codex claude --model gpt-6-astra
alc --codex claude --model gpt-6-astra --save
```

## Watching a background session from a script

`claude agents --json --all` carries both `state` and `status`, and the one
that says whether the work finished is `state`: `working` becomes `done`.
`status` only goes `busy` to `idle`.

A conversation you sent to the background with `←` ends at `state: "blocked"` —
"Needs input" on the card — rather than `done`, because it is a live session
waiting for your next turn.

## `alc update` cannot find the release archive

An installation from before 1.4.0 looks for a second binary that no longer
ships. Use a 2.0.1-or-newer installer for the stable-front migration; if Windows
has the old executable locked, defer or install side-by-side rather than
stopping active work. See [one-time migration](./getting-started.md#one-time-migration-from-older-alc).

## `alc tps` has no measured rows, or old rows are all `N/A`

Older v1/v2 turns, launches, native-history records, and cumulative checkpoints
have no observed request timing. They are not zero-speed requests, and alc
cannot reconstruct past TTFT/TPS. A reused older bridge may keep writing such
turns after the CLI was updated.

The default report selects timed `Request` records before sorting/limiting;
coverage counts explain excluded history. Inspect it with:

```sh
alc tps --include-unmeasured --source all --json
```

For future measurements, start a new session on the new generation; its host
must advertise `request-metrics-v3`. Existing older hosts/sessions can keep
running. Even measured failed/cancelled requests or requests without usage can
still have unavailable individual metrics; see [timing definitions](./usage.md#ttft-and-tokens-per-second).

## A Windows migration is pending, not complete

Old 2.0.0 self-update used an exit-time finalizer. The new payload cannot
retroactively change that old updater. Use a 2.0.1-or-newer installer to bootstrap
the stable front. A locked old entry point causes an explicit error with the
verified payload retained for retry; no new finalizer, process kill, or active
switch is performed. Wait until the old processes exit naturally, or choose
another `ALC_INSTALL_DIR` and invoke that side-by-side path explicitly. After
bootstrap, updates activate a manifest without replacing the front; on Windows
the new generation then replaces the front with its own copy the first time it
runs (see [Update](./getting-started.md#update)).

## A local update bundle fails verification

Keep the complete directory produced by `alc update --download-only BUNDLE_DIR`;
the destination must be new or empty. Keep separate bundles in separate directories.
`alc update --from BUNDLE_DIR --offline` makes no GitHub/network lookup and checks
bounded metadata, archive checksum, platform, and packaged binary version before
activation. Do not bypass a mismatch or run scripts from the bundle; obtain a
fresh verified bundle for this platform. A failed verification leaves the
active generation unchanged. Rollback requires a retained generation and does
not roll back config/credentials or restart hosts.

## A host stop or session prefix is ambiguous

`alc sessions` lists owners and their page URLs across legacy and generations.
Use a full session ID or global `--runtime <id|legacy>` for the intended owner.
When several owners run, `hub stop` and `bridge stop` require an explicit target.
Stopping a bridge can interrupt long requests; `hub stop --drain` ends its
sessions. Do not use either merely as an update step.

## I cannot find the sharing setting in `alc config`

It is the third screen — `Tab`, `Shift+Tab` or the number key moves between
`1 Providers`, `2 Agent defaults` and `3 Sharing & remote`. Share-by-default,
the bind address and the permission ceiling are all there.

Outside the TUI, `alc remote auto-share on` sets the same thing and `alc remote
status` reports it. A row reading `on (inactive)` means sharing itself is off:
run `alc remote on`.

## `alc doctor` reports an invalid `max_permission`

`plan (invalid max_permission "everything")` means the hub will use its
strictest ceiling at startup. Set `max_permission` in `remote.toml` to
`plan`, `ask`, `auto-edit`, `auto` or `full`. Omitting it selects `auto-edit`.
Check `alc remote status` and restart the affected hub when its sessions
finish. See [permission modes](./remote-control.md#permission-modes).

## `alc remote token --rotate` exits 1

Read the reason and treat old tokens as valid until you can confirm rotation.
If alc says it couldn't update the running hub and changed only the page
token files, the hub still accepts old links and rejects new ones. Close
exposed tunnels. Use `alc sessions` to identify the runtime. When its sessions
finish, run `alc --runtime <id|legacy> hub stop`, then rotate again with that
runtime's executable before restarting.
For environment overrides or file errors, see [replacing a link](./remote-control.md#replacing-a-link).

## `alc supports Codex 0.177.3 or newer`

`alc doctor` marks the **codex** row with a warning when the installed Codex
CLI is older than the oldest release alc supports:
`` (0.177.2) · alc supports Codex 0.177.3 or newer · run `codex update` ``.
alc follows Codex forward as it adds models instead of keeping old releases
working, so the fix is to upgrade: `codex update`. Nothing is refused: an older
Codex still launches, and the row does not count as an issue in the summary.
When Codex prints no version, or one alc cannot read, the row shows what it
found and does not guess.

## `--mux needs pairmux 1.10.0 or newer`

`--mux` runs the agent inside pairmux, and needs **1.10.0 or newer** on PATH, or
the binary named by `ALC_PAIRMUX`. When there is none, alc says so and names the
install command; when the one it finds is older, it says
`` `--mux` needs pairmux 1.10.0 or newer, and the pairmux alc found is X.Y.Z, at … ``
followed by the one command that fixes it for that install: `uv tool upgrade pairmux`
for one uv installed, `brew upgrade --cask pairmux` for a Homebrew cask,
`uv tool install --force pairmux` for any other, and, when `ALC_PAIRMUX` named it,
pointing `ALC_PAIRMUX` at a newer one. Install or upgrade it, then open a new
terminal:

```sh
uv tool install pairmux                                  # or: uv tool upgrade pairmux
brew install --cask treeleaves30760/pairmux/pairmux      # macOS (or: brew upgrade --cask pairmux)
```

or use the installer at [pairmux.treeleaves30760.com](https://pairmux.treeleaves30760.com).
The **pairmux** row of `alc doctor` says which version it found, where, and the
same fix, and
`alc --dry-run --share --mux <agent>` prints a `mux:` line that says whether the
session would start. If you would rather not install it, drop `--mux`;
[remote control](./remote-control.md) works without it, the size is then your
terminal's and the page scales the agent's screen to fit.

## `the running hub (alc …) predates --mux`

The hub was started by an older alc that does not know `--mux`. Run
`alc hub stop` once its sessions are done and retry, or drop the flag.

## A `--mux` session that is slow to appear, or never does

Every step of a `--mux` start waits on a pairmux command - `pairmux version`,
`pairmux new` (which also starts the session's server), the hub's own attach,
and `pairmux kill` when something fails - and each has a limit: 30 seconds
for the quick ones, 90 for `pairmux new`, 60 for a stop. A step that runs out
is stopped, and `alc --share --mux` prints which one it was instead of waiting
on. After five seconds of waiting, alc says that it is waiting and where the
hub's log is: `hub.log` in the runtime's run directory (the path is in the
message). The hub writes a line there for each step of a `--mux` start with
how long it took, for a step still running after five seconds, and for every
start that failed and why - so a slow or stuck start can be read back
afterwards. The log holds alc's and pairmux's own messages, never a launch's
environment or arguments. Once `hub.log` reaches 512 KiB, the next write
renames it to `hub.log.1` and starts a new log.

## Secrets in output

`alc --dry-run` redacts API keys and auth tokens, `alc config show` prints only
whether a profile has a key, and `alc usage` never prints a credential of any
kind. The hub masks the session secret in mirrored output. agy's own logs
may contain it in a URL path, so redact that path before sharing logs.

## What `alc doctor` checks

`alc doctor` reports the environment and credential paths, all nineteen agent
binaries (with Codex's version, and a warning when it is older than the
[minimum alc supports](#alc-supports-codex-01773-or-newer)), every provider profile against all nineteen agents, the resolved
per-agent defaults, a leftover GPT model pinned in `~/.claude/settings.json`,
the Codex bridge's model, effort, context choice and `codex login` state, and
the Antigravity CLI: agy's binary, the profile, the model source, a line on how
other agents hand agy tasks through `alc mcp agy`, and a dimmed warning that
`alc --codex agy` changes the official client's endpoint, which Antigravity
does not sanction. alc never reads agy's login, so there is no login row.

It also checks an enabled Ollama, llama.cpp or vLLM profile against its running
server ([Local models](./local-models.md)), the pairmux it would use for `--mux`,
and the remote-control posture — then prints a summary of issues with a fix for
each, and exits non-zero when it finds one.

The slow checks (Codex's version and login, each local model server, pairmux)
run at the same time and the report still prints in this order, so `doctor`
takes about as long as its slowest check rather than all of them added up.
A local server that is not running costs nothing to find out: on Windows a
connection to a port on this machine that nobody listens on is normally
refused only after two seconds of retries, and alc asks without those retries,
so the answer comes back in about a millisecond. A server that is running but
slow to answer still has the full timeout. The same goes for launching an agent
on a local profile, which asks the server for its context window first.
`doctor` also re-hashes the running alc executable in full: ordinary commands
trust a recorded hash for at most a day, and only while the file's size, time
stamps and identity are unchanged ([Update](./getting-started.md#update)), and
`doctor`, like `alc update` and `--rollback`, is where a mismatch is looked for
from scratch. A mismatch is a failing `alc` row under "Agent binaries", with
the fix, and `doctor` exits 1.

## `provider '…' falls back to '…', which cannot be used`

The launched profile lists a [fallback](./configuration.md#fallback-profiles)
alc cannot reach from this shell: it has no API key, it names no model, its
Codex login is missing, or it is a `codex` profile on the same login as the
session. The
message after the colon says which. Fix that profile, or take it off the list
with `alc config upsert <name> --fallback ''`.

`alc bridge status` printing `fallback  codex's fallback … could not be set up`
is the background bridge saying the same about its own environment: usually a
key that only exists in an environment variable the bridge never saw. Save it
with `alc config key <name>`, then `alc bridge stop` so the next session starts
a bridge that reads it.
