---
id: providers
title: Provider compatibility
sidebar_position: 5
description: Which LLM providers work with each of the nineteen coding agents, the sixteen built-in provider-kind presets and their default URLs, key envs and models.
keywords:
  - anthropic messages api
  - openai responses api
  - llm gateway
  - provider presets
  - coding agent compatibility
---

# Provider compatibility

The nineteen agents do not all speak the same model protocol, so alc checks the
pair before launch instead of sending a request that cannot work.

| Agent | Accepts | Protocol |
| --- | --- | --- |
| Claude Code | An Anthropic-compatible endpoint | `anthropic-messages` |
| Codex CLI | The OpenAI Responses API | `openai-responses` |
| OpenCode | Any API-compatible provider | any |
| Pi | Anthropic, OpenAI, or OpenAI-compatible | any |
| Copilot CLI | OpenAI- or Anthropic-compatible | `openai-chat`, `anthropic-messages` |
| Goose | OpenAI- or Anthropic-compatible | `openai-chat`, `anthropic-messages` |
| Qwen Code | OpenAI-, Anthropic-, or Gemini-compatible | `openai-chat`, `anthropic-messages` |
| Kimi Code CLI | OpenAI- or Anthropic-compatible | `openai-chat`, `anthropic-messages` |
| Kilo CLI | Any API-compatible provider | any |
| Aider | OpenAI- or Anthropic-compatible | `openai-chat`, `anthropic-messages` |
| Gemini CLI | The Gemini API on Google's own address | a `google` profile only |
| [Crush](./agents.md#crush) | Chat Completions, Responses or Anthropic Messages | `openai-chat`, `openai-responses`, `anthropic-messages`, `dual` |
| [OpenHands CLI](./agents.md#openhands-cli) | Chat Completions, Responses or Anthropic Messages. OpenHands chooses between the two OpenAI APIs by model name. | `openai-chat`, `openai-responses`, `anthropic-messages`, `dual` |
| [Mistral Vibe](./agents.md#mistral-vibe) | Chat Completions, Responses or Anthropic Messages | `openai-chat`, `openai-responses`, `anthropic-messages`, `dual` |
| [Cline CLI](./agents.md#cline-cli) | Chat Completions, Responses or Anthropic Messages | `openai-chat`, `openai-responses`, `anthropic-messages`, `dual` |
| [Hermes Agent](./agents.md#hermes-agent) | Chat Completions, Responses or Anthropic Messages | `openai-chat`, `openai-responses`, `anthropic-messages`, `dual` |
| [Grok Build](./agents.md#grok-build) | Chat Completions, Responses or Anthropic Messages | `openai-chat`, `openai-responses`, `anthropic-messages`, `dual` |
| [Junie CLI](./agents.md#junie-cli) | Chat Completions, Responses or Anthropic Messages | `openai-chat`, `openai-responses`, `anthropic-messages`, `dual` |
| Antigravity CLI | Its own Google login; the Codex login or any API through alc's bridge | `antigravity-native` |

Whatever an agent accepts natively, it also runs on one `codex login` through
the [Codex bridge](./codex-to-claude.md) with four exceptions. Gemini CLI speaks
only the Gemini API. Hermes Agent needs a profile with its own address because
its gateway outlives the bridge. Grok Build would have to save the bridge's
per-session address in a shared `config.toml`. Junie CLI needs a profile with its own
API address. The Antigravity CLI runs there too,
still signed in to Google for its own models ([On the Codex
login](./agents.md#on-the-codex-login)). agy's own Google login is for agy
alone; other agents can hand tasks to agy instead ([Antigravity](#antigravity)).

## Any provider, any agent

For Claude Code, Codex CLI and agy, a pair the table rules out still runs: alc
starts its bridge in-process for the session and translates each turn to the
provider's own wire. Claude Code on
OpenAI, Groq, xAI or Gemini, Codex CLI on a Chat Completions or Anthropic-only
provider, and agy on any provider with an API all launch this way.

| Profile offers | The bridge speaks |
| --- | --- |
| `openai-responses` | OpenAI Responses (`…/responses`) |
| `openai-chat` or `dual` | Chat Completions (`…/chat/completions`) |
| `anthropic-messages` only | Anthropic Messages (`…/v1/messages`) |

The agent uses a [session secret](./security.md#per-session-adapter) to reach
the bridge. The bridge signs upstream requests with the profile's key and
retries once without a field the provider refuses by name (`max_tokens` on a
reasoning model, say). Tool calls and their results travel as tool calls;
reasoning a provider streams is shown, never replayed. Claude Code on this path
runs every model alias on the profile's model, and its [background
sessions](./background-sessions.md) end with the alc that started them. agy
lists the profile's model in its `/model` picker, tagged with the profile name,
and still needs its own Google sign-in to start.

`alc doctor` prints this matrix resolved against your own profiles.

## Your own gateway

Use a custom profile and the address your gateway documents, with its path:

```sh
alc config upsert work --kind custom --protocol anthropic-messages \
  --base-url https://gateway.example/team-a/v1 \
  --model my-model --api-key-env GATEWAY_KEY
alc config test work
alc -p work claude
```

[`alc config test`](./configuration.md#test-a-profile) sends one short request
and says whether the address, the key and the model name work.

- **Anthropic Messages.** The address works with or without `/v1` at its end.
  Requests go to `<address without /v1>/v1/messages`.
- **Chat Completions and Responses.** alc uses the address as you give it, so
  include `/v1` if the gateway's paths have it. Requests go to
  `<address>/chat/completions` or `<address>/responses`.
- **Two addresses.** When the gateway has a separate address for the Anthropic
  API, give it with `--anthropic-base-url`. Agents that use that API get this
  address, and never the provider's own. On `--protocol anthropic-messages`
  one of the two is enough.
- A trailing slash does not matter.
- **Responses only.** On a custom `openai-responses` profile, Pi, Copilot CLI,
  Goose, Qwen Code, Kimi Code CLI and Aider still use Chat Completions, and
  OpenHands chooses by model name. They need a gateway that serves both.

These forms were measured on macOS against a stand-in server and against
LiteLLM 1.114.1, with every agent in the table that takes a custom profile,
except Antigravity CLI.

### Azure, Foundry and Bedrock addresses

These values come from each cloud's documentation. alc has not been tested
against an account on them, so run `alc config test` before you rely on one.

| Service | `--base-url` | `--protocol` | `--auth` | `--model` |
| --- | --- | --- | --- | --- |
| [Azure OpenAI](https://learn.microsoft.com/en-us/azure/foundry/openai/api-version-lifecycle) | `https://<resource>.openai.azure.com/openai/v1` | `openai-responses` | `bearer` | Your deployment name |
| [Claude in Microsoft Foundry](https://platform.claude.com/docs/en/build-with-claude/claude-in-microsoft-foundry) | `https://<resource>.services.ai.azure.com/anthropic` | `anthropic-messages` | `api-key` | Your deployment name |
| [Amazon Bedrock, OpenAI-compatible](https://docs.aws.amazon.com/bedrock/latest/userguide/inference-responses-api.html) | `https://bedrock-runtime.<region>.amazonaws.com/openai/v1` | `openai-responses`, or `openai-chat` for GPT OSS models | `bearer` | The inference profile or model ID |

Leave out `?api-version=…` and anything else after a `?`. Agents add a path to
the end of the address, so alc refuses to save one with a `?`. The key is an API
key of that service; alc does not sign in with Entra ID or AWS credentials.

On Foundry, `alc config test` sends the key in `x-api-key` only, as Microsoft
documents. Claude Code sends it in `Authorization` as well, and whether Foundry
accepts both together has not been checked.

## Presets

Choosing a `--kind` fills in an endpoint, a key variable and a starting model.
Every value is a plain field in `config.toml` that `alc config upsert`
overrides.

| Kind | Default endpoint | Key env | Starting model |
| --- | --- | --- | --- |
| `anthropic` | `https://api.anthropic.com` | `ANTHROPIC_API_KEY` | `sonnet` |
| `openai` | `https://api.openai.com/v1` | `OPENAI_API_KEY` | `gpt-6.2-sol` |
| `openrouter` | `https://openrouter.ai/api/v1` | `OPENROUTER_API_KEY` | `anthropic/claude-sonnet-5.6` |
| `codex` | — (native `codex login`) | — | — |
| `antigravity` | — (native `agy` login) | — | `claude-opus-5-5-high` |
| `ollama` | `http://localhost:11434` | — | `qwen3-coder` |
| `vllm` | `http://localhost:8000/v1` | — | — (ships disabled) |
| `llamacpp` | `http://localhost:8080/v1` | `LLAMA_API_KEY` | — (the name the server lists) |
| `deepseek` | `https://api.deepseek.com/v1` | `DEEPSEEK_API_KEY` | `deepseek-v4-pro` |
| `moonshot` | `https://api.moonshot.ai/v1` | `MOONSHOT_API_KEY` | `kimi-k3.1-pro` |
| `zai` | `https://api.z.ai/api/paas/v4` | `ZAI_API_KEY` | `glm-5.4` |
| `minimax` | `https://api.minimax.io/v1` | `MINIMAX_API_KEY` | `MiniMax-M4` |
| `groq` | `https://api.groq.com/openai/v1` | `GROQ_API_KEY` | `openai/gpt-oss-120b` |
| `xai` | `https://api.x.ai/v1` | `XAI_API_KEY` | `grok-4.7` |
| `google` | `https://generativelanguage.googleapis.com/v1beta/openai` | `GEMINI_API_KEY` | `gemini-3.8-flash` |
| `mistral` | `https://api.mistral.ai/v1` | `MISTRAL_API_KEY` | `mistral-large-4-0` |
| `alibaba` | `https://dashscope-intl.aliyuncs.com/compatible-mode/v1` | `DASHSCOPE_API_KEY` | `qwen4-max` |
| `cerebras` | `https://api.cerebras.ai/v1` | `CEREBRAS_API_KEY` | `gpt-oss-120b` |
| `together` | `https://api.together.ai/v1` | `TOGETHER_API_KEY` | `moonshotai/Kimi-K3.1-Pro` |
| `fireworks` | `https://api.fireworks.ai/inference/v1` | `FIREWORKS_API_KEY` | `accounts/fireworks/models/kimi-k3p1-pro` |
| `deepinfra` | `https://api.deepinfra.com/v1/openai` | `DEEPINFRA_API_KEY` | `moonshotai/Kimi-K3.1-Pro` |
| `nvidia` | `https://integrate.api.nvidia.com/v1` | `NVIDIA_API_KEY` | `nvidia/nemotron-3-ultra-550b-a55b` |
| `huggingface` | `https://router.huggingface.co/v1` | `HF_TOKEN` | `zai-org/GLM-5.3` |
| `sambanova` | `https://api.sambanova.ai/v1` | `SAMBANOVA_API_KEY` | `MiniMax-M3.1-Flash` |
| `custom` | — (you provide it) | — (name it with `--api-key-env`) | — |

A preset's address can be changed to a gateway or proxy with `--base-url`. Every
agent then sends its requests and the key there. Gemini CLI cannot be moved, so
alc refuses to start it on such a profile.

**A gateway set up in the shell.** Some companies set `ANTHROPIC_BASE_URL` and
`ANTHROPIC_API_KEY` on every machine. alc takes a key from the shell, but never
an address, so the gateway's key would go to the vendor. When the shell has both
and they are not for the profile's address, alc uses the key saved with
`alc config key`. Without a saved key it stops and shows the command that gives
the profile the gateway's address:

```sh
alc config upsert anthropic --base-url "$ANTHROPIC_BASE_URL"
```

This covers `anthropic`, `openai`, `openrouter` and `google` profiles that take
the key from the vendor's usual variable, and these addresses:
`<VENDOR>_BASE_URL`, `<VENDOR>_API_BASE` and `<VENDOR>_HOST`, and for `google`
`GOOGLE_GEMINI_BASE_URL` and `GEMINI_API_BASE`. An address on this machine, such
as a local proxy, does not count. `alc doctor` reports such a shell too.

Claude Code can also sign in with your own account. If the shell points to a
gateway and the `anthropic` profile has no key, `alc claude` uses that account
at Anthropic and says so. To use a gateway that takes `ANTHROPIC_AUTH_TOKEN`:

```sh
alc config upsert anthropic --base-url "$ANTHROPIC_BASE_URL" \
  --auth bearer --api-key-env ANTHROPIC_AUTH_TOKEN
```

`alc config upsert anthropic --auth native` keeps the account and hides the note.

The same goes for `ANTHROPIC_CUSTOM_HEADERS`, `OPENAI_CUSTOM_HEADERS`,
`GEMINI_CLI_CUSTOM_HEADERS` and OpenAI's organization and project variables,
which several agents send wherever they are pointed. An agent gets them only when
the profile is on the server that the shell names beside them, or when the shell
names none and the profile is on that vendor or on an address of your own.

Crush and older versions of Pi also sent `ANTHROPIC_AUTH_TOKEN` along with the
profile's key. When the shell has that token and the profile uses Anthropic
Messages, `alc crush` and `alc pi` start without it, `ANTHROPIC_BASE_URL` and
`ANTHROPIC_API_KEY`. Commands that the agent runs do not see them either. A
profile whose key variable is `ANTHROPIC_AUTH_TOKEN` keeps all three.

**A gateway in Claude Code's own settings.** `~/.claude/settings.json` and a
project's `.claude/settings.json` can hold `ANTHROPIC_BASE_URL` together with a
token or an `apiKeyHelper`. An `anthropic` profile without a key follows them, as
`claude` does, and alc says so. On every other profile alc keeps them out: the
token and `ANTHROPIC_CUSTOM_HEADERS` go to no other server. alc stops when it
cannot keep them apart, for example when the profile has another address but no
key. Managed settings win over alc's settings in Claude Code, and alc does not
check them.

New `openai` profiles also start with `low` reasoning effort. Existing profiles
keep their saved model and effort.

`antigravity` launches the Antigravity CLI on its own login, and only the
Antigravity CLI: every other agent is refused on it
([Antigravity](#antigravity)). A `config.toml` written before it existed lacks
the profile; `alc config upsert antigravity --kind antigravity` adds it.

**The hosted platforms.** `mistral`, `alibaba`, `cerebras`, `together`,
`fireworks`, `deepinfra`, `nvidia`, `huggingface` and `sambanova` are each the
vendor's own API. Add one and save its key:

```sh
alc config upsert together --kind together
alc config key together
alc --together claude
```

- `alibaba` is Alibaba Cloud Model Studio (DashScope) in the Singapore region. A
  key from the Beijing region belongs on `dashscope.aliyuncs.com`:

  ```sh
  alc config upsert alibaba --kind alibaba \
    --base-url https://dashscope.aliyuncs.com/compatible-mode/v1 \
    --anthropic-base-url https://dashscope.aliyuncs.com/apps/anthropic
  ```

  A workspace with an address of its own is set the same way.
- `huggingface` is Hugging Face Inference Providers. A model id can end in
  `:fastest`, `:cheapest` or `:<provider>` to choose who serves it.
- `cerebras` has a smaller context window than most: 65K on the free tier for
  the starting model. A long session fills it quickly.
- `nvidia` is the hosted API of build.nvidia.com.

The addresses and starting models of these nine were checked on 2026-12-30
against each vendor's documentation and, where there is one, its public model
list. alc's tests cover what each agent is given. A session with a real key on
each of them has not been run.

Model IDs drift faster than alc releases, so treat every starting model as a
value to edit rather than a promise about what the provider serves today.

## Claude-ready without extra configuration

DeepSeek, Moonshot, Z.ai, MiniMax, Alibaba Model Studio, Together, Fireworks,
DeepInfra, Hugging Face and SambaNova each publish a second,
Anthropic-compatible base URL beside their OpenAI-shaped one, so Claude Code
runs on them directly:

| Kind | Anthropic-compatible URL |
| --- | --- |
| `deepseek` | `https://api.deepseek.com/anthropic` |
| `moonshot` | `https://api.moonshot.ai/anthropic` |
| `zai` | `https://api.z.ai/api/anthropic` |
| `minimax` | `https://api.minimax.io/anthropic` |
| `alibaba` | `https://dashscope-intl.aliyuncs.com/apps/anthropic` |
| `together` | `https://api.together.ai` |
| `fireworks` | `https://api.fireworks.ai/inference` |
| `deepinfra` | `https://api.deepinfra.com/anthropic` |
| `huggingface` | `https://router.huggingface.co` |
| `sambanova` | `https://api.sambanova.ai` |

Moving one of these to a gateway with `--base-url` moves Claude Code too: alc
then translates its requests for the gateway's Chat Completions API and leaves
the address above alone, and Alibaba's Beijing address with it. If the gateway
has an Anthropic address, give it with `--anthropic-base-url`.

An Anthropic address you gave yourself, such as a workspace's, is not moved:
alc cannot tell whose it is. When `--base-url` alone takes such a profile to
another server, `alc config upsert` says where Claude Code still goes; pass
`--anthropic-base-url ''` to send it through the new address too.

## Claude Code on a local server

Ollama, llama.cpp and vLLM each answer Anthropic Messages at their root, beside
the OpenAI routes, so Claude Code runs on all three whichever OpenAI protocol a
profile names for the other agents. [Local models](./local-models.md) covers
what alc sets for each and how to keep the first turn short.

## Antigravity

`alc agy` launches Google's Antigravity CLI on its own Google login
([Antigravity CLI](./agents.md#antigravity-cli-agy)). That login is agy's
alone. Antigravity's [terms](https://antigravity.google/terms) (clause 6) say
that "using third party software, tools, or services to access the Service
(e.g. using OpenClaw with Antigravity OAuth) is a breach of this Agreement",
and Google has suspended accounts for it. Older alc releases ran every other
agent on that login by reading the token agy stores and presenting themselves
to Google as agy; that route is gone. alc no longer reads agy's login at all.

Any other agent on the `antigravity` profile — `alc --agy claude`,
`alc --agy opencode`, `alc -p antigravity pi` — is refused before launch:

```text
error: provider 'antigravity' is agy's own Google login, which only the Antigravity CLI may use: Antigravity's terms forbid other tools from signing in with it, and alc no longer routes claude through it. Run agy itself with `alc agy`, or use `alc claude --with-agy` (Claude Code on its own provider, with agy as a tool it can hand tasks to)
```

For an agent other than Claude Code the last part reads "or use \<agent\> on
another provider, with agy added as an MCP server: `alc mcp agy` (stdio)". A
`[defaults]` entry that points another agent at the antigravity profile no
longer fails config validation; the launch that would use it reports the error
above. A background bridge route an older alc wrote for Antigravity no longer
parses and is refused; start the session again on another provider.

`alc usage` lists the antigravity profile with the note "agy's own login; see
its quota inside agy", and `alc doctor` checks agy's binary, the profile and its
models.

### Handing tasks to agy

`alc mcp agy` is a stdio MCP server with one tool, `agy` (`mcp__agy__agy` in
Claude Code). Each call runs your own, unmodified
`agy --print <prompt> --output-format stream-json` in the server's working
directory — the calling agent's project — on agy's own sign-in, and returns
agy's final answer with a `conversation_id`. alc handles no Google credential
on this path.

`alc claude --with-agy` wires it into Claude Code for one session. Claude Code
runs on the provider `alc claude` would use, and alc appends an
`--mcp-config` naming this alc and its config directory:

```sh
alc claude --with-agy
alc --codex claude --with-agy
```

It is refused when `agy` is not on `PATH`, and together with Claude
subcommands that run directly, such as `alc claude mcp ...`. Any other MCP
client adds the server itself:

```sh
claude mcp add agy -- alc mcp agy
```

```json
{"mcpServers": {"agy": {"command": "alc", "args": ["mcp", "agy"]}}}
```

| Argument | Meaning |
| --- | --- |
| `prompt` | Required. The task, complete on its own: agy sees nothing of the calling conversation. |
| `mode` | `plan`, `accept-edits` or `auto`. `plan` reads and plans without editing. Omitted, agy uses its own default, which edits files. |
| `model` | An agy model id, as `agy models` lists them, such as `gemini-3.8-flash-low`. Omitted, the antigravity profile's model; a bare family id becomes its wire id for the effort. |
| `effort` | `low`, `medium`, `high`, `xhigh` or `max`. Omitted, the antigravity profile's; `ultra` and `persistent` run as `max`. |
| `conversation_id` | Continue an earlier agy conversation (passed as `agy --conversation`). |

Calls run concurrently. Progress notifications report agy's steps
(`agy: write_file`), and a `notifications/cancelled` stops that agy run. If agy
is not installed, the call returns an error saying to install it and sign in
with `agy`. Usage of these agy runs is not recorded in alc's usage ledger.

Headless agy behaves differently from an interactive session (verified on agy
1.5.18). In print mode it writes files in the workspace without asking. It
cannot ask before a shell command, so it denies the command, and the tool
result then ends with "agy was denied: Bash. Headless agy cannot ask for
permission; the user can allow it under permissions.allow in agy's
settings.json". alc never passes `--dangerously-skip-permissions`.

### agy on the Codex login

`alc --codex agy` points agy's `CLOUD_CODE_URL` at alc's bridge, which adds the
Codex models to agy's picker. Before relaying agy's own traffic to Google,
alc strips the session secret from the path and drops `Referer`. It keeps
agy's Google authorization header ([On the Codex login](./agents.md#on-the-codex-login)).

:::caution

This changes the official client's endpoint, which Antigravity does not
sanction, and so does agy on any provider other than its own login, which
reaches alc's bridge the same way. Use it at your own risk.

:::

## Auto mode on every provider

Claude Code's auto mode checks each tool call with a classifier. Anthropic runs
that check on its own servers, which no other provider can, so on every other
provider alc has Claude Code run its local classifier on the profile's model:
it pins `ANTHROPIC_DEFAULT_SONNET_MODEL` — the `sonnet` alias the classifier
uses — to that model and sets `CLAUDE_CODE_AUTO_MODE_SERVER=0` to skip the
server attempt. Auto mode then works on OpenRouter, DeepSeek, a custom endpoint
or anything else Claude Code can reach, and its classifier calls spend that
provider's quota. `/model sonnet` names the profile's model too.

Four cases differ:

- The `anthropic` kind — your own Claude login or API key — keeps Anthropic's
  server-side check and its alias table.
- A profile whose model is itself a Claude Code alias, such as `sonnet` or
  `opus`, is not pinned: Claude Code would send that alias verbatim as the
  model's name. The server attempt is still skipped.
- A profile whose model is a Claude id in full, such as `claude-opus-5`, is not
  pinned either: its endpoint is a gateway in front of Anthropic (LiteLLM, a
  corporate proxy) that already serves `claude-sonnet-*` by name, so `/model
  sonnet` and every subagent declared `model: sonnet` keep Claude Sonnet. The
  server attempt is still skipped. A provider's own spelling, such as
  OpenRouter's `anthropic/claude-sonnet-5`, is not a Claude id in full and is
  pinned.
- A `--settings` of your own that names `ANTHROPIC_DEFAULT_SONNET_MODEL` still
  wins over alc's. One set in `~/.claude/settings.json` does not: alc's
  settings take precedence over it.

The [Codex bridge](./codex-to-claude.md#auto-mode-and-prompt-caching) and local
servers already worked this way.

## Protocols by kind

What each provider kind speaks, and whether Claude Code runs on it:

| Kind | Protocols | Claude-ready? |
| --- | --- | --- |
| `anthropic` | anthropic | Yes |
| `openai` | responses, chat | Yes (bridge) |
| `openrouter` | anthropic, responses, chat | Yes |
| `codex` | native | Yes (bridge) |
| `antigravity` | native (`agy` only) | No (agy only; see [Antigravity](#antigravity)) |
| `ollama` | anthropic, responses, chat | Yes |
| `vllm` | responses, chat (+ anthropic) | Yes |
| `llamacpp` | anthropic, responses, chat | Yes |
| `deepseek` | chat (+ anthropic) | Yes |
| `moonshot` | chat (+ anthropic) | Yes |
| `zai` | chat (+ anthropic) | Yes |
| `minimax` | chat (+ anthropic) | Yes |
| `groq` | chat | Yes (bridge) |
| `xai` | chat | Yes (bridge) |
| `google` | chat | Yes (bridge) |
| `mistral` | chat | Yes (bridge) |
| `alibaba` | chat (+ anthropic) | Yes |
| `cerebras` | chat | Yes (bridge) |
| `together` | chat (+ anthropic) | Yes |
| `fireworks` | chat (+ anthropic) | Yes |
| `deepinfra` | chat (+ anthropic) | Yes |
| `nvidia` | chat | Yes (bridge) |
| `huggingface` | chat (+ anthropic) | Yes |
| `sambanova` | chat (+ anthropic) | Yes |
| `custom` | configurable | Yes (directly or through the bridge) |

For the hosted kinds marked "(+ anthropic)", it is the
separate Anthropic-compatible base URL listed under [Claude-ready without extra
configuration](#claude-ready-without-extra-configuration), also shown by
`alc config show`. The local servers answer Anthropic Messages at their root
([Claude Code on a local server](#claude-code-on-a-local-server)). "Yes
(bridge)" means Claude Code runs there through alc's bridge ([Any provider, any
agent](#any-provider-any-agent)).

## Failover when a provider runs out

When the provider behind a bridged session refuses a turn because its quota
or rate limit is spent, alc can hand that same turn to another profile and let
the session carry on. The agent sends the whole conversation with every
request, so the profile that takes over sees everything the first one did.
Nothing changes unless you ask for it: list the fallbacks on the profile you
launch.

```toml
[providers.codex]
kind = "codex"
fallback = ["openrouter", "ollama"]
```

or `alc config upsert codex --fallback openrouter,ollama` (an empty value
clears the list). Fallbacks are tried in order; [Fallback
profiles](./configuration.md#fallback-profiles) has the rules a list must
follow.

**When it switches.** Only when the upstream says no before any of the answer
has reached the agent, and only for quota: HTTP 429, HTTP 402 (out of credits,
as OpenRouter and DeepSeek say it), or a ChatGPT plan whose Codex quota is
exhausted. A 400, 401 or 403 is yours to fix and is shown as it always was.
Server errors (5xx) and connection failures do not switch either — they are
usually over before the agent's own retry, and moving a session for an outage
would bill another account for something that clears in a minute. A turn that
fails halfway through is never re-sent anywhere.

**What the fallback runs.** Its own default model (`model` on its profile), and
its own `reasoning_effort` when it pins one. Claude Code keeps seeing the model
id it asked for; the Chat Completions and Responses clients see the fallback's
model id in the answer, as they already see the upstream's own name for the
model on the Codex login.

**How long it stays.** Until the refused provider's own reset time, when it
gives one (`retry-after`, the rate-limit reset headers, or the ChatGPT plan's
window), otherwise five minutes — and never more than an hour, so a weekly
window that resets in days is asked again hourly. The first turn after that
goes back to the launched profile. If every fallback refuses too, the launched
profile is asked anyway, and the agent gets its refusal with each fallback's
answer appended.

**History.** Text, tool calls and tool results carry over to any provider.
Reasoning does not: a ChatGPT plan's reasoning is encrypted for that account,
and Claude Code's thinking blocks are never sent upstream on the bridge. alc
drops what the receiving side cannot read, so neither the fallback nor the
launched profile, once it is back, refuses a turn over the other's leftovers.
After a switch, a session on the Codex login loses reasoning continuity for
the rest of that bridge's life; it does not lose turns.

**Finding out.** Nothing is printed over the agent. `alc bridge status` and
`alc doctor` show the latest switch and return of the last day, and why:

```text
failover  codex -> openrouter since 12 min ago · codex refused for quota: rate_limit_error (429 Too Many Requests) · asked again in 48 min
```

Each switch is a line in `failover.jsonl` in alc's config directory (profile
names and status codes only, never a key or the provider's own message). Every
turn a fallback serves is counted in [`alc usage`](./usage.md) under the
fallback's profile, provider and model — the account that actually paid for it
— and its row in `usage.jsonl` names the launched profile as `failover_from`.
The refused request is a failed row under the launched profile.

**Where it works.** alc applies `fallback` to sessions that use its bridge.
This includes Claude Code, OpenCode, Pi, Kimi, Copilot, Goose, Qwen, Kilo,
Aider, Crush, OpenHands CLI, Mistral Vibe, Cline CLI and agy on a `codex` profile. It also includes
Claude Code on a profile without an Anthropic endpoint, Codex CLI on a profile
without a Responses API and agy on an API profile. Direct connections skip
alc's `fallback` list. OpenHands can still use fallback models saved in
[its own settings](./agents.md#openhands-cli).

**Keys.** A fallback's key is read the way that profile's key is always read,
but by the process running the bridge: your shell for an ordinary launch, the
hub for a shared session, the [background
bridge](./background-sessions.md#the-background-bridge) for Claude Code on a
Codex profile. A key saved with `alc config key <name>` works everywhere; one
that lives only in an environment variable works where that variable is set.
The launch checks every fallback in your shell first and refuses to start with
one it cannot use; the background bridge leaves out one it cannot set up and
says so in `alc bridge status`.
