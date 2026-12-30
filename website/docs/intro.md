---
id: intro
slug: /
title: all-code (alc)
sidebar_label: Overview
sidebar_position: 1
description: Run Claude Code and fourteen other coding agents on one Codex login. Choose a provider for each of nineteen agents, mirror sessions to a browser and track usage.
keywords:
  - claude code
  - codex cli
  - chatgpt subscription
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
  - llm provider
  - coding agent
hide_title: true
hide_table_of_contents: true
pagination_next: null
pagination_prev: null
---

<div className="alc-hero">

<p className="alc-hero__eyebrow">alc · one binary · macOS, Linux, Windows</p>

<h1 className="alc-hero__title">Claude Code on your <em>ChatGPT plan</em>.</h1>

<p className="alc-hero__lead">One <code>codex login</code> serves Claude Code and fourteen other coding agents, including Crush, OpenHands CLI, Mistral Vibe and Cline CLI. Choose a provider for each of the nineteen agents and control sessions from your browser.</p>

```sh
curl -fsSL https://raw.githubusercontent.com/treeleaves30760/all-code/main/install.sh | sh
codex login
alc --codex claude
```

<p className="alc-hero__note">Windows PowerShell: <code>irm https://raw.githubusercontent.com/treeleaves30760/all-code/main/install.ps1 | iex</code></p>

<div className="alc-actions">

[Get started](./getting-started.md) [Download](https://github.com/treeleaves30760/all-code/releases/latest)

</div>

</div>

<div className="alc-section">

<p className="alc-section__title">What it does</p>

<div className="alc-grid">

<div className="alc-card">

[Codex bridge](./codex-to-claude.md)

`alc --codex <agent>` puts a loopback adapter in front of one session. Claude
Code gets every GPT model in its own `/model` picker; the other agents pick
one at launch.

</div>

<div className="alc-card">

[Any provider](./providers.md)

Anthropic, OpenAI, OpenRouter, Ollama, llama.cpp, vLLM, DeepSeek, Moonshot, Z.ai,
MiniMax, Groq, xAI, Google, Mistral, Alibaba Model Studio, Cerebras, Together,
Fireworks, DeepInfra, NVIDIA, Hugging Face, SambaNova, or your own endpoint. Change it for one run with
a flag.

</div>

<div className="alc-card">

[Remote control](./remote-control.md)

`alc --share claude` mirrors the session to its owner's web page, driven from a
phone. Same interface for every agent; `alc sessions` finds owners across updates.
Your terminal keeps working.

</div>

<div className="alc-card">

[Usage](./usage.md)

`alc usage` shows quota and precise daily token/cost totals. Select this week,
month, or year, or export an offline PNG; `alc tps` shows measured request timing.
On a terminal both open interactive views.

</div>

</div>

</div>

<div className="alc-section">

<p className="alc-section__title">Agents</p>

<div className="alc-chips">

[Claude Code](./agents.md#claude-code)
[Codex CLI](./agents.md#codex-cli)
[OpenCode](./agents.md#opencode)
[Pi](./agents.md#pi)
[Copilot CLI](./agents.md#copilot-cli)
[Goose](./agents.md#goose)
[Qwen Code](./agents.md#qwen-code)
[Kimi Code CLI](./agents.md#kimi-code-cli)
[Antigravity CLI](./agents.md#antigravity-cli-agy)
[Kilo CLI](./agents.md#kilo-cli)
[Aider](./agents.md#aider)
[Gemini CLI](./agents.md#gemini-cli)
[Crush](./agents.md#crush)
[OpenHands CLI](./agents.md#openhands-cli)
[Mistral Vibe](./agents.md#mistral-vibe)
[Cline CLI](./agents.md#cline-cli)
[Hermes Agent](./agents.md#hermes-agent)
[Grok Build](./agents.md#grok-build)
[Junie CLI](./agents.md#junie-cli)

</div>

<p className="alc-hero__note">alc launches agents that are already installed; it does not bundle them.</p>

</div>

<div className="alc-section">

<p className="alc-section__title">How it works</p>

<ul className="alc-facts">
  <li><strong>No config step</strong>The starter configuration is compiled in. <code>alc --codex claude</code> can use it without creating <code>config.toml</code>. The bridge and agent still write runtime files.</li>
  <li><strong>Checked before launch</strong>Agents and providers disagree on wire protocols. alc refuses a pair that cannot work instead of sending the request.</li>
  <li><strong>API keys</strong>alc reads keys from your environment or <code>credentials.toml</code> (plaintext, mode 0600 on Unix). A launch can pass keys to an agent or bridge.</li>
</ul>

</div>
