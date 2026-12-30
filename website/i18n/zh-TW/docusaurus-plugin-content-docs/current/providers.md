---
id: providers
title: Provider 相容性
sidebar_position: 5
description: 十九個 coding agent 各自能搭配哪些 LLM provider，以及十六種內建 provider kind 預設值的端點、金鑰環境變數與起始模型。
keywords:
  - anthropic messages api
  - openai responses api
  - llm gateway
  - provider presets
  - coding agent compatibility
  - 中文
---

# Provider 相容性

這十九個 agent 講的模型協定並不相同，所以 alc 會在啟動前先檢查這個組合，而不是
把一個注定失敗的請求送出去。

| Agent | 支援端點 | 協定 |
| --- | --- | --- |
| Claude Code | Anthropic 相容端點 | `anthropic-messages` |
| Codex CLI | OpenAI Responses API | `openai-responses` |
| OpenCode | 任何 API 相容的 provider | 皆可 |
| Pi | Anthropic、OpenAI，或 OpenAI 相容端點 | 皆可 |
| Copilot CLI | OpenAI 或 Anthropic 相容端點 | `openai-chat`、`anthropic-messages` |
| Goose | OpenAI 或 Anthropic 相容端點 | `openai-chat`、`anthropic-messages` |
| Qwen Code | OpenAI、Anthropic，或 Gemini 相容端點 | `openai-chat`、`anthropic-messages` |
| Kimi Code CLI | OpenAI 或 Anthropic 相容端點 | `openai-chat`、`anthropic-messages` |
| Kilo CLI | 任何 API 相容的 provider | 皆可 |
| Aider | OpenAI 或 Anthropic 相容端點 | `openai-chat`、`anthropic-messages` |
| Gemini CLI | Google 自己位址上的 Gemini API | 只限 `google` profile |
| [Crush](./agents.md#crush) | Chat Completions、Responses 或 Anthropic Messages | `openai-chat`、`openai-responses`、`anthropic-messages`、`dual` |
| [OpenHands CLI](./agents.md#openhands-cli) | Chat Completions、Responses 或 Anthropic Messages。OpenHands 會依模型名稱選擇兩種 OpenAI API 之一。 | `openai-chat`、`openai-responses`、`anthropic-messages`、`dual` |
| [Mistral Vibe](./agents.md#mistral-vibe) | Chat Completions、Responses 或 Anthropic Messages | `openai-chat`、`openai-responses`、`anthropic-messages`、`dual` |
| [Cline CLI](./agents.md#cline-cli) | Chat Completions、Responses 或 Anthropic Messages | `openai-chat`、`openai-responses`、`anthropic-messages`、`dual` |
| [Hermes Agent](./agents.md#hermes-agent) | Chat Completions、Responses 或 Anthropic Messages | `openai-chat`、`openai-responses`、`anthropic-messages`、`dual` |
| [Grok Build](./agents.md#grok-build) | Chat Completions、Responses 或 Anthropic Messages | `openai-chat`、`openai-responses`、`anthropic-messages`、`dual` |
| [Junie CLI](./agents.md#junie-cli) | Chat Completions、Responses 或 Anthropic Messages | `openai-chat`、`openai-responses`、`anthropic-messages`、`dual` |
| Antigravity CLI | 它自己的 Google 登入；透過 alc 橋接的 Codex 登入或任何 API | `antigravity-native` |

不論一個 agent 原生支援什麼，它同樣能透過 [Codex 橋接](./codex-to-claude.md)，
只靠一次 `codex login` 運作，但有四個例外。Gemini CLI 只支援 Gemini API。
Hermes Agent 的閘道在橋接結束後仍會執行，需要有自己位址的設定檔。
Grok Build 若使用橋接，就得把個別 session 的位址寫進共用的 `config.toml`。
Junie CLI 需要有自己 API 位址的設定檔。
Antigravity CLI 也能跑在那裡，自己的模型仍用它的
Google 登入（見[在 Codex 登入上](./agents.md#在-codex-登入上)）。agy 自己的 Google
登入只屬於 agy；其他 agent 可以改把工作交給 agy（見 [Antigravity](#antigravity)）。

## 任何 provider 接任何 agent

對 Claude Code、Codex CLI 與 agy 來說，上表排除的組合照樣能跑：alc 會為那個
session 在行程內啟動橋接，把每一輪轉譯成 provider 自己的協定。Claude Code 接 OpenAI、Groq、xAI 或 Gemini，Codex CLI 接只有
Chat Completions 或只有 Anthropic 的 provider，以及 agy 接任何有 API 的 provider，
都是這樣啟動的。

| Profile 提供 | 橋接使用 |
| --- | --- |
| `openai-responses` | OpenAI Responses（`…/responses`） |
| `openai-chat` 或 `dual` | Chat Completions（`…/chat/completions`） |
| 只有 `anthropic-messages` | Anthropic Messages（`…/v1/messages`） |

agent 使用 [session 專屬金鑰](./security.md#個別-session-的轉接器)連到橋接程式，
橋接程式再用 profile 的金鑰簽署送往上游的請求。provider 若點名拒絕某個欄位
（例如推理模型上的 `max_tokens`），橋接會拿掉它再試一次。工具呼叫與結果以工具
呼叫的形式往返；provider 串流回來的推理會顯示出來，但不會重送。走這條路的
Claude Code，每個模型別名都對應到 profile 的模型，它的[背景
session](./background-sessions.md) 會隨啟動它的 alc 一起結束。agy 會在 `/model`
選單裡列出 profile 的模型，標上 profile 名稱，而且啟動時仍需要它自己的 Google
登入。

`alc doctor` 會把這張表換成你自己的 profile，印出實際的結果。

## 自己的閘道

建立自訂設定檔，填入閘道文件提供的位址，包含路徑：

```sh
alc config upsert work --kind custom --protocol anthropic-messages \
  --base-url https://gateway.example/team-a/v1 \
  --model my-model --api-key-env GATEWAY_KEY
alc config test work
alc -p work claude
```

[`alc config test`](./configuration.md#測試設定檔) 會送出一個簡短請求，告訴你位址、
金鑰和模型名稱是否正確。

- **Anthropic Messages。** 位址結尾有沒有 `/v1` 都可以。請求會送到
  `<去掉 /v1 的位址>/v1/messages`。
- **Chat Completions 與 Responses。** alc 直接使用你填的位址，所以閘道的路徑若有
  `/v1`，就要一起填。請求會送到 `<位址>/chat/completions` 或 `<位址>/responses`。
- **兩個位址。** 閘道若另有 Anthropic API 專用的位址，請用 `--anthropic-base-url`
  指定。使用該 API 的 agent 會連到這個位址，不會連到供應商自己的位址。使用
  `--protocol anthropic-messages` 時，兩個位址填一個就夠。
- 結尾多一個斜線沒有影響。
- **只提供 Responses 的閘道。** 自訂設定檔選 `openai-responses` 時，Pi、Copilot CLI、
  Goose、Qwen Code、Kimi Code CLI 和 Aider 仍然使用 Chat Completions，OpenHands 則依
  模型名稱決定。這些 agent 需要兩種 API 都提供的閘道。

以上寫法是在 macOS 上用測試伺服器和 LiteLLM 1.114.1 實測的，涵蓋上表中所有能使用
自訂設定檔的 agent，Antigravity CLI 除外。

### Azure、Foundry 與 Bedrock 的位址

以下設定取自各家雲端的官方文件，alc 沒有用真實帳號測試過，正式使用前請先執行
`alc config test`。

| 服務 | `--base-url` | `--protocol` | `--auth` | `--model` |
| --- | --- | --- | --- | --- |
| [Azure OpenAI](https://learn.microsoft.com/en-us/azure/foundry/openai/api-version-lifecycle) | `https://<resource>.openai.azure.com/openai/v1` | `openai-responses` | `bearer` | 你的部署名稱 |
| [Microsoft Foundry 上的 Claude](https://platform.claude.com/docs/en/build-with-claude/claude-in-microsoft-foundry) | `https://<resource>.services.ai.azure.com/anthropic` | `anthropic-messages` | `api-key` | 你的部署名稱 |
| [Amazon Bedrock（相容 OpenAI）](https://docs.aws.amazon.com/bedrock/latest/userguide/inference-responses-api.html) | `https://bedrock-runtime.<region>.amazonaws.com/openai/v1` | `openai-responses`；GPT OSS 模型用 `openai-chat` | `bearer` | inference profile 或模型 ID |

不要加上 `?api-version=…` 或其他 `?` 後面的內容。agent 會在位址結尾接上路徑，所以 alc
會拒絕儲存含有 `?` 的位址。金鑰要用該服務的 API 金鑰；alc 不支援用 Entra ID 或 AWS
憑證登入。

在 Foundry 上，`alc config test` 依照 Microsoft 文件，只用 `x-api-key` 送出金鑰。
Claude Code 還會同時用 `Authorization` 送出，Foundry 是否接受兩者並存尚未確認。

## 預設值

選定一個 `--kind`，端點、金鑰環境變數和起始模型就都填好了。這些值在
`config.toml` 裡都只是一般欄位，`alc config upsert` 隨時可以覆寫。

| Kind | 預設端點 | 金鑰環境變數 | 起始模型 |
| --- | --- | --- | --- |
| `anthropic` | `https://api.anthropic.com` | `ANTHROPIC_API_KEY` | `sonnet` |
| `openai` | `https://api.openai.com/v1` | `OPENAI_API_KEY` | `gpt-6.2-sol` |
| `openrouter` | `https://openrouter.ai/api/v1` | `OPENROUTER_API_KEY` | `anthropic/claude-sonnet-5.6` |
| `codex` | —（原生 `codex login`） | — | — |
| `antigravity` | —（原生 `agy` 登入） | — | `claude-opus-5-5-high` |
| `ollama` | `http://localhost:11434` | — | `qwen3-coder` |
| `vllm` | `http://localhost:8000/v1` | — | —（預設為停用狀態） |
| `llamacpp` | `http://localhost:8080/v1` | `LLAMA_API_KEY` | —（填伺服器列出的名稱） |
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
| `custom` | —（自行提供） | —（用 `--api-key-env` 指定名稱） | — |

預設的位址可以用 `--base-url` 改成閘道或代理伺服器。之後每個 agent 都會把請求
和金鑰送到新位址。Gemini CLI 無法改位址，所以 alc 不會用這種 profile 啟動它。

**在 shell 裡設定的閘道。** 有些公司會在每台電腦設定 `ANTHROPIC_BASE_URL` 與
`ANTHROPIC_API_KEY`。alc 會使用 shell 裡的金鑰，但不會使用 shell 裡的位址，閘道的
金鑰就會送到原廠。如果 shell 裡兩者都有，而且和 profile 的位址不同，alc 會改用
`alc config key` 儲存的金鑰。沒有儲存金鑰時，alc 會停下來，並顯示把閘道位址寫進
profile 的指令：

```sh
alc config upsert anthropic --base-url "$ANTHROPIC_BASE_URL"
```

這適用於從供應商慣用變數讀取金鑰的 `anthropic`、`openai`、`openrouter` 與 `google`
profile。會檢查的位址變數是 `<供應商>_BASE_URL`、`<供應商>_API_BASE` 與
`<供應商>_HOST`，`google` 則是 `GOOGLE_GEMINI_BASE_URL` 與 `GEMINI_API_BASE`。
指向這台電腦的位址（例如本機代理）不算。`alc doctor` 也會回報這種 shell。

Claude Code 也能用你自己的帳號登入。如果 shell 指向閘道，而 `anthropic` profile
沒有金鑰，`alc claude` 會用這個帳號連到 Anthropic，並顯示提示。如果閘道使用
`ANTHROPIC_AUTH_TOKEN`，請執行：

```sh
alc config upsert anthropic --base-url "$ANTHROPIC_BASE_URL" \
  --auth bearer --api-key-env ANTHROPIC_AUTH_TOKEN
```

`alc config upsert anthropic --auth native` 會繼續使用帳號，並隱藏提示。

`ANTHROPIC_CUSTOM_HEADERS`、`OPENAI_CUSTOM_HEADERS`、`GEMINI_CLI_CUSTOM_HEADERS` 與
OpenAI 的組織、專案變數也是如此，因為有些代理不管連到哪裡都會送出。只有兩種情況代理
會拿到：profile 就在 shell 指定的伺服器上；或 shell 沒有指定位址，而 profile 使用該
供應商或你自己的位址。

Crush 與舊版 Pi 還會把 `ANTHROPIC_AUTH_TOKEN` 連同 profile 的金鑰一起送出。shell 裡有
這個 token、而 profile 使用 Anthropic Messages 時，`alc crush` 與 `alc pi` 啟動的代理
不會拿到它，也不會拿到 `ANTHROPIC_BASE_URL` 與 `ANTHROPIC_API_KEY`；代理執行的指令
同樣看不到。如果 profile 的金鑰變數就是 `ANTHROPIC_AUTH_TOKEN`，三個都會保留。

**Claude Code 自己設定的閘道。** `~/.claude/settings.json` 與專案的
`.claude/settings.json` 可以同時設定 `ANTHROPIC_BASE_URL` 與 token 或
`apiKeyHelper`。沒有金鑰的 `anthropic` profile 會照著使用，和直接執行 `claude`
一樣，alc 也會顯示提示。使用其他 profile 時，alc 不會把這個 token 與
`ANTHROPIC_CUSTOM_HEADERS` 送到別的伺服器。無法分開時 alc 會停下來，例如 profile
有別的位址卻沒有金鑰。公司集中管理的設定（managed settings）在 Claude Code 裡優先於
alc 的設定，alc 不會檢查。

新建的 `openai` profile 也會以 `low` 推理強度啟動。既有 profile 已儲存的模型
與強度維持原樣。

`antigravity` 會在 Antigravity CLI 自己的登入上啟動它，而且只給 Antigravity CLI
用：其他 agent 在這個 profile 上都會被拒絕（見 [Antigravity](#antigravity)）。在它
出現之前寫出的 `config.toml` 沒有這個 profile；
`alc config upsert antigravity --kind antigravity` 會把它加上。

**代管平台。** `mistral`、`alibaba`、`cerebras`、`together`、`fireworks`、
`deepinfra`、`nvidia`、`huggingface` 與 `sambanova` 都是各家自己的 API。加入其中
一個並存好金鑰：

```sh
alc config upsert together --kind together
alc config key together
alc --together claude
```

- `alibaba` 是阿里雲 Model Studio（DashScope）的新加坡區。北京區的金鑰要用在
  `dashscope.aliyuncs.com`：

  ```sh
  alc config upsert alibaba --kind alibaba \
    --base-url https://dashscope.aliyuncs.com/compatible-mode/v1 \
    --anthropic-base-url https://dashscope.aliyuncs.com/apps/anthropic
  ```

  工作區有自己的位址時，也用同樣的方式設定。
- `huggingface` 是 Hugging Face Inference Providers。model ID 後面可以加
  `:fastest`、`:cheapest` 或 `:<provider>`，指定由誰提供。
- `cerebras` 的 context window 比多數平台小：起始模型在免費方案是 65K，長時間的
  session 很快就會用滿。
- `nvidia` 是 build.nvidia.com 的代管 API。

這九個的位址與起始模型，在 2026-12-30 對照過各家的文件，以及有公開模型清單的
平台的清單。alc 的測試涵蓋每個 agent 拿到的設定。還沒有用真實金鑰在每一家跑過
session。

model ID 換得比 alc 發版還快，所以上面每一個起始模型都只是拿來改的值，不是
provider 今天真的提供什麼的保證。

## 不用額外設定就能跑 Claude

DeepSeek、Moonshot、Z.ai、MiniMax、阿里雲 Model Studio、Together、Fireworks、
DeepInfra、Hugging Face 與 SambaNova 在 OpenAI 格式的端點之外，各自還公開了
第二個 Anthropic 相容的 base URL，所以 Claude Code 可以直接跑在它們上面：

| Kind | Anthropic 相容 URL |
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

用 `--base-url` 把這幾種 profile 改到閘道時，Claude Code 也會跟著過去：alc 會把它的
請求轉譯成閘道的 Chat Completions，不再使用上表的位址，阿里雲北京區的位址也一樣。
閘道若有 Anthropic 位址，請用 `--anthropic-base-url` 指定。

您自己填的 Anthropic 位址（例如工作區專屬的位址）不會跟著移動：alc 無法判斷它屬於誰。
只用 `--base-url` 把這種 profile 改到另一台伺服器時，`alc config upsert` 會說明
Claude Code 仍然連到哪裡；加上 `--anthropic-base-url ''`，就會一起改走新位址。

## 在本機伺服器上跑 Claude Code

Ollama、llama.cpp 與 vLLM 都在根路徑上提供 Anthropic Messages，和 OpenAI 路由
並列，所以不論 profile 替其他 agent 指定哪一種 OpenAI 協定，Claude Code 在這三者
上都能跑。[本機模型](./local-models.md)說明 alc 替每一種設定了什麼，以及怎麼讓
第一輪不要拖太久。

## Antigravity

`alc agy` 會在 Google 的 Antigravity CLI 自己的 Google 登入上啟動它（見
[Antigravity CLI](./agents.md#antigravity-cli-agy)）。這個登入只屬於 agy。
Antigravity 的[服務條款](https://antigravity.google/terms)第 6 條寫明：「Using
third party software, tools, or services to access the Service (e.g. using
OpenClaw with Antigravity OAuth) is a breach of this Agreement」（用第三方軟體、
工具或服務存取本服務即違反本協議），Google 也曾因此停用帳號。舊版 alc 會讀取
agy 存好的 token、以 agy 的身分向 Google 連線，讓其他每個 agent 跑在這個登入上；
這條路已經移除，alc 也不再讀取 agy 的登入。

其他任何 agent 跑在 `antigravity` profile 上 —— `alc --agy claude`、
`alc --agy opencode`、`alc -p antigravity pi` —— 都會在啟動前被拒絕：

```text
error: provider 'antigravity' is agy's own Google login, which only the Antigravity CLI may use: Antigravity's terms forbid other tools from signing in with it, and alc no longer routes claude through it. Run agy itself with `alc agy`, or use `alc claude --with-agy` (Claude Code on its own provider, with agy as a tool it can hand tasks to)
```

Claude Code 以外的 agent，最後一段會是「or use \<agent\> on another provider, with
agy added as an MCP server: `alc mcp agy` (stdio)」。`[defaults]` 裡把其他 agent
指向 antigravity profile 的設定，不會再讓設定檢查失敗；改由真正用到它的那次啟動
回報上面的錯誤。舊版 alc 替 Antigravity 寫下的背景橋接路由已經無法解析，會被
拒絕；請在其他 provider 上重新開始那個 session。

`alc usage` 會列出 antigravity profile，並附註「agy's own login; see its quota
inside agy」；`alc doctor` 會檢查 agy 的執行檔、profile 與它的模型。

### 把工作交給 agy

`alc mcp agy` 是一個 stdio MCP 伺服器，只有一個工具 `agy`（在 Claude Code 裡
顯示為 `mcp__agy__agy`）。每次呼叫都會在伺服器的工作目錄 —— 也就是呼叫端
agent 的專案 —— 執行你自己那份未經修改的
`agy --print <prompt> --output-format stream-json`，用的是 agy 自己的登入，並回傳
agy 最後的回答與一個 `conversation_id`。這條路上 alc 不經手任何 Google 憑證。

`alc claude --with-agy` 會替這一次的 Claude Code session 接上它。Claude Code
照常跑在 `alc claude` 會用的 provider 上，alc 再附加一個 `--mcp-config`，指向
這個 alc 與它的設定目錄：

```sh
alc claude --with-agy
alc --codex claude --with-agy
```

`agy` 不在 `PATH` 上時它會被拒絕；和會直接執行的 Claude 子指令（例如
`alc claude mcp ...`）一起用時也會被拒絕。其他 MCP 用戶端請自行加入這個伺服器：

```sh
claude mcp add agy -- alc mcp agy
```

```json
{"mcpServers": {"agy": {"command": "alc", "args": ["mcp", "agy"]}}}
```

| 參數 | 意義 |
| --- | --- |
| `prompt` | 必填。完整、能獨立成立的任務：agy 看不到呼叫端的對話內容。 |
| `mode` | `plan`、`accept-edits` 或 `auto`。`plan` 只讀取與規劃、不改檔案。省略時用 agy 自己的預設，會修改檔案。 |
| `model` | `agy models` 列出的 agy 模型 id，例如 `gemini-3.8-flash-low`。省略時用 antigravity profile 的模型；只寫家族 id 時，會依強度換成對應的 wire id。 |
| `effort` | `low`、`medium`、`high`、`xhigh` 或 `max`。省略時用 antigravity profile 的；`ultra` 與 `persistent` 以 `max` 執行。 |
| `conversation_id` | 接續先前的 agy 對話（以 `agy --conversation` 傳入）。 |

多個呼叫可以同時執行。進度通知會回報 agy 的每一步（`agy: write_file`），
`notifications/cancelled` 會停掉那一次 agy 執行。沒有安裝 agy 時，呼叫會回傳
錯誤，請你安裝它並執行 `agy` 登入。這些 agy 執行的用量不會記進 alc 的用量紀錄。

無頭模式的 agy 和互動式 session 不一樣（在 agy 1.5.18 上驗證過）。在 print 模式
下，它會直接寫入工作區裡的檔案、不會先問。它沒辦法在執行 shell 指令前詢問，
所以會拒絕那個指令，工具結果最後會附上「agy was denied: Bash. Headless agy
cannot ask for permission; the user can allow it under permissions.allow in agy's
settings.json」。alc 從不傳入 `--dangerously-skip-permissions`。

### agy 用 Codex 登入

`alc --codex agy` 會把 agy 的 `CLOUD_CODE_URL` 指向 alc 的橋接，橋接會把 Codex
模型加進 agy 的選單。alc 將 agy 自己的請求轉送給 Google 前，會移除網址路徑中的
session 金鑰和 `Referer` 標頭，保留 agy 的 Google 驗證標頭（見[在 Codex 登入上](./agents.md#在-codex-登入上)）。

:::caution

這會改變官方用戶端連線的端點，Antigravity 並不認可這種做法；在 agy 自己登入以外的任何 provider 上跑 agy 也一樣，因為它同樣是經由 alc 的 bridge 連線。請自行承擔風險。

:::

## Auto 模式在每個 provider 上都能用

Claude Code 的 Auto 模式會用一個分類器檢查每一次工具呼叫。Anthropic 在自己的
伺服器上執行這個檢查，其他 provider 都做不到，所以在其他每個 provider 上，alc
會讓 Claude Code 改用本機的分類器，並跑在 profile 的模型上：它把分類器使用的
`sonnet` 別名（`ANTHROPIC_DEFAULT_SONNET_MODEL`）釘到那個模型，並設定
`CLAUDE_CODE_AUTO_MODE_SERVER=0` 跳過伺服器端的嘗試。這樣 Auto 模式在
OpenRouter、DeepSeek、自訂端點，或任何 Claude Code 連得到的地方都能運作，分類器
請求使用的是那個 provider 的額度。`/model sonnet` 也會指向 profile 的模型。

有四種情況例外：

- `anthropic` 這個 kind —— 你自己的 Claude 登入或 API key —— 保留 Anthropic
  的伺服器端檢查與它的別名對照表。
- profile 的模型本身就是 Claude Code 的別名（例如 `sonnet` 或 `opus`）時不會
  被釘住：否則 Claude Code 會把那個別名原封不動當成模型名稱送出。伺服器端的
  嘗試仍會跳過。
- profile 的模型是完整的 Claude 模型 id（例如 `claude-opus-5`）時也不會被釘住：
  它的端點是架在 Anthropic 前面的閘道（LiteLLM、公司內部的 proxy），原本就以
  名稱提供 `claude-sonnet-*`，所以 `/model sonnet` 與每個宣告 `model: sonnet`
  的 subagent 仍使用 Claude Sonnet。伺服器端的嘗試仍會跳過。provider 自己的
  寫法（例如 OpenRouter 的 `anthropic/claude-sonnet-5`）不算完整的 Claude 模型
  id，仍會被釘住。
- 你自己的 `--settings` 若指定了 `ANTHROPIC_DEFAULT_SONNET_MODEL`，仍以你的
  為準。寫在 `~/.claude/settings.json` 裡的則不會：alc 的設定優先於它。

[Codex 橋接](./codex-to-claude.md#auto-模式與提示快取)與本機伺服器原本就是這樣
運作。

## 各 kind 支援的協定

每一種 provider kind 講哪些協定，以及 Claude Code 能不能跑在上面：

| Kind | 支援協定 | Claude 可用？ |
| --- | --- | --- |
| `anthropic` | anthropic | 可 |
| `openai` | responses, chat | 可（橋接） |
| `openrouter` | anthropic, responses, chat | 可 |
| `codex` | native | 可（橋接） |
| `antigravity` | native（只有 `agy`） | 否（只給 agy；見 [Antigravity](#antigravity)） |
| `ollama` | anthropic, responses, chat | 可 |
| `vllm` | responses, chat (+ anthropic) | 可 |
| `llamacpp` | anthropic, responses, chat | 可 |
| `deepseek` | chat (+ anthropic) | 可 |
| `moonshot` | chat (+ anthropic) | 可 |
| `zai` | chat (+ anthropic) | 可 |
| `minimax` | chat (+ anthropic) | 可 |
| `groq` | chat | 可（橋接） |
| `xai` | chat | 可（橋接） |
| `google` | chat | 可（橋接） |
| `mistral` | chat | 可（橋接） |
| `alibaba` | chat (+ anthropic) | 可 |
| `cerebras` | chat | 可（橋接） |
| `together` | chat (+ anthropic) | 可 |
| `fireworks` | chat (+ anthropic) | 可 |
| `deepinfra` | chat (+ anthropic) | 可 |
| `nvidia` | chat | 可（橋接） |
| `huggingface` | chat (+ anthropic) | 可 |
| `sambanova` | chat (+ anthropic) | 可 |
| `custom` | 可設定 | 可（直接或透過橋接） |

對標示「(+ anthropic)」的代管 kind 來說，它指的是
[不用額外設定就能跑 Claude](#不用額外設定就能跑-claude) 列出的那個另外的
Anthropic 相容 base URL，`alc config show` 也看得到。本機伺服器則在根路徑上提供
Anthropic Messages（見[在本機伺服器上跑 Claude Code](#在本機伺服器上跑-claude-code)）。
「可（橋接）」表示 Claude Code 是透過 alc 的橋接跑在上面（見[任何 provider 接任何
agent](#任何-provider-接任何-agent)）。

## 供應商額度用完時自動切換

橋接中的 session 所用的 provider 因為額度或速率上限用完而拒絕某一回合時，alc
可以把同一個回合交給另一個 profile，讓 session 繼續下去。agent 每次請求都會送出
整段對話，所以接手的 profile 看得到先前 provider 看過的一切。你不設定就什麼都
不會改變：在你啟動的 profile 上列出備援即可。

```toml
[providers.codex]
kind = "codex"
fallback = ["openrouter", "ollama"]
```

或是 `alc config upsert codex --fallback openrouter,ollama`（給空值則清除清單）。
備援依序嘗試；清單必須遵守的規則見[備援 profile](./configuration.md#備援-profile)。

**什麼時候切換。** 只在上游於任何一段回答送到 agent 之前就拒絕、而且原因是額度
時才切換：HTTP 429、HTTP 402（OpenRouter 與 DeepSeek 用來表示點數用完），或
ChatGPT 方案的 Codex 額度已經用盡。400、401、403 是要由你修正的問題，會和以前
一樣原樣顯示。伺服器錯誤（5xx）與連線失敗也不會切換 —— 它們通常在 agent 自己
重試之前就恢復了，為了一次短暫中斷就把 session 搬走，等於讓另一個帳號替一分鐘
就會好的問題付錢。已經回答到一半才失敗的回合，絕不會再送到任何地方。

**備援跑什麼模型。** 它自己的預設模型（profile 上的 `model`），以及它有固定時
的 `reasoning_effort`。Claude Code 看到的仍是它自己要求的模型 id；Chat
Completions 與 Responses 的 client 會在回應裡看到備援的模型 id，就像它們在
Codex 登入上本來就會看到上游自己對模型的稱呼一樣。

**會停留多久。** 直到被拒絕的 provider 自己給出的重置時間（`retry-after`、速率
上限的重置標頭，或 ChatGPT 方案的時間窗），沒有給的話就是五分鐘 —— 而且最多
一小時，所以要好幾天後才重置的每週時間窗，每小時會再問一次。時間到之後的第一個
回合會回到你啟動的 profile。若每個備援也都拒絕，仍會再問一次啟動的 profile，
agent 收到的是它的拒絕訊息，後面附上每個備援的回應。

**對話歷史。** 文字、工具呼叫與工具結果可以帶到任何 provider。推理內容則不行：
ChatGPT 方案的推理是針對該帳號加密的，而 Claude Code 的 thinking 區塊在橋接上
本來就不會送往上游。alc 會丟掉接收端讀不懂的部分，所以無論是備援，或是回到原本
profile 之後，都不會因為對方留下的東西而拒絕回合。切換過之後，Codex 登入上的
session 在這個橋接剩下的生命週期裡會失去推理的連續性，但不會掉回合。

**怎麼知道發生了切換。** 不會在 agent 畫面上印任何東西。`alc bridge status` 與
`alc doctor` 會顯示過去一天內最近一次的切換與切回，以及原因：

```text
failover  codex -> openrouter since 12 min ago · codex refused for quota: rate_limit_error (429 Too Many Requests) · asked again in 48 min
```

每次切換都會在 alc 設定目錄的 `failover.jsonl` 留下一行（只有 profile 名稱與
狀態碼，絕不含金鑰或 provider 自己的訊息）。備援服務的每個回合都會在
[`alc usage`](./usage.md) 裡記在備援的 profile、provider 與模型名下 —— 也就是
真正付錢的那個帳號 —— 它在 `usage.jsonl` 的那一列會以 `failover_from` 註明原本
啟動的 profile。被拒絕的那次請求，則是記在原 profile 名下的一筆失敗紀錄。

**適用範圍。** alc 會在經過橋接的 session 套用 `fallback`，包括使用 `codex` 設定檔的
Claude Code、OpenCode、Pi、Kimi、Copilot、Goose、Qwen、Kilo、Aider、Crush、OpenHands CLI、Mistral Vibe、Cline CLI 和 agy。
Claude Code 使用沒有 Anthropic 端點的設定檔、Codex CLI 使用沒有 Responses API 的設定檔，
以及 agy 使用 API 設定檔時也適用。直連時不會套用 alc 的 `fallback` 清單。
OpenHands 仍可使用[本身設定](./agents.md#openhands-cli)中儲存的備援模型。

**金鑰。** 備援的金鑰用該 profile 平常讀取金鑰的方式讀取，但讀取的是執行橋接的
那個行程：一般啟動是你的 shell，共享 session 是 hub，`codex` profile 上的 Claude
Code 則是[背景橋接](./background-sessions.md#背景橋接)。用 `alc config key` 存起來
的金鑰在任何地方都能用；只放在環境變數裡的金鑰，只有在設了那個變數的地方能用。
啟動時會先在你的 shell 裡檢查每一個備援，遇到無法使用的就拒絕啟動；背景橋接則會
略過它無法設定的備援，並在 `alc bridge status` 裡說明。
