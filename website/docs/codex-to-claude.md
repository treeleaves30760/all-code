---
id: codex-to-claude
title: Codex bridge
sidebar_label: Codex bridge
sidebar_position: 3
description: One codex login reaches Claude Code and thirteen other coding agents through the bundled bridge — Claude Code and the Antigravity CLI with an in-session GPT model picker, and the others through one bridged model per session.
keywords:
  - claude code with gpt
  - codex subscription
  - chatgpt plan coding agent
  - gpt-6.3-astra
  - gpt-6.2-sol
  - gpt-6.2-astra
  - gpt-6.1-terra
  - gpt-6.1-sol
  - gpt-6-astra
  - gpt-6-sol
  - gpt-6-luna
  - reasoning effort
---

# Codex bridge

One `codex login` serves fifteen of the nineteen agents. Gemini CLI uses Google's
API. [Hermes Agent](./agents.md#hermes-agent) keeps a background gateway
running after a session ends. It would keep the bridge's old address and
secret, so use a profile with its own address for Hermes.
[Grok Build](./agents.md#grok-build) also needs its own address. Otherwise
a per-session bridge address would go in the profile's shared `config.toml`.
[Junie CLI](./agents.md#junie-cli) also requires a profile with its own API address.
Codex CLI uses the login directly.
With `alc --codex <agent>`, Claude Code connects to a background host and the
other thirteen agents each get a per-session loopback adapter. The Antigravity CLI
keeps its own Google login for its own models and gains the Codex models next to
them ([On the Codex login](./agents.md#on-the-codex-login)). That Google login
stays agy's alone; no other agent runs on it
([Antigravity](./providers.md#antigravity)).

```sh
codex login
alc --codex claude
alc --codex opencode      # or pi, copilot, goose, qwen, kimi, kilo, aider, crush, openhands, vibe, cline
alc --codex agy           # the Codex models in agy's own /model picker
```

| Agent | What the bridge serves it | How it picks a model |
| --- | --- | --- |
| Claude Code | Anthropic Messages | `/model` picker, mid-session |
| OpenCode, Kilo CLI, Pi, Kimi Code CLI, [Mistral Vibe](./agents.md#mistral-vibe), [Cline CLI](./agents.md#cline-cli) | OpenAI Responses | one model, chosen at launch |
| Copilot CLI, Goose, Qwen Code, Aider, [Crush](./agents.md#crush) | OpenAI Chat Completions | one model, chosen at launch |
| [OpenHands CLI](./agents.md#openhands-cli) | Chat Completions or Responses, chosen by OpenHands from the model name | one model, chosen at launch |
| Antigravity CLI | Its own Code Assist API, beside its Google models | `/model` picker, mid-session |

Claude Code and the Antigravity CLI can switch mid-session, because they name
the model and effort in every request, so alc pins neither on the adapter.
agy is pointed at the adapter with `CLOUD_CODE_URL` and lists one Codex entry
per effort; whatever is not a Codex model goes on to Google. Pointing the
official client at another endpoint is not something Antigravity sanctions, so
`alc --codex agy` is at your own risk. The other clients use their usual
[OpenAI provider settings](./agents.md) to reach the adapter.

## Models

Claude Code lists these in its own `/model` picker:

| Model | Use case | Codex default effort |
| --- | --- | --- |
| `gpt-6.3-astra` | GPT-6.3 Astra. The most capable and intuitive model; recommended starting point | `medium` |
| `gpt-6.2-sol` | GPT-6.2 Sol. Fast, go-to model for coding and everyday work, with the 500K window | `low` |
| `gpt-6.2-astra` | Previous generation; complex coding and professional work | `low` |
| `gpt-6.1-terra` | GPT-6.1 Terra. Efficient; strong at visual understanding and computer use, with the 500K window | `low` |
| `gpt-6.1-sol` | Previous generation; coding and everyday work, with the 500K window | `low` |
| `gpt-6-astra` | Previous generation; complex coding and professional work | `medium` |
| `gpt-6-sol` | Legacy; everyday coding and agentic work | `medium` |
| `gpt-5.6-luna` | Previous generation; fast, affordable work | `medium` |
| `gpt-6-luna` | GPT-6. Fast and the cheapest; quick fixes and high-volume work | `medium` |

See OpenAI's [GPT-6.3 Astra reference](https://developers.openai.com/api/docs/models/gpt-6.3-astra)
and [GPT-6 Luna reference](https://developers.openai.com/api/docs/models/gpt-6-luna)
for current upstream details.

The bridge keeps no allowlist: whatever slug it is handed goes upstream and
chatgpt.com decides, so a model alc does not track is still reachable with
`--model`. That is why a new model works on the day Codex ships it rather than
on the day alc catches up.

## Every Claude model becomes a Codex model

Under `alc --codex claude` no request reaches a Claude model: the `/model`
picker lists these, plus any models discovery adds. Every alias Claude
Code has — `opus`, `sonnet`, `haiku`, `fable`, `best`, `opusplan` — lands on a
Codex model, and a Claude model named in full is answered by the same tier.
`opus` and `fable` use GPT-6.3 Astra; `haiku` and small-fast work stay on GPT-6 Luna;
`sonnet` follows the session's starting model.
Claude Code's own background work goes the same way, so a title or a summary is
Codex quota rather than a request to Anthropic. [Background
sessions](./background-sessions.md#every-claude-model-becomes-a-codex-model) has
the whole table, alias by alias.

## Effort

`/model`'s left and right arrows move the effort slider; `/effort` sets one
directly. Every model takes `low`, `medium`, `high`, `xhigh` or `max`. Higher
effort gives the model more room to reason, and uses more of your quota.

Every model but the two Lunas also offers `ultra`, which native `alc codex` can
reach but the bridge cannot. alc clamps it to `max` and says so at launch,
rather than letting the request be refused mid-session.

GPT-6.3 Astra also offers `persistent`, for long-running tasks. It is a mode of
the Codex client rather than a deeper effort: Codex adds instructions to keep
going, and a deadline it renews every 12 hours, so a turn can keep working for
hours. Since 3.7.0, native `alc codex` passes it to Codex as is:

```sh
alc config upsert codex --effort persistent             # the Codex profile's default
alc codex -c model_reasoning_effort='"persistent"'     # this run only
```

The guided model and effort chooser in the
[configuration TUI](./configuration.md#the-configuration-tui) offers it too: its
effort list shows only the levels the chosen model accepts.

A bridged session has no Codex agent loop to keep going, so `persistent` starts
there at `max`, with the same note as `ultra`.

## Context window

Each model starts on the window Codex itself gives it: 500K tokens for GPT-6.2
Sol, GPT-6.1 Sol and GPT-6.1 Terra, 272K for the others (GPT-6.3 Astra
included). Every one of them can run with up to 872K, and
`--context max` asks for that:

```sh
alc --codex claude --context max         # this run only
alc config upsert codex --context max    # the Codex profile's default
```

Past the standard window a turn uses your plan limits faster. OpenAI documents
the larger window as opt-in in Codex too (`model_context_window` in Codex's own
config), and alc keeps it opt-in the same way: `standard` is the default and is
never written, `max` is saved as `context = "max"` on the Codex profile, and
the [configuration TUI](./configuration.md#the-configuration-tui) has a
**Context** row for it right after Reasoning effort.

`alc models` prints both numbers — `Codex context: 500K (max 872K)` — and
`alc doctor` adds `/ max context` to the bridge row of a profile set to it. The
profile's choice reaches every agent on the bridge, not only Claude Code. The
per-run `--context`, like `--effort`, belongs to `alc claude` and is refused
off a Codex provider.

## Starting somewhere else

An unconfigured session starts on GPT-6.3 Astra at `medium` effort. A model or effort
you already selected on the alc profile or in your Codex config still wins.

```sh
alc --codex claude --model gpt-6-luna --effort low
alc --codex claude --model gpt-6.2-sol --effort low --save
alc --codex claude --context max --save
```

`--save` stores the model, the effort and the context choice on the provider
profile. Without them a session starts on the profile's values, then the
selected Codex profile, then the model's own default; the context choice comes
only from `--context` or the profile, and is the standard window otherwise.
Arguments after `--` can override the agent's model selection. Overriding
its provider or credentials can cause a [session bridge 401](./troubleshooting.md#session-bridge-401).

A model chosen with `/model` applies to that session only; the next launch
starts from the profile again.

## Your plain `claude` still reaches Anthropic

Claude Code writes the model you settle on to `~/.claude/settings.json` as your
default for new sessions, and every session on the machine reads that file —
including the ones alc did not start, which have no adapter in front of them
and would ask Anthropic for a GPT model.

alc reads that one key before the launch and puts it back when the session
exits. Nothing else in the file is touched, and nothing is written at all
unless the value it finds is one only the adapter can serve.

A real Claude model you switched to mid-session is your choice about your own
default, so it stands.

A session killed outright — `kill -9`, a crash, a power cut — runs no cleanup,
so alc also keeps a small note of what the key said before the launch (the
file's path and the model ids, nothing secret) under its own config directory
for as long as the session runs. The next `alc` command you run, any command
and any agent, finds the note of a session that is no longer alive and puts
your original value back; `alc doctor` does the same and says what it
repaired. If another bridged session is still running on the same file, the
note waits for that session to exit and is completed then. Until some `alc`
command runs, a plain `claude` still sees the leftover.

Do not try to isolate this with `CLAUDE_CONFIG_DIR`: that moves Claude Code's
whole configuration home, login included.

## Model catalog

Synced from your ChatGPT account — the same party the adapter posts every turn
to — so a model that account can drive is offered even when the installed Codex
CLI has never heard of it. `codex debug models` is the fallback when that fetch
cannot happen, and the catalog bundled into the binary is a floor neither of
them can drop below: a synced list may add models, never remove one. The sync
runs once a day, and again as soon as Codex is upgraded.

alc declares at least Codex client version `0.177.3`, the client the bundled
catalog was captured with, or your installed version if newer. It is what alc
tells chatgpt.com, and since 3.6.0 also the oldest Codex CLI alc supports
(`0.177.3`, the first whose own catalog has GPT-6.3 Astra)
([Agents](./agents.md#codex-cli)). This operational
floor is separate from the upstream model row's literal `minimal_client_version`
of `0.153.0`; you do not need to upgrade Codex just to see the bundled model.

```sh
alc models
alc models --refresh
alc models --json
```

The window the profile chose — the model's standard one, or its maximum under
`context = "max"` — reaches Claude Code as
[`CLAUDE_CODE_MAX_CONTEXT_TOKENS`](https://code.claude.com/docs/en/env-vars),
so a GPT model compacts at the real Codex limit rather than the 200k Claude
Code assumes for an ID it does not know. The other agents get the same number
in their own window fields, and `alc --codex --dry-run claude` shows it in the
settings it would pass.

## Auto mode and prompt caching

No setup or extra flags are needed.

**Auto mode still works.** Codex cannot perform Claude Code's server-side check,
so Claude Code uses its own classifier instead, running on the session's model.
Classifier calls go through Codex and consume Codex quota. Every other provider
except the `anthropic` kind works the same way — see [Auto mode on every
provider](./providers.md#auto-mode-on-every-provider).

**Prompt-cache routing is automatic.** alc keeps a Claude Code session on a
stable Codex cache route. Reuse still needs the same prompt prefix, so changing
the model, effort, tools or prompt, compacting the conversation, cache expiry,
and Claude Code upgrades can cause misses.

Use [`alc usage`](./usage.md) to see what Codex actually reused. `CACHED` is the
number of input tokens read from cache, and `CACHE %` is their share of total
input—not a request hit rate. Cache reuse does not guarantee lower quota use or
billing.

After upgrading alc, start a new session to receive these defaults; running
background sessions keep their launch settings. Your own `--settings` can still
override alc's Claude Code defaults.

## How it works

For Claude Code on the Codex login, the bridge runs as a background process
of its own on a loopback port it keeps (`alc bridge`), because a session moved
into the background outlives the `alc` that started it — see [Background
sessions](./background-sessions.md#the-background-bridge). This host checks
a token from Claude Code's credential helper.

Per-session adapters run inside `alc` on a random loopback-only port until the
session ends. They check the host and port, reject requests with `Origin` or a
`Sec-Fetch-Site` other than `none` or `same-origin`, and require a fresh secret
per session. Only `/healthz` stays open. agy sends the secret in the URL path.
The adapter strips it before forwarding requests to Google, but agy's own
logs may contain the secret. Redact it before sharing those logs.

The bridge reads and may refresh `~/.codex/auth.json`. Codex credentials stay
out of alc's own configuration. New helpers and hosts are pinned to their runtime generation;
updates leave existing hosts/session routes in place and new launches use the
new generation. New alc-managed refreshes lock the canonical auth path across
processes and reread after locking. Older hosts and external Codex CLI do not
cooperate with that lock, so shared-login rotation can still affect them.

:::caution[Third-party compatibility layer]

This adapter is not an official OpenAI or Anthropic integration. Review the
project's `THIRD_PARTY.md` and your provider terms before using subscription
credentials through it.

:::

## What it needs, and what it leaves behind

`alc --codex claude` needs the `auth.json` that `codex login` writes, and
`claude` on PATH — alc launches coding agents, it does not bundle them. It does
not need an API key, an alc configuration file, or the `codex` binary at launch;
that one is for running `codex login` itself and for keeping the [model
catalog](#model-catalog) fresh. alc checks the login before it looks for the
agent, so somebody missing both is told about `codex login` first.

It writes no `config.toml`: the starter configuration, compiled into the binary,
already carries a Codex profile and is read in memory. What it does keep is a
model catalog cache, metadata-only usage records, and the runtime and settings
files that let [background sessions](./background-sessions.md) survive.

alc prints nothing at launch — bar one note when an `ultra` or `persistent`
effort from your Codex config is clamped to `max` — so what you are looking at
is Claude Code.

## The picker

alc passes the model list through Claude Code's
[`modelPicker`](https://code.claude.com/docs/en/settings-reference#modelpicker)
setting, added in Claude Code 2.1.243. The picker shows only the GPT models and
the Default row, because Claude's own lineup cannot be served through the
adapter; older clients ignore the setting and still get the launch default as a
selectable entry. The Default row follows the alc default.

## How the other agents are wired

OpenCode, Kilo CLI, Pi, Kimi Code CLI, Mistral Vibe and Cline CLI use OpenAI Responses. The inline
`alc-codex` provider in OpenCode and Kilo reads `ALC_BRIDGE_API_KEY`. Pi's `models.json` has one
`alc-codex-<port>` provider per session, each reading its key from the
`ALC_BRIDGE_API_KEY_<port>` environment variable. Kimi reads the secret from the temporary
`KIMI_MODEL_API_KEY` environment variable.

For Mistral Vibe, alc sets the `alc` provider in `VIBE_PROVIDERS` to use the
`generic` backend and `openai-responses` at `<bridge>/v1`. Vibe reads the session secret from
`ALC_VIBE_API_KEY`. This path was not tested end to end.

For Cline CLI, alc points both `openai-native` and `openai-compatible` at
`<bridge>/v1` in the profile's private `settings/providers.json`. It selects
`openai-native` for Responses and sets `OPENAI_API_KEY` to the session secret.
This path was not tested end to end.

Copilot CLI, Goose, Qwen Code, Aider and Crush use OpenAI Chat Completions.
alc supplies the session secret in `COPILOT_PROVIDER_API_KEY` for Copilot,
`OPENAI_API_KEY` for Goose, Qwen and Aider, and `ALC_CRUSH_API_KEY` for
[Crush](./agents.md#crush). The Crush bridge path has not been tested end to end.

[OpenHands CLI](./agents.md#openhands-cli) gets `LLM_MODEL=openai/<model>`,
`LLM_BASE_URL=<bridge>/v1` and the session secret in `LLM_API_KEY`. The same
listener serves both `/v1/chat/completions` and `/v1/responses`, so OpenHands
can choose either API. This path was not tested end to end.

## Upstream references

See OpenAI's [model selection guide](https://developers.openai.com/api/docs/guides/latest-model)
for current upstream details. Because the bridge keeps no allowlist, a model
alc has not been taught about is reachable on the day Codex ships it: that is
what made `gpt-6-astra` usable in alc 1.5.0, when the hard-coded list in the
bridge alc used to depend on was a release behind.
