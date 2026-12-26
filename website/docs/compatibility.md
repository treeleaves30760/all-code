---
id: compatibility
title: Compatibility
sidebar_position: 9
description: Release targets, CI coverage and the versions of Codex CLI, pairmux and other agents that matter to alc.
---

# Compatibility

Check the machine that will **run** alc. The [installer](./administration.md)
chooses an archive for that OS and CPU. Install the agents separately.

## Release builds and CI

| OS | x86-64 target | Arm64 target | Release build |
| --- | --- | --- | --- |
| macOS | `x86_64-apple-darwin` | `aarch64-apple-darwin` | `macos-15-intel` and `macos-15`, tar.gz |
| Linux | `x86_64-unknown-linux-musl` | `aarch64-unknown-linux-musl` | `ubuntu-24.04` and `ubuntu-24.04-arm`, statically linked, tar.gz |
| Windows | `x86_64-pc-windows-msvc` | `aarch64-pc-windows-msvc` | `windows-latest` and `windows-11-arm` with MSVC, zip |

[CI](https://github.com/treeleaves30760/all-code/blob/main/.github/workflows/ci.yml)
runs Clippy and Rust tests, including live pairmux tests, on the default hosts
for `ubuntu-latest`, `macos-latest` and `windows-latest`. It also tests the Unix
installer on Ubuntu and macOS, and the Windows installer with a local x64
payload under Windows PowerShell 5.1 and PowerShell 7. Ubuntu runs the web
page's JavaScript tests and verifies vendored assets.

The [release workflow](https://github.com/treeleaves30760/all-code/blob/main/.github/workflows/release.yml)
builds each of the six targets on a machine of its own kind and starts the
binary from its archive before anything is published. It then smoke-tests the
published Windows installer under both shells. Starting is all it does: the
tests above don't run on Linux Arm64, on Windows Arm64 or against the musl
binaries, and a runner name is not a minimum supported OS version. Source
builds require **Rust 1.88** or newer. CI checks 1.88 on Ubuntu and uses stable Rust for tests.

## Codex and pairmux

| Feature | Version | What happens with an older installation |
| --- | --- | --- |
| Codex CLI | **0.177.3** or newer | `alc doctor` warns if it can parse an older version. Launch still proceeds. This is the catalog baseline for GPT-6.3 Astra. |
| `--share --mux` (`--tmux` also works) | **pairmux 1.10.0** or newer | alc checks `pairmux version` and refuses `--mux` for a missing, unreadable or too-old version. Plain `--share` works without pairmux. |
| Activity indicator in alc 3.8.0 | **pairmux 1.12.0** or newer | The remote session list shows whether a `--mux` agent is working, waiting for approval at a prompt or idle when its CLI reports that state. With pairmux 1.10.x or 1.11.x, `--mux` still works without the indicator. |

Use `alc doctor` and `pairmux version` in the same environment as the launch.
The installer checks the first pairmux on PATH. If you set `ALC_PAIRMUX`,
check that executable too. A prerelease of the minimum, such as
`1.10.0-rc.1`, falls below it.

## Agent CLIs

The [agent guide](./agents.md) describes the provider combinations in detail.
Only Codex has a declared overall minimum. For the rest, check the feature
your launch uses before rolling out a new CLI.

| Agent | What the repository records |
| --- | --- |
| Claude Code (`claude`) | Uses `--settings` and, on managed credential routes, `apiKeyHelper`. The [model picker](./codex-to-claude.md) uses `modelPicker` from 2.1.243. Older clients still get a selectable launch default. |
| Codex CLI (`codex`) | Supported from 0.177.3. A bridged ChatGPT login needs the `auth.json` written by `codex login`. Native `alc codex` handles `persistent` effort. Also checked with 0.180.0 on macOS: a one-shot `codex exec` on a Responses profile sent the same single request as 0.177.3, and Codex accepted the sandbox and approval options alc passes for a shared session. The bridged login was not tested with 0.180.0. |
| OpenCode (`opencode`) | alc checks the major version. For ordinary sessions it adds `--standalone` on 2 and later to isolate the launch environment. Version 1 rejects that flag. |
| Kilo CLI (`kilo`) | Tested with 7.10.0 (`@kilocode/cli`). Configured via `KILO_CONFIG_CONTENT` with `KILO_NO_DAEMON=1` always set so a running Kilo daemon does not take the session and ignore the profile. With alc 3.22.1, the checks of where the key and the prompt go were repeated with 7.11.3 on macOS. |
| Aider (`aider`) | Measured with 0.86.2 (`aider-chat`). Speaks Chat Completions and Anthropic Messages through LiteLLM. alc gives the endpoint on the command line and in a model settings file of its own, so a project's `.env`, `.aider.conf.yml` or `.aider.model.settings.yml` does not move the request; see [Aider](agents.md#aider) for what that costs. |
| Gemini CLI (`gemini`) | Checked against 0.74.1 (`@google/gemini-cli`). Supports `google` profiles on Google's own address only; a custom `base_url` is not supported yet. Reads user, workspace and system settings and refuses to start if they select or enforce a sign-in other than `gemini-api-key`. |
| Crush (`crush`) | Direct API requests and config precedence measured with 1.1.0. Windows and the end-to-end Codex bridge path were not tested. See [Crush](./agents.md#crush) for the pre-launch checks. |
| [OpenHands CLI](./agents.md#openhands-cli) (`openhands`) | Direct requests, saved settings and resume measured on macOS with CLI 1.16.0, SDK 1.21.0 and LiteLLM 1.114.2. Windows was not tested. The Codex bridge was not tested end to end. |
| [Mistral Vibe](./agents.md#mistral-vibe) (`vibe`) | Direct requests, configuration precedence, folder trust and title requests measured with 3.2.7 on macOS. Windows, Linux and the end-to-end Codex bridge path were not tested. |
| [Cline CLI](./agents.md#cline-cli) (`cline`) | Direct requests, daemon isolation, folder trust and history measured with npm package `cline` 3.0.77 on macOS. Windows, Linux and the end-to-end Codex bridge path were not tested. |
| [Hermes Agent](./agents.md#hermes-agent) (`hermes`) | Measured with 1.0.8 on macOS using an isolated home. All three API formats and gateway isolation were tested. Windows, Linux and installations made with the Hermes installer were not tested. The Codex login is unsupported. |
| [Grok Build](./agents.md#grok-build) (`grok`) | Measured with 1.0.116 on macOS in an isolated home. One-shot and interactive sessions were tested. Linux and Windows were not tested. The Codex login is unavailable. |
| [Junie CLI](./agents.md#junie-cli) (`junie`) | Measured with 26.12.2 (4327.12) on macOS arm64. One-shot and interactive sessions worked without JetBrains sign-in. Windows and Linux were not tested. |
| Pi (`pi`) | Uses `models.json`, `--provider`, `--model` and, when configured, `--thinking`. On Codex, Pi reads the session token from the environment and sends it as a bearer token with `authHeader: true`. With alc 3.22.1, the checks of where the key and the prompt go were run with 0.74.2, 1.11.0 and 1.12.0 on macOS. |
| Copilot CLI (`copilot`) | Uses the `COPILOT_PROVIDER_*` and `COPILOT_MODEL` environment variables for provider keys and model selection. |
| Goose (`goose`) | Uses `GOOSE_PROVIDER`, `GOOSE_MODEL` and the chosen provider's variables. |
| Qwen Code (`qwen`) | Uses `--auth-type` and the matching OpenAI, Anthropic or Gemini variables. With alc 3.22.1, the checks of where the key and the prompt go were run with 0.31.0 and 0.32.0 on macOS. |
| Kimi Code CLI (`kimi`) | Configured for the run through `KIMI_MODEL_*` environment variables (writes nothing; `~/.kimi-code/config.toml` stays untouched). Passing `-m`/`--model` selects an alias from your own config and bypasses the alc profile. The archived `kimi-cli` is unsupported and refused on macOS and Linux. |
| Antigravity CLI (`agy`) | Uses its own Google login. Bridged sessions require the client to preserve the `CLOUD_CODE_URL` path on both RPC and resource requests, as observed in 1.5.32. The MCP `stream-json` example is from 1.5.18. Neither version is an enforced minimum. |

When testing an agent upgrade, start a fresh session through alc. The client
must use the [session credential](./security.md#per-session-adapter) supplied
at launch. If a saved provider or an existing server overrides it, see
[Session bridge 401](./troubleshooting.md#session-bridge-401).
