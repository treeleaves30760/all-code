---
id: intro
slug: /
title: all-code (alc)
sidebar_label: 總覽
sidebar_position: 1
description: 用同一次 Codex 登入執行 Claude Code 和另外十四個 coding agent。為十九個 agent 各自選擇 provider，從瀏覽器操作 session 並追蹤用量。
keywords:
  - claude code
  - codex cli
  - chatgpt 訂閱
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
  - 中文
hide_title: true
hide_table_of_contents: true
pagination_next: null
pagination_prev: null
---

<div className="alc-hero">

<p className="alc-hero__eyebrow">alc · 單一執行檔 · macOS、Linux、Windows</p>

<h1 className="alc-hero__title">用你的 <em>ChatGPT 方案</em>跑 Claude Code。</h1>

<p className="alc-hero__lead">一次 <code>codex login</code> 就能讓 Claude Code 和包括 Crush、OpenHands CLI、Mistral Vibe 和 Cline CLI 在內的另外十四個 coding agent 共用訂閱。你可以為十九個 agent 各自選擇 provider，並從瀏覽器操作 session。</p>

```sh
curl -fsSL https://raw.githubusercontent.com/treeleaves30760/all-code/main/install.sh | sh
codex login
alc --codex claude
```

<p className="alc-hero__note">Windows PowerShell：<code>irm https://raw.githubusercontent.com/treeleaves30760/all-code/main/install.ps1 | iex</code></p>

<div className="alc-actions">

[快速上手](./getting-started.md) [下載](https://github.com/treeleaves30760/all-code/releases/latest)

</div>

</div>

<div className="alc-section">

<p className="alc-section__title">它能做什麼</p>

<div className="alc-grid">

<div className="alc-card">

[Codex 橋接](./codex-to-claude.md)

`alc --codex <agent>` 在單一 session 前面放一個 loopback 轉接器。Claude Code
的 `/model` 選單裡會列出每個 GPT 模型；其他 agent 在啟動時選定一個。

</div>

<div className="alc-card">

[任何 provider](./providers.md)

Anthropic、OpenAI、OpenRouter、Ollama、llama.cpp、vLLM、DeepSeek、Moonshot、Z.ai、
MiniMax、Groq、xAI、Google、Mistral、阿里雲 Model Studio、Cerebras、Together、
Fireworks、DeepInfra、NVIDIA、Hugging Face、SambaNova，或你自己的端點。加一個旗標就能只為這次執行換掉。

</div>

<div className="alc-card">

[遠端控制](./remote-control.md)

`alc --share claude` 把 session 鏡射到其 owner 的網頁，用手機操作。每個 agent
介面相同；`alc sessions` 跨更新找到各 owner。你的終端機照常運作。

</div>

<div className="alc-card">

[用量](./usage.md)

`alc usage` 顯示額度與精確的每日 token／成本總計。可選本週、本月或本年，或
匯出離線 PNG；`alc tps` 顯示實際量測的請求時間。在終端機上兩者都會開啟互動式檢視。

</div>

</div>

</div>

<div className="alc-section">

<p className="alc-section__title">Agent</p>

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

<p className="alc-hero__note">alc 只啟動已經安裝好的 agent，不會替你打包它們。</p>

</div>

<div className="alc-section">

<p className="alc-section__title">運作方式</p>

<ul className="alc-facts">
  <li><strong>不用先設定</strong>起始設定已編譯進執行檔。<code>alc --codex claude</code> 不必先建立 <code>config.toml</code> 就能啟動，橋接程式和 agent 仍會寫入執行時所需的檔案。</li>
  <li><strong>啟動前先檢查</strong>agent 與 provider 講的線路協定不一樣。alc 會拒絕注定失敗的組合，而不是把請求送出去。</li>
  <li><strong>API 金鑰</strong>alc 從環境變數或 <code>credentials.toml</code>（明文，Unix 權限 0600）讀取金鑰，啟動時可能交給 agent 或橋接程式。</li>
</ul>

</div>
