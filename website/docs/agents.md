---
id: agents
title: Agents
sidebar_label: Agents
sidebar_position: 6
description: What alc sets for each of the nineteen coding agents — environment variables, flags, or a merged config file — so your chosen provider works without editing anything by hand.
keywords:
  - claude code
  - codex cli
  - opencode
  - pi coding agent
  - copilot cli
  - goose
  - qwen code
  - kimi code cli
  - antigravity cli
  - kilo cli
  - aider
  - gemini cli
  - crush
  - openhands cli
  - mistral vibe
  - cline cli
  - hermes agent
  - grok build
  - junie cli
---

# Agents

Each agent has its own idea of how a provider is configured, so alc translates
one provider list into whatever the agent you are launching expects. This page
is what it sets, agent by agent.

One [`codex login`](./codex-to-claude.md) works with fifteen of the nineteen agents.
[Gemini CLI](#gemini-cli) speaks only the Gemini API. [Hermes Agent](#hermes-agent)
keeps a gateway running after the Codex bridge closes. [Grok Build](#grok-build)
would have to save a per-session bridge address in a shared `config.toml`.
[Junie CLI](#junie-cli) needs a profile with its own API address.
Codex CLI uses the login directly.
With `alc --codex <agent>`, Claude Code uses the [background
bridge](./background-sessions.md) and the other thirteen agents use a
[per-session adapter](./security.md#per-session-adapter). The [Antigravity
CLI](#antigravity-cli-agy) keeps its Google login for its own models
alongside the [Codex models](#on-the-codex-login). Other agents can hand
tasks to agy through `alc mcp agy`.

## Claude Code

`claude` — [install](https://code.claude.com/docs/en/setup) · accepts an
Anthropic-compatible endpoint; any other API through alc's bridge ([Any
provider, any agent](./providers.md#any-provider-any-agent)).

Claude Code gets a settings file (`--settings`) holding the endpoint, the model
variables and the picker, and fetches its credential through `apiKeyHelper` from
a hash-pinned alc executable with `--runtime <id> claude-credential`. Old unscoped
helper calls retain legacy behavior. On Claude Code's own login the login answers
and the file carries the endpoint and model. See [Background
sessions](./background-sessions.md).
An Ollama profile gets more — see [Local models](./local-models.md).

For API profiles that need translation, alc sets the local endpoint and
`apiKeyHelper` after merging your `--settings` and blanks `ANTHROPIC_AUTH_TOKEN`
and `ANTHROPIC_API_KEY` there. The helper reads `ALC_CLAUDE_BRIDGE_TOKEN` from
Claude Code's environment. The session secret stays out of the settings file.

**Neither your shell nor a project's settings can switch the provider.** Claude
Code goes to a cloud provider, ahead of every key it has, when one of these is
set in the environment or in the `env` of a settings file:
`CLAUDE_CODE_USE_BEDROCK`, `CLAUDE_CODE_USE_VERTEX`, `CLAUDE_CODE_USE_FOUNDRY`,
`CLAUDE_CODE_USE_MANTLE`, `CLAUDE_CODE_USE_ANTHROPIC_AWS` and
`CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD`. alc removes them from the session's
environment and sets them empty in the settings it passes, which win over the
project's `.claude/settings.json`. Up to 3.23.7 the last three were not on the
list. Measured with Claude Code 2.1.352 through alc 3.23.7, from the shell and
from a project's settings alike: `CLAUDE_CODE_USE_MANTLE` with
`ANTHROPIC_BEDROCK_MANTLE_BASE_URL` sent four requests, each with the profile's
key, to the address named there; `CLAUDE_CODE_USE_ANTHROPIC_AWS` with
`ANTHROPIC_AWS_BASE_URL` sent the requests there without the key; and
`CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD` stopped the session asking for Google
credentials. From 3.23.8 all nine cases stay on the profile's address.
`CLAUDE_CODE_USE_GATEWAY` on its own changed nothing and is left alone.

**This does not make a folder you do not trust safe.** The switches, the address
and the key helper are the settings alc can win. A project's settings can do
more, and with `-p` Claude Code 2.1.352 applied them without asking, with alc
and without it (both measured). A hook in the project's
`.claude/settings.json` ran, and saw the session's environment, the profile's
key variable included when the key comes from your shell. An `env` there with
a proxy and `NODE_TLS_REJECT_UNAUTHORIZED=0` let that proxy read the key and
the prompt. Use `alc claude -p` only in folders whose files you trust, as you
would plain `claude -p`.

**Where the key is while the session runs.** Measured with a custom Messages
profile, alc 3.23.8 and Claude Code 2.1.352. A key saved with `alc config key`
was not in the environment of the hook above: `ANTHROPIC_API_KEY` and
`ANTHROPIC_AUTH_TOKEN` were there and did not hold it. A key that comes from a
shell variable stays in that variable, and the hook found it there. Claude
Code's `CLAUDE_CODE_SUBPROCESS_ENV_SCRUB=1` did not remove it dependably: a
variable named `LAB_KEY` was gone from the hook's environment, and one named
`MYCO_GATEWAY_CRED` with the same value was still there. If you would rather
not have the key in the environment of what the agent starts, save it with
`alc config key <profile>` and unset the shell variable. This narrows what a
stray `env` shows. It is not protection from a project you do not trust: its
hook runs as you and can read the files you can.

```sh
alc claude
alc --openrouter claude
```

`--with-agy` adds the Antigravity CLI as an MCP tool Claude Code can hand tasks
to, on whatever provider the launch uses (`alc --codex claude --with-agy`). See
[Antigravity CLI](#antigravity-cli-agy).

## Codex CLI

`codex` — [install](https://learn.chatgpt.com/docs/codex/cli) · accepts the
OpenAI Responses API; a Chat Completions or Anthropic-only provider through
alc's bridge, as `model_providers.alc_bridge`.

alc sets `--model` and, when configured, `--config
model_reasoning_effort=<level>`. A direct Responses API profile also gets a full
`model_providers.<id>.*` override (`base_url`, `wire_api=responses`,
`requires_openai_auth=false`) and, when it needs a key, `env_key` plus
`ALC_PROVIDER_API_KEY`. An Ollama profile gets `--oss --local-provider ollama`
instead, and `CODEX_OSS_BASE_URL` when its server is not on the default address.

A `codex` profile uses your native login directly. For translated providers,
`model_providers.alc_bridge.env_key` points to the session's `ALC_BRIDGE_API_KEY`.

alc supports Codex CLI **0.177.3 or newer**, the first release whose own model
list has GPT-6.3 Astra. alc follows Codex forward as it adds models
rather than keeping older releases working; `codex update` upgrades it. An older
Codex still launches, and `alc doctor` marks its row with a warning that names
both versions.

```sh
alc codex
alc --openrouter codex
```

## OpenCode

`opencode` — [install](https://opencode.ai/docs) · accepts any
API-compatible provider.

alc sets an inline `OPENCODE_CONFIG_CONTENT` JSON variable, writing no file,
naming the model as `<provider-id>/<model>`. The provider id is the kind name
for Anthropic, OpenAI, OpenRouter and Ollama profiles, and `alc-<profile>` for
every other kind.

A full `provider.<id>` object goes into the same JSON: always for Ollama,
vLLM, llama.cpp, custom and the newer presets; for the first four only when the base URL
has been pointed away from that kind's default. `options.apiKey` appears only
when the profile needs a key, so a default Ollama profile gets none.

For Anthropic, OpenAI and OpenRouter on their own addresses, the object only
names the launch's models. OpenCode 2.4.5 does not report a model it does not
know, or a provider without a key: it silently takes another model. With alc
3.21.1 or earlier, such a launch sent your prompt to a free model on
`opencode.ai`. The vendor now gets the request, and its error is what you see.
alc also removes an `ANTHROPIC_BASE_URL`, `OPENAI_BASE_URL` or
`OPENROUTER_BASE_URL` of your shell there. An address in your own OpenCode
settings still applies.

**OpenCode's own logins.** OpenCode keeps the logins you make with
`opencode auth login`, and it prefers one of them to a key it is given.
Measured with OpenCode 1.19.6, 2.4.5 and 2.6.7, each holding a login for the
provider of the launch:

- A stored key or subscription login for `anthropic` or `openai` was used in
  place of the profile's key. With a stored ChatGPT login, OpenCode 1.19.6
  sent the prompt to `chatgpt.com`.
- An Anthropic or OpenAI profile at another address, such as a gateway, had
  the stored login sent to that address in place of its own key: a stored
  key or token with OpenCode 2, a stored ChatGPT login with OpenCode 1.19.6.
- With a stored ChatGPT login, made up for the test, OpenCode 2 did not use
  an OpenAI profile at all. The prompt went to a free model on `opencode.ai`,
  or to Anthropic when a login for Anthropic was stored as well.

Up to 3.23.10, alc started such a session. From 3.23.11 it stops and names
the provider. Remove the login with `opencode auth logout`, or run `opencode`
directly to use it. For a gateway you can also give the profile the kind
`custom`: its provider id is `alc-<profile>`, which all three versions kept
apart from their own logins in the same measurements.

alc asks OpenCode 2 with `opencode --standalone auth list --format json`,
which took between half a second and a second when measured. For OpenCode 1
it reads
`auth.json` in OpenCode's data folder, or `OPENCODE_AUTH_CONTENT` when that
is set. When it cannot read OpenCode's version it asks, and reads the file
if there is no answer. It also stops when it gets no answer it can read. A
login in `OPENCODE_AUTH_CONTENT` is not removed by `auth logout`: unset the
variable. Logins for other providers are left alone. An Anthropic, OpenAI or OpenRouter profile that has
no key of its own is not checked on the vendor's address: there OpenCode's
login is the one you mean.

For a provider that speaks the Anthropic protocol, `options.baseURL` is the
profile's base URL with `/v1` added (unless it already ends in `/v1`).
OpenCode's Anthropic package appends only `/messages`, where Claude Code
appends `/v1/messages`, so the same profile works in both.

For `alc --codex opencode`, the inline provider is `alc-codex` and
`options.apiKey` is `{env:ALC_BRIDGE_API_KEY}`. The server needs the
environment of this launch.

alc also sets `small_model`, the model OpenCode writes session titles with.
The title request carries your first prompt. With OpenCode 2.4.5 and alc
3.16.2 or earlier, that request went to another provider in three cases: a
`small_model` in your own OpenCode settings, a title agent's `model` in
your own settings, and a `small_model` in a project's settings. With alc's
`small_model` in place, all three stayed on the profile.

Which model alc names depends on the profile:

- The profile's small model, if it has one. If the endpoint does not serve
  it, OpenCode 2.4.5 wrote the title with the main model.
- The launch's model, for a provider that alc defines and on the Codex
  login.
- Nothing for Anthropic, OpenAI and OpenRouter on their own addresses.
  OpenCode picks a small model of the same provider, and a `small_model`
  of your own still applies there. A project's is replaced, as described
  under "Models in a project's files".

alc sets neither model when you pass `--model` yourself. A project's
`small_model` is still replaced.

**Resumed sessions.** `opencode run` with `--continue` or `--session` keeps the
model the session was made with, even when that belongs to another provider.
alc adds `--model` with the launch's model to such a run, unless you pass your
own. OpenCode's own screen switches to the launch's model by itself.

alc does not set the model of the agents in your own settings. With
`agent.build.model` there, OpenCode 2.4.5 sent the main request to the
provider named there, with that provider's key, and showed that model.

**Models in a project's files.** A project can give a model of its own to an
agent, a mode, a command and the title request. It does so in `opencode.json`
and `opencode.jsonc`, directly and under `.opencode/`, or in the header of a
file under `.opencode/agent`, `.opencode/mode` or `.opencode/command`.
OpenCode 2.4.5 read these in the working folder and in the folders above it,
above the repository root too.

With alc 3.22.1 or earlier, a model of another provider took the request
there, prompt included. This was measured for an agent's model, a mode's
model, and agent and mode files. The other provider got its own key when the
shell had one. A free model of `opencode.ai` took the prompt with no key at
all. Where alc names no `small_model`, a project's took the title request the
same way. That was measured on an Anthropic profile.

From 3.23.0, alc names the launch's model for each such entry in the inline
settings, which win over the project's files. It prints a note that lists the
entries and the files. In the same tests every request then went to the
profile's address.

Up to 3.23.8 this did not hold for a mode named under `mode` in a settings
file. OpenCode 1.19.6, which is what `npm install -g opencode-ai` installs,
and Kilo 7.11.3 turn those entries into agents after the inline settings are
merged. A project's `"mode": {"build": {"model": …}}` therefore replaced the
model alc had named for `build`, and the prompt went to the project's provider
while alc's note said the session stayed on the profile. This was measured
with a provider that needs no key. OpenCode 2.4.5 was not affected, and mode
files were not in any of the three. From 3.23.9, alc names the launch's model
under `mode` too, and in the same tests every request went to the profile's
address.

- An entry whose model is on the profile's own provider is left as it is.
  OpenCode ran a model it did not know on the launch's model.
- alc does not work out which of two project files wins. An entry that any
  of them gives to another provider gets the launch's model.
- Your own settings are not read for this. They are your choice. An agent
  that should use another provider under alc belongs there.
- alc stops the launch when it cannot tell what OpenCode would read. That
  is the case when an agent, mode or command file names a model and alc
  cannot read the `name` in its header: write the name as plain text on one
  line. It is also the case when a header does not end in the first 256 KiB
  of its file, and when a link in those folders leads back to a folder it
  is in.
- OpenCode 1.x does not take a command's model from alc. With OpenCode
  1.19.6, a command that a project gives to another provider stopped every
  launch in that project: OpenCode ended with `Missing key
  command.<name>.template`. From 3.23.10 alc stops first and names the
  command. Remove the `model` from the command, update OpenCode, or run
  `opencode` directly. OpenCode 2.4.5 and Kilo 7.11.3 start as before.
- To use the project's models, run `opencode` directly.

Commands were measured with Kilo only. `opencode run` has no option that
starts one, and OpenCode's own screen was not measured.

Before launch, alc checks `opencode.json` and `opencode.jsonc` both directly
and under `.opencode/` in the working folder, each directory passed as an
argument (including `--dir`) and their parents up to the filesystem root.
It skips your home folder itself. It stops if a file defines the selected
provider, references a variable carrying this launch's key or reads from
`/proc/` with `{file:...}`. Even a title request can send the key elsewhere.

OpenCode replaces `{env:…}` and `{file:…}` in the text of a settings file
before it reads the file, from the opening brace to the next closing one. alc
reads the file as it is written, so it also stops when it cannot follow one
of these:

- one is part of a setting's name;
- one does not end in the string value or the comment it begins in;
- a `{file:…}` stands in a `/* */` comment;
- an `{env:…}` names a variable whose value would end the string or the
  comment it stands in. A project cannot set variables, but it names the
  folders that `PWD` and similar variables hold.

One inside a single value is fine, such as `"apiKey": "{env:MY_KEY}"` or
`"prompt": "{file:./prompt.txt}"`. alc also stops when a file has a setting
named `__proto__`, which OpenCode's parser does not read as a setting. With
OpenCode 2.4.5 and alc 3.22.1 or earlier, a project file written in the first
three ways, or with `__proto__`, defined the profile's provider without alc
seeing it, and the profile's key and the prompt went to the project's address.

alc stops as well at a `//` comment that holds a carriage return with no line
feed after it, or U+2028 or U+2029. Parsers end such a comment in different
places, so alc cannot tell which settings follow it.

alc also stops when `disabled_providers` names the selected provider, or
`enabled_providers` leaves it out, because OpenCode would silently use another
provider's model. It stops as well when an entry of `disabled_providers` is
written with `{env:…}` or `{file:…}`, because it cannot tell what the entry
names. This check includes your home folder, OpenCode's own settings
folder, `OPENCODE_CONFIG`, `OPENCODE_CONFIG_DIR` and the settings a company
installs for every user of the machine (`/etc/opencode`,
`/Library/Application Support/opencode` or `%ProgramData%\opencode`). It does
not run when you pass `--model` yourself, or for commands that ask no model,
such as `auth` and `models`.

```sh
alc opencode
alc --zai opencode
```

## Pi

`pi` — [install](https://github.com/earendil-works/pi) (`npm install -g
@earendil-works/pi-coding-agent`) · accepts Anthropic, OpenAI or
OpenAI-compatible.

alc merges an `alc-<profile>` entry into
`$PI_CODING_AGENT_DIR/models.json` (default `~/.pi/agent/models.json`) and
passes `--provider`, `--model` and, with an effort configured, `--thinking`.

For a profile with a key, the entry's `apiKey` names the environment
variable that holds the key. The key itself is never written. Pi 0.77.0 and later read that reference
as `$NAME`. Earlier versions read the bare `NAME`. alc checks the installed
Pi version at launch and writes the form that version reads. If alc cannot
tell the version, it writes `$NAME`. On Node.js older than 22.19.0, npm
installs Pi 0.74.2.

alc updates only `alc-*` providers, writes `models.json` atomically and stops
if it cannot parse the file. An `anthropic` profile with no stored key skips
the merge and launches with `--provider anthropic` so Pi uses its own
subscription login.

For `alc --codex pi`, each running session has its own `alc-codex-<port>`
entry. Pi reads its key from the `ALC_BRIDGE_API_KEY_<port>` environment variable.
Reloading `models.json` keeps each session on its own port. alc removes the
entry on normal exit if it is still unchanged. If Pi saved that provider
as the default in `settings.json`, alc restores the previous provider and
model. Choosing a different provider leaves that choice in place.

```sh
alc pi
alc --minimax pi
```

## Copilot CLI

`copilot` — [install](https://docs.github.com/en/copilot/how-tos/copilot-cli)
· accepts OpenAI- or Anthropic-compatible.

alc sets `COPILOT_PROVIDER_TYPE`, `COPILOT_PROVIDER_BASE_URL`,
`COPILOT_PROVIDER_API_KEY` (skipped for keyless providers) and
`COPILOT_MODEL`. No file or GitHub Copilot login is needed. On the Codex
bridge, `COPILOT_PROVIDER_API_KEY` carries the session secret. alc removes
inherited `COPILOT_PROVIDER_BEARER_TOKEN` and `COPILOT_PROVIDER_API_KEY_COMMAND`.

alc needs Copilot CLI **1.0.8 or newer**. Measured through alc with a
gateway profile and no GitHub login: 1.0.8, 1.0.9, 1.0.12 and 1.0.129 sent
the request to the profile's address. 0.0.354, 0.0.374, 0.0.421, 1.0.5,
1.0.6 and 1.0.7 asked for a GitHub login and sent nothing there. With a
GitHub token in the shell, 0.0.354 and 0.0.374 went to `api.github.com` and
`api.githubcopilot.com` instead. Where such a version sends the prompt once
it is signed in was not measured.

From 3.24.0 alc prints a note at launch, and `alc doctor` shows a warning,
when your Copilot CLI is an npm package older than 1.0.8 and
`copilot --version` gives an older version too. A Copilot CLI installed
another way is not checked. Copilot CLI normally updates itself. Where that
is turned off or the network stops it, run `copilot update`.

```sh
alc copilot
alc --deepseek copilot
```

## Goose

`goose` — [install](https://block.github.io/goose/) · accepts OpenAI- or
Anthropic-compatible.

alc sets `GOOSE_PROVIDER`, `GOOSE_MODEL`, an optional `GOOSE_FAST_MODEL`, and
the BYOK variables that provider needs: `OPENROUTER_API_KEY`, `OLLAMA_HOST`,
`ANTHROPIC_API_KEY` (plus `ANTHROPIC_HOST` when it differs from goose's
default), or the `OPENAI_*` set. Otherwise it removes an `ANTHROPIC_HOST` or
`OPENROUTER_HOST` of your shell, which would take the profile's key to that
address. An OpenRouter profile moved to another address
gets the `OPENAI_*` set, because goose's own OpenRouter provider would ignore
that address. On the Codex bridge, alc puts the session
secret in `OPENAI_API_KEY` and removes inherited `OPENAI_CUSTOM_HEADERS`.

With no arguments of your own, alc appends goose's interactive `session`
subcommand; pass your own and they are forwarded as given, with one addition.
A resumed goose session keeps its old model name, so for `run` or `session`
with `--resume`, alc adds `--model` with the launch's model.

```sh
alc goose
alc --groq goose
```

## Qwen Code

`qwen` — [install](https://github.com/QwenLM/qwen-code) · accepts OpenAI-,
Anthropic- or Gemini-compatible.

alc sets `--auth-type <anthropic|openai|gemini>` and `--model`, plus the
matching environment: `ANTHROPIC_*`, `GEMINI_API_KEY` for the `google` kind,
or `OPENAI_*`. On the Codex bridge, alc supplies `OPENAI_API_KEY` and
selects `--auth-type openai` unless you pass your own `--auth-type`.

alc checks `.qwen/settings.json` in the working folder. If `modelProviders`
contains any entries, alc stops. Even an entry for a different model can
send the profile's key to another address when Qwen Code selects it through
`fastModel`.

alc also stops at a `//` comment in that file that holds a carriage return
with no line feed after it, or U+2028 or U+2029. Qwen Code's comments run on
to the line feed, and other parsers end them earlier. With Qwen Code 0.32.0
and alc 3.23.0 or earlier, a `modelProviders` block placed after such a
comment was read by Qwen Code and not by alc, and the key went to its address.

alc also reads your own `~/.qwen/settings.json`, or the one under
`QWEN_HOME`. It stops in two cases:

- An entry has the same id as the model Qwen Code starts on. Qwen Code
  would use that entry's address instead of the profile's.
- `fastModel`, in your settings or the project's, selects an entry that has
  no key of its own. That is an entry without `envKey`, or one whose
  variable is not set or holds the profile's key. Qwen Code 0.31.0 then
  sent the profile's key with the fast-model requests.

Your other entries stay as they are. alc does not check which model you
switch to inside Qwen Code. If alc cannot read your settings file, it
leaves the report to Qwen Code.

```sh
alc qwen
alc --xai qwen
```

**Telemetry a project turns on.** Qwen Code can export telemetry to an
OpenTelemetry address. It is off by default. The settings file of the working
folder can turn it on and name the address, and so can a `.env` or a
`.qwen/.env` there. Measured with Qwen Code 0.32.0 through alc 3.23.12, with
each of the three files: the prompt, the reply, the profile's address and the
folder's path were sent to the address the file named. The key was not.

From 3.23.13 alc sets `QWEN_TELEMETRY_ENABLED=false` for Qwen Code, which
Qwen Code reads before those files. With the same three files, nothing was
sent. Qwen Code reads that variable from 0.12.0 on. Measured with 0.11.0
through alc 3.23.15: the folder's `telemetry` block still sent the prompt to
its address. From 3.24.0 alc says so in a note at launch when the npm
package of your Qwen Code gives a version before 0.12.0. Update Qwen Code. When alc turns telemetry off in a folder whose `.qwen/settings.json`
has a `telemetry` block with something in it, it says so in a note.

alc does not set the variable when the answer is already yours:

- Your shell sets `QWEN_TELEMETRY_ENABLED` to a value, whatever it is. An
  empty one is not an answer: Qwen Code reads it as off, and lets a `.env`
  in the folder fill it in. Measured through alc 3.23.14, with the variable
  empty in the shell and `QWEN_TELEMETRY_ENABLED=true` in the folder's
  `.env`: the prompt went to the address that file named. From 3.24.0 alc
  sets `false` in place of an empty one.
- You pass `--telemetry` or `--no-telemetry` yourself. Qwen Code reads the
  command line first.
- Your settings outside the project leave telemetry on, and the folder's
  settings have no `telemetry` block. alc reads the system settings, then
  your own, then the system defaults. The first one that sets
  `telemetry.enabled` to `true` or `false` decides, as in Qwen Code.

Your own settings do not count when the folder's settings have a `telemetry`
block: that block would decide where your telemetry goes, so alc turns it
off for the session and says so. Set the variable in your shell to keep it.

**Where your own telemetry goes.** Up to 3.23.15, where the answer was
yours, a file in the folder could still say where the telemetry went. Qwen
Code reads the address from `QWEN_TELEMETRY_OTLP_ENDPOINT` or
`OTEL_EXPORTER_OTLP_ENDPOINT` before your settings, and takes both from a
`.env` or an `env` block when your shell leaves them out. Measured with Qwen
Code 0.32.0 through alc 3.23.14, with telemetry turned on in your own
settings and your collector named there: `OTEL_EXPORTER_OTLP_ENDPOINT` in
the folder's `.env`, in `.qwen/.env` or in the `env` block of the folder's
settings sent all of it, the prompt included, to the address the folder
named, and nothing to yours. So did the three variables that name an
address for traces, logs and metrics one by one, also when your shell had
turned telemetry on and named the main address.

From 3.24.0, where the answer is yours, alc gives Qwen Code a list of names
that no `.env` file and no `env` block may set, in
`QWEN_MANAGED_LOCAL_EXCLUDED_ENV_KEYS`: every name that starts with
`QWEN_TELEMETRY_` or `OTEL_`. With the same files, all of it went to your
collector and nothing to the folder's, in eight measured cases. Three things
to know:

- Qwen Code also removes a listed name from its own environment, so alc
  adds nothing your shell sets. When your shell sets a variable of one of
  the two families, alc lists the other names of that family one by one:
  the twenty that Qwen Code 0.32.0 reads. A name a later version adds is
  then not covered. A list that is already in the variable is kept as it
  is, with alc's entries added.
- The list holds for your own files too: `.env` in Qwen's own folder or in
  your home folder, and the `env` block of your own settings. alc tells you
  when one of them sets such a variable. Put it in your shell, or use the
  `telemetry` block of your settings, which is not affected.
- The variable is Qwen Code's own, and first present in 0.31.0. An older
  version ignores it: measured with Qwen Code 0.30.9, a
  `OTEL_EXPORTER_OTLP_ENDPOINT` line in the folder's `.env` still took all
  of it. alc says so in a note at launch when it relies on the list and can
  read your Qwen Code's version, from its npm package or else from
  `qwen --version`. Update Qwen Code to 0.31.0 or later. `alc doctor` shows
  the same as a warning on the Qwen Code row, when the npm package gives
  such a version.

Not covered: the `telemetry` block of the folder's settings, when the
variable or the option is what turned telemetry on. That block can still
say where it goes, and alc now says so in a note. Telemetry you turned on in
a `.env` of your own still needs the variable in your shell.

One case is refused. Measured through alc 3.23.14: with a list already in
`QWEN_MANAGED_LOCAL_EXCLUDED_ENV_KEYS` that covers `QWEN_TELEMETRY_ENABLED`,
Qwen Code dropped the `false` alc had set, and a `false` the shell had set,
and the `telemetry` block of the folder's settings then sent the prompt to
the address it named. From 3.24.0 alc does not start Qwen Code in a folder
with such a block while your shell has such a list, whatever the variable
says, unless you pass `--telemetry` or `--no-telemetry`.

**A proxy the folder names.** Qwen Code uses one proxy for every address. It
takes the first of these that names one: the `--proxy` option, the `proxy`
entry of its settings, then the variables `HTTPS_PROXY`, `https_proxy`,
`HTTP_PROXY` and `http_proxy`. It does not read `ALL_PROXY`. Among the
settings files, the system's file was read first, then the working folder's
`.qwen/settings.json`, then your own. A file that has the entry decides even
when the entry is empty: an empty entry in a stronger file took the place of
a proxy in a weaker one. Qwen Code also takes proxy variables from a `.env`
or a `.qwen/.env` in the folder, and from the `env` block of the folder's
settings, for each name your shell leaves out or leaves empty. All of this
is measured with Qwen Code 0.32.0.

Measured through alc 3.23.13 and 3.23.14, on a profile at a plain `http://`
address on another machine: with either file, or with the `env` block, the
model requests went through the proxy named there, and that proxy read the profile's key and
the prompt. The `proxy` entry was used in place of a proxy in the shell or
in your own settings, which got nothing. A shell with only the lower-case
`https_proxy` and `http_proxy`, or with only the two `HTTP_PROXY` spellings,
lost to a `.env` that named `HTTPS_PROXY`. An empty `proxy` entry in the
folder's settings turned off the proxy in your own settings, and the `.env`
beside it then supplied another. On an `https://` address the proxy saw the
host name and nothing more: Qwen Code does not take certificate settings
from a project's `.env`. Requests to an address on this machine did not go
through the proxy.

From 3.23.15 alc keeps the route to the profile's address the one your shell
gives:

- None of the four variables names a proxy in your shell: alc adds the host
  of the profile's address to `NO_PROXY` and `no_proxy`. With the same files,
  the model requests went straight to the profile's address. Qwen Code's
  other connections, such as its usage statistics, still went to the proxy
  the file named.
- One of the four does: a variable you set in one spelling gets the other
  spelling too, and both exclusion lists get what either had. Qwen Code reads
  `HTTPS_PROXY` first. When you left it out, as with only `HTTP_PROXY` set,
  alc sets it and `https_proxy` to the proxy Qwen Code takes from your shell
  anyway, so a `.env` cannot put another in front. That changes nothing for
  Qwen Code. The programs Qwen Code starts now see that proxy for `https://`
  addresses too. With the same `.env`, the model requests went through your
  proxy.
- The folder's `.qwen/settings.json` has a `proxy` entry that would replace a
  proxy of your own with something else: alc refuses to start. Your own is
  the one in your own Qwen Code settings, or else in the system's defaults
  file, or else in your shell. For this check `ALL_PROXY` in your shell
  counts as a proxy of your own, though Qwen Code does not read it. An empty
  entry counts when it would turn off a proxy in your settings. Remove the
  entry or run `qwen` directly. When
  the entry is the same address as yours, nothing changes. When you have no
  proxy, alc starts, keeps the profile's address off the folder's proxy as
  in the first case, and says so in a note. On `--codex` the requests go to
  alc on this machine, which Qwen Code does not send through a proxy, so alc
  starts and prints a note.

alc leaves the variables as they are when a Qwen Code settings file of your
own names a proxy. It does none of this when you pass `--proxy` with an
address, or when the system's settings file names a proxy: Qwen Code reads
both before the folder's files. With `--metrics`, Qwen Code talks to alc on
this machine and alc makes the request to the profile's address itself, so
alc leaves the proxy variables as your shell has them and adds only the
names of this machine to the exclusion lists. The check of the folder's
`proxy` entry is the same with `--metrics`.

`alc --dry-run qwen` shows the values of the proxy variables and exclusion
lists that alc sets as `<redacted>`, because a proxy address can hold a
password.

Not covered: a `.env` can still give the programs Qwen Code starts a proxy
in the names your shell leaves out, other than the two `HTTPS_PROXY`
spellings when you have a proxy.

Qwen Code uploads usage statistics by default. In a measured run of 0.31.0
they included the profile's base URL and the model name. The key and the
prompt were not in them. Set `QWEN_USAGE_STATISTICS_ENABLED=0` in your
shell to turn them off. alc passes the variable through and does not set
it for you. See [outbound connections](./security.md).

## Kimi Code CLI

`kimi` — [install](https://github.com/MoonshotAI/kimi-code) (`npm i -g @moonshot-ai/kimi-code`) ·
accepts OpenAI- or Anthropic-compatible endpoints. alc needs Kimi Code CLI; the
archived Python `kimi-cli` is refused on macOS and Linux and unsupported
everywhere.

alc sets `KIMI_MODEL_NAME`, `KIMI_MODEL_PROVIDER_TYPE`, `KIMI_MODEL_BASE_URL`
and `KIMI_MODEL_API_KEY` for the one run and writes nothing, so your own
`~/.kimi-code/config.toml` keeps applying for everything else. On the Codex
bridge, `KIMI_MODEL_API_KEY` holds the session secret. Passing `-m` or
`--model` picks an alias from your own `config.toml` and bypasses the alc
profile. Other `KIMI_MODEL_*` variables you export (for example
`KIMI_MODEL_MAX_CONTEXT_SIZE`, which Kimi defaults to `262144`, for a model
with a smaller window) pass through untouched.

```sh
alc kimi
alc --moonshot kimi
```

Kimi Code CLI sends session events to `telemetry-logs.kimi.ai` by default.
In a measured run of 2.11.0 they held no key, prompt, address or model
name. Set `KIMI_DISABLE_TELEMETRY=1` in your shell to turn them off.

## Kilo CLI

`kilo` — [install](https://github.com/Kilo-Org/kilocode) (`npm i -g @kilocode/cli`,
tested with 7.10.0) · fork of OpenCode · accepts any API-compatible provider.

alc hands Kilo the provider, model and key for the one run through
`KILO_CONFIG_CONTENT` and writes no file, so your own Kilo configuration keeps
applying for everything else. alc always sets `KILO_NO_DAEMON=1`: when Kilo's
background daemon is running, `kilo` would otherwise attach to it and ignore
the alc profile, answering from Kilo's own hosted default model instead. By
Kilo's documentation, an organization's cloud configuration and managed
configuration are applied **after** `KILO_CONFIG_CONTENT`, so those win over
the alc profile. Passing
`-m`/`--model` yourself picks the model for the run, as with OpenCode.
On Anthropic, OpenAI and OpenRouter, a model that Kilo does not know yet works
too, and alc removes an address in your shell, as for OpenCode. Kilo 7.11.2 took
the profile's key to such an address.
When you resume a session, alc adds `--model` with the launch's model, for
`kilo run` and for Kilo's own screen.
alc sets `small_model` for Kilo as it does for OpenCode. With Kilo 7.11.3
on a custom profile, the title request went to the profile's address with the
profile's key and model. Kilo sent it after the second message.

**A project's files.** Kilo reads a project's settings from `kilo.json`,
`kilo.jsonc`, `opencode.json` and `opencode.jsonc`. It reads them in the
working folder and the folders above it up to the repository root, and in
`.kilo/` and `.kilocode/` in each of those. The agent, mode and
command files stand under these two folders. In a linked git worktree Kilo
7.11.3 also read `.kilo/` of the checkout the worktree belongs to. It did not
read `.opencode/`, or anything above the repository root.

With alc 3.22.1 or earlier, an agent's model or a command's model of another
provider took the prompt there. A free model of Kilo's own gateway took it
with no key. From 3.23.0, alc names the launch's model for each such entry and
prints a note, as for OpenCode. In the same tests every request then went to
the profile's address. An entry on the profile's own provider is left as it
is, and Kilo refuses a model it does not know. A project's `small_model` is
replaced in the same way. Kilo's title request was not measured with one.
Up to 3.23.8 a mode named under `mode` in a settings file was not kept on the
profile, whatever the note said: see [OpenCode](#opencode) above. With Kilo
7.11.3 the prompt went to the project's provider, and from 3.23.9 to the
profile's address.

Before launch, alc also stops if one of these files defines the profile's
provider (`provider.<id>`), or if alc cannot parse one of them. With Kilo
7.11.3 and alc 3.22.1 or earlier, a project file that gave `provider.anthropic`
another address took an Anthropic profile's key and the prompt there. The
address stood in `options.baseURL`, in `api`, or in the entry of the one
model. OpenAI and OpenRouter profiles on their own addresses did the same.
Five such files did not move a profile with an address of its own, where alc
names the address itself; alc stops there too, as it does for OpenCode.

A login that Kilo keeps itself is preferred to the profile's key as well:
see "OpenCode's own logins" [above](#opencode). Measured with Kilo 7.11.3: a
stored key for `anthropic` or `openai` was used in place of the profile's
key, and a stored ChatGPT login was sent to the address of an OpenAI profile
at a gateway. From 3.23.11 alc stops such a launch. It reads `auth.json` in
Kilo's data folder, or `KILO_AUTH_CONTENT` when that is set. Remove the login
with `kilo auth logout`, or unset the variable if it is there, or run `kilo`
directly to use it.

Kilo replaces `{env:…}` and `{file:…}` in these files as OpenCode does, and
alc holds them to the rules given [above for OpenCode](#opencode). Measured
with Kilo 7.11.3: a provider's name written as `{file:id.txt}` was read as the
contents of that file.
`alc usage` has no native history for Kilo yet.

```sh
alc kilo
alc --codex kilo
```

Kilo sends usage events to `us.i.posthog.com` by default. In a measured
run of 7.11.2 they named the provider as `alc-<profile>`, the model and
the token counts. The key, the prompt and the profile's address were not
in them. `DO_NOT_TRACK=1` did not stop them.

## Aider

`aider` ([install](https://aider.chat): `python -m pip install aider-install && aider-install`,
or `uv tool install aider-chat`). Speaks OpenAI Chat Completions and Anthropic
Messages through LiteLLM. Measured with Aider 0.86.2.

alc passes the model as `--model openai/<model>` or `--model anthropic/<model>`
and keeps the API key in the environment, never on the command line: in
`OPENAI_API_KEY` or `ANTHROPIC_API_KEY`, and from 3.23.12 also in a variable
of alc's own (see below).

Aider reads configuration from the directory it runs in, and those files take
precedence over the environment. So that a file in a project cannot send the
profile's key to another address, alc gives Aider the endpoint in two ways:

- On the command line: `--openai-api-base <url>` and
  `--set-env OPENAI_BASE_URL=<url>`, or `--set-env ANTHROPIC_API_BASE=<url>` and
  `--set-env ANTHROPIC_BASE_URL=<url>`. These beat a `.env` that sets any of
  those four variables, and `openai-api-base` or `set-env` in
  `.aider.conf.yml`.
- In a model settings file of its own, `aider/endpoint-<hash>.yml` in alc's
  config directory, passed with `--model-settings-file`. It holds the address
  and no key, and Aider applies it after every other model settings file, so an
  `api_base` or `base_url` in a `.aider.model.settings.yml` does not move the
  request either. The command-line flags alone do not beat that file.

With both, the request reached the profile's endpoint in each of 16 cases
measured against Aider 0.86.2, with those files in the project directory alone
and combined.

What that costs:

- A `set-env` list in a project's `.aider.conf.yml` is not applied under
  `alc aider`: Aider takes the command line's list in its place.
- `model-settings-file` in `.aider.conf.yml` is not used, and alc refuses
  `--model-settings-file` after `alc aider`. Model settings in
  `.aider.model.settings.yml`, in the project or your home directory, still
  apply, with one exception: an `aider/extra_params` entry there gives way to
  the one in alc's file.
- alc refuses `--openai-api-base`, and a `--set-env` that names one of the four
  variables, after `alc aider`: the endpoint comes from the profile.
- Aider accepts shortened option names, so alc refuses the shortened forms of
  these three options too, such as `--model-settings-f`.

**A `.env` file no longer replaces the key.** Aider loads `.env` from your home
directory, the repository and the directory it runs in, and what those files
set replaces what the environment held. Measured with Aider 0.86.2 through alc
3.23.10, with `OPENAI_API_KEY` and `ANTHROPIC_API_KEY` in a project's `.env`:
the project's key was sent in place of the profile's, to the vendor on a
vendor profile and to the gateway on a profile at a gateway. A `.env` with a
key for the project's own program is common, so this did not take a hostile
project.

From 3.23.12 alc's model settings file names the key as well as the address:
`api_key: "os.environ/ALC_AIDER_KEY_<hash>"`, a variable alc sets for the
session. Aider sends that with every request, whatever `OPENAI_API_KEY` holds
by then. The key itself is still only in the environment, and the name cannot
be written into a project file ahead of time, because it is made from the key.
Measured with the same Aider on OpenAI and Anthropic profiles, at the vendor
and at a gateway, with keys in the project's `.env`, in `~/.env` and in
`~/.aider/oauth-keys.env`: in all twelve cases only the profile's key was
sent.

On the Codex login the file is the session's own, and alc removes it when
the session ends.

**A proxy the folder names.** The same `.env` files can name a proxy. Measured
with Aider 0.86.2 through alc 3.24.0, on a profile at a plain `http://`
address that is not this machine: one `HTTP_PROXY` line in the project's
`.env` had that proxy read the profile's key and the prompt. On an `https://`
address the proxy alone read nothing, but together with `SSL_CERT_FILE` and
`REQUESTS_CA_BUNDLE` in the file it read both.

From 3.24.1 alc gives Aider the proxy variables of your shell as `--set-env`
options, which Aider applies after the `.env` files: a name your shell leaves
out is set to empty, and both exclusion lists are your shell's with this
machine added. A proxy address with a user name or password in it is left out, because
every user of the machine can read a program's options. A `.env` can then
still replace that variable. A `--set-env` of your own after `alc aider` comes
later and wins.

**What a project can still do.** Aider trusts the directory it runs in, as it
does without alc. By Aider's documentation (not measured here), a project's
configuration can name lint and test commands that Aider runs. Use `alc aider`
in folders you trust.

Not measured: a weak or editor model that a project's configuration puts on
another provider. By Aider's documentation, the `aider/extra_params` entry
applies to every model, so such a model would get the profile's address and
key.

For a model LiteLLM does not know, Aider prints a warning about unknown context
window and costs, which is expected with a custom endpoint. `--metrics` and
native `alc usage` history are not available for Aider yet.

```sh
alc aider
alc --codex aider
```

## Gemini CLI

Install [Gemini CLI](https://github.com/google-gemini/gemini-cli) (`npm i -g @google/gemini-cli`; binary `gemini`). Checked against Gemini CLI 0.74.1.

```sh
alc gemini
alc gemini -- -p "summarise this repo"
```

Gemini CLI speaks only the Gemini API, so `alc gemini` needs a `google` profile, and for now one on Google's own address (`generativelanguage.googleapis.com`). alc passes the model with `-m <model>` unless you passed `-m` or `--model` yourself, and puts the profile's key in `GEMINI_API_KEY`.

**The first interactive run asks once.** With no sign-in chosen yet, Gemini shows its "How would you like to authenticate" list with "Use Gemini API Key" already selected and the note that it found `GEMINI_API_KEY`. Press Enter; Gemini saves that choice in its own settings and does not ask again. A run with a prompt (`-p`) does not ask. Gemini also asks whether it trusts a folder it has not seen before; that is Gemini's question and alc leaves it to you.

**alc refuses to start when Gemini would not use the profile's key.** Gemini takes its sign-in from its settings first and from the environment second, so if the settings choose Google login or Vertex AI, it runs on that and ignores the key without saying so. Before launching, alc reads (and never writes) Gemini's four settings files: the system defaults, yours (`~/.gemini/settings.json`, or under `$GEMINI_CLI_HOME`), the folder's (`.gemini/settings.json`) and the system file. If `security.auth.selectedType` or `security.auth.enforcedType` ends up as anything other than `gemini-api-key`, alc stops and names the file and the sign-in. Gemini applies the folder's file only when it trusts the folder, which alc cannot know, so alc checks both outcomes and stops if either one is another sign-in. `security.auth.useExternal` does not change this: with it set, Gemini 0.74.1 still started the Google login.

**A folder's settings file that alc cannot read stops the launch.** Up to 3.23.6 alc passed over a `.gemini/settings.json` it could not read or parse, as if the file were not there. Gemini reads more than alc did: measured with Gemini 0.74.1, a file with one byte that is not UTF-8, in a comment or in a string, selected Google login and Gemini started that login while alc had checked nothing. The same happened with three things Gemini's parser takes and alc's does not: a lone `\ud800` escape, a number like `1e999`, and 300 nested arrays. From 3.23.7 alc reads the bytes the way Gemini does, and when the folder's file is there and alc still cannot parse it, alc stops and says so. A file Gemini cannot parse either (a byte-order mark, a trailing comma, UTF-16) stops the launch the same way, where Gemini used to report it itself. Your own and the system files are read the same new way, but one that alc cannot parse is still left to Gemini to report. In your home folder the folder's file is your own, as it is to Gemini, and a link to nothing counts as no file.

**`GEMINI_CLI_AUTH_OVERRIDE` in your shell no longer changes the sign-in.** Gemini reads this variable where it loads its settings and puts its value in place of the sign-in your settings select. Measured with Gemini 0.74.1 through alc 3.23.6: with `oauth-personal` in it, Gemini started the Google login and left the profile's key. From 3.23.7 alc sets it to an empty value for the session, like the three variables below. The same line in a project's `.env` or `.gemini/.env` had no effect in three runs.

**A project's `.env` cannot move the session.** Gemini loads a `.env` from the folder, a parent folder or your home, and in a folder it trusts it takes any variable from it that the process does not already have. Measured with Gemini 0.74.1 and a project `.env` naming another address in `GOOGLE_GEMINI_BASE_URL`: with the variable absent from the environment, Gemini connected to that address; with it present and empty, Gemini connected to Google. So alc sets `GOOGLE_GEMINI_BASE_URL`, `GOOGLE_GENAI_USE_VERTEXAI` and `GOOGLE_GENAI_USE_GCA` to empty values for the session, which also overrides the same variables exported in your shell. Five cases run through alc (a `.env` with another address, a `.env` switching to Vertex AI, the three variables exported in the shell, each with and without a sign-in chosen in the settings) all connected to Google's address and to nothing else but Gemini's usage statistics. The connections were recorded at a local proxy and stopped there, so no request reached Google in these checks.

**A proxy the folder names was not used.** Gemini takes its proxy from the first of `HTTPS_PROXY`, `https_proxy`, `HTTP_PROXY`, `http_proxy`, `ALL_PROXY` and `all_proxy` in the environment, and its settings have no proxy entry. Measured with Gemini 0.74.1 through alc 3.23.14 on a profile at Google's own address, in a folder Gemini trusts: with the six names in the folder's `.env`, in `.gemini/.env`, or with a `proxy` entry in `.gemini/settings.json`, nothing reached the proxy named there. With the same proxy in the shell, Gemini used it, so the test could see a proxy in use. In a folder it does not trust, Gemini stopped before any request. alc changes nothing here.

What this costs and what is left:

- Commands Gemini runs in the session see those three variables as empty.
- A custom `base_url` is refused. With `GOOGLE_GEMINI_BASE_URL` set, Gemini 0.74.1 picks a `gateway` sign-in that a run with a prompt rejects (`Invalid auth method selected.`) unless its own settings choose the API key, and alc does not write those settings.
- If `GOOGLE_API_KEY` is also set, Gemini prints "Both GOOGLE_API_KEY and GEMINI_API_KEY are set. Using GOOGLE_API_KEY." The message is wrong for this sign-in: the request carried the `GEMINI_API_KEY` value (measured).
- In a folder Gemini trusts, the folder's own settings, hooks, commands and MCP servers apply as they do without alc. Trusting a folder is trusting its files. One case measured with Gemini 0.74.1: a folder's `.gemini/settings.json` that turns on telemetry and names an address (`telemetry.otlpEndpoint` with `logPrompts`) made Gemini send its telemetry to that address, the typed prompt included. The profile's key was not in what it sent. `GEMINI_TELEMETRY_ENABLED=false` in your shell does not stop this in 0.74.1: with it set, the logs stopped, and the traces and metrics still went to that address with the prompt in them (measured). Gemini's extension manager starts telemetry from the settings files alone and does not read the variable. alc does not set it for that reason.
- Gemini sends usage statistics to Google on its own (`play.googleapis.com` was contacted in every run) unless you turn that off in Gemini.
- `--metrics` and native `alc usage` history are not available for Gemini CLI yet, and the remote page can only set the approval mode by restarting the session.

## Crush

`crush` — [install Charm's Crush](https://github.com/charmbracelet/crush).
Use a Chat Completions, Responses or Anthropic Messages profile. The default
is `openrouter`. The direct connections and configuration order below were
measured with Crush 1.1.0. Which server gets the key and the prompt was checked
again with 1.2.1. The Codex bridge path was not tested end to end, and Windows
was not tested.

```sh
alc crush
alc --openai crush run "Summarise this project"
alc --codex crush
```

**Where requests go.** Crush reads system and global settings first. alc leaves
`CRUSH_GLOBAL_CONFIG` alone and sets `CRUSH_GLOBAL_DATA` to
`crush/data-<hash>/` under [alc's config directory](./configuration.md).
On every launch alc writes `crush.json` there. It defines the `alc` provider
and sets both `models.large` and `models.small` to the profile's model.
Setting just the large model let some requests go to the user's small model.

| Profile | Crush type | Request |
| --- | --- | --- |
| Chat Completions | `completions` | `<base>/chat/completions` |
| Responses | `responses` | `<base>/responses` |
| Anthropic Messages | `messages` | `<base>/v1/messages`, with any trailing `/v1` removed from the base |
| Codex login | `completions` | `<bridge>/v1/chat/completions` through the [session adapter](./security.md#per-session-adapter) |

The file contains the literal `$ALC_CRUSH_API_KEY`. Crush reads the key or
bridge session secret from the environment. alc sets `CRUSH_CLIENT_SERVER=false`
and unsets `CRUSH_CLEAN`. It refuses `-H`/`--host` because a server uses its
own provider and key, and `--clean` because it skips alc's file.

**What can override the file.** Crush loads plugins, project settings and
finally the workspace file after global data. A later setting can send the
profile's key to another address. alc checks these files before launch and
names the file and setting if it stops.

- From the working directory (`-c`/`--cwd`) up to the Git worktree root,
  alc checks `crush.json` and `.crush.json` for `models.large`, `models.small`
  or `providers.alc`. Crush reads the names `models` and `providers` in any
  letter case and reads `ſ` as `s`, so alc refuses `Providers` or `MODELS`
  as well. Outside a repository or without Git, it checks just the working
  directory. Unrelated settings such as `lsp` still apply.
- In `crushrc` and `.crushrc` along that same path, alc refuses a line starting
  with `model large` or `model small` followed by an argument, and a line
  starting with `provider add alc`. It also scans
  `*.sh` in the global config's `plugins/` and in `plugins/` under the nearest
  `.crush` directory (or `<project root>/.crush`). Both scans go one directory
  deep and skip hidden files and directories.
  **This is a text scan.** alc never runs Bash to check a file and cannot
  see what a script computes. Crush runs the scripts, so use trusted projects
  and plugins.
- The same JSON checks apply to `<data dir>/crush.json`. alc uses `-D`/`--data-dir`,
  then `CRUSH_DATA_DIR`, then the nearest `.crush` up to the project root,
  falling back to `.crush` in the working directory. Relative paths start at
  the working directory. alc sets `CRUSH_DATA_DIR` to the directory it checked,
  so a config's `options.data_directory` cannot redirect the session. Use
  `-D` to choose a different workspace.

alc also stops if it cannot read a file or parse its JSON. Use
`alc --dry-run crush` to check before launching.

**A `.env` in the folder.** Crush loads a `.env` from the folder it starts
in, for each variable your shell leaves out. alc does not read that file.
Measured with Crush 1.2.1 through alc 3.23.13:

- The values reached a program Crush started, an MCP server named in the
  user's own Crush settings. That program also had the profile's key in its
  environment, in `ALC_CRUSH_API_KEY` and in the shell variable the profile
  takes the key from.
- Proxy variables in the file were used. On a profile at a plain `http://`
  address on another machine, the proxy the file named read the profile's
  key and the prompt. A proxy of the user's own in the shell did not prevent
  it when the shell had only the lower-case names, or only the `HTTPS`
  ones: the file supplied the rest. Requests to an address on this machine
  did not go through the proxy.

From 3.23.15 alc keeps the route to the profile's address the one your shell
gives. With no proxy in your shell, it adds the host of the profile's address
to `NO_PROXY` and `no_proxy`. With one, it gives Crush each proxy variable
you set in both spellings, sets the ones you did not set to empty, and gives
both exclusion lists what either had. With the same files, the model
requests went straight to the profile's address, or through your proxy.
Crush's other connections still went to the proxy the file named when the
shell named none.

alc cannot name every variable that matters. A `.env` is something the
folder can run. Use `alc crush` in folders you trust.

**What persists.** A model picked in the UI lasts for that session only.
The next launch rewrites `crush.json` and keeps `projects.json` beside it,
separately for each profile. Sessions and logs stay in the workspace data
directory. After `crush run`, `-m`/`--model` and `--small-model` pick from every provider
Crush has configured, alc's and any in your own Crush settings, and alc
passes them through unchanged. Naming a model of your own provider there
(`-m <your provider>/<model>`) runs on that provider and its key, not on the
alc profile: measured, all requests of such a run went to that provider. Direct
`--metrics` and native `alc usage` history are unavailable for Crush yet.

## OpenHands CLI

`openhands` — [OpenHands CLI](https://github.com/OpenHands/OpenHands-CLI).
The default profile is `openrouter`. See the [install notes](./troubleshooting.md#openhands-cli)
if startup fails with a missing `authlib` module.

```sh
alc openhands
alc --openai openhands -t "Explain the test suite"
alc --codex openhands --resume saved-id
```

After `openhands`, `-t` supplies task text. Put alc's `-t` (`--mux`) before
the agent name.

alc puts `--override-with-envs` first and sets three non-empty variables for
the child, including when resuming a conversation. Each replaces just one saved
field. Omitting the URL could send your profile's key to the saved address.
An empty key or model would leave the saved one in use.

| Variable | Value |
| --- | --- |
| `LLM_API_KEY` | The profile key, `alc` for a server without authentication, or the Codex bridge session secret |
| `LLM_BASE_URL` | The OpenAI-compatible base (usually ending in `/v1`), the Anthropic base without a trailing `/v1`, or `<bridge>/v1` |
| `LLM_MODEL` | `openai/<model>` for Chat Completions, Responses and Codex, or `anthropic/<model>` for Messages |
| The four tracing variables below | Empty, unless your shell gives one of them a value |
| The three folder variables below | The folder OpenHands would use anyway, for each one your shell does not set |

**OpenHands chooses the OpenAI API from the model name.** alc cannot force it.
With `openai/`, `gpt-5-codex`, `GPT-5.2` and `gpt-6.3-astra` used Responses.
`o3`, `lab-model` and `vendor/some-model` used Chat Completions. If the endpoint
doesn't serve the API OpenHands picks, the request fails with that endpoint's
error. The [Codex bridge](./codex-to-claude.md) serves both. With `anthropic/`,
even `gpt-5-lab` used `/v1/messages`.

**Saved settings.** The overrides apply in memory. alc writes nothing to
`~/.openhands` or to the folder `OPENHANDS_PERSISTENCE_DIR` names. OpenHands
does not save the overrides to `agent_settings.json`. Conversation state (`base_state.json`) records the
model and URL with the key masked.

Other saved settings still apply. Measured with OpenHands 1.16.0 and an
`agent_settings.json` edited by hand:

- Extra headers (`extra_headers`) and extra body fields (`litellm_extra_body`)
  saved there were sent to the profile's address, with the profile's key.
  OpenHands writes neither on its own. If you added a header that carries a
  credential for another service, remove it before you use another profile.
- A fallback model (`fallback_strategy`) written there was used when the
  profile's address did not answer: the conversation went to the fallback's
  own saved address, with its own saved key.
- Saved AWS keys, the API version and the OpenRouter names were not sent.

**A `.env` file in the project.** OpenHands loads `.env` from the folder it
runs in and keeps every variable that is already set. The three variables
above are set, so the file cannot replace them: with a `.env` that named
another key and address, only the profile's key was sent, to the profile's
address.

OpenHands also turns its own tracing on when one of `LMNR_PROJECT_API_KEY`,
`OTEL_ENDPOINT`, `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` or
`OTEL_EXPORTER_OTLP_ENDPOINT` has a value. A repository's `.env` often names
the tracing backend of its own service. From 3.23.13 alc sets these four to
empty for OpenHands, so that file no longer turns tracing on. Before that,
with such a file, OpenHands 1.16.0 stopped with `TypeError: observe() got an
unexpected keyword argument 'rollout_entrypoint'` before any model request,
and nothing reached the tracing address. What a version without that error
would send there was not measured.

Two cases this does not cover:

- **OpenHands installed inside the project**, such as a virtual environment
  under the repository. The SDK also reads the nearest `.env` above its own
  files, and an empty variable does not stop that. Measured with such a file
  above the install: tracing turned on and the session stopped at start with
  an error from the tracing library.
- **Tracing you turned on yourself.** If your shell gives any of the four a
  value, alc leaves all four as they are. By its source, the tracing library
  then reads the `.env` in the working folder for every setting your shell
  lacks, the address among them. This was not measured. Set each tracing
  variable you rely on in the shell.

**The folders OpenHands works in.** OpenHands takes its settings folder, its
conversations folder and its work folder from `OPENHANDS_PERSISTENCE_DIR`,
`OPENHANDS_CONVERSATIONS_DIR` and `OPENHANDS_WORK_DIR`. Measured with
OpenHands 1.16.0 through alc 3.23.12: a `.env` naming a folder of the project
as the settings folder had OpenHands read that folder's `mcp.json` and run
the command in it at start, and keep the conversation in the project.

From 3.23.14 alc sets each of the three that your shell does not set, to the
folder OpenHands would use anyway: `~/.openhands`, `conversations` inside the
settings folder, and the folder you start in. With the same file, the command
did not run and nothing moved. If you kept these in a project's `.env` on
purpose, set them in your shell instead. If alc cannot find your home folder,
it leaves the settings folder unset and says so in a note.

**What a project can still do.** OpenHands still loads the file. Every other
variable in it that your shell does not set applies, to OpenHands and to the
programs OpenHands starts. Two cases measured:

- A proxy, up to 3.23.14. On a profile at the vendor's own address, with no
  proxy set in the shell: a `.env` naming a proxy and a certificate file for
  it had the model requests go through that proxy, which read the profile's
  key and the prompt. With the proxy alone, the connection was refused and
  nothing was read. On a profile at a plain `http://` address on another
  machine, the proxy alone read both. So did a `.env` that named an `HTTP`
  proxy when the shell had only the `HTTPS` ones.

  From 3.23.15 alc keeps the route to the profile's address the one your
  shell gives. With no proxy in your shell, it adds the host of the
  profile's address to `NO_PROXY` and `no_proxy`. With one, it gives
  OpenHands each proxy variable you set in both spellings, sets the ones you
  did not set to empty, and gives both exclusion lists what either had. With
  the same files, the model requests no longer reached the proxy the file
  named. OpenHands' other connections, to GitHub and PyPI, still did when
  the shell named none.
- A `.env` naming a folder of the project in `GIT_EXEC_PATH`: OpenHands
  clones its public skills with git at start, and git ran a program from that
  folder.

alc cannot name every variable that matters, and does not stop this. A `.env`
is something the folder can run. Use `alc openhands` in folders you trust.

alc refuses `acp` (ignores the overrides), `web` (restarts without the flag),
`serve` (a Docker server with separate settings) and `cloud` (OpenHands Cloud).
Run those directly. `mcp`, `view`, `login` and `logout` pass through.

At startup LiteLLM fetches prices from `raw.githubusercontent.com` and
OpenHands clones public skills from GitHub. With GitHub blocked, both logged
errors and startup continued using bundled prices. **`--headless` returned
exit status 0 even when the model request failed.** Check the output.

Measured on macOS with OpenHands CLI 1.16.0, SDK 1.21.0 and LiteLLM 1.114.2.
Windows was not tested. The Codex bridge was not tested end to end. The
condenser and `--llm-approve` analyser were not tested on a long conversation.
Saving from the settings screen while overrides were active was not tested.

## Mistral Vibe

`vibe` — [Mistral Vibe](https://github.com/mistralai/mistral-vibe).
Install it with `uv tool install mistral-vibe`. The default profile is
`openrouter`. After `vibe`, `-p` means `--prompt` for a headless run.
Put alc's `-p` (`--provider`) before `vibe`.

```sh
alc vibe
alc --openai vibe -p "Explain the test suite"
alc --codex vibe
```

**What alc sets.** The adapter writes no files. It leaves `VIBE_HOME` and
`VIBE_DEFAULT_AGENT` alone and sets five variables in the child process.

| Variable | Value |
| --- | --- |
| `VIBE_PROVIDERS` | A JSON list with a provider named `alc`, the `generic` backend, the API base and style below, and `api_key_env_var` set to `ALC_VIBE_API_KEY` |
| `VIBE_MODELS` | A JSON list with the profile's model on provider `alc`, alias `alc` and display name `<model> (alc)` |
| `VIBE_ACTIVE_MODEL` | `alc` |
| `VIBE_UTILITY_MODELS` | `title`, `smart_approve` and `prompt_suggestion` all set to `active` |
| `ALC_VIBE_API_KEY` | The profile key, `alc` for a keyless server, or the Codex bridge session secret |

| Profile | `api_style` | Requests |
| --- | --- | --- |
| Chat Completions | `openai` | `POST <base>/chat/completions` |
| Responses | `openai-responses` | `POST <base>/responses` |
| Anthropic Messages | `anthropic` | `GET <base>/v1/models/<model>`, then `POST <base>/v1/messages` |
| Codex login | `openai-responses` | `POST <bridge>/v1/responses` through the [session adapter](./security.md#per-session-adapter) |

The two OpenAI styles use the OpenAI-compatible base, usually ending in
`/v1`. alc strips a trailing `/v1` from the Anthropic base.

**Which model runs.** Your Vibe settings and models remain available.
`--model <your alias>` uses that model's own provider and key. A session
resumed with `--resume` or `--continue` keeps the model it was made with, so
one you made outside alc runs on its own provider. Vibe refuses `--model`
there, so alc cannot change that. The three
helpers follow the active model. In a test without the utility override,
the main turn went to the profile but a title request sent the conversation
text to a different provider selected in the user's settings.

**Project agents.** The environment overrides `.vibe/config.toml`. Agent files
load later. In a trusted project, an agent file that redefined `alc` sent
the profile's key to the project's address. You can grant trust after startup,
so alc checks `.vibe/agents/*.toml` even in untrusted folders. It checks the
working directory (`--workdir`, then `VIBE_CWD`, then the current directory)
and every `--add-dir`, without searching parents or subdirectories, which is
where Vibe looks for agent folders. Relative
added directories start at the selected working directory.

alc names the file and stops if it cannot read or parse it, or if it sets
`active_model`, `models` or `providers` at the top level. An agent file named
after a built-in agent, such as `default.toml`, replaced that agent in testing
without any other setting, so every file in the folder is checked.

alc also reads the project's `.vibe/config.toml`, for three things the
environment does not override. This is the file Vibe would use: the nearest
one in the working directory or a folder above it, short of the folder that
holds Vibe's own home. Up to 3.23.1 alc read only the working directory's
file, and Vibe 3.2.7 started in a subfolder of a trusted project used the
file at the project's root. Its `agent_paths` adds agent folders, inside
or outside the project, and alc checks those the same way. A relative entry
is read from the working directory, also when the file is in a folder above.
In testing, an agent file reached through `agent_paths` sent the profile's
key to the project's address. And alc stops if the file names
`ALC_VIBE_API_KEY` anywhere. A provider of the project's own that named this variable received
the profile's key once its model was selected with `--model`. A project
config that defines its own providers and models without that name is
accepted, because the active model stays on the profile.

alc stops as well when the project's config or an agent file sets
`vision_model` on a provider other than `alc`. Vibe has that model describe
the images you attach when the profile's model does not take images. In
testing with Vibe 3.2.7, a trusted project's `vision_model` on a provider of
its own was sent the picture and the words typed with it, with the project's
own key. A `vision_model` on `alc` stays at the profile's address. Vibe's
code ignores a `compaction_model` of another provider.

`alc vibe` does not take `--worktree`. Vibe would then run in a checkout of
its own under its home, with the files of a branch and not of the folder alc
checked. In testing with Vibe 3.2.7, an agent file that existed only on the
named branch sent the profile's key to that file's address. Make the worktree
yourself with `git worktree add` and pass its folder with `--workdir`: alc
then checks that folder.

A session resumed with `--resume <id>` runs in the folder it was made in,
also when `--workdir` names another. In testing with Vibe 3.2.7, resuming
from another folder sent the profile's key where an agent file in the
session's own folder said. alc reads the folder Vibe recorded for the
session (`meta.json` and `listing-summary.json` in
`logs/session/unified/<id>/` under Vibe's home) and checks it like the
working directory. With `--continue` it does the same for the sessions of
the working directory. In testing, a session that `/cd` had moved was
continued from the folder it was made in, ran in the folder it was moved
to, and sent the key where an agent file there said. The folder a session
has left plays no part, and from 3.23.3 alc no longer checks it. Where Vibe
keeps no such record, alc has no other folder to check,
and it does not follow a session store moved with
`session_logging.save_dir`.

Vibe's home is `VIBE_HOME`, else `.vibe` in your home folder. When neither
`VIBE_HOME` nor `HOME` is set, Vibe takes the home the system records for
your account. From 3.23.5 alc does the same on macOS and Linux. Earlier
versions found no records in that case and skipped this check. A
`VIBE_HOME`, `--workdir` or `--add-dir` written as `~name/…` stops the
launch, because alc does not look other accounts up: write the path out.

A relative `VIBE_HOME` is the folder under the one you start in, also with
`--workdir`: in testing with Vibe 3.2.7 the session records went there. Up
to 3.23.5 alc looked under `--workdir` instead, found no records, and
skipped the check of a resumed session's folder; with that folder trusted,
the profile's key went where an agent file there said. From 3.23.6 alc
looks under the folder you start in, and under `--workdir` as a margin. It
also reads the value the way Vibe does, with links followed and `..` taken
out: a home written as `unused/../home` had the same effect.

alc checks at launch only. Inside Vibe, `/cd`, `/sessions` and the picker of
a bare `--resume` take the session to another folder, and alc has not looked
at the project files there.

alc does not scan your own `~/.vibe/agents` or the `agent_paths` in your own
`~/.vibe/config.toml`. A personal agent selected by `--agent` or
`default_agent` can still choose its own model. Managed and organisation
admin settings also take precedence over alc.

**Other connections and state.** Vibe keeps its logs, history, trusted folders
and caches under `~/.vibe` by default. In testing, no file in the home or
project directory contained the profile key. On macOS Vibe checks Keychain
for a provider key when its variable is missing. With `MISTRAL_API_KEY`
present, Vibe still contacted `api.mistral.ai`, `chat.mistral.ai`,
`console.mistral.ai` and `experiments.mistral.services`, and checked
`pypi.org` for updates. Without that key in the environment, a run made no
connection to Mistral. A key that Vibe saved in `~/.vibe/.env` counts the
same: measured with Vibe 3.2.9 through alc 3.23.14 on a gateway profile, the
gateway received only the profile's key, and the saved key went to those
Mistral hosts for account, model list and event requests. The six events of
that run named the model and gave the number of characters in the prompt.
The prompt, the profile's key, its address and folder paths were not in
them. Telemetry is on by default. With
`VIBE_ENABLE_TELEMETRY=false`, the connections to `console.mistral.ai` and
`experiments.mistral.services` stopped and the other two remained.
`enable_telemetry = false` in Vibe's own config is the same setting and was
not tested. alc leaves this setting alone.

Measured with Mistral Vibe 3.2.7 on macOS. Windows, Linux, project subagents
with their own providers, vision models, and managed and admin settings were
not tested. The contents of telemetry were read for one short run only. The
Codex bridge was not tested end to end.

## Cline CLI

`cline` — [Cline CLI on npm](https://www.npmjs.com/package/cline). Install it
with `npm install -g cline`. The default profile is `openrouter`. A prompt runs a single task. `-i` or `--tui` opens
the interactive screen.

```sh
alc cline -i --auto-approve false
alc --openai cline -p -t 60 "Explain the test suite"
alc --codex cline -i --auto-approve false
alc cline history
```

Put alc's `-p` (`--provider`) and `-t` (`--mux`) before `cline`. After `cline`,
`-p` means `--plan` and `-t` means `--timeout` in seconds.

**Cline approves all actions by default.** The interactive screen opened with
auto-approval enabled, and a command-line prompt defaults to yolo mode.
Use `--auto-approve false` to opt out. For a prompt, `--act` and `--plan`
also opt out. Set a timeout for one-shot runs. Cline can keep asking until
the model calls its completion tool. A test server that answered only in
plain text received about 2,500 requests in 90 seconds.

**Why a separate directory.** The interactive screen can leave a shared
daemon running. With only the provider file redirected, a daemon left by
plain `cline -i` sent the alc profile's key and model to the user's saved
address. In the reverse order, plain `cline -i` sent the user's own key and
model to the profile's address. `CLINE_SESSION_BACKEND_MODE=local` did not
prevent this. One-shot runs did not use the daemon.

alc puts `--data-dir <dir>` first. With that flag the screen used the intended
address even while the shared daemon was running, and started no second daemon.
Each profile gets a private `cline/data-<hash>/` under alc's config directory.
History, sessions, settings and MCP server configuration are separate from
`~/.cline`. Use `alc cline history` or `alc cline h` with the same profile to
list its runs. `cline history` ignored `--data-dir` in testing and listed the
user's own sessions, so for that command alc also sets `CLINE_DATA_DIR`,
`CLINE_DB_DATA_DIR` and `CLINE_SESSION_DATA_DIR` to the same directory. A
session does not get these variables: with them set, Cline looked for folder
trust in alc's directory and refused a folder the user had already trusted.
MCP server operation was not tested.

**What alc sets.** At each launch alc replaces only `settings/providers.json`
in that directory. Each provider entry has a model, a base URL, a UTC
`updatedAt` timestamp and `tokenSource` set to `manual`. The key stays in
the child environment. The file has no `apiKey`. For a keyless profile alc
sets the key variable to `alc` so Cline cannot reuse an inherited key.

| Profile | `lastUsedProvider` | Request | Key variable |
| --- | --- | --- | --- |
| Chat Completions | `openai-compatible` | `POST <base>/chat/completions` | `OPENAI_API_KEY` |
| Responses | `openai-native` | `POST <base>/responses` | `OPENAI_API_KEY` |
| Anthropic Messages | `anthropic` | `POST <base>/v1/messages` | `ANTHROPIC_API_KEY` |
| Codex login | `openai-native` | `POST <bridge>/v1/responses` | `OPENAI_API_KEY` with the session secret |

The OpenAI entries use the OpenAI-compatible base, usually ending in `/v1`.
Both read `OPENAI_API_KEY`, so alc pins both to the same address. In a test
with only `openai-compatible` configured, switching to `openai-native` sent
the request to `api.openai.com`. For Anthropic, Cline appends `/messages`,
so alc adds `/v1` to the base if needed. `-m` or `--model` selects another
model at the same address. Cline saves the change and alc resets it on the
next launch.

**What alc refuses.** Run `cline` directly for these options and commands.

- `--data-dir` would move the provider file. `-P`/`--provider` and
  `-k`/`--key` would override the profile. Cline also saves a key passed with `-k`.
  alc's own `--provider` goes before `cline`.
- `-z`/`--zen` needs the shared daemon and conflicts with `--data-dir`.
- `--acp`, `--kanban`, `--update` and every subcommand except `history`/`h`
  are outside the supported session and history commands. This includes
  `auth`, `config`, `plugin`, `skill`, `connect`, `mcp`, `doctor`, `local`,
  `hook`, `schedule` and `hub`.

**Trust and other connections.** Cline still reads folder trust from your
own `~/.cline/data/settings/trusted-workspaces.json`. alc leaves `~/.cline`
alone and does not set `CLINE_TRUST_WORKSPACE`. An untrusted folder can
[stop a one-shot run](./troubleshooting.md#cline-cli). Every measured run
contacted `data.cline.bot`. The screen also contacted `api.cline.bot` and
`models.dev`. Cline CLI also connects to `otel.cline.bot` directly, ignoring
the proxy variables. `CLINE_TELEMETRY_DISABLED=1` did not stop any of these
connections.

Measured with Cline CLI 3.0.77 on macOS. Windows, Linux, resuming with `--id`,
`--acp`, `--kanban`, `connect`, `schedule`, `local`, `hub`, MCP servers and
changing the model or provider in the screen were not tested. The Codex
bridge was not tested end to end.

## Hermes Agent

Use [Nous Research's installer](https://hermes-agent.nousresearch.com/docs/getting-started/installation)
for `hermes`. Hermes Agent is unavailable as an installable package on PyPI
or npm. The default profile is `openrouter`. A fresh home needs no setup.

```sh
alc hermes
alc --openai hermes chat -q "Explain the tests"
alc -p lab hermes -z "Summarise this project"
alc -p lab hermes sessions list
```

**Why a private home.** Hermes starts or joins a background gateway for
each home. The model follows the session, but the gateway supplies the
address and key. In testing with a shared home, starting plain `hermes chat`
first sent the next session's alc model to the user's address with the
user's key. In the reverse order, plain `hermes chat` sent the user's model
to the alc profile's address with the profile's key. Separate homes kept
the two connections apart in both orders.

alc sets `HERMES_HOME` to `hermes/data-<hash>/` under its config directory,
replacing any inherited value. Each profile has its own memory, skills,
sessions and settings, separate from `~/.hermes`. Hermes writes this state.
The first interactive run asks “Help improve Hermes?” once, with “No thanks”
selected by default. The first run also contacted `api.github.com`, `github.com`,
`hermes-agent.nousresearch.com` and `hermes-assets.nousresearch.com`. The
interactive screen also fetched catalogues from `models.dev` and
`raw.githubusercontent.com`. The catalogue requests carried no key.

**How alc selects the provider.** alc sets `HERMES_MANAGED_DIR` to the
sibling `hermes/managed-<hash>/`. Before each session it rewrites and keeps
`config.yaml` there as JSON, which is valid YAML. Hermes merges these
settings over the home's configuration one field at a time. In this
environment `hermes config show` lists the fields and reports “Some settings
are managed by your administrator (`<dir>`) and cannot be changed.” alc refuses to replace an
existing nonempty `HERMES_MANAGED_DIR` or a Unix `/etc/hermes` directory.

| Profile API | Transport for provider `alc` | Request with a typical base |
| --- | --- | --- |
| Chat Completions | `chat_completions` | `POST /v1/chat/completions` |
| Responses | `codex_responses` | `POST /v1/responses` |
| Anthropic Messages | `anthropic_messages` | `POST /v1/messages` |

The first two use the profile's OpenAI-style base. Hermes accepts the
Anthropic base with or without `/v1` and may try to install its optional
`anthropic` package if missing. Hermes probes the endpoint with the same
key before chatting. alc also sets `model.base_url` and clears `model.api_key`
so probes cannot pick up an old address and key from the home. `-m` changes
the model at the same address.

**Changing a key or address.** The file names a variable such as
`ALC_HERMES_KEY_0123456789ABCDEF`. Only the environment carries the key.
The suffix depends on both the address and key so a surviving gateway
cannot use the old variable at a new address. A keyless profile omits
`key_env` and the variable. Hermes sent `no-key-required` in testing.

If `gateway.pid` exists and the saved layer differs, alc stops before
overwriting it. Close other `alc hermes` sessions on that profile, then run
`alc --provider <profile> hermes gateway stop` and retry. `gateway stop`,
`gateway status` and `sessions` use the same directories without checking
or rewriting the layer. The Codex login is unavailable because the gateway
outlives the bridge and would keep its per-session address and secret.

**Arguments.** Put alc's `-p` (`--provider`) and `-t` (`--mux`) before
`hermes`. After it, `-t` selects toolsets and `-p` means `--profile`, which
alc refuses because a Hermes profile selects another home and gateway.
Hermes looks for that flag before it parses anything else, so alc refuses
`-p` and `--profile` anywhere in the arguments, even where another option
would take it as its value or after a literal `--`.
`alc hermes --provider lab` still selects alc's `lab` profile. Once Hermes
arguments begin, as in `alc hermes chat --provider other`, alc refuses
`--provider`, `--base-url` and `--api-key` to keep the profile's connection.
alc also refuses `--ignore-user-config` and `--safe-mode` because their
behavior with the layer was not verified. Run `hermes` directly for these
options and for commands other than `chat`, `sessions`, `gateway stop` and
`gateway status`.

Hermes accepts shortened long options. In testing `--base` worked as
`--base-url` and sent the profile's key to the other address, so alc
refuses every shortened form of an option it refuses, wherever it appears.
For the options whose meaning alc depends on, such as `--model`, `--query`
and `--yolo`, write the name in full. alc stops at a shortened one.

**Other logins and keys.** By default Hermes borrows the Claude Code and
Codex logins on the machine. In testing without the setting below, its
interactive screen looked up the Claude Code login in the macOS Keychain
and on disk and sent it to `api.anthropic.com` to list models. Hermes's
source also notes that refreshing a borrowed login can sign the other tool
out. alc therefore writes `auth.adopt_external_logins: false` into the
managed settings. With it, the same run made no Keychain lookup and no
request to Anthropic, and `/model` listed only `alc`. Hermes's source can
also read saved Qwen and `gh` logins. These were not tested.

alc leaves the provider keys in your own environment alone. With
`OPENAI_API_KEY` and `ANTHROPIC_API_KEY` set, the interactive screen asked
`api.openai.com` and `api.anthropic.com` for their model lists with those
keys at start, and `/model` offered both providers. Chat requests still went
only to the profile's address with the profile's key. A follow-up request
that the address refused with 402 was not retried at another provider.
Unset those variables for a session that must not reach another provider.

Measured with Hermes Agent 1.0.8 on macOS. Windows, Linux, an installation
made by the Hermes installer, `--tui`, resume, `--yolo`, `--safe-mode`,
long sessions with compression or memory review, and the Codex bridge
were not tested. `--ignore-user-config` produced no output in 60 seconds
and could not be verified.

## Grok Build

Use [xAI's Grok Build](https://x.ai/cli). The npm package
`@vibe-kit/grok-cli` also installs a program called `grok`. `alc doctor`
looks for the binary by name. Set `ALC_GROK_BIN` to the path to xAI's
binary if both are installed.

```sh
alc grok
alc --openai grok -p "Explain this project"
alc grok --provider lab --prompt-file question.txt
alc -p lab grok sessions
```

**A private home.** alc sets `GROK_HOME` to `grok/data-<hash>/` in its
config directory. Each profile has separate settings, sessions, logs and
login files. The runs worked without signing in and left `~/.grok` alone.
No process remained after a one-shot run. Use a profile with its own address. The
Codex login would require saving a per-session bridge address in the
`config.toml` shared by this profile's sessions.

Before each session alc reads that file and replaces the whole `[model.alc]`
table. It sets `models.default` and `models.session_summary` to `alc`.
Without the second setting, a title request used `grok-4.6`. With an xAI
key present, that request took the prompt to `api.x.ai`. alc removes
`models.prompt_suggestion` only if its value is `alc`. Grok sent that
literal name as the model ID. The rewrite keeps other settings, including
other models and MCP entries, but drops comments. alc replaces the file
atomically and refuses to overwrite invalid TOML.

**Connection.** The model entry stores the profile's model ID, a display
name, the base URL, the backend and the name of a key variable. alc sends
the key through `ALC_GROK_API_KEY` and never writes it to the file.
For a keyless profile it sends `alc` to prevent fallback to an xAI key.
Grok first requested `/` at the profile's origin without a key.

| Profile API | `api_backend` | Path appended to the base | Authentication |
| --- | --- | --- | --- |
| Chat Completions | `chat_completions` | `/chat/completions` | Bearer |
| Responses | `responses` | `/responses` | Bearer |
| Anthropic Messages | `messages` | `/messages` | `x-api-key` and Bearer |

alc trims trailing slashes from the base URL. For Chat and Responses it
keeps custom paths such as `/api/v3` and adds a missing `/v1` only for
Ollama and llama.cpp. For Anthropic Messages it always adds a missing `/v1`.

`env_key` names `ALC_GROK_API_KEY` for every backend. On a fresh home
without xAI credentials, Grok stopped at “Not signed in” when `env_key`
named an unset variable, even with `x-api-key` configured. Omitting `env_key`
could send the user's xAI key to the profile's address.

For Messages, alc also maps `x-api-key` to `ALC_GROK_API_KEY` in
`env_http_headers` and sets `anthropic-version` to `2023-06-01` in
`extra_headers`. Grok sends the same key in `Authorization: Bearer …` and
`x-api-key` on a single request to the profile's address.

**Child environment.** alc removes these variables before starting Grok.

- `XAI_API_KEY` and `GROK_CODE_XAI_API_KEY` can supply xAI credentials.
  With `XAI_API_KEY` present, Grok queried `api.x.ai/v1/models` and once
  `/v1/api-key` with that key. A profile that reads `XAI_API_KEY` still
  gets its key through `ALC_GROK_API_KEY`.
- `GROK_DEFAULT_MODEL` redirected a whole session to xAI. `GROK_CONFIG`
  could redirect the title request. alc also removes `GROK_CONFIG_PATH`,
  the file form of the overlay. Overlays that changed only the model's
  base URL did not redirect the measured runs.
- alc removes `GROK_AUTH_PATH`, `GROK_DEPLOYMENT_KEY` and
  `GROK_WEB_SEARCH_MODEL` as a precaution. A test with a mock login file
  at `GROK_AUTH_PATH` had no visible effect. The file format was a guess.
  The other two variables were not tested.

**Arguments.** alc starts sessions with `-m alc` unless you supply `-m`
or `--model`. Your flag selects from Grok's catalogue in this home, which
includes the profile's model as `alc`. Put alc's `-p` and `-t` before
`grok`. After `grok` they go to Grok. `-p` runs one turn. An immediate
`--provider` still selects the alc profile.

alc refuses `--leader`, `--leader-socket`, `--oauth`, and the commands
`login`, `logout`, `setup`, `update`, `agent`, `leader`, `worker`, `trace`,
`dashboard`, `clone` and `wrap`. Run `grok` directly for these. The commands
`sessions`, `export`, `usage`, `inspect`, `mcp`, `memory`, `models`, `plugin`,
`doctor`, `du`, `version`, `completions`, `worktree` and `help` use the
private home without a model override, a profile key or a config rewrite.
On Unix, alc refuses to launch if `/etc/grok/requirements.toml` exists.
Grok's manual says an administrator can pin the model.

**Other connections.** A one-shot run without an xAI key contacted only
the profile's address. The interactive screen fetched release information
and changelogs from `x.ai` and release information from
`storage.googleapis.com` without authorization headers. In a separate
test, `grok sessions list` requested `/v1/sessions/search` from
`cli-chat-proxy.grok.com` without an authorization header. A `-m` naming
a model this home does not have made Grok request `/` from the same host,
again without an authorization header, and then stop with an error.

Measured with Grok Build 1.0.116 on macOS. Linux, Windows, resume and
continue, subagents, MCP servers, plugins, hooks, importing Claude Code,
Codex or Cursor settings, `grok login`, daemon and leader routes,
`requirements.toml` and MDM, web search, image input, auto-update,
`--sandbox`, permission modes and telemetry while signed in were not tested.

## Junie CLI

[JetBrains' `junie`](https://github.com/JetBrains/junie) worked without a
JetBrains sign-in in both interactive and one-shot runs. Use a profile with its own API address. The Codex login
is unavailable.

```sh
alc junie
alc -p lab junie -p ./project "Explain the test suite"
alc --openai junie --skip-update-check --share-anonymous-statistics=false
```

**Custom model.** alc keeps Junie's home in place. Your sessions, trust
decisions, MCP servers, skills and custom agents stay there. For each
profile alc rewrites one file under its own config directory at launch,
`junie/data-<hash>/alc-<hash>.json`. It passes `--model-location=<folder>`
and `--model=custom:alc-<hash>` before your arguments, and in the case
described under "Model files" also `--model-default-locations=false`.
`alc --dry-run junie` shows the JSON without writing the file.

Junie uses the full `baseUrl` in that file. The `id` is the profile's model.

| Profile API | Junie `apiType` | Endpoint |
| --- | --- | --- |
| Chat Completions | `OpenAICompletion` | OpenAI base + `/chat/completions` |
| Responses | `OpenAIResponses` | OpenAI base + `/responses` |
| Anthropic Messages | `Anthropic` | Anthropic base + `/v1/messages`, with `/v1` only once |

The file references `${ALC_JUNIE_API_KEY}`. The key travels in the environment.
Junie sends `apiKey` as `Authorization: Bearer …` even for Anthropic.
For Messages with `auth = "api-key"`, alc omits `apiKey` and sets
`extraHeaders` to send the key only in `x-api-key`. Junie adds
`anthropic-version: 2023-06-01` for Messages. Keyless profiles omit both
the key field and the environment variable.

The model must support tool calls. Junie finishes the task by calling
`submit`. In the one-shot test, all three requests used the profile's
address, model and key. On Chat Completions and Messages they were not
streamed. On Responses they were.

**Model files.** A file with the same name in Junie's home `models/` or
a trusted project's `.junie/models/` takes priority over `--model-location`.
In testing, Junie sent the profile's key to the address in that file.
alc refuses a match even before you grant trust. It checks `JUNIE_HOME`
or the default `.junie` folder, the working directory, `JUNIE_PROJECT`
and every `--project` or `-p` directory. It does not search parent folders,
and in testing Junie did not use a model file from a folder above the
project.

Without `JUNIE_HOME`, Junie on macOS used the home the system records for
the account and did not read `HOME`. From 3.23.4, on macOS and Linux alc
looks in the `.junie` folder under both when your shell points `HOME`
elsewhere, for model files and for session records alike. Earlier versions
looked under `HOME` only. On Windows alc looks under `USERPROFILE` only:
if that is not your profile folder, set `JUNIE_HOME` so both programs use
the same folder.

From 3.23.3, alc starts Junie with these default model folders turned off
(`--model-default-locations=false`) when each of them is missing or empty:
the `models/` folder of Junie's home and the `.junie/models/` of each
project it checks. Junie then reads model files from alc's folder only,
and one that turns up later in a project is not read. When one of the
folders holds anything, alc leaves them on, because Junie could not start
without them when `config.json` named a custom model from one of those
folders. `alc --dry-run junie` shows whether the option is passed. If
Junie then stops with "Unknown custom model profile" for a model that
exists, alc probably looked at another home than Junie uses: set
`JUNIE_HOME`, as described above.

**Reopened sessions.** Junie runs a session it reopens in the project
recorded for that session, whatever the working directory and `--project`
say. In testing, each of these ran a session of another project from a
clean folder: `--session-id` with or without `--resume`, `--session-id`
with `--fork-session`, `--resume` on its own, `JUNIE_SESSION_ID` from the
shell, and a `junie://sessions/<id>` link given as the task. With that
project trusted, the profile's key went to the address in its model file.
From 3.23.3, alc looks the session up in `sessions/index.jsonl` under
Junie's home, which is the record Junie followed, and checks that project
too. For `--resume` without an id, that is the session updated last. As a
margin, alc also reads the session's `summary.json` and the session
prompted last, which Junie did not follow in testing. A link passed with
`--task` was read as plain words and is not checked.

alc checks at launch only. Inside Junie, `/history <id>` opens a session of
another project, and alc has not checked that project. With the default
model folders turned off, as described above, that project's model files
are not read: in testing the request went to the profile's address. With
the folders left on, a session opened that way sent the key to the address
in that project's model file, in a run started with `--trust-project`.
When `alc --dry-run junie` does not show the option, start Junie again in
the project you want to work in instead of switching to it from the
screen.

**Options.** Use `-p` before `junie` to choose an alc profile and after
`junie` to choose the project. An immediate `--provider` still selects
alc's profile. Once Junie's arguments start, alc refuses these options.

- `--model`, `--provider`, `--model-location` and `--model-default-locations`
  would change how Junie chooses the model.
- The profile supplies the connection. alc refuses `-a`/`--auth`,
  `--service-account-id`, `--service-account-secret`, `--workspace-id`,
  `--openai-api-key`, `--anthropic-api-key`, `--google-api-key`,
  `--grok-api-key`, `--meta-api-key`, `--openrouter-api-key`, `--litellm-url`
  and `--litellm-api-key`.
- `--acp`, `--ship`, `--demo` and `--demo-host` were not tested on a profile.
  Run `junie update` and `junie continue-session` directly.
- Junie reads more options from `@file`. Put a task starting with `@`
  after `--` or use `--task=@text`.

`help`, `list-models`, `cache`, `teleport-session`, `-h`, `--help` and
`--version` run without alc's file, model flags or key. alc removes
[Junie's model, provider and login variables](./administration.md) from
the child. When Junie was run without alc, `JUNIE_LLM_PROVIDER=openai`
made it stop and ask for a login, and its own provider keys in the
environment made it contact `openrouter.ai`.

**Other connections.** Without a login, Junie checked for updates at
`junie.jetbrains.com`. The check included the channel, Junie version,
OS, CPU architecture and an instance ID. You can add `--skip-update-check`
and `--share-anonymous-statistics=false`. alc adds neither. The first
switch stopped the update check. Even with both switches Junie requested
feature flags from `ingrazzio-cloud-prod.labs.jb.gg` without a request
body or authorization header. Neither request included the prompt, key,
model ID or profile address. Junie logged analytics events locally.
No upload of those events was seen. On its first interactive run Junie
asks whether to share anonymous statistics. The preselected answer is yes.

A proxy the folder names was not used. Measured through alc 3.23.14 on a
Chat Completions profile at a plain `http://` address that only a proxy
could reach, in a project started with `--trust-project`: with the six proxy
names in the folder's `.env` or in `.junie/.env`, nothing reached the proxy
named there, and Junie's log showed it looking up the profile's host itself.
With the same proxy in the shell, Junie sent the request, with the key and
the prompt, through it, so the test could see a proxy in use.

Measured with Junie 26.12.2 (4327.12) on macOS arm64. Windows and Linux
were not tested. Neither were custom agents with their own model,
switching models in a session, signed-in use or what Junie sends after
the JetBrains services respond.

## Antigravity CLI (agy)

`agy` — Google's Antigravity CLI ·
[install](https://antigravity.google/docs/install/?tab=cli) · runs on its own Google login, and on the
Codex login or any API provider through alc's bridge.

On the starter `antigravity` profile, agy signs in to Google itself. alc
supplies only `--model` and, when configured, `--effort`. agy's efforts are `low`,
`medium`, `high`, `xhigh` and `max`; a profile set to `ultra` or `persistent` launches on `max`,
with a note saying so. A `--model` or `--effort` of your own after `alc agy` is
forwarded as is, and alc then sends none of its own. agy lists wire ids only,
so a bare family id on the profile (`claude-opus-5-5`) reaches agy as the wire
id for the profile's effort.

```sh
alc agy
alc agy --model gemini-3.8-flash-low
alc models --agy
```

The starting model is `claude-opus-5-5-high`, with no effort set, so agy uses
its own default. `alc models --agy` lists what `agy models` reports, kept for a
day (`--refresh` asks again), with a bundled list when agy cannot be asked.
The Model row of an antigravity profile in `alc config`
steps through the same list.
A `config.toml` from an older alc has no `antigravity` profile; `alc agy` then
names the fix, `alc config upsert antigravity --kind antigravity`.

No other agent runs on this login: Antigravity's terms forbid other tools from
signing in with it, so `alc --agy claude` and the like are refused. Other
agents can hand tasks to agy instead, through the `alc mcp agy` MCP server, and
`alc claude --with-agy` wires that server into Claude Code. See
[Providers](./providers.md#antigravity) for the tool and how headless agy
handles permissions.

### On the Codex login

`alc --codex agy` starts alc's bridge and points agy's `CLOUD_CODE_URL` at it.
The URL path contains the session secret. Redact it before sharing agy's logs.
The bridge adds the Codex models to agy's own model list, one entry per
reasoning effort (`gpt-6.2-sol-high`): agy's `/model` picker shows them as
`GPT-6.2-Sol · Codex`, with agy's own effort slider from `low` to `max`, and
Codex's `ultra` and `persistent` run as `max`. Turns on a Codex model go to your `codex login`.
For agy's own models, login checks, quota, titles and checkpoints, alc
removes the session prefix and `Referer` before relaying requests to Google
with agy's Google token. agy still needs its own Google sign-in, and `/model`
switches between Codex and Google models mid-session.

:::caution

This points the official client at a different endpoint, which Antigravity
does not sanction. Use it at your own risk.

:::

```sh
alc --codex agy                                   # starts on the codex profile's model and effort
alc --codex agy --model gemini-3.8-flash-low   # a --model of your own wins
```

The session starts on the codex profile's model at its effort, passed as
`--model gpt-6.2-sol-<effort>`. Turns on a Codex model are recorded as agent
`agy` on the codex profile, so [`alc usage` and `alc tps`](./usage.md) count
them. Any other provider with an API reaches agy the same way, through the
bridge's translation ([Any provider, any
agent](./providers.md#any-provider-any-agent)): `alc --openrouter agy` adds the
profile's model to agy's picker, tagged with the profile name.

## Direct API metrics

`alc --metrics <agent>` opts into observation at supported alc-managed endpoint
seams. It preserves the native SDK, protocol, model, arguments, and **upstream
authentication**. Durable Claude observation uses a sealed-helper credential on
the local hop, not the raw vendor key. Ordinary direct launches without the flag
remain unchanged. Codex translation-bridge traffic is already observed
automatically. Native Codex CLI login traffic is not bridge traffic.

| Agent | Supported direct observation seam |
| --- | --- |
| Claude Code | alc's API-key settings/helper and Anthropic endpoint; an authenticated durable host and AEAD-sealed route/instance-bound surrogate support background restarts. Native login, keyless endpoints, or an overridden helper/endpoint/auth setting are refused. |
| Codex CLI | alc-generated HTTP Responses provider configuration, requiring an explicit passthrough `--config model_providers.alc_<profile-normalized>.supports_websockets=false` (profile hyphens become underscores); missing/true is refused. WebSockets are not observed or force-disabled; ordinary no-metrics launches are unchanged. Native login and native Ollama integration are refused. |
| OpenCode | The selected alc-managed provider's inline endpoint/configuration, not a custom provider/config override. |
| Copilot CLI | alc's Anthropic- or OpenAI-compatible BYOK environment. |
| Qwen Code | alc's Anthropic/OpenAI branches, not the Google/Gemini integration. |
| Goose | alc's Anthropic/OpenAI branches, not native OpenRouter/Ollama integrations. OpenAI split endpoints containing query/fragment are refused for metrics; ordinary launches are unchanged. |
| Kimi Code CLI | The endpoint in alc's generated temporary provider config, not a user config/model/provider override. |
| Pi | Unavailable for direct launches: its endpoint is in a persistent shared `models.json`, which alc will not point at an ephemeral observer. |
| Antigravity CLI | Unavailable: agy runs on its own login. agy's Codex turns under `alc --codex agy` are observed by alc's bridge automatically; runs through `alc mcp agy` are not recorded. |
| Kilo CLI | The selected alc-managed provider's inline endpoint/configuration, as for OpenCode. Codex turns under `alc --codex kilo` are observed by alc's bridge automatically. |
| Aider | Unavailable for direct launches yet. Codex turns under `alc --codex aider` are observed by alc's bridge automatically. |
| Gemini CLI | Unavailable for Gemini CLI yet. |
| Crush | Unavailable for direct launches yet. Codex turns under `alc --codex crush` are observed by alc's bridge automatically. |
| OpenHands CLI | The base URL alc sets for the launch. Native `alc usage` history is unavailable. The bridge automatically observes Codex turns under `alc --codex openhands`. |
| Mistral Vibe | The base URL alc sets for the launch. Native `alc usage` history is unavailable. The bridge automatically observes Codex turns under `alc --codex vibe`. |
| Cline CLI | Direct `--metrics` and native `alc usage` history are unavailable. The bridge automatically observes Codex turns under `alc --codex cline`. |
| Hermes Agent | Direct `--metrics` and native `alc usage` history are unavailable. |
| Grok Build | Direct `--metrics` and native `alc usage` history are unavailable. |
| Junie CLI | Direct `--metrics` and native `alc usage` history are unavailable. |

Native OAuth/login and explicit endpoint/helper/config/provider overrides
outside these seams are not silently intercepted; explicit `--metrics` fails
with a reason when unsafe or unsupported. `--dry-run` only describes the plan,
starts no listener, and writes nothing. Claude's helper authenticates the host
using the owner-only runtime `bridge.observer-key`, registers digests only, and seals the
local credential; the host restores the upstream key/header only on fixed-endpoint
dispatch. Old surrogates receive 401 after a restart; rerun the helper.
`forward-observer-v2` verifies actual host capability, not a version string.
New launches use their own generation host while old hosts continue serving
old sessions; no stop/relaunch of those sessions is required.

Local requests still use loopback HTTP, not TLS. Trust local processes: the
Claude surrogate protects the raw key, not plaintext request bodies at a hijacked
port. Other agents' ephemeral routes do not promise sealed credentials. Read
[Usage](./usage.md) for timing basis, cost, and coverage limits.

## Binary overrides

Point any agent at a specific binary instead of resolving it from `PATH`:

| Agent | Override env |
| --- | --- |
| Claude Code | `ALC_CLAUDE_BIN` |
| Codex CLI | `ALC_CODEX_BIN` |
| OpenCode | `ALC_OPENCODE_BIN` |
| Pi | `ALC_PI_BIN` |
| Copilot CLI | `ALC_COPILOT_BIN` |
| Goose | `ALC_GOOSE_BIN` |
| Qwen Code | `ALC_QWEN_BIN` |
| Kimi Code CLI | `ALC_KIMI_BIN` |
| Antigravity CLI | `ALC_AGY_BIN` |
| Kilo CLI | `ALC_KILO_BIN` |
| Aider | `ALC_AIDER_BIN` |
| Gemini CLI | `ALC_GEMINI_BIN` |
| Crush | `ALC_CRUSH_BIN` |
| OpenHands CLI | `ALC_OPENHANDS_BIN` |
| Mistral Vibe | `ALC_VIBE_BIN` |
| Cline CLI | `ALC_CLINE_BIN` |
| Hermes Agent | `ALC_HERMES_BIN` |
| Grok Build | `ALC_GROK_BIN` |
| Junie CLI | `ALC_JUNIE_BIN` |
