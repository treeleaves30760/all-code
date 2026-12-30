# all-code (`alc`)

**Run Claude Code on the Codex/ChatGPT subscription you already pay for** — and
use the same login for fourteen other coding agents, including Crush, OpenHands CLI, Mistral Vibe and Cline CLI. Choose
a provider per agent. Mirror a session to a browser and drive it from your
phone, and see what every login has left and what every request cost.

[![CI](https://github.com/treeleaves30760/all-code/actions/workflows/ci.yml/badge.svg)](https://github.com/treeleaves30760/all-code/actions/workflows/ci.yml)
[![Latest release](https://img.shields.io/github/v/release/treeleaves30760/all-code?logo=github)](https://github.com/treeleaves30760/all-code/releases/latest)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![Platforms](https://img.shields.io/badge/platforms-macOS%20%7C%20Linux%20%7C%20Windows-lightgrey)](#install)

📖 **[Documentation](https://treeleaves30760.github.io/all-code/)** ·
🇹🇼 **[繁體中文](https://treeleaves30760.github.io/all-code/zh-TW/)**

[Security overview](https://treeleaves30760.github.io/all-code/security) · [Administration](https://treeleaves30760.github.io/all-code/administration) · [Compatibility](https://treeleaves30760.github.io/all-code/compatibility)

## Quick start

```sh
curl -fsSL https://raw.githubusercontent.com/treeleaves30760/all-code/main/install.sh | sh
codex login
alc --codex claude
```

Windows PowerShell: `irm https://raw.githubusercontent.com/treeleaves30760/all-code/main/install.ps1 | iex`

There is no configuration step: the starter configuration is compiled into the
binary. alc needs the `auth.json` that `codex login` writes and `claude` on
PATH — it launches coding agents, it does not bundle them — and no API key.

**Where to next:**
[Claude Code on a Codex plan](#claude-code-on-your-codexchatgpt-plan) ·
[any provider or a local model](#any-provider-or-a-local-model) ·
[drive it from your phone](#drive-it-from-your-phone-or-browser) ·
[background sessions](#background-sessions) ·
[usage, TPS and cost](#usage-tps-and-cost) ·
[install](#install)

## Claude Code on your Codex/ChatGPT plan

Claude Code starts on `gpt-6.3-astra` at `medium` effort — or on whatever your own
`~/.codex/config.toml` names — on the model's real Codex context window (500K
for GPT-6.2 Sol, GPT-6.1 Sol and Terra, 272K for the others, GPT-6.3 Astra included), with every GPT model Codex serves in its
own `/model` picker. Every Claude alias lands on a Codex model, so no request
reaches a Claude model. Your plain `claude` still reaches Anthropic afterwards:
alc puts back the default model the picker writes to `~/.claude/settings.json`,
and if a session is killed before it can, the next `alc` command does it.

```sh
alc --codex claude --model gpt-6-luna --effort low   # this run only
alc --codex claude --context max                     # up to 872K; spends plan limits faster
alc --codex opencode                                 # or pi, copilot, goose, qwen, kimi, kilo, aider, crush, openhands, vibe, cline
alc codex                                            # Codex CLI itself, on its own login
```

One `codex login` works with fifteen of the nineteen agents. Gemini CLI uses
Google's API. Hermes Agent needs a profile with its own address because its
background process outlives the Codex bridge. Grok Build also needs its own
address. Its shared `config.toml` would otherwise store a per-session bridge address.
Junie CLI needs a profile with its own API address.
Claude Code and the Antigravity CLI offer a Codex model picker.
OpenCode, Pi, Copilot CLI, Goose, Qwen Code, Kimi Code CLI, Kilo CLI, Aider,
Crush, OpenHands CLI, Mistral Vibe and Cline CLI get one Codex model at launch.

alc supports Codex CLI **0.177.3 or newer** and follows Codex forward as it adds
models, rather than keeping older releases working: `codex update` upgrades it.
`alc doctor` warns when the installed Codex is older; launching it still works.

→ [Codex bridge](https://treeleaves30760.github.io/all-code/codex-to-claude):
the model table, effort tiers, context windows, and what the adapter does with
your credentials.

## Any provider, or a local model

Point any agent at Anthropic, the OpenAI API, OpenRouter, a local Ollama,
llama.cpp or vLLM server, DeepSeek, Moonshot, Z.ai, MiniMax, Groq, xAI, Google,
Mistral, Alibaba Model Studio, Cerebras, Together, Fireworks, DeepInfra, NVIDIA,
Hugging Face, SambaNova, or a custom endpoint — and change it for a single run with a flag.

```sh
alc config                 # keys and per-agent defaults live here
alc claude                 # each agent on its configured default
alc --openrouter codex
alc --deepseek pi
alc --openai crush run "Summarise this project"
alc --openai openhands -t "Explain the test suite"
alc --openai vibe -p "Explain the test suite"
alc --openai cline -i --auto-approve false
alc --openai hermes
alc --openai grok -p "Explain this project"
alc --openai junie "Explain the test suite"
alc --ollama claude
alc -p local-vllm opencode
```

alc checks each agent/provider pair before launch, and where an agent cannot
speak a provider's API it translates each turn through its own bridge. Auto
mode works on every provider. On a local server alc pins every model alias to
the loaded model, reads the real context window, and raises the first-token
timeouts to thirty minutes.

**Failover.** When the provider behind a bridged session runs out of quota, alc
hands the same turn to a fallback profile and the session carries on, then goes
back once the limit resets. It is off until a profile names one:

```toml
[providers.codex]
kind = "codex"
fallback = ["openrouter", "ollama"]
```

Google's Antigravity CLI runs as itself: `alc agy` launches it on its own
Google login, which alc never reads. Antigravity's terms forbid other tools
from signing in with that login, so any other agent on it is refused;
`alc claude --with-agy` lets Claude Code hand tasks to agy over MCP instead.
Gemini CLI (`alc gemini`) runs on `google` profiles pointing at Google's own
address.

[Crush](https://treeleaves30760.github.io/all-code/agents#crush) (`alc crush`)
uses Chat Completions, Responses or Anthropic Messages. alc keeps the key in
`ALC_CRUSH_API_KEY` and resets both model choices at launch. Run
`alc --dry-run crush` to check for conflicting project settings and plugins.

[OpenHands CLI](https://treeleaves30760.github.io/all-code/agents#openhands-cli)
(`alc openhands`) gets the profile's model, address and key in memory.
Your saved settings stay in place. For OpenAI-compatible profiles, OpenHands
chooses Chat Completions or Responses from the model name.

[Mistral Vibe](https://treeleaves30760.github.io/all-code/agents#mistral-vibe)
(`alc vibe`) gets the profile through its environment. alc checks project
agent files before launch and keeps title, smart approval and prompt
suggestion requests on the active model.

[Cline CLI](https://treeleaves30760.github.io/all-code/agents#cline-cli)
(`alc cline`) gets a private data directory per profile so the shared Cline
daemon cannot mix connections. `alc cline history` lists that profile's runs.
Cline approves all actions by default. Use `--auto-approve false` to opt out.

[Hermes Agent](https://treeleaves30760.github.io/all-code/agents#hermes-agent)
(`alc hermes`) gets a separate home and gateway per profile. After changing
the key or address, close that profile's sessions and run
`alc --provider <profile> hermes gateway stop` before starting another.

[Grok Build](https://treeleaves30760.github.io/all-code/agents#grok-build)
(`alc grok`) uses a private `GROK_HOME` per profile. alc sets the model
for conversations and titles and passes the key through `ALC_GROK_API_KEY`.

[Junie CLI](https://treeleaves30760.github.io/all-code/agents#junie-cli)
(`alc junie`) uses a custom model file in alc's folder. The key stays in the
environment. Junie keeps its own home, sessions and trust settings.

→ [Providers](https://treeleaves30760.github.io/all-code/providers) ·
[Agents](https://treeleaves30760.github.io/all-code/agents) ·
[Local models](https://treeleaves30760.github.io/all-code/local-models)

## Drive it from your phone or browser

Any session, any agent, any provider — mirrored to a browser page you can open
from anywhere that can reach the machine. Your terminal keeps working.

```sh
alc --share claude         # prints the page link
alc sessions               # the link again, then what is running
alc attach 7QK2            # back on a session, from any terminal

alc remote tunnel tailscale    # your tailnet only: prints a QR code to scan
alc remote tunnel cloudflare   # public link, works over cellular; Ctrl-C closes it
alc remote qr                  # the link again, as a QR code
```

![The remote page with a session open](website/static/img/remote/session.png)

The page gives you the live screen, a key bar for the keys a phone keyboard
lacks, a composer that sends a whole prompt at once, a read-only file panel,
and Usage, Studio and Settings tabs that mods can extend. Sessions belong to a
background hub, so they outlive the terminal that started them (`ctrl-\` then
`d` detaches). On a phone, thumb-sized Confirm, Cancel and Interrupt buttons
and dictation answer the agent. It listens on loopback only until you allow
more: `--bind-lan` for your own Wi-Fi, or a tunnel, which the hub answers to
only while it runs.

With `--mux` and pairmux 1.12.0 or newer, the session list shows whether each
agent is working, idle or waiting for approval. The indicator uses only the
state the agent's CLI reports and stores nothing the agent says.

The link is the credential: anyone who has it can type into the session.
Shared Claude Code, Codex, OpenCode and agy sessions start in **ask** mode, and
loosening a session past the ceiling you set needs `alc confirm <ticket>` typed
at a terminal on the host machine.

→ [Remote control](https://treeleaves30760.github.io/all-code/remote-control):
reaching it from a phone, `--mux`, permissions and the threat model ·
[Mods and themes](https://treeleaves30760.github.io/all-code/mods)

## Background sessions

Claude Code's agent view — `claude agents`, `claude --bg`, `←` on an empty
prompt — works on the provider alc gave the session:

```sh
alc --codex claude agents                     # every dispatch runs on Codex
alc --codex claude --bg "fix the flaky test"  # straight to the background
alc bridge                                    # the background bridge: running or not, and where
```

alc hands Claude Code its provider in a settings file that holds no key, and
the Codex bridge runs as a small process of its own that stops after an hour
with nothing to do.

→ [Background sessions](https://treeleaves30760.github.io/all-code/background-sessions)

## Usage, TPS and cost

```sh
alc usage                  # what each login has left, plus daily tokens and estimated cost
alc usage weekly --chart   # this calendar week, with a PNG chart
alc usage yearly --wrapped # one shareable image across every agent and provider
alc tps                    # time to first token and tokens per second of recent requests
```

```text
Accounts
     PROFILE     ACCOUNT          PLAN  LEFT        REMAINING
  ✓  anthropic   ~/.claude        max   ▰▰▰▰▰▰▰▰▱▱  5h 97% left, resets in 2h 53m — week 79% left, resets in 6d 4h
  ✓  codex       you@example.com  pro   ▰▰▰▰▰▰▰▱▱▱  week 66% left, resets in 5d 9h — no credits
```

alc asks each login's own vendor what is left and never writes a credential
back. Token and cost statistics come from alc's own ledger and the Claude Code
and Codex histories on the machine, priced from a bundled snapshot. The dollars are
API-equivalent estimates, not invoices. On a terminal, `alc usage`, `alc tps`
and `alc doctor` open interactive dashboards; the remote page has the same
statistics in its Usage tab.

→ [Usage](https://treeleaves30760.github.io/all-code/usage): what is measured,
coverage, cost and JSON reports

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/treeleaves30760/all-code/main/install.sh | sh   # macOS, Linux, WSL
```

```powershell
irm https://raw.githubusercontent.com/treeleaves30760/all-code/main/install.ps1 | iex   # Windows PowerShell
```

The installer verifies the download, puts `alc` in `~/.local/bin` (Windows:
`%USERPROFILE%\.local\bin`) and adds it to your PATH. When pairmux 1.10.0 or newer is
missing it also offers to set it up (with `uv`, when present), though only `--mux` needs it;
`ALC_NO_PAIRMUX_INSTALL=1` and `ALC_NO_PATH_UPDATE=1` opt out. Install the agents you plan to use yourself.

```sh
alc doctor                 # binaries, credentials, compatibility; a fix for each issue
alc update                 # verify and activate the latest release
alc update --rollback previous
```

From source, with Rust 1.88 or newer: `cargo build --release --locked`. To
uninstall, remove `alc` and its adjacent `.alc` directory once no session uses
it, then optionally the directory `alc config path` names — which also deletes
your saved API keys.

→ [Getting started](https://treeleaves30760.github.io/all-code/getting-started):
every platform, pairmux setup, installer opt-outs, updating, building, uninstalling ·
[Command reference](https://treeleaves30760.github.io/all-code/getting-started#command-reference) ·
[Configuration](https://treeleaves30760.github.io/all-code/configuration) ·
[Troubleshooting](https://treeleaves30760.github.io/all-code/troubleshooting)

## Third-party software and terms

The Codex bridge is a third-party compatibility layer, not an official OpenAI
or Anthropic integration. Review [THIRD_PARTY.md](THIRD_PARTY.md) and your
provider's terms before routing subscription credentials through it.
`alc --codex agy` points Google's official Antigravity client at alc's local
bridge, which Antigravity does not sanction: use it at your own risk.

## License

`alc` is MIT licensed. Bundled third-party notices are in
[THIRD_PARTY.md](THIRD_PARTY.md).
