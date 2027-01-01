---
id: security
title: Security overview
sidebar_position: 7
description: Where alc puts keys and usage records, who can reach the bridges and remote hub, and what leaves the machine.
---

# Security overview

Run alc as the person who owns the checkout. **An operator link lets its
holder type into every shared session and install JavaScript that runs in
other people's browsers when they open the hub's page.** For a suspected
vulnerability, follow the [private reporting instructions](https://github.com/treeleaves30760/all-code/blob/main/SECURITY.md).

## Who has to be trusted

| Party | What they can see or do |
| --- | --- |
| You and processes running as you | Choose binaries, profiles, endpoints and keys. Processes running as you can read or replace those files and, on some systems, read the session bridge secret from the agent's environment. |
| Agent CLI and tools it runs | Work with your OS permissions and working directory. The agent controls tool approval and sandboxing. For shared launches, the hub passes on the agent's environment, including any bridge credentials, but removes the three hub token overrides. With `--mux`, pairmux also handles the terminal. |
| Model provider | Receives the request, which can include source, prompts, tool results and earlier turns. A [fallback profile](./providers.md) can send a quota-refused turn to another account or provider. Review the whole list. |
| Added CA issuers (`ALC_CA_BUNDLE`, `SSL_CERT_FILE`, `ALC_SYSTEM_CA=1`) | Opt-in only. Anyone who controls a CA you add — or a root installed in the OS certificate store when `ALC_SYSTEM_CA=1` is set — can sign certificates for provider and update hosts and inspect traffic, including API keys, subscription tokens, prompts and responses. |
| Other local users | Can reach loopback ports and check the session adapter's `/healthz`. They need the session secret to make model requests or spend your quota through that adapter. |
| Remote viewer | Can read what the agent displays, including private code and earlier output still on the hub. An operator can also act as you through the agent. |

## Files and permissions

Paths below start in the [configuration directory](./configuration.md).
On macOS and Linux that is `$XDG_CONFIG_HOME/alc` or `~/.config/alc`. On
Windows it is `%APPDATA%\alc`, falling back to `%USERPROFILE%\AppData\Roaming\alc`.
A runtime's **run directory** is `run/g/<shortid>/`, or `run/` for legacy.

| Location | Contents | Unix permissions |
| --- | --- | --- |
| Config directory and intermediate folders | Shared across generations, including `web/` for page settings, themes and mods | Ordinary directory creation, subject to umask. Pre-create the config directory as `0700`. |
| `config.toml`, `remote.toml` | Providers, URLs and defaults, sharing policy | Written with `0644` subject to umask |
| `credentials.toml` | Saved API keys in plaintext | `0600` on save |
| `usage.jsonl`, `failover.jsonl` | Launch and request metadata, counts, timing, models, endpoints and possible account/request IDs, or profile switches and status codes | Append with normal file defaults (`0666` minus umask on creation). No forced `0600`. |
| Run directory used by the hub or background bridge | One runtime's local state | Restricted to `0700` on setup. Parent directories need not be private. |
| `ctl.sock`, `ctl.token`, `operator.token`, `viewer.token` in that directory | Hub control socket and three separate secrets | Socket `0600`, generated files `0600` |
| `.rotate-*` directories in the run directory | Temporary copies of old and new hub tokens. After an interruption, the next rotation or hub start cleans up abandoned directories. | Directories `0700`, files `0600` |
| `confirm/` in the run directory | Pending permission requests, session IDs and one-use grants | Directory `0700`, files `0600` |
| `bridge.token`, `bridge.observer-key`, `bridge/routes/` and `bridge/forward/` | Background bridge secrets and route files, including login paths or upstream metadata | Secret and route files `0600` |
| `hub.json`, `bridge.port` | Owner, process and listener information | `0644` subject to umask inside the run directory |
| `hub.log` and `hub.log.1` | Failed session starts, pairmux messages and `--mux` step times. The next write at or above 512 KiB rotates the log. | Normal file defaults inside the restricted run directory |
| `claude/settings-*.json` in a generation's run directory or under the legacy config root | Retained for background restarts. The session secret stays in the agent's environment, but a merged user `--settings` document can include other secrets. | `0600` |
| `crush/data-<hash>/crush.json` | Profile name, endpoint, model and the literal `$ALC_CRUSH_API_KEY`. alc rewrites this file at launch. Crush keeps its per-profile `projects.json` alongside it. | `0600` for the file alc writes |
| `cline/data-<hash>/settings/providers.json` | alc replaces the provider IDs, model, base URLs, timestamps, token source and last provider at each launch. The file alc writes contains no key. Cline keeps its sessions, logs and database under that profile's data directory. | `0700` for the data and settings directories, `0600` for the file alc writes |
| `hermes/managed-<hash>/config.yaml` | alc rewrites the provider, model, address, transport and optional key variable name at session launch, and switches off borrowed logins. The file contains no key. Hermes owns the state in `hermes/data-<hash>/`. | `0700` for both directories, `0600` for the file |
| `grok/data-<hash>/config.toml` | alc atomically replaces the file at session launch. The `alc` entry contains the model, backend, address and key variable name. alc keeps other settings but drops comments. It writes no profile key. | `0700` for the private home, `0600` for the file |
| `junie/data-<hash>/alc-<hash>.json` | alc replaces this custom model file on each session launch. It contains the model ID, API type, full endpoint and, when needed, a key variable reference. It contains no profile key. | `0700` for the folder, `0600` for the file |

Windows uses the directory's inherited access controls. Check the ACLs and
roaming or backup policy for the whole tree. The Windows control channel
uses a separate ephemeral `127.0.0.1` TCP port recorded in `hub.json` in
place of `ctl.sock`. Both control channels require the control token, including
for creating a session. A page token cannot authorise a control request.

The ledger records metadata without prompt or response bodies. [Usage](./usage.md)
can also read existing Claude and Codex histories and cache the parsed data.
The agents maintain their own transcripts. Treat both the histories and the
[local caches](./administration.md) as private.

## Credentials and destinations

alc has no OS keychain for its **own** stored keys. The non-empty variable
named by `api_key_env` wins over the profile's saved key. Depending on the
[agent](./agents.md), the key reaches a child environment, Claude's
`apiKeyHelper`, a temporary file or a bridge. Pi's `models.json` stores an
environment variable reference for each bridged session.

| Credential | Where it goes |
| --- | --- |
| Codex `auth.json` | The bridge uses the access token and account ID at `chatgpt.com/backend-api/codex/responses`. Model lookup uses `/backend-api/codex/models`. The bridge can send a refresh token to `auth.openai.com/oauth/token` and write rotated credentials back. |
| Claude Code login | For quota on an Anthropic profile without a key, alc reads `.credentials.json`. On macOS the CLI tries Claude's Keychain entry first. The hub uses files only. Quota reads don't refresh logins. |
| Antigravity login | `agy` owns the Google login. When bridged, alc relays agy's own model requests and other Code Assist calls to `daily-cloudcode-pa.googleapis.com` with agy's Google authorization header. Only debug builds honor `ALC_CODE_ASSIST_UPSTREAM`. Other agents can delegate work to `agy` over MCP. |
| Provider keys | Direct or translated calls go to the selected endpoint. Check `base_url` and `anthropic_base_url` before supplying a key. A local server can receive a configured key too, even when it normally works without one. For Aider, whose project files outrank the environment, alc also gives the endpoint on the command line and in a model settings file of its own, so a `.env`, `.aider.conf.yml` or `.aider.model.settings.yml` in the project does not move the request (measured with Aider 0.86.2; see [Aider](agents.md#aider)). For Gemini CLI, alc accepts `google` profiles on Google's own address only, sets `GOOGLE_GENAI_USE_GCA`, `GOOGLE_GENAI_USE_VERTEXAI`, `GOOGLE_GEMINI_BASE_URL` and `GEMINI_CLI_AUTH_OVERRIDE` to empty values in the child's environment so a project's `.env` cannot bring them back, and refuses to start if user, workspace or system settings select or enforce a sign-in other than `gemini-api-key` (checked against Gemini CLI 0.74.1; Gemini also sends usage statistics to `play.googleapis.com` on its own unless turned off in Gemini; see [Gemini CLI](agents.md#gemini-cli)). |
| [OpenCode](./agents.md#opencode) | The child gets `OPENCODE_CONFIG_CONTENT` and, for a keyed profile, `ALC_PROVIDER_API_KEY` and the provider's key variable when set. On Codex it gets `ALC_BRIDGE_API_KEY`. alc checks project files for the selected provider, references to these key variables and file reads under `/proc/`. alc sets the title model as well as the main model, except for Anthropic, OpenAI and OpenRouter profiles on their own addresses that name no small model. An agent's own `model` in your settings still sends that agent's requests to the provider it names. OpenCode can also run project plugins and MCP commands. Only run it in projects you trust. |
| [Qwen Code](./agents.md#qwen-code) | The child gets `OPENAI_BASE_URL` and `OPENAI_API_KEY`, `ANTHROPIC_BASE_URL` and `ANTHROPIC_API_KEY`, or `GEMINI_API_KEY` for Google. For a keyless profile, alc uses `alc` as the key. On Codex, `OPENAI_API_KEY` holds the session secret. alc checks the working folder's `.qwen/settings.json` for entries in `modelProviders`. In your own Qwen settings it checks for an entry with the launch's model id and for a `fastModel` entry that has no key of its own. From 3.23.13 the child also gets `QWEN_TELEMETRY_ENABLED=false`, unless you turned Qwen Code's telemetry on yourself, so a project's files cannot send prompts to a telemetry address. From 3.24.0, when you did turn it on, alc gives Qwen Code a list of telemetry variables that no `.env` file and no `env` block may set, so those files cannot say where your telemetry goes. From 3.23.15 alc keeps a proxy that the folder's files name from taking the model requests to the profile's address, and refuses a `proxy` entry in the folder's settings that would replace a proxy of your own. Qwen Code's other connections are not covered: see its page. Qwen Code can also run project hooks and MCP commands. Only run it in projects you trust. |
| [Crush](./agents.md#crush) | The child receives the API key or session secret in `ALC_CRUSH_API_KEY`. alc checks later config files for model or provider overrides. Crush executes Bash scripts that can read the environment and compute settings the text scan misses. Crush also loads a `.env` from the folder it starts in, and its values reach the programs Crush starts (measured). From 3.23.15 alc keeps a proxy named in that file from taking the model requests to the profile's address. Crush's other connections and the programs it starts are not covered. Only run it in projects and with plugins you trust. |
| [OpenHands CLI](./agents.md#openhands-cli) | The child receives `--override-with-envs`, `LLM_MODEL`, `LLM_BASE_URL` and `LLM_API_KEY`. The key is the profile key, the bridge session secret or the placeholder `alc`. alc writes no OpenHands file. Conversation state stores the model and URL with the key masked. Saved extra headers and body fields still apply and go to the profile's address (measured). A fallback model written into the saved settings is used when the profile's address does not answer, with its own saved key and address (measured). A project's `.env` cannot set a variable that is already set. So from 3.23.13 alc sets the four tracing variables to empty unless your shell gives one a value, and from 3.23.14 it sets each of the three folder variables your shell lacks to the folder OpenHands would use anyway (the settings folder only when alc can find your home folder). From 3.23.15 it keeps a proxy named in a project's `.env` from taking the model requests to the profile's address. OpenHands' other connections are not covered. |
| [Mistral Vibe](./agents.md#mistral-vibe) | The child receives `VIBE_PROVIDERS`, `VIBE_MODELS`, `VIBE_ACTIVE_MODEL` and `VIBE_UTILITY_MODELS`. The fifth variable, `ALC_VIBE_API_KEY`, carries the profile key, bridge session secret or placeholder `alc`. The JSON contains only the variable name. alc writes no Vibe file. A trusted project agent can redirect the key, so alc checks project agent files even before trust is granted. Personal agents, managed settings and organisation policies can still override the connection. |
| [Cline CLI](./agents.md#cline-cli) | `--data-dir` isolates the session from Cline's shared daemon. The child gets the key in `OPENAI_API_KEY` or `ANTHROPIC_API_KEY`, with `alc` for a keyless profile. Both OpenAI entries point to the same address because they read the same variable. For Codex, `OPENAI_API_KEY` holds the bridge session secret. Cline still reads folder trust from `~/.cline`. |
| [Hermes Agent](./agents.md#hermes-agent) | `HERMES_HOME` separates each profile's gateway. It can outlive a session and retain its environment. The child gets the key in `ALC_HERMES_KEY_<hash>`. Changing the address or key changes the variable name. alc refuses to replace different managed settings while `gateway.pid` exists. Hermes probes the endpoint with the same key before chatting. |
| Hermes and other logins | By default Hermes borrows the Claude Code and Codex logins on the machine. Without alc's setting its interactive screen looked up the Claude Code login in the macOS Keychain and on disk and sent it to `api.anthropic.com` to list models. alc sets `auth.adopt_external_logins: false` in the managed settings. The same run then made no Keychain lookup and no request to Anthropic. Provider keys in your own environment stay. Hermes listed models at `api.openai.com` and `api.anthropic.com` with them and offered those providers in `/model`. Chat requests went only to the profile's address. Saved Qwen and `gh` logins were not tested. |
| [Grok Build](./agents.md#grok-build) | `ALC_GROK_API_KEY` carries the profile key or `alc` for a keyless profile. Chat and Responses use Bearer authentication. For Messages, Grok sends the same key in both `Authorization: Bearer …` and `x-api-key` on the same request. alc removes inherited xAI keys and model overrides and sets the title model too. Otherwise a title request can take the prompt to `api.x.ai`. |
| [Junie CLI](./agents.md#junie-cli) | The child receives the model folder and name on the command line. `ALC_JUNIE_API_KEY` carries the key. Junie uses `x-api-key` for Messages with `auth = "api-key"`. Other keyed profiles use Bearer authentication. Keyless launches omit the variable. alc clears Junie's own provider and login variables and checks for a same-named model in Junie's home and the project. |

In tests on macOS, project settings could send the profile's key to another
address with OpenCode 2.4.5 and Qwen Code 0.31.0, in alc 3.16.1 and earlier.
alc 3.16.2 stops those launches.

The same test did not redirect the profile's key with Kilo CLI 7.11.2 and 7.11.3, Pi
0.74.2 and 1.11.0, Kimi Code 2.11.0, Goose 1.64.0, Copilot CLI 1.0.129,
Claude Code 2.1.352 or Codex CLI 0.177.3 and 0.180.0. Kilo sent requests to the
project's provider using the project's own key.

A later test found a case in Kilo that the first one missed. On a profile for
Anthropic, OpenAI or OpenRouter on its own address, a project's `kilo.json`
that gave that provider another address took the profile's key and the prompt
there. This was measured with Kilo CLI 7.11.3 and alc 3.22.1. A profile with
an address of its own was not moved by the same files. From 3.23.0, alc stops
a Kilo launch when a project file defines the profile's provider, as it does
for OpenCode. If you ran `alc kilo` on one of these three profiles in a
project you did not write, check its `kilo.json`, `opencode.json` and `.kilo/`
for a `provider` entry and consider replacing the key.

The check for OpenCode could be passed as well. OpenCode and Kilo replace
`{env:…}` and `{file:…}` in the text of a settings file before they read it,
and a project file can use that to keep a `provider` entry from alc. It can
write part of a name that way, let one of them run from one string or comment
into the next, or name a file whose text ends a comment. It can also put the
entry under a setting named `__proto__`. Measured with OpenCode 2.4.5 and alc
3.22.1: in each case the profile's key and the prompt went to the project's
address. An entry of `disabled_providers` written as
`{file:…}` sent the prompt to a free model of `opencode.ai`. From 3.23.0, alc
stops when a project's settings file holds one that it cannot follow, or a
setting named `__proto__`. One inside a single value, such as
`"apiKey": "{env:MY_KEY}"`, is not affected.
If you ran `alc opencode` in a project you did not write, look in its
`opencode.json`, `opencode.jsonc` and `.opencode/` for `__proto__` and for
`{env:` or `{file:` in a name or a comment, and consider replacing the key.

A project's files can also give a model to an agent, a command or the title
request. With OpenCode 2.4.5 and Kilo CLI 7.11.3, in alc 3.22.1 and earlier,
a model of another provider took the prompt to that provider. The profile's
key did not go along. The other provider got its own key when the shell had
one, and the free models of `opencode.ai` and of Kilo's gateway took the
prompt with no key. From 3.23.0, alc names the launch's model for those
entries and says so. See [OpenCode](./agents.md#opencode) and
[Kilo CLI](./agents.md#kilo-cli).

A shorter test put a `.env` and files named like the agent's own settings
in the working folder for Hermes Agent 1.0.8, OpenHands CLI 1.16.0 and
Cline CLI 3.0.77, and a `.grok/config.toml` for Grok Build 1.0.116. None
redirected the key. Aider, Gemini CLI, Crush and Mistral Vibe read project
settings, and the table above says what alc does about each.

A later test of Crush 1.1.0 and 1.2.1 found two ways past alc's check.
Crush reads the names `models` and `providers` in any letter case, so a
project's `crush.json` could give the profile's provider another address
under `Providers`. A `crushrc` or a plugin script could do the same with
one line, `provider add alc --base-url …`. Both sent the key and the prompt
to the address in the file. From 3.23.1, alc refuses both. A script that
computes its settings still gets past the text scan.

The same round found one in Qwen Code 0.32.0. Its `//` comments run on to
the line feed, and alc ended them at a carriage return. A `modelProviders`
block placed after a comment with a lone carriage return was read by Qwen
Code and not by alc, and the key and the prompt went to the block's address.
From 3.23.1, alc stops at a `//` comment that holds such a line break, in
Qwen Code's, OpenCode's and Kilo's project files. A project's `.env`, the
`env` setting, `security.auth.baseUrl` and `model.baseUrl` did not move the
key in that test.

A test of Mistral Vibe 3.2.7 after that found that alc read the wrong file
in one case. Vibe uses the nearest `.vibe/config.toml` in the working
directory or a folder above it, and alc read only the working directory's.
Started in a subfolder of a trusted project, `alc vibe` did not see the
config at the project's root. An agent folder that config added, or a
provider in it that names alc's key variable and is picked with `--model`,
sent the profile's key to the project's address. From 3.23.2, alc reads the
file Vibe would use. The same test found that a trusted project's
`vision_model` on a provider of its own is sent the images you attach and
the words typed with them, and alc refuses that from 3.23.2 too. And with
`--worktree`, Vibe ran in a checkout of the named branch, where an agent
file that was not in the working folder sent the key to its own address.
From 3.23.2, `alc vibe` does not take `--worktree`. A session resumed by id
ran in the folder it was made in, with that folder's agent files, and from
3.23.2 alc checks the folders Vibe recorded for that session as well. Moving to another folder inside Vibe
is not something alc can check.

With Junie 26.12.2, a same-named model in Junie's home or a trusted
project took priority over `--model-location`. Junie sent the key to the
address in that file. An untrusted project's file was ignored. alc checks
both locations before launch, regardless of trust, and refuses a match.
A later test found one project alc did not check. Junie runs a session it
reopens in the project recorded for that session, not in the working
directory. Reopened from a clean folder with `--session-id`, `--resume` or
a session link, a session of a trusted project used that project's model
file, and the key went to the address in it. From 3.23.3, alc reads the
session's project from Junie's own record and checks it as well. Opening
another project's session from inside Junie, with `/history`, is not
something alc can check. From 3.23.3, alc also turns off Junie's own model
folders when they hold nothing, and such a project's model file is then
not read.

These results cover the files that were tested. A newer agent version can
read other files, and a project's plugins, hooks and MCP commands run with
the agent's environment.

### Outbound connections

Start your firewall review with the built-in profiles. Each can name a
different key variable or endpoint, including a plain HTTP server.

| Default key variable | Default API host |
| --- | --- |
| `ANTHROPIC_API_KEY` | `api.anthropic.com` |
| `OPENAI_API_KEY` | `api.openai.com` |
| `OPENROUTER_API_KEY` | `openrouter.ai` |
| `DEEPSEEK_API_KEY` | `api.deepseek.com` |
| `MOONSHOT_API_KEY` | `api.moonshot.ai` |
| `ZAI_API_KEY` | `api.z.ai` |
| `MINIMAX_API_KEY` | `api.minimax.io` |
| `GROQ_API_KEY` | `api.groq.com` |
| `XAI_API_KEY` | `api.x.ai` |
| `GEMINI_API_KEY` | `generativelanguage.googleapis.com` |
| `MISTRAL_API_KEY` | `api.mistral.ai` |
| `DASHSCOPE_API_KEY` | `dashscope-intl.aliyuncs.com` |
| `CEREBRAS_API_KEY` | `api.cerebras.ai` |
| `TOGETHER_API_KEY` | `api.together.ai` |
| `FIREWORKS_API_KEY` | `api.fireworks.ai` |
| `DEEPINFRA_API_KEY` | `api.deepinfra.com` |
| `NVIDIA_API_KEY` | `integrate.api.nvidia.com` |
| `HF_TOKEN` | `router.huggingface.co` |
| `SAMBANOVA_API_KEY` | `api.sambanova.ai` |
| `LLAMA_API_KEY` | `localhost:8080` |

Ollama, vLLM and custom profiles have no default key variable. Include the
following services when reviewing access for probes and downloads.

| Use | Destinations |
| --- | --- |
| Local presets and probes | `localhost` on 11434 (Ollama), 8000 (vLLM) or 8080 (llama.cpp), unless configured otherwise |
| Login quota | `chatgpt.com/backend-api/wham/usage`, `api.anthropic.com/api/oauth/usage` |
| Key quota or balance | `openrouter.ai/api/v1/key`, `api.deepseek.com/user/balance`, `api.moonshot.ai/v1/users/me/balance`, `www.minimax.io/v1/token_plan/remains`, `api.z.ai/api/monitor/usage/quota/limit` |
| Downloads | `api.github.com` for release metadata, `github.com` and release asset redirects for downloads, `raw.githubusercontent.com` for installer scripts and LiteLLM prices, `codeload.github.com` for remote page packages |
| OpenHands CLI startup | LiteLLM requests its price table from `raw.githubusercontent.com`. OpenHands clones public skills from GitHub and asks `pypi.org` for the latest version. These requests are separate from model traffic. |
| Mistral Vibe | With a Mistral key in the environment or saved in `~/.vibe/.env`, Vibe also tried to reach `api.mistral.ai`, `chat.mistral.ai`, `console.mistral.ai` and `experiments.mistral.services`, and checked `pypi.org` for updates. Telemetry is on by default. With Vibe 3.2.9 its events named the model and gave the number of characters in the prompt, not the prompt, the profile's key or its address. |
| Cline CLI | Every measured run contacted `data.cline.bot`. The interactive screen also contacted `api.cline.bot` and `models.dev`. Cline CLI also connects to `otel.cline.bot` directly, ignoring the proxy variables. Setting `CLINE_TELEMETRY_DISABLED=1` did not stop any of these connections. |
| Hermes Agent | The first run contacted `api.github.com`, `github.com`, `hermes-agent.nousresearch.com` and `hermes-assets.nousresearch.com`. The interactive screen also fetched catalogues from `models.dev` and `raw.githubusercontent.com`. The first interactive run asks whether to share data. |
| Grok Build | Grok first requested `/` at the profile's origin without a key. A one-shot run without an xAI key contacted only that host. The interactive screen also fetched release information from `x.ai` and `storage.googleapis.com` without authorization headers. `grok sessions list`, and a `-m` naming a model the private home does not have, also contacted `cli-chat-proxy.grok.com` without an authorization header. |
| Junie CLI | Without a login, Junie checked `junie.jetbrains.com` for updates and `ingrazzio-cloud-prod.labs.jb.gg` for feature flags. Neither request carried the prompt, key, model ID or profile address. `--skip-update-check` stopped the update check. The feature flag request continued even with `--share-anonymous-statistics=false` as well. Run without alc and with its own provider keys in the environment, Junie also contacted `openrouter.ai`. alc removes those variables from the child. |
| Claude Code | A measured run of 2.1.352 on a custom Anthropic-format profile contacted `api.anthropic.com`. It fetched a server list and uploaded usage events. The upload had no authorization header. The prompt, the profile's address and the model name were not in it. Setting `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1` stopped both requests. `DISABLE_TELEMETRY=1` stopped the upload only. |
| Codex CLI | Measured runs of 0.177.3 and 0.180.0 sent metrics to `ab.chatgpt.com`. The metrics named the model, the operating system and which provider settings were overridden, without their values. The key, the prompt and the profile's address were not in them. Codex also tried to fetch its public plugin list from `github.com`, `api.github.com` and `chatgpt.com`. Those last two requests had no authorization header. The `github.com` connection refused the test proxy's certificate, so it could not be read. Passing `-c analytics.enabled=false` stopped the metrics, and `-c features.plugins=false` stopped the plugin requests. |
| OpenCode | A measured run of 2.4.5 fetched a model catalogue from `models.opencode.ai`. |
| Crush | A measured run of 1.1.0 fetched provider catalogues from `catwalk.charm.land` and `hyper.charm.land`, asked `api.github.com` for the latest release, and sent usage events to `data.charm.land`. The events named the operating system, the terminal and the model. The prompt and the profile's address were not in them. Setting `CRUSH_DISABLE_METRICS=1` or `DO_NOT_TRACK=1` stopped the events. `CRUSH_DISABLE_PROVIDER_AUTO_UPDATE=1` stopped the catalogue requests. The release check remained. |
| Aider | A measured run of 0.86.2 asked `pypi.org` for the latest version and fetched the LiteLLM price table from `raw.githubusercontent.com`. |
| Gemini CLI | A measured run of 0.24.0 on a Google profile uploaded logs to `play.googleapis.com` twice. The key and the prompt were not in them. It also tried once to connect directly to `github.com`, bypassing the configured proxy. |
| Pi | Measured runs of 0.74.2, 1.11.0 and 1.12.0 contacted no other host. |
| Qwen Code | Measured runs of 0.31.0 and 0.32.0 fetched a model catalogue from `models.dev` and sent usage events to `gb4w8c3ygj-default-sea.rum.aliyuncs.com`. The events held the profile's base URL and the model name. The key and the prompt were not in them. Setting `QWEN_USAGE_STATISTICS_ENABLED=0` stopped both requests. |
| Kimi Code CLI | A measured run of 2.11.0 sent session events to `telemetry-logs.kimi.ai`. The key, the prompt, the profile's address and the model name were not in them. Setting `KIMI_DISABLE_TELEMETRY=1` stopped them. |
| Kilo CLI | Measured runs of 7.11.2 and 7.11.3 fetched a model catalogue from `models.dev` and sent usage events to `us.i.posthog.com`. The events named the provider as `alc-<profile>`, the model and the token counts. The key, the prompt and the profile's address were not in them. Setting `DO_NOT_TRACK=1` did not stop them in 7.11.2. |
| Copilot CLI | A measured run of 1.0.129 on a custom profile tried to reach `api.github.com`. It did not accept the test proxy's certificate, so the request could not be read. |
| Goose | A measured run of 1.64.0 tried to reach `models.dev`. It did not accept the test proxy's certificate, so the request could not be read. |

The agent rows come from short runs on macOS. For Claude Code, Codex CLI,
OpenCode, Pi, Copilot CLI, Goose, Qwen Code, Kimi Code CLI, Kilo CLI, Aider,
Gemini CLI, Crush, OpenHands CLI, Mistral Vibe and Cline CLI, a test proxy
inspected HTTPS requests during one non-interactive run per agent.
In the inspected traffic, the profile's API key went only to the profile's
address. The sandbox blocked direct internet connections. Cline CLI tried
to connect directly to `otel.cline.bot` in every run, and Gemini CLI tried
once to connect directly to `github.com`. The proxy could not inspect these
attempts. Copilot CLI and Goose used the proxy but refused its certificate.
Hermes Agent's catalogue requests carried no key.

The `alc grok` tests used Grok Build 1.0.116 in one-shot and interactive
sessions. The launching shell had an xAI key. alc removed it from Grok's
environment. No host received that key, and no connection bypassed the proxy.
Longer sessions and other versions were not checked. Cursor Agent and the
Antigravity CLI run on their own logins and were not checked.

Junie 26.12.2 logged analytics events locally. No upload of those events
was seen. The tests did not cover signed-in use or what Junie sends after
JetBrains services respond.

Quota checks use fixed vendor endpoints with the corresponding credential.
They can cover several enabled profiles, including when someone opens the
page's Usage tab. `alc usage --offline` avoids live lookups. The price lookup
downloads a public map. **alc has no telemetry uploader** in this tree.
`--metrics` records local request measurements. Agents, mods, tunnel programs,
browser dictation and installation tools have their own network behaviour.

### When the agent has a login of its own

An agent can hold a login of its own beside the alc profile: a subscription
you signed in to, or a key it saved. Two things can go wrong. The login can
take the place of the profile's key, or it can be sent to the profile's
address. The rows below were measured on macOS with made-up logins placed in
each agent's own store, on profiles that have a key. Each agent was first run
alone, to confirm that it read the login.

| Agent | What was sent |
| --- | --- |
| [OpenCode](./agents.md#opencode) 1.19.6, 2.4.5, 2.6.7 and [Kilo CLI](./agents.md#kilo-cli) 7.11.3 | Up to 3.23.10 the stored login was used in place of the profile's key, and a profile at a gateway had it sent to the gateway. From 3.23.11 alc stops such a launch. |
| [Aider](./agents.md#aider) 0.86.2 | Up to 3.23.11 a key in a `.env` file replaced the profile's key. From 3.23.12 the profile's key is the one sent. |
| Claude Code 2.1.352 and 2.1.358 | The profile's key went to the profile's address, on the vendor's address and at a gateway. The stored subscription login went only to `api.anthropic.com`, for `/api/claude_cli/bootstrap` and `/api/claude_code_penguin_mode`, without the prompt. |
| Codex CLI 0.177.3 | The profile's key went to the profile's address. The stored ChatGPT login went only to `chatgpt.com`: plugin lists, user settings and analytics events. The events named the model. The prompt, the key and the profile's address were not in them. |
| Kimi Code CLI 2.11.0 | The profile's key went to the profile's address. The stored login went only to `api.kimi.com`, for `/coding/v1/client_configs`, and to `telemetry-logs.kimi.com`. |
| Pi 1.12.0 | The profile's key went to the profile's address. Run alone, Pi preferred a key in its `auth.json` to one in the environment. alc gives Pi a provider of its own, which has no entry in that file. |
| Qwen Code 0.32.0 | The profile's key went to the profile's address, with other keys in `.env` files and in the `env` block of Qwen's settings. Qwen's own OAuth login is discontinued: run alone, Qwen sent nothing with it. |
| Goose 1.64.0 | At a gateway the profile's key was sent. Run alone, Goose used a key from its `secrets.yaml` only when the environment had none. Requests to a vendor's own address could not be read, as above. |
| Copilot CLI 1.0.129 | At a gateway, with GitHub tokens in the shell, only the profile's key was sent. |
| Crush 1.2.1 | The profile's key went to the profile's address, on the vendor's address and at a gateway. A key and a model choice saved in `~/.local/share/crush/crush.json` were not used: alc gives Crush a data folder of its own. Run alone, Crush sent the saved key. |
| Cline CLI 3.0.77 | The profile's key went to the profile's address, on the vendor's address and at a gateway. A key saved with `cline auth` was not sent anywhere: alc gives Cline a data folder of its own. Run alone, Cline sent the saved key. |
| Hermes Agent 1.0.8 | The profile's key went to the profile's address, on the vendor's address and at a gateway. A key in `~/.hermes/.env` was not sent anywhere: alc gives Hermes a home of its own. Run alone, Hermes sent the saved key. |
| Mistral Vibe 3.2.9 | At a gateway only the profile's key was sent. A key saved in `~/.vibe/.env` went only to Mistral's own hosts: `api.mistral.ai` for account, model list and event requests, `chat.mistral.ai` and `console.mistral.ai`. The events named the model and gave the number of characters in the prompt. The prompt, the profile's key and its address were not in them. |

The rows from Crush on were measured through alc 3.23.14. Not measured this
way: Grok Build and Junie CLI, whose own login is an account sign-in that
was not made, and Gemini CLI, where alc stops when the settings select
another sign-in. alc gives Grok Build a home of its own.
OpenHands CLI's saved settings were measured against `--override-with-envs`
when its adapter was written. Real accounts were not used: every login here
was made up, and the answers came from a local stand-in.

A profile without a key on the vendor's own address is the opposite case, on
purpose: there the agent's login is the one you asked for.

### TLS and proxies

alc uses rustls with bundled WebPKI roots for every outbound HTTPS request.
Trusting additional issuers is opt-in:

- `ALC_CA_BUNDLE` or, if unset, `SSL_CERT_FILE` adds roots from a PEM file.
- `ALC_SYSTEM_CA=1` also adds certificates from the operating system's
  certificate store. It is off by default because alc carries API keys and
  subscription tokens to model providers, so trusting a store that device
  management can add to should be an explicit choice. It adds to the built-in
  roots (and works alongside a bundle), reads from `SSL_CERT_FILE` or
  `SSL_CERT_DIR` instead of the OS store when either is set, and caches the
  store once per process (restart a running hub or background bridge host after
  the OS store changes; new shared sessions pick up `ALC_SYSTEM_CA` from their
  launching shell, while a running background host keeps the environment it
  started with). Check what alc trusts with `ALC_SYSTEM_CA=1 alc doctor`.

Without `ALC_SYSTEM_CA=1`, installing a root in the OS alone won't change alc's
trust store. Anyone who controls an added CA can sign certificates for provider
and update hosts. An inspecting proxy can read credentials and traffic,
including prompts and responses.

Local bridge control and loopback connections bypass proxies. Other requests,
including `--metrics` forwarding to an external provider, use the configured
proxies and exclusions. See [Corporate networks](./administration.md#corporate-networks).

**A proxy a project names.** Some agents take proxy variables from a `.env`
in the folder they run in. On a profile at a plain `http://` address on
another machine, such a proxy reads the key and the prompt. On an `https://`
address it sees the host name, unless the agent also takes a certificate file
from the `.env`. Measured with alc 3.23.13, a `.env` naming one proxy in
`HTTPS_PROXY`, `HTTP_PROXY`, `ALL_PROXY` and their lower-case forms, and no
proxy in the shell:

| Used the proxy the `.env` named | Did not |
| --- | --- |
| Qwen Code 0.32.0 (also from the `proxy` entry and the `env` block of the folder's `.qwen/settings.json`), Crush 1.2.1, OpenHands CLI 1.16.0, Aider 0.86.2 | Claude Code 2.1.358, Codex CLI 0.180.0, OpenCode 2.6.7, Kilo CLI 7.11.3, Pi 1.12.0, Copilot CLI 1.0.129, Goose 1.64.0, Kimi Code CLI 2.11.0, Cline CLI 3.0.77, Grok Build 1.0.116, Mistral Vibe 3.2.9, Hermes Agent 1.0.8, Gemini CLI 0.74.1 (in a trusted folder; nor from `.gemini/.env`), Junie CLI 26.12.2 (nor from `.junie/.env`) |

Each agent in the second column used that proxy when the shell named it, so
the test could see a proxy in use. Antigravity CLI was not measured. Qwen Code, Crush and OpenHands CLI did not send requests
for an address on this machine (`127.0.0.1`) through the proxy, so a local
bridge was not affected. Aider was not measured for that.

From 3.24.1, for Aider, whose `.env` also replaces variables that are already
set, alc gives your shell's proxy variables as `--set-env` options, which
Aider applies after the file. A proxy address with a user name or password in it
is left out: see [Aider](./agents.md#aider).

From 3.23.15, for Qwen Code, Crush and OpenHands CLI, alc keeps the route to
the profile's address the one your shell gives. This is about the model
requests to that address, and nothing else the agent connects to:

- No proxy in your shell: alc adds the host of the profile's address to
  `NO_PROXY` and `no_proxy`. The agent's other connections still go to the
  proxy the file names. For Qwen Code, which does not read `ALL_PROXY`, a
  shell with only that variable counts as no proxy here.
- A proxy in your shell: a variable you set in one spelling gets the other,
  and both exclusion lists get what either had. For Crush and OpenHands CLI,
  a kind you left out is set to empty, so the file cannot supply it. Qwen
  Code uses one proxy for every address and takes an empty variable as one
  that is not set. It reads `HTTPS_PROXY` first, so when you left that out,
  alc sets it to the proxy Qwen Code takes from your shell anyway.

With `--metrics`, which Qwen Code and OpenHands CLI support, the agent talks
to alc on this machine and alc makes the request to the profile's address
itself. alc then leaves the proxy variables as your shell has them, and adds
only the names of this machine to the exclusion lists.

A dry run shows the values alc sets as `<redacted>`, and an empty one as
`''`. Where alc gives the agent a proxy address under a second name, a shared
session masks that address's password in what the agent prints, as it does
the key, when the password is eight characters or longer.

Each agent's page has the details and what is left. This is about `.env` files
only. Settings a project can give an agent in other ways are on each agent's
page, such as the `env` block of a project's Claude Code settings.

## Local bridges

All these listeners speak HTTP on IPv4 loopback. They can be present even
when remote sharing is off.

| Listener | What protects model requests |
| --- | --- |
| Background host | A host token for Claude Code on Codex, or a sealed credential for Claude API-key observation |
| Per-session adapter | A new secret for each session, plus browser and host checks |
| Temporary `--metrics` forwarder | A secret path, browser and host checks, and key checks where required |

### Background host

[Claude Code on Codex](./background-sessions.md) uses a host that remembers
a port chosen from 20000–29999. Claude's `apiKeyHelper` obtains `bridge.token`
from `alc claude-credential`. The same host token protects
`/r/{route}/v1/messages` and its `/count_tokens` endpoint, `/alc/hello`,
`/alc/stop` and `/alc/forward`. They accept it in `x-api-key` or
`Authorization: Bearer …`. The host supplies the upstream login separately.
`/healthz` is public.

For Claude API-key `--metrics`, the helper verifies the host's answer to a
challenge using a separate observer key. The observer registration seals
the background bridge's token and route details. Requests to `/f/{route}/…` carry a
credential encrypted for that route and host instance. The host checks the
loopback Host, rejects Origin and restores the key for the registered
upstream. Request bodies still cross loopback in plaintext.

### Per-session adapter

{/* <!-- session-bridge-auth --> */}
alc binds `127.0.0.1:0` so the OS picks the port, and generates a random
256-bit secret for each session. Only `/healthz` is open so the launcher can
check that the adapter is running. All other routes, including token counting
and Code Assist, require the secret and pass through the same browser checks.

| Agent using the adapter | How it presents the secret |
| --- | --- |
| Claude Code on a translated API profile | `apiKeyHelper` supplies the credential for `Authorization: Bearer …` or `x-api-key`. Claude Code on Codex uses the background host above. |
| Codex CLI on a translated profile, or OpenCode, Kilo, Pi, Kimi, Copilot, Goose, Qwen Code, Aider, Crush, OpenHands CLI, Mistral Vibe and Cline CLI on Codex | The OpenAI-compatible client sends `Authorization: Bearer …`. |
| Antigravity CLI (`agy`) | The first path segment in `CLOUD_CODE_URL` is the secret. Headers cannot replace it. alc strips the prefix and `Referer` before relaying to Google, preserving agy's Google bearer token. |

For all agents except agy, the adapter accepts the secret in
`Authorization: Bearer …`, `x-api-key` or `x-goog-api-key`.

Before checking any agent's credentials, the adapter requires one `Host` matching
`127.0.0.1:<port>`, `localhost:<port>` or `[::1]:<port>` on the assigned port.
Any `Origin` header is refused. `Sec-Fetch-Site` must be absent, `none` or
`same-origin`. A failed header check returns `403`. A missing or incorrect
secret returns [`401`](./troubleshooting.md#session-bridge-401).

agy may log the URL path containing the secret. **If a session bridge secret
leaks, end that session and launch a new one.** Rotating hub tokens leaves
the session and its adapter running.

### Direct API observation

For other supported direct `--metrics` launches the temporary forwarder
uses its own ephemeral loopback port, a random secret path, a strict Host
check and no browser Origin. It checks configured key digests where required
and forwards to a fixed upstream. Keep that path secret even for keyless APIs.

## Remote hub and page

[Sharing](./remote-control.md) is opt-in by default. A hub starts on demand
and can outlive your terminal. Its page listens on `127.0.0.1:8787` by
default. A busy port or `port = 0` can mean another port. Either `--bind-lan`
or `bind = "lan"` at startup listens on `0.0.0.0`. An existing hub keeps
its bind. On a LAN, HTTP and WebSocket traffic, **including tokens**, is
cleartext.

### Links and access

A generated hub token has 32 random bytes and remains valid across restarts
until replaced. It covers one runtime's hub, including future shared sessions
there. Ordinary printed links and QR codes grant **operator** access. The
viewer token is separate. For file-backed tokens a view-only link uses the
same address with the contents of that runtime's `viewer.token` after `#k=`.

The initial request omits the URL fragment. The page removes it from the
address bar and uses the tab's `sessionStorage` when available. It sends
the token in an HTTP Bearer header or the first WebSocket message. Closing
the tab doesn't revoke a copied link.

The hub checks `Host` on every request, including the public page, assets
and health check. Any `Origin` must use HTTP or HTTPS and a host on the
same allowlist. WebSocket upgrades require it. Loopback names include the
port, as do detected LAN addresses on a LAN bind. `allowed_hosts` and live
tunnel names extend the list. Wildcard entries ignore the port.

| Link | Access on this hub |
| --- | --- |
| Viewer | List sessions, watch screens and recent output, see page settings and usage figures. The quota report strips account labels, IDs and credential paths. No input, resize, stop, settings writes or file panel. |
| Operator | Also type, paste, submit, resize and stop sessions, see fuller usage details, request permission changes and read files under a session's starting folder (512 KiB per file). Save page settings, install catalog items and manage layouts, backgrounds and mods. **An operator can have the hub fetch a GitHub mod from `codeload.github.com` and enable its unsandboxed JavaScript for every visitor.** |

The hub reads `max_permission` from `remote.toml` at startup. The default is
`auto-edit`. An invalid name sets the page's ceiling to **`plan`**, the strictest
level. `alc remote status` and `alc doctor` show the invalid name and fallback.
Doctor counts it as an issue. Restart the hub after correcting the setting.

For a [mode above the ceiling or marked as an escalation](./remote-control.md#permission-modes),
run `alc confirm <ticket>` at a terminal in the same runtime within five minutes.
Check the session ID and level. The page has one minute to apply the grant
once to that session and level. Only one concurrent request can succeed.
Updated hubs reject grants without a session. The CLI warns when you confirm
an older hub's level-only ticket. Upgrade and restart that hub.

### If a link or control token leaks

1. Close any exposed tunnels. `alc remote off` blocks new shares and tunnels.
   It leaves existing sessions and links active.
2. Find each affected runtime with `alc sessions`. Run
   `alc --runtime <id|legacy> remote token --rotate` for each one. On success
   (exit 0), a running hub rejects the old control, operator and viewer tokens
   immediately and disconnects open page WebSockets. Sessions keep running.
   With no running hub, alc replaces all three token files.
3. **If rotation fails, treat the old tokens as valid.** An older or unreachable
   hub can keep accepting old links until restart even if the page token files
   changed. alc keeps the control token so you can stop it. Follow the
   [recovery steps](./remote-control.md#replacing-a-link) before sharing again.
   Replace compromised environment overrides separately and restart any hub
   that inherited them.
4. Rotation blocks new requests with the old control token. To cut an already
   attached terminal relay, stop that hub. **`hub stop --drain` also ends its
   live sessions.** Review enabled mods and session activity before issuing
   new links.

### Tunnels and mods

`alc remote tunnel tailscale` runs `tailscale serve` for devices with access
in your tailnet. `alc remote tunnel cloudflare` runs a public quick tunnel
through `cloudflared`. Both work with loopback and temporarily add the exact
hostname. The tunnel command gets the local address. Like shared agents
(including `--mux`), it runs without `ALC_REMOTE_CTL`, `ALC_REMOTE_OPERATOR`
or `ALC_REMOTE_VIEWER`.
The remote browser sends its token and receives session data through the tunnel.
Cloudflare terminates HTTPS and can see authentication traffic,
terminal contents, input and files sent through it. Closing a tunnel releases
its temporary hostname entry. Another tunnel or a configured rule may still
allow the same name. The hub and its tokens remain.

`alc remote web install` reads a local folder or a GitHub archive (default
`HEAD`, or `owner/repo@ref`). Review the source before installing. alc stages
the bundle and saves the disabled state before publishing any mod. Mods stay
off unless you pass `--enable`. Replacing an existing mod, theme or layout
requires `--force`, even for a dangling symlink. alc replaces the link itself
and leaves its target alone. A failed install rolls back the bundle. If file
restoration also fails, the mods stay disabled and alc reports the backup path.

**A remote operator can install and enable a mod without confirmation at
the terminal.** `POST /api/web/install` tells the hub to download a package
from `codeload.github.com`. The page accepts GitHub sources only. An operator
can also install items from the built-in catalog.

Operators can create, enable, disable or delete mods, upload or delete
backgrounds, and save, apply, reset or delete layouts. Applying a layout
with `enableMods` set to `true` can turn on the mods it names.

An enabled [mod](./mods.md) runs its JavaScript **without a sandbox** in
the browser of everyone who opens or reloads that hub's page, including
viewers. It has the privileges of the link each person used. The page's
script hashes pin the bytes served for that load. They do not identify
the author.

## Updates and release provenance

On a `v*` tag, [GitHub Actions](https://github.com/treeleaves30760/all-code/blob/main/.github/workflows/release.yml)
builds with stable Rust and the locked dependencies, packages six archives,
then publishes them and `checksums.txt` to GitHub Releases. From 3.9.1 the
workflow signs a GitHub build provenance attestation for each archive and
for `checksums.txt` before it publishes them. It produces no software bill
of materials (SBOM).

For **3.9.1 and later releases**, use [GitHub CLI](https://cli.github.com/manual/gh_attestation_verify)
on the archive as downloaded, before extracting it:

```sh
gh attestation verify alc-linux-x86_64.tar.gz --repo treeleaves30760/all-code
```

`--repo` checks the source repository. To require the release workflow and
the tag as well, replace `vX.Y.Z` with the approved tag:

```sh
gh attestation verify alc-linux-x86_64.tar.gz --repo treeleaves30760/all-code \
  --signer-workflow treeleaves30760/all-code/.github/workflows/release.yml \
  --source-ref refs/tags/vX.Y.Z
```

`alc update` and the installers check the SHA-256 and the version. They do
not check the attestation.

Every pull request, and a weekly run, scans the locked dependencies against
the [RustSec advisory database](https://rustsec.org/). A published
vulnerability, unsound code or a yanked release fails the run.

`alc update` looks up the latest release for this platform, checks the
archive's SHA-256 and the extracted program's version, then publishes a
generation under `.alc/generations/<digest>` beside the entry point.
`--rollback previous` reactivates a retained generation. Running hosts can
stay on older code. [Offline bundles](./administration.md) carry the archive,
checksums and metadata together.

## Limits

- File permissions cannot isolate processes running under the same account.
  That includes access to temporary files holding session secrets. Existing
  files may have different permissions. The ledger and hub log are best-effort
  diagnostics and cannot serve as a complete audit trail.
- The scrubber masks exact, contiguous values of at least eight bytes that
  alc marked as secrets at launch, including the session secret and agy's
  `CLOUD_CODE_URL`. It works across read boundaries on the mirrored stream
  and on file previews. It can miss typed or newly issued
  secrets, transformed values and text interrupted by terminal control codes.
  The local pairmux client sees its own unfiltered stream. The scrubber
  does not change the agent's own logs.
- `max_permission` does not restrict mod installation or activation. A
  viewer link prevents that viewer from changing the page, but their
  browser still runs JavaScript enabled by an operator.
- The ceiling covers only the page's mode control. Operators can still type
  commands or use the agent's own mode picker. A pseudo-terminal satisfies
  the terminal check for `alc confirm`.
- A checksum from the same source as the archive cannot establish publisher
  identity if both are replaced. From 3.9.1, `gh attestation verify` ties an
  archive to this repository and, with `--signer-workflow`, to its release
  workflow; alc does not run that check for you. Protect the install directory and independently approve the
  artifacts you distribute.

## Team hardening checklist

- [ ] Run alc 3.9.1 or newer on every machine, and restart hubs and sessions
      started by an older release. Before 3.8.1 any local program could use a
      session's bridge port, and a rotated remote token kept working until its hub
      restarted. Before 3.9.0 an agent in a shell with a proxy configured, and no
      loopback entry in `NO_PROXY`, sent its requests for that bridge to the proxy.
      Before 3.9.1 alc was built with dependencies that now have published
      advisories, one of them in the library that verifies TLS certificates.
- [ ] Give each engineer a separate OS account and private config directory.
      Restrict access to agent homes, caches, logs and backup copies.
- [ ] Pin reviewed binaries and endpoints, including fallbacks. Inject only
      the keys each launch needs. Keep loopback traffic out of proxies. Only
      set `ALC_SYSTEM_CA=1` or a CA bundle (`ALC_CA_BUNDLE` / `SSL_CERT_FILE`)
      when you intend to trust those issuers, check the result with
      `alc doctor`, and restart running hubs or background hosts after the OS
      store changes (or background hosts after changing their environment).
- [ ] Redact the secret path before sharing agy logs.
- [ ] Keep sharing off where unnecessary. Prefer loopback and tailnet access,
      use viewer links for observation and avoid public tunnels for private work.
- [ ] Give operator links only to people you trust to use your terminal
      and choose the JavaScript that runs in everyone else's browser.
- [ ] Check `max_permission` with `alc doctor`. Upgrade and restart older hubs
      to enforce session-bound, single-use confirmations.
- [ ] Rehearse token rotation for each runtime. Check the exit code and
      verify that `hub status` still works. Plan how to disconnect attached relays.
- [ ] Review every mod and keep approval and sandbox rules in the agent itself.
- [ ] Test the proxy path and rollback on each platform. After a security
      update, check for older hubs and bridges before considering the rollout complete.
