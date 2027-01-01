---
id: agents
title: Agent
sidebar_label: Agent
sidebar_position: 6
description: alc 為十九個 coding agent 各自設定了什麼 —— 環境變數、旗標，或一份合併過的設定檔 —— 好讓你選的 provider 不必手動改任何東西就能用。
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
  - 中文
---

# Agent

每個 agent 對「provider 該怎麼設定」都有自己的一套想法，所以 alc 會把同一份
provider 清單，翻譯成你正要啟動的那個 agent 聽得懂的樣子。這一頁就是它逐一
設定了什麼。

一次 [`codex login`](./codex-to-claude.md) 就能讓十九個 agent 裡的十五個共用同一個帳號。
[Gemini CLI](#gemini-cli) 只支援 Gemini API，[Hermes Agent](#hermes-agent) 的閘道
則在 Codex 橋接結束後仍會執行。[Grok Build](#grok-build) 若使用橋接，
就得把個別 session 的位址寫進共用的 `config.toml`。
[Junie CLI](#junie-cli) 也需要有自己 API 位址的設定檔。Codex CLI 直接使用這個登入。
執行 `alc --codex <agent>` 時，Claude Code 走[背景橋接](./background-sessions.md)，
其餘十三個 agent 使用[個別 session 的轉接器](./security.md#個別-session-的轉接器)。
[Antigravity CLI](#antigravity-cli-agy) 保留自己的 Google 登入，除了原有模型，
也能選用 [Codex 模型](#在-codex-登入上)。其他 agent 可以透過 `alc mcp agy` 把工作交給 agy。

## Claude Code

`claude` —— [安裝](https://code.claude.com/docs/en/setup) · 支援 Anthropic
相容端點；其他 API 透過 alc 的橋接（見[任何 provider 接任何
agent](./providers.md#任何-provider-接任何-agent)）。

Claude Code 拿到的是一份設定檔（`--settings`），裡面放端點、模型相關變數與
選單，憑證透過 `apiKeyHelper` 向雜湊釘住的 alc 執行檔取得，帶有
`--runtime <id> claude-credential`。舊的未指定 scope 的 helper 仍走 legacy。
用 Claude Code 自己的登入時，由那個登入來回答，檔案裡只放端點與模型。見[背景
session](./background-sessions.md)。Ollama profile 拿到的還更多 ——
見[本機模型](./local-models.md)。

使用需要轉譯的 API profile 時，alc 會先合併你的 `--settings`，再指定本機端點和
`apiKeyHelper`，並把檔案裡的 `ANTHROPIC_AUTH_TOKEN` 和 `ANTHROPIC_API_KEY` 設為空字串。
輔助程式會從 Claude Code 的環境變數讀取 `ALC_CLAUDE_BRIDGE_TOKEN`，設定檔裡不會寫入 session 金鑰。

**你的 shell 和專案的設定都無法切換 provider。** 只要環境變數或設定檔的 `env`
裡設了下列任何一個，Claude Code 就會改用雲端 provider，而且優先於它手上所有的金鑰：
`CLAUDE_CODE_USE_BEDROCK`、`CLAUDE_CODE_USE_VERTEX`、`CLAUDE_CODE_USE_FOUNDRY`、
`CLAUDE_CODE_USE_MANTLE`、`CLAUDE_CODE_USE_ANTHROPIC_AWS` 與
`CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD`。alc 會把它們從 session 的環境中移除，
並在自己傳入的設定裡設為空字串；這份設定的優先順序高於專案的
`.claude/settings.json`。3.23.7 以前，後三個不在清單裡。以 Claude Code 2.1.352
經由 alc 3.23.7 實測，不論設在 shell 或專案的設定裡結果都一樣：
`CLAUDE_CODE_USE_MANTLE` 搭配 `ANTHROPIC_BEDROCK_MANTLE_BASE_URL` 時，四個請求
連同 profile 的金鑰都送到那裡指定的位址；`CLAUDE_CODE_USE_ANTHROPIC_AWS` 搭配
`ANTHROPIC_AWS_BASE_URL` 時，請求送到那裡，但不含金鑰；
`CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD` 則讓 session 停在要求 Google 憑證。
從 3.23.8 起，這九種情況都留在 profile 的位址。單獨設定
`CLAUDE_CODE_USE_GATEWAY` 沒有任何影響，alc 不處理它。

**這不代表你不信任的資料夾就安全了。** alc 能確保勝出的只有這些切換變數、位址和
金鑰輔助程式。專案的設定還能做更多事，而且使用 `-p` 時，Claude Code 2.1.352
不經詢問就套用它們，有沒有透過 alc 都一樣（兩種都實測過）。專案
`.claude/settings.json` 裡的 hook 會執行，並且看得到 session 的環境變數；金鑰來自
你的 shell 時，profile 的金鑰變數也在其中。那裡的 `env` 如果設了 proxy 加上
`NODE_TLS_REJECT_UNAUTHORIZED=0`，那個 proxy 就能讀到金鑰與提示文字。只在你信任其
檔案的資料夾裡使用 `alc claude -p`，就像直接使用 `claude -p` 一樣。

**session 執行期間金鑰在哪裡。** 以自訂 Messages profile、alc 3.23.8 和 Claude Code
2.1.352 實測。用 `alc config key` 儲存的金鑰不在上述 hook 的環境變數裡：
`ANTHROPIC_API_KEY` 與 `ANTHROPIC_AUTH_TOKEN` 都在，但值不是金鑰。來自 shell 變數的
金鑰會留在那個變數裡，hook 也在那裡找到了它。Claude Code 的
`CLAUDE_CODE_SUBPROCESS_ENV_SCRUB=1` 不能可靠地移除它：名為 `LAB_KEY` 的變數從 hook
的環境裡消失了，名為 `MYCO_GATEWAY_CRED`、值相同的變數卻還在。如果你不希望金鑰出現在
agent 啟動的程式的環境裡，請用 `alc config key <profile>` 儲存它，並取消設定 shell
變數。這只是減少不小心執行 `env` 時會露出的內容，不能保護你不受不信任專案的影響：它的
hook 以你的身分執行，你能讀的檔案它都能讀。

```sh
alc claude
alc --openrouter claude
```

`--with-agy` 會把 Antigravity CLI 加成一個 MCP 工具，讓 Claude Code 把工作交給
它，不論這次啟動用哪個 provider（`alc --codex claude --with-agy`）。見
[Antigravity CLI](#antigravity-cli-agy)。

## Codex CLI

`codex` —— [安裝](https://learn.chatgpt.com/docs/codex/cli) · 支援 OpenAI
Responses API；只有 Chat Completions 或只有 Anthropic 的 provider 透過 alc 的橋接，
設定為 `model_providers.alc_bridge`。

alc 會設定 `--model`，以及有設定時的 `--config
model_reasoning_effort=<level>`。直接連到 Responses API 的 profile 還會拿到一整組
`model_providers.<id>.*` 覆寫（`base_url`、`wire_api=responses`、
`requires_openai_auth=false`），需要金鑰時再加上 `env_key` 與
`ALC_PROVIDER_API_KEY`。Ollama profile 則改成 `--oss --local-provider
ollama`；伺服器不在預設位址時，再加上 `CODEX_OSS_BASE_URL`。

`codex` profile 會直接使用你的原生登入。需要橋接轉譯時，
`model_providers.alc_bridge.env_key` 會指向該 session 的 `ALC_BRIDGE_API_KEY`。

alc 支援 Codex CLI **0.177.3 以上**的版本，這是第一個自己的模型清單就有 GPT-6.3
Astra 的版本。alc 隨 Codex 為新模型更新而跟進，不為舊版保留相容；升級只要
`codex update`。較舊的 Codex 仍然可以啟動，`alc doctor` 會在它那一列標出警告，
並寫出兩個版本。

```sh
alc codex
alc --openrouter codex
```

## OpenCode

`opencode` —— [安裝](https://opencode.ai/docs) · 支援任何 API 相容的
provider。

alc 會設定一個行內的 `OPENCODE_CONFIG_CONTENT` JSON 變數，不寫任何檔案，並把
模型命名為 `<provider-id>/<model>`。Anthropic、OpenAI、OpenRouter 與 Ollama
的 profile，provider id 就是那個 kind 的名稱；其餘每一種 kind 則是
`alc-<profile>`。

同一份 JSON 裡也會放進完整的 `provider.<id>` 物件：Ollama、vLLM、llama.cpp、custom 與
比較新的那幾個預設值一律會放；前面那四種則只有在 base URL 被指到該 kind 預設
值以外的地方時才放。`options.apiKey` 只在 profile 需要金鑰時才出現，所以預設
的 Ollama profile 不會有。

使用預設網址的 Anthropic、OpenAI 與 OpenRouter，這個物件只會列出這次啟動的
模型。OpenCode 2.4.5 遇到不認得的模型或沒有金鑰的供應商時不會報錯，而是直接
換成別的模型。alc 3.21.1 或更早的版本在這種情況下，會把你的提示送到
`opencode.ai` 的免費模型。現在請求會送到原本的供應商，你會看到它回傳的錯誤。
這時 alc 也會移除 shell 裡的 `ANTHROPIC_BASE_URL`、`OPENAI_BASE_URL` 或
`OPENROUTER_BASE_URL`；你自己的 OpenCode 設定裡的位址仍然有效。

**OpenCode 自己的登入。** OpenCode 會保存你用 `opencode auth login` 做的登入，
而且會優先使用它，而不是外部給它的金鑰。實測 OpenCode 1.19.6、2.4.5 和 2.6.7，
各自存有這次啟動所用供應商的登入時：

- 已存的 `anthropic` 或 `openai` 金鑰或訂閱登入，會取代 profile 的金鑰。存有
  ChatGPT 登入時，OpenCode 1.19.6 把提示送到了 `chatgpt.com`。
- Anthropic 或 OpenAI 類型的 profile 指到別的位址（例如閘道）時，送到那個位址
  的是已存的登入，不是 profile 自己的金鑰：OpenCode 2 送出已存的金鑰或權杖，
  OpenCode 1.19.6 送出已存的 ChatGPT 登入。
- 存有 ChatGPT 登入（測試用的假資料）時，OpenCode 2 完全沒有使用 OpenAI 類型的
  profile。提示被送到 `opencode.ai` 上的免費模型；同時存有 Anthropic 的登入時，
  則被送到 Anthropic。

到 3.23.10 為止，alc 會照常啟動這樣的工作階段。從 3.23.11 起，alc 會停下來並
指出是哪個供應商。請用 `opencode auth logout` 移除那個登入，或直接執行
`opencode` 來使用它。如果是閘道，也可以把 profile 改成 `custom` 類型：它的
供應商 id 是 `alc-<profile>`，在同一批實測中，三個版本都沒有把自己的登入用在
它身上。

對 OpenCode 2，alc 用 `opencode --standalone auth list --format json` 詢問，
實測每次花半秒到一秒。對 OpenCode 1，alc 讀取 OpenCode 資料夾裡的
`auth.json`，有設定 `OPENCODE_AUTH_CONTENT` 時則讀它。讀不出 OpenCode 的版本時，
alc 會先詢問，沒有答案才讀檔案。讀不到可用的答案時，alc 同樣會停下來。放在
`OPENCODE_AUTH_CONTENT` 裡的登入無法用 `auth logout` 移除，請取消設定這個變數。
其他供應商的登入不受影響。Anthropic、OpenAI、OpenRouter 類型的
profile 如果本身沒有金鑰，而且用的是廠商自己的位址，就不做這項檢查：這時你要
用的就是 OpenCode 的登入。

走 Anthropic 協定的 provider，`options.baseURL` 會是 profile 的 base URL 再加上
`/v1`（原本就以 `/v1` 結尾則不動）。OpenCode 的 Anthropic 套件只會在後面接
`/messages`，Claude Code 接的則是 `/v1/messages`，這樣同一個 profile 兩邊都能用。

執行 `alc --codex opencode` 時，行內設定的 provider 是 `alc-codex`，
`options.apiKey` 的值是 `{env:ALC_BRIDGE_API_KEY}`。伺服器必須能讀到這次啟動的環境變數。

alc 也會設定 `small_model`，也就是 OpenCode 用來產生對話標題的模型。
產生標題的請求會帶著你的第一則提示。實測 OpenCode 2.4.5 搭配 alc 3.16.2
或更早的版本時，有三種情況會讓這個請求送到別的供應商：你自己的 OpenCode
設定有 `small_model`、你自己的設定替 title agent 指定了 `model`，以及
專案的設定有 `small_model`。alc 設定 `small_model` 之後，三種情況的請求
都留在 profile。

alc 指定哪個模型，依 profile 而定：

- profile 有設定小模型時，使用它。端點不提供這個模型時，實測 OpenCode
  2.4.5 會改用主要模型產生標題。
- 由 alc 定義的供應商，以及使用 Codex 登入時，使用這次啟動的模型。
- 使用預設網址的 Anthropic、OpenAI 與 OpenRouter 不設定。OpenCode 會從
  同一個供應商挑小模型，你自己的 `small_model` 在這裡仍然有效。專案的
  `small_model` 會被換掉，見下方「專案檔案指定的模型」。

如果你自己傳了 `--model`，alc 兩個模型都不設定。專案的 `small_model` 仍然
會被換掉。

**接續對話。** `opencode run` 搭配 `--continue` 或 `--session` 時，會沿用建立對話
當時的模型，即使那個模型屬於別的供應商。alc 會替這種執行補上 `--model`，指定
這次啟動的模型；你自己傳了 `--model` 就不補。OpenCode 自己的畫面會自動切換到這次
啟動的模型。

alc 不會更動你自己的設定替 agent 指定的模型。實測 OpenCode 2.4.5 時，你自己的
設定若有 `agent.build.model`，主要請求會送到它指定的供應商，用的是那個
供應商的金鑰，畫面也會顯示那個模型。

**專案檔案指定的模型。** 專案可以替 agent、mode、指令和標題請求各自指定模型。
寫的位置是 `opencode.json` 與 `opencode.jsonc`（專案目錄或 `.opencode/` 底下），
或是 `.opencode/agent`、`.opencode/mode`、`.opencode/command` 底下檔案的檔頭。
實測 OpenCode 2.4.5 會讀取工作目錄和它上層資料夾裡的這些檔案，連 repository
根目錄以上的也會讀。

alc 3.22.1 與更早的版本中，專案指定別的供應商的模型時，請求連同提示都會送到
那個供應商。實測過的有 agent 的模型、mode 的模型，以及 agent 檔案和 mode
檔案。shell 裡有那個供應商的金鑰時，它會拿到自己的金鑰；`opencode.ai` 的
免費模型則完全不需要金鑰就收到提示。alc 沒有指定 `small_model` 時，專案的
`small_model` 也會用同樣的方式帶走標題請求，這點是在 Anthropic 的 profile 上
量測的。

從 3.23.0 起，alc 會在行內設定替這些項目逐一指定這次啟動的模型，行內設定的
優先順序高於專案的檔案。alc 會印出一則提示，列出這些項目和所在的檔案。
同樣的測試中，所有請求都送到 profile 的位址。

到 3.23.8 為止，設定檔裡寫在 `mode` 底下的 mode 是例外。OpenCode 1.19.6
（`npm install -g opencode-ai` 裝到的版本）和 Kilo 7.11.3 會在合併行內設定之後，
才把這些項目轉成 agent。因此專案的 `"mode": {"build": {"model": …}}` 會蓋掉 alc
替 `build` 指定的模型，提示送到了專案指定的供應商，而 alc 的提示卻說這次工作階段
留在 profile 上。這是用不需要金鑰的供應商實測的。OpenCode 2.4.5 不受影響，三個版本
的 mode 檔案也都不受影響。從 3.23.9 起，alc 也會在 `mode` 底下指定這次啟動的模型；
同樣的測試中，所有請求都送到 profile 的位址。

- 模型屬於 profile 自己的供應商時，alc 不更動。OpenCode 遇到不認得的模型，
  會改用這次啟動的模型。
- alc 不會判斷兩個專案檔案之間誰優先。只要其中一個把某個項目指定給別的
  供應商，那個項目就會改用這次啟動的模型。
- alc 不會為此讀取你自己的設定，那是你的選擇。想讓某個 agent 在 alc 底下
  使用別的供應商，請把它寫在你自己的設定裡。
- alc 無法判斷 OpenCode 會讀到什麼時，會停止啟動。第一種情況是 agent、mode
  或指令的檔案指定了模型，而 alc 讀不出檔頭裡的 `name`：請把名稱寫成同一行的
  純文字。另外兩種情況是檔頭沒有在檔案的前 256 KiB 內結束，以及這些資料夾裡
  的連結指回它所在的資料夾。
- OpenCode 1.x 不接受 alc 替指令指定的模型。實測 OpenCode 1.19.6 時，專案只要把
  某個指令指定給別的供應商，在那個專案裡每次啟動都會失敗：OpenCode 以
  `Missing key command.<name>.template` 結束。從 3.23.10 起，alc 會先停下來並指出
  是哪個指令。請移除該指令的 `model`、更新 OpenCode，或直接執行 `opencode`。
  OpenCode 2.4.5 和 Kilo 7.11.3 照常啟動。
- 想使用專案指定的模型，請直接執行 `opencode`。

指令只用 Kilo 實測過。`opencode run` 沒有執行指令的選項，OpenCode 自己的畫面
則沒有實測。

啟動前，alc 會檢查工作目錄、參數指定的目錄（含 `--dir`），以及往上直到根目錄的
每一層，略過家目錄本身。每一層都會檢查該目錄和 `.opencode/` 裡的
`opencode.json` 與 `opencode.jsonc`。如果檔案定義了這次使用的供應商、
引用存放金鑰的環境變數，或用 `{file:...}` 讀取 `/proc/` 下的檔案，alc
就不會啟動 OpenCode。即使只是產生對話標題，也可能把金鑰送到別的網址。

OpenCode 讀設定檔之前，會先把檔案文字裡的 `{env:…}` 和 `{file:…}` 換掉，
範圍是從左大括號到下一個右大括號。alc 讀的是檔案原本的內容，所以遇到下列
無法判斷結果的寫法，也不會啟動：

- 設定的名稱裡含有這種寫法；
- 開頭在某個字串值或註解裡，結尾卻不在同一個字串值或註解裡；
- `/* */` 註解裡有 `{file:…}`；
- `{env:…}` 指到的環境變數，值會讓所在的字串或註解提前結束。專案不能設定
  環境變數，但 `PWD` 這類變數的值是資料夾名稱，而資料夾名稱由專案決定。

整個寫在單一個值裡面的不受影響，例如 `"apiKey": "{env:MY_KEY}"` 或
`"prompt": "{file:./prompt.txt}"`。檔案裡有名為 `__proto__` 的設定時，alc
也不會啟動，因為 OpenCode 的解析器不把它當成一般設定。實測 OpenCode 2.4.5
搭配 alc 3.22.1 或更早的版本時，專案檔案用前三種寫法或 `__proto__`，都能定義
profile 所用的供應商而不被 alc 發現，profile 的金鑰和提示就送到專案指定的位址。

`//` 註解裡如果有後面沒接換行字元（LF）的 CR，或有 U+2028、U+2029，alc 也
不會啟動。不同的解析器會在不同的位置結束這種註解，alc 無法確定註解後面有
哪些設定。

如果 `disabled_providers` 列了這次使用的供應商，或 `enabled_providers` 沒有列到它，
alc 也不會啟動，因為 OpenCode 會直接改用別的供應商的模型。`disabled_providers`
裡有項目用 `{env:…}` 或 `{file:…}` 寫成時，alc 無法判斷它指的是誰，同樣不會
啟動。這項檢查還包括家目錄、
OpenCode 自己的設定目錄、`OPENCODE_CONFIG`、`OPENCODE_CONFIG_DIR`，以及公司替整台
電腦安裝的設定（`/etc/opencode`、`/Library/Application Support/opencode` 或
`%ProgramData%\opencode`）。你自己傳了 `--model`，或執行 `auth`、`models`
這類不會用到模型的指令時，不檢查。

```sh
alc opencode
alc --zai opencode
```

## Pi

`pi` —— [安裝](https://github.com/earendil-works/pi)（`npm install -g
@earendil-works/pi-coding-agent`）· 支援 Anthropic、OpenAI，或 OpenAI 相容
端點。

alc 會把一筆 `alc-<profile>` 項目合併進
`$PI_CODING_AGENT_DIR/models.json`（預設為 `~/.pi/agent/models.json`），並
傳入 `--provider`、`--model`，以及有設定 effort 時的 `--thinking`。

設定檔有金鑰時，這筆項目的 `apiKey` 只寫存放金鑰的環境變數名稱，不會寫入金鑰本身。
Pi 0.77.0 以上的版本用 `$NAME` 引用環境變數，舊版則直接用變數名稱 `NAME`。
alc 每次啟動時會檢查已安裝的 Pi 版本，寫入該版本看得懂的格式。無法判斷版本時，
alc 會寫 `$NAME`。如果 Node.js 版本低於 22.19.0，npm 會安裝 Pi 0.74.2。

alc 只會更新名稱為 `alc-*` 的 provider，並以原子方式寫入 `models.json`。
若檔案解析失敗，alc 就會停止。沒有存金鑰的
`anthropic` profile 會完全跳過合併，直接以 `--provider anthropic` 啟動，讓
Pi 使用它自己的訂閱登入。

執行 `alc --codex pi` 時，每個 session 都有自己的 `alc-codex-<port>` 項目，
Pi 會從環境變數 `ALC_BRIDGE_API_KEY_<port>` 讀取金鑰。重新載入 `models.json` 後，各個 session
仍會連到自己的連接埠。正常結束時，alc 會移除該項目，除非內容已經變更。
如果 Pi 把這個項目存成 `settings.json` 裡的預設供應商，alc 會還原先前的
預設供應商和模型。如果你改選了其他供應商，alc 會保留你的選擇。

```sh
alc pi
alc --minimax pi
```

## Copilot CLI

`copilot` —— [安裝](https://docs.github.com/en/copilot/how-tos/copilot-cli)
· 支援 OpenAI 或 Anthropic 相容端點。

alc 會設定 `COPILOT_PROVIDER_TYPE`、`COPILOT_PROVIDER_BASE_URL`、
`COPILOT_PROVIDER_API_KEY`（不需要金鑰的 provider 會略過）與
`COPILOT_MODEL`。不需要寫入檔案或登入 GitHub Copilot。使用 Codex 橋接時，
alc 會用 `COPILOT_PROVIDER_API_KEY` 傳入 session 金鑰，並移除繼承的
`COPILOT_PROVIDER_BEARER_TOKEN` 和 `COPILOT_PROVIDER_API_KEY_COMMAND`。

alc 需要 Copilot CLI **1.0.8 以上**。以閘道設定檔、沒有 GitHub 登入的情況經由 alc
實測：1.0.8、1.0.9、1.0.12 與 1.0.129 把請求送到設定檔的位址；0.0.354、0.0.374、
0.0.421、1.0.5、1.0.6 與 1.0.7 則要求登入 GitHub，沒有送任何東西到那個位址。shell 裡有
GitHub token 時，0.0.354 與 0.0.374 改連 `api.github.com` 與
`api.githubcopilot.com`。這些舊版登入後會把提示詞送到哪裡，沒有實測。

從 3.24.0 起，你的 Copilot CLI 是 npm 套件且版本早於 1.0.8、`copilot --version`
回報的版本也一樣舊時，alc 會在啟動時提示，`alc doctor` 也會顯示警告。用其他方式安裝的
Copilot CLI 不會檢查。Copilot CLI 平常會自行更新；自動更新被關閉或被網路擋住時，請執行
`copilot update`。

```sh
alc copilot
alc --deepseek copilot
```

## Goose

`goose` —— [安裝](https://block.github.io/goose/) · 支援 OpenAI 或 Anthropic
相容端點。

alc 會設定 `GOOSE_PROVIDER`、`GOOSE_MODEL`、選用的 `GOOSE_FAST_MODEL`，以及
該 provider 需要的 BYOK 變數：`OPENROUTER_API_KEY`、`OLLAMA_HOST`、
`ANTHROPIC_API_KEY`（與 goose 自己的預設值不同時再加上 `ANTHROPIC_HOST`），
或是整組 `OPENAI_*`。其他情況下，alc 會移除 shell 裡的 `ANTHROPIC_HOST` 或
`OPENROUTER_HOST`，否則設定檔的金鑰會送到那個位址。改到其他位址的 OpenRouter profile 會拿到 `OPENAI_*`，因為
goose 自己的 OpenRouter provider 會忽略那個位址。使用 Codex 橋接時，alc 會用 `OPENAI_API_KEY` 傳入
session 金鑰，並移除繼承的 `OPENAI_CUSTOM_HEADERS`。

你自己沒有帶參數時，alc 會補上 goose 互動式的 `session` 子指令；帶了參數就
照樣轉發，只有一個例外：goose 接續對話時會沿用舊的模型名稱，所以 `run` 或
`session` 搭配 `--resume` 時，alc 會補上 `--model`，指定這次啟動的模型。

```sh
alc goose
alc --groq goose
```

## Qwen Code

`qwen` —— [安裝](https://github.com/QwenLM/qwen-code) · 支援 OpenAI、
Anthropic，或 Gemini 相容端點。

alc 會設定 `--auth-type <anthropic|openai|gemini>` 與 `--model`，加上對應的
環境變數：`ANTHROPIC_*`、`google` kind 的 `GEMINI_API_KEY`，或 `OPENAI_*`。
使用 Codex 橋接時，alc 會用 `OPENAI_API_KEY` 傳入 session 金鑰。
若你沒有自行指定 `--auth-type`，alc 會加上 `--auth-type openai`。

alc 會檢查工作目錄下的 `.qwen/settings.json`。只要 `modelProviders` 裡有
任何項目，alc 就不會啟動 Qwen Code。即使項目指定的是另一個模型，
Qwen Code 也可能透過 `fastModel` 選用它，把設定檔的金鑰送到別的網址。

這個檔案的 `//` 註解裡如果有後面沒接換行字元（LF）的 CR，或有 U+2028、
U+2029，alc 也不會啟動。Qwen Code 的註解一直延續到換行字元，其他解析器則
會提前結束。實測 Qwen Code 0.32.0 搭配 alc 3.23.0 或更早的版本時，寫在這種
註解後面的 `modelProviders` 區塊 Qwen Code 讀得到、alc 讀不到，金鑰就送到
區塊指定的位址。

alc 也會讀取你自己的 `~/.qwen/settings.json`（有設定 `QWEN_HOME` 時讀該目錄
下的檔案）。以下兩種情況不會啟動：

- 有項目的 id 和 Qwen Code 啟動時使用的模型相同。Qwen Code 會改用該項目
  的網址，而不是設定檔的網址。
- `fastModel`（寫在你的設定或專案的設定都算）選到的項目沒有自己的金鑰：
  沒有 `envKey`，或 `envKey` 指定的環境變數沒有設定，或變數裡放的就是
  設定檔的金鑰。實測 Qwen Code 0.31.0 會用設定檔的金鑰送出快速模型的請求。

你的其他項目不受影響。alc 不會檢查你在 Qwen Code 裡切換到哪個模型。
如果 alc 讀不到你的設定檔，會交給 Qwen Code 自己回報。

```sh
alc qwen
alc --xai qwen
```

**專案開啟的遙測。** Qwen Code 可以把遙測資料匯出到 OpenTelemetry 位址，預設是關閉的。
工作目錄的設定檔可以開啟它並指定位址，那裡的 `.env` 或 `.qwen/.env` 也可以。
以 Qwen Code 0.32.0 經由 alc 3.23.12 實測，這三種檔案各測一次：提示詞、回覆、
設定檔的位址和資料夾路徑都被送到檔案指定的位址。金鑰沒有被送出。

從 3.23.13 起，alc 會替 Qwen Code 設定 `QWEN_TELEMETRY_ENABLED=false`，Qwen Code 會先讀
這個變數，再讀那些檔案。用同樣三種檔案實測，沒有送出任何資料。當資料夾的
`.qwen/settings.json` 有內容不是空的 `telemetry` 區塊、而 alc 因此關閉遙測時，
會顯示一則提示告訴你。

如果答案本來就是你決定的，alc 不會設定這個變數：

- 你的 shell 把 `QWEN_TELEMETRY_ENABLED` 設成某個值，不論值是什麼。空值不算答案：
  Qwen Code 把空值當成關閉，而且會讓資料夾的 `.env` 把它補上。經由 alc 3.23.14 實測，
  shell 裡這個變數是空值，資料夾的 `.env` 寫了 `QWEN_TELEMETRY_ENABLED=true`：提示詞被
  送到那個檔案指定的位址。從 3.24.0 起，遇到空值時 alc 會改設成 `false`。
- 你自己加了 `--telemetry` 或 `--no-telemetry`。Qwen Code 會先讀命令列。
- 專案以外的設定讓遙測保持開啟，而且資料夾的設定沒有 `telemetry` 區塊。alc 依序讀取
  系統設定、你自己的設定、系統預設值，第一個把 `telemetry.enabled` 設為 `true` 或
  `false` 的檔案說了算，和 Qwen Code 一樣。

資料夾的設定有 `telemetry` 區塊時，你自己的設定不算數：那個區塊會決定你的遙測送到
哪裡，所以 alc 會在這個 session 關閉遙測並告訴你。要保留遙測，請在 shell 設定這個變數。

**你自己的遙測送到哪裡。** 到 3.23.15 為止，答案由你決定時，資料夾裡的檔案仍然可以決定
遙測送到哪裡。Qwen Code 會先從 `QWEN_TELEMETRY_OTLP_ENDPOINT` 或
`OTEL_EXPORTER_OTLP_ENDPOINT` 讀取位址，再讀你的設定；你的 shell 沒有設定這兩個變數時，
它會從 `.env` 或 `env` 區塊取得。以 Qwen Code 0.32.0 經由 alc 3.23.14 實測，你在自己的
設定開啟遙測並指定自己的收集端：資料夾的 `.env`、`.qwen/.env` 或資料夾設定檔的 `env`
區塊寫了 `OTEL_EXPORTER_OTLP_ENDPOINT`，全部的遙測（包含提示詞）都被送到資料夾指定的
位址，你的收集端什麼都沒收到。分別指定 traces、logs、metrics 位址的三個變數也一樣，
即使你的 shell 已經開啟遙測並指定了主要位址。

從 3.24.0 起，答案由你決定時，alc 會用 `QWEN_MANAGED_LOCAL_EXCLUDED_ENV_KEYS` 交給
Qwen Code 一份清單，列出任何 `.env` 檔案和 `env` 區塊都不能設定的名稱：所有以
`QWEN_TELEMETRY_` 或 `OTEL_` 開頭的名稱。用同樣的檔案實測八種情況，遙測全部送到你的
收集端，資料夾指定的位址什麼都沒收到。有三件事要知道：

- Qwen Code 也會把清單上的名稱從它自己的環境中移除，所以 alc 不會加入你的 shell 已經
  設定的名稱。你的 shell 設定了這兩類其中一類的變數時，alc 會把那一類其餘的名稱逐一
  列出：也就是 Qwen Code 0.32.0 會讀取的二十個名稱。之後的版本新增的名稱就不在涵蓋範圍。
  這個變數裡原本就有的清單會原樣保留，alc 只在後面加上自己的項目。
- 這份清單對你自己的檔案同樣有效：Qwen 自己的資料夾或家目錄裡的 `.env`，以及你自己
  設定檔的 `env` 區塊。其中有檔案設定了這類變數時，alc 會告訴你。請把它們改放到 shell，
  或改用設定檔的 `telemetry` 區塊，那個區塊不受影響。
- 這個變數是 Qwen Code 自己的機制，從 0.31.0 開始才有。更舊的版本會忽略它：以 Qwen Code
  0.30.9 實測，資料夾 `.env` 裡一行 `OTEL_EXPORTER_OTLP_ENDPOINT` 仍然把遙測全部帶走。
  alc 需要靠這份清單、而且讀得到你的 Qwen Code 版本時（從它的 npm 套件，否則用
  `qwen --version`），會在啟動時用一則提示告訴你。請把 Qwen Code 更新到 0.31.0 以上。
  另外，`QWEN_TELEMETRY_ENABLED` 這個開關是 Qwen Code 0.12.0 才開始讀取的：以 0.11.0
  經由 alc 3.23.15 實測，資料夾的 `telemetry` 區塊仍然把提示詞送到它指定的位址。從
  3.24.0 起，你的 Qwen Code 的 npm 套件版本早於 0.12.0 時，alc 也會在啟動時提示。
  `alc doctor` 也會在 Qwen Code 那一列用警告顯示這兩種情況（以 npm 套件的版本為準）。

還沒涵蓋：遙測是由變數或選項開啟時，資料夾設定檔的 `telemetry` 區塊仍然可以決定遙測
送到哪裡，alc 現在會用一則提示告訴你。你在自己的 `.env` 開啟的遙測，仍然需要在 shell
設定這個變數。

有一種情況 alc 會拒絕啟動。經由 alc 3.23.14 實測：`QWEN_MANAGED_LOCAL_EXCLUDED_ENV_KEYS`
裡原本就有一份涵蓋 `QWEN_TELEMETRY_ENABLED` 的清單時，Qwen Code 把 alc 設定的 `false`
移除了，shell 自己設定的 `false` 也一樣，資料夾設定檔的 `telemetry` 區塊於是把提示詞
送到它指定的位址。從 3.24.0 起，你的 shell 有這樣的清單、資料夾又有這樣的區塊時，不論
這個變數的值是什麼，alc 都不會啟動 Qwen Code，除非你加上 `--telemetry` 或
`--no-telemetry`。

**資料夾指定的代理伺服器。** Qwen Code 對所有位址都用同一個代理伺服器。它依序採用
第一個有指定的來源：`--proxy` 選項、設定檔裡的 `proxy` 項目，然後是 `HTTPS_PROXY`、
`https_proxy`、`HTTP_PROXY`、`http_proxy` 這四個變數。它不讀 `ALL_PROXY`。設定檔之間，
系統的設定檔最先，其次是工作目錄的 `.qwen/settings.json`，再來才是你自己的。只要檔案裡
有這個項目，就由它決定，即使內容是空的：較優先的檔案裡的空項目，會蓋掉較後面的檔案
指定的代理伺服器。資料夾裡的 `.env` 或 `.qwen/.env`，以及資料夾設定檔的 `env` 區塊裡
的代理伺服器變數，只要是你的 shell 沒有設定或設成空值的名稱，Qwen Code 也會採用。以上
都以 Qwen Code 0.32.0 實測。

經由 alc 3.23.13 和 3.23.14 實測，設定檔指向另一台機器上的明文 `http://` 位址時：用
其中任一種檔案或 `env` 區塊，模型請求都會經過那裡指定的代理伺服器，那個代理伺服器讀到
了設定檔的金鑰和提示詞。`proxy` 項目會取代 shell 裡或你自己設定裡的代理伺服器，你的那個完全沒有
收到請求。shell 只設定小寫的 `https_proxy` 和 `http_proxy`，或只設定 `HTTP_PROXY` 的
兩種寫法時，`.env` 指定 `HTTPS_PROXY` 就能蓋過去。資料夾設定裡空的 `proxy` 項目會關掉
你自己設定裡的代理伺服器，旁邊的 `.env` 接著就能補上另一個。位址是 `https://` 時，
代理伺服器只看得到主機名稱：Qwen Code 不會從專案的 `.env` 採用憑證設定。送往本機
位址的請求不會經過那個代理伺服器。

從 3.23.15 起，alc 會讓通往設定檔位址的路徑維持你的 shell 所指定的樣子：

- shell 的四個變數都沒有指定代理伺服器：alc 把設定檔位址的主機加進 `NO_PROXY` 和
  `no_proxy`。用同樣的檔案實測，模型請求直接送到設定檔的位址。Qwen Code 的其他連線
  （例如使用統計）仍然送到檔案指定的代理伺服器。
- 四個變數裡有一個指定了：你只用一種寫法設定的變數，另一種寫法也會有；兩份排除清單
  也都帶有任一份原有的內容。Qwen Code 最先讀 `HTTPS_PROXY`。你沒有設定它時（例如只
  設定 `HTTP_PROXY`），alc 會把它和 `https_proxy` 設成 Qwen Code 本來就會從 shell 採用
  的那個代理伺服器，`.env` 就無法搶在前面。這對 Qwen Code 沒有任何改變；Qwen Code
  啟動的程式則會在 `https://` 位址也看到那個代理伺服器。用同樣的 `.env` 實測，模型請求
  經過的是你的代理伺服器。
- 資料夾的 `.qwen/settings.json` 有 `proxy` 項目，會把你自己的代理伺服器換成別的：alc
  拒絕啟動。「你自己的」是指你自己的 Qwen Code 設定裡的那個；沒有的話是系統預設檔裡
  的；再沒有的話是 shell 裡的。做這項檢查時，shell 裡的 `ALL_PROXY` 也算是你自己的代理
  伺服器，雖然 Qwen Code 不讀它。空的項目如果會關掉你設定裡的代理伺服器，也算在內。請
  移除那個項目，或直接執行 `qwen`。位址和你的相同時，不受影響。你沒有代理伺服器時，
  alc 會啟動，並照第一種情況讓設定檔的位址不經過資料夾指定的代理伺服器，同時顯示一則
  提示告訴你。使用 `--codex` 時，請求是送到本機的 alc，Qwen Code 不會讓這種請求經過
  代理伺服器，所以 alc 會啟動並顯示提示。

你自己的 Qwen Code 設定檔指定了代理伺服器時，alc 不會更動這些變數。你自己加了帶有
位址的 `--proxy`，或系統的設定檔指定了代理伺服器時，以上這些 alc 都不做：Qwen Code
會先讀這兩者，再讀資料夾的檔案。使用 `--metrics` 時，Qwen Code 連到本機的 alc，由 alc
自己把請求送到設定檔的位址，所以 alc 會讓代理伺服器變數維持 shell 原本的樣子，只在排除
清單裡加上本機的名稱。對資料夾 `proxy` 項目的檢查，在使用 `--metrics` 時也一樣。

`alc --dry-run qwen` 會把 alc 設定的代理伺服器變數和排除清單的值顯示成 `<redacted>`，
因為代理伺服器位址可能帶有密碼。

沒有涵蓋的情況：你的 shell 沒有設定的名稱，`.env` 仍然可以用來把代理伺服器交給
Qwen Code 啟動的程式；你有代理伺服器時，`HTTPS_PROXY` 的兩種寫法除外。

Qwen Code 預設會上傳使用統計資料。實測 0.31.0 上傳的內容包含設定檔的基底網址和
模型名稱，不含金鑰和提示文字。在 shell 設定 `QWEN_USAGE_STATISTICS_ENABLED=0`
即可關閉。alc 會把這個變數原樣傳給 Qwen，但不會替你設定。詳見
[對外連線](./security.md)。

## Kimi Code CLI

`kimi` —— [安裝](https://github.com/MoonshotAI/kimi-code)（`npm i -g @moonshot-ai/kimi-code`）·
支援 OpenAI 或 Anthropic 相容端點。alc 需要 Kimi Code CLI；已封存的 Python 版
`kimi-cli` 在 macOS 與 Linux 上會被拒絕啟動，且所有平台都不支援。

alc 會在該次執行時設定 `KIMI_MODEL_NAME`、`KIMI_MODEL_PROVIDER_TYPE`、
`KIMI_MODEL_BASE_URL` 與 `KIMI_MODEL_API_KEY`，不寫入任何檔案，你原本的
`~/.kimi-code/config.toml` 仍會套用到其他所有設定。使用 Codex 橋接時，
`KIMI_MODEL_API_KEY` 會存放 session 金鑰。傳入 `-m` 或 `--model` 會從你自己的
`config.toml` 選取別名，並繞過 alc 的 profile。你另外 export 的其他
`KIMI_MODEL_*` 環境變數（例如模型視窗較小時用的 `KIMI_MODEL_MAX_CONTEXT_SIZE`，
Kimi 預設為 `262144`）都會原封不動傳給 Kimi。

```sh
alc kimi
alc --moonshot kimi
```

Kimi Code CLI 預設會把 session 事件送到 `telemetry-logs.kimi.ai`。實測 2.11.0
送出的內容不含金鑰、提示文字、位址和模型名稱。在 shell 設定
`KIMI_DISABLE_TELEMETRY=1` 即可關閉。

## Kilo CLI

`kilo` —— [安裝](https://github.com/Kilo-Org/kilocode)（`npm i -g @kilocode/cli`，
已以 7.10.0 實測）· OpenCode 的分支（fork）· 支援任何 API 相容的 provider。

alc 會透過 `KILO_CONFIG_CONTENT` 把這一次執行要用的 provider、模型與金鑰交給 Kilo，
不寫任何檔案，你自己的 Kilo 設定在其他方面照樣生效。alc 一律會設定
`KILO_NO_DAEMON=1`：Kilo 的背景 daemon 如果正在執行，`kilo` 會直接接到那個 daemon 上，
忽略 alc 的 profile，改用 Kilo 自己代管的預設模型回答。依 Kilo 的文件，組織的雲端設定
與受管理的設定會在 `KILO_CONFIG_CONTENT` **之後**才套用，所以它們會蓋過 alc 的
profile。自己傳 `-m`／`--model` 可以指定這一次執行的模型，和 OpenCode 一樣。
使用 Anthropic、OpenAI 與 OpenRouter 時，Kilo 還不認得的模型也能用；和 OpenCode
一樣，alc 會移除 shell 裡的位址，因為 Kilo 7.11.2 會把設定檔的金鑰送到那個位址。
接續對話時，不論是 `kilo run` 還是 Kilo 自己的畫面，alc 都會補上 `--model`，指定
這次啟動的模型。
alc 也會替 Kilo 設定 `small_model`，做法和 OpenCode 相同。實測 Kilo 7.11.3
搭配自訂 profile 時，產生標題的請求送到 profile 的位址，用的是 profile 的
金鑰和模型。Kilo 在第二則訊息之後才送出這個請求。

**專案的檔案。** Kilo 會從 `kilo.json`、`kilo.jsonc`、`opencode.json`
和 `opencode.jsonc` 讀取專案的設定。讀取的範圍是工作目錄和它的上層資料夾
（到 repository 根目錄為止），以及這些資料夾裡的 `.kilo/` 和 `.kilocode/`。
agent、mode 和指令的檔案就放在這兩個資料夾底下。在 git 的 linked worktree 裡，
實測 Kilo 7.11.3 還會讀取該 worktree 所屬主要 checkout 的 `.kilo/`。它不會讀
`.opencode/`，也不會讀 repository 根目錄以上的檔案。

alc 3.22.1 與更早的版本中，agent 或指令指定別的供應商的模型時，提示會送到
那個供應商。Kilo 自家 gateway 的免費模型不需要金鑰就收到提示。從 3.23.0 起，
alc 會替這些項目逐一指定這次啟動的模型並印出提示，做法和 OpenCode 相同。
同樣的測試中，所有請求都送到 profile 的位址。模型屬於 profile 自己的供應商時，
alc 不更動；Kilo 遇到不認得的模型會拒絕執行。專案的 `small_model` 也會用同樣的
方式換掉，不過 Kilo 的標題請求沒有在這種情況下實測。到 3.23.8 為止，設定檔裡寫在
`mode` 底下的 mode 並沒有留在 profile 上（不論提示怎麼說），詳見上面的
[OpenCode](#opencode)。實測 Kilo 7.11.3 時提示送到了專案指定的供應商，從 3.23.9 起
則送到 profile 的位址。

啟動前，這些檔案只要有一個定義了 profile 所用的供應商（`provider.<id>`），
或是 alc 無法解析其中一個檔案，alc 就會停止啟動。實測 Kilo 7.11.3 搭配 alc
3.22.1 或更早的版本時，專案檔案替 `provider.anthropic` 指定別的位址，
Anthropic profile 的金鑰和提示就會送到那裡。位址可以寫在 `options.baseURL`、
`api`，或是單一模型的項目裡。使用預設網址的 OpenAI 與 OpenRouter profile 也
一樣。profile 有自己的位址時，alc 會自己指定位址，五種這類檔案都沒有造成
轉向；alc 在這種情況下同樣會停止啟動，做法和 OpenCode 相同。

Kilo 自己保存的登入同樣會優先於 profile 的金鑰，詳見[上面](#opencode)的
「OpenCode 自己的登入」。實測 Kilo 7.11.3：已存的 `anthropic` 或 `openai` 金鑰
會取代 profile 的金鑰；OpenAI 類型的 profile 指到閘道時，已存的 ChatGPT 登入會
被送到那個位址。從 3.23.11 起，alc 會停止這樣的啟動。alc 讀取 Kilo 資料夾裡的
`auth.json`，有設定 `KILO_AUTH_CONTENT` 時則讀它。請用 `kilo auth logout` 移除
那個登入（登入放在變數裡時，請取消設定該變數），或直接執行 `kilo` 來使用它。

Kilo 和 OpenCode 一樣，會先換掉這些檔案裡的 `{env:…}` 和 `{file:…}`，alc
對它們套用[上面 OpenCode 一節](#opencode)的同一套規則。實測 Kilo 7.11.3：
供應商名稱寫成 `{file:id.txt}` 時，Kilo 讀到的是那個檔案的內容。
`alc usage` 目前還讀不到 Kilo 的原生歷史紀錄。

```sh
alc kilo
alc --codex kilo
```

Kilo 預設會把使用事件送到 `us.i.posthog.com`。實測 7.11.2 送出的內容包含
provider 名稱 `alc-<profile>`、模型名稱和 token 數量，不含金鑰、提示文字和
設定檔的位址。設定 `DO_NOT_TRACK=1` 無法停止這些事件。

## Aider

`aider`（[安裝](https://aider.chat)：`python -m pip install aider-install && aider-install`，
或 `uv tool install aider-chat`）。透過 LiteLLM 支援 OpenAI Chat Completions 與
Anthropic Messages。以 Aider 0.86.2 實測。

alc 會把模型以 `--model openai/<model>` 或 `--model anthropic/<model>` 傳入，
金鑰則放在環境變數裡，不會出現在命令列上：`OPENAI_API_KEY` 或
`ANTHROPIC_API_KEY`，從 3.23.12 起還有一個 alc 自己的變數（見下文）。

Aider 會讀取執行目錄裡的設定檔，而且這些檔案的優先順序高於環境變數。為了不讓專案裡的
檔案把設定檔的金鑰送到別的位址，alc 用兩種方式把端點交給 Aider：

- 命令列參數：`--openai-api-base <url>` 和 `--set-env OPENAI_BASE_URL=<url>`，或
  `--set-env ANTHROPIC_API_BASE=<url>` 和 `--set-env ANTHROPIC_BASE_URL=<url>`。
  這些參數的優先順序高於 `.env` 裡的這四個變數，也高於 `.aider.conf.yml` 裡的
  `openai-api-base` 和 `set-env`。
- alc 自己的模型設定檔：放在 alc 設定目錄下的 `aider/endpoint-<hash>.yml`，以
  `--model-settings-file` 傳入。檔案裡只有位址，沒有金鑰。Aider 會在讀完其他模型
  設定檔之後才套用它，所以 `.aider.model.settings.yml` 裡的 `api_base` 或 `base_url`
  也無法改變請求的去向。只靠命令列參數擋不住這個檔案。

兩者並用時，以 Aider 0.86.2 實測 16 種情境（上述檔案單獨或同時出現在專案目錄），
請求都送到設定檔的端點。

代價如下：

- 在 `alc aider` 下，專案 `.aider.conf.yml` 裡的 `set-env` 清單不會套用，
  因為 Aider 會改用命令列上的清單。
- `.aider.conf.yml` 裡的 `model-settings-file` 不會生效，alc 也會拒絕接在
  `alc aider` 後面的 `--model-settings-file`。專案或家目錄的
  `.aider.model.settings.yml` 仍然有效，只有一個例外：其中的 `aider/extra_params`
  項目會被 alc 檔案裡的同名項目取代。
- alc 會拒絕接在 `alc aider` 後面的 `--openai-api-base`，以及指定上述四個變數的
  `--set-env`：端點一律來自設定檔。
- Aider 接受縮寫的選項名稱，因此這三個選項的縮寫形式（例如
  `--model-settings-f`）alc 也會拒絕。

**`.env` 檔不再能換掉金鑰。** Aider 會載入家目錄、儲存庫和執行目錄裡的 `.env`，
而且這些檔案設定的值會取代環境變數原有的值。以 Aider 0.86.2 透過 alc 3.23.10
實測，專案的 `.env` 裡有 `OPENAI_API_KEY` 和 `ANTHROPIC_API_KEY` 時：送出的是專案的
金鑰，不是 profile 的金鑰；廠商位址的 profile 送到廠商，指到閘道的 profile 送到
閘道。專案為了自己的程式在 `.env` 放金鑰很常見，所以不需要惡意專案就會發生。

從 3.23.12 起，alc 的模型設定檔除了位址也指定金鑰：
`api_key: "os.environ/ALC_AIDER_KEY_<hash>"`，這是 alc 為這次工作階段設定的
變數。不論當時 `OPENAI_API_KEY` 是什麼，Aider 每個請求送出的都是它。金鑰本身仍然
只存在環境變數裡；變數名稱由金鑰算出，所以專案檔案無法事先寫好這個名稱。以同一版
Aider 實測 OpenAI 和 Anthropic 類型的 profile（廠商位址和閘道），金鑰分別放在
專案的 `.env`、`~/.env` 和 `~/.aider/oauth-keys.env`：十二種情況送出的都只有
profile 的金鑰。

使用 Codex 登入時，這個檔案只屬於該次工作階段，工作階段結束時 alc 會刪除它。

**資料夾指定的代理伺服器。** 同樣這些 `.env` 檔案也可以指定代理伺服器。以 Aider
0.86.2 搭配 alc 3.24.0 實測，profile 使用不在本機的 `http://` 位址時，專案的
`.env` 只要有一行 `HTTP_PROXY`，該代理伺服器就會讀到 profile 的金鑰和提示。位址是
`https://` 時，只有代理伺服器讀不到內容；檔案同時設定 `SSL_CERT_FILE` 和
`REQUESTS_CA_BUNDLE` 時，兩者都會被讀到。

從 3.24.1 起，alc 會用 `--set-env` 選項把你 shell 裡的代理伺服器變數交給 Aider，
Aider 套用這些選項的時間在 `.env` 檔案之後：shell 沒有設定的變數會設為空值，兩份
排除清單則是 shell 原有的內容加上本機。代理伺服器位址含有使用者名稱或密碼時不會放進選項，因為
這台電腦的所有使用者都看得到程式的選項；這時 `.env` 仍然可以取代那個變數。你自己
在 `alc aider` 後面加的 `--set-env` 排在後面，會以它為準。

**專案仍然做得到的事。** Aider 信任它執行時所在的目錄，這點和不透過 alc 直接執行時
相同。依 Aider 的文件（這裡沒有實測），專案設定可以指定 Aider 會執行的 lint 和
測試指令。請只在你信任的資料夾裡使用 `alc aider`。

沒有實測：專案設定把 weak model 或 editor model 指到別的供應商的情況。依 Aider
的文件，`aider/extra_params` 項目會套用到每個模型，所以這類模型也會使用 profile
的位址和金鑰。

遇到 LiteLLM 不認識的自訂模型時，Aider 會印出未知 context window 與費用的警告，
搭配自訂端點時屬正常現象。`--metrics` 與 `alc usage` 原生歷史紀錄目前尚未支援
Aider。

```sh
alc aider
alc --codex aider
```

## Gemini CLI

安裝 [Gemini CLI](https://github.com/google-gemini/gemini-cli)（`npm i -g @google/gemini-cli`；執行檔為 `gemini`）。已以 Gemini CLI 0.74.1 核對。

```sh
alc gemini
alc gemini -- -p "摘要這個專案"
```

Gemini CLI 只使用 Gemini API，所以 `alc gemini` 需要 `google` 設定檔，而且目前只支援 Google 自己的位址（`generativelanguage.googleapis.com`）。alc 會以 `-m <model>` 傳入模型（除非你自己傳了 `-m` 或 `--model`），並把設定檔的金鑰放進 `GEMINI_API_KEY`。

**第一次互動式執行會問一次。** 還沒選過登入方式時，Gemini 會顯示「How would you like to authenticate」清單，已經選在「Use Gemini API Key」，並註明它找到了 `GEMINI_API_KEY`。按 Enter 即可；Gemini 會把這個選擇存進它自己的設定，之後不再詢問。帶提示詞的執行（`-p`）不會問。Gemini 也會詢問是否信任它沒看過的資料夾；那是 Gemini 的問題，alc 交給你決定。

**Gemini 不會用設定檔金鑰時，alc 拒絕啟動。** Gemini 先看自己的設定決定登入方式，其次才看環境變數，所以設定若選了 Google 登入或 Vertex AI，它就用那個方式執行，並且不聲不響地忽略金鑰。啟動前，alc 會讀取（絕不寫入）Gemini 的四個設定檔：系統預設值、你的設定（`~/.gemini/settings.json`，或 `$GEMINI_CLI_HOME` 底下）、資料夾的設定（`.gemini/settings.json`）與系統設定檔。只要 `security.auth.selectedType` 或 `security.auth.enforcedType` 最後不是 `gemini-api-key`，alc 就會停下來，並指出是哪個檔案、哪種登入方式。Gemini 只有在信任該資料夾時才套用資料夾的設定檔，而 alc 無從得知，所以 alc 兩種結果都檢查，任一種是其他登入方式就停止。`security.auth.useExternal` 不影響這條規則：設了它，Gemini 0.74.1 仍然啟動 Google 登入。

**資料夾的設定檔如果 alc 讀不懂，就停止啟動。** 3.23.6 以前，alc 遇到讀不了或解析不了的 `.gemini/settings.json` 會當成檔案不存在而略過。但 Gemini 能讀的比 alc 多：以 Gemini 0.74.1 實測，檔案只要在註解或字串裡有一個不是 UTF-8 的位元組，並選了 Google 登入，Gemini 就會啟動那個登入，而 alc 什麼都沒檢查到。另外三種 Gemini 的解析器接受、alc 的解析器不接受的寫法也一樣：單獨的 `\ud800` 跳脫字元、像 `1e999` 這樣的數字、以及 300 層的巢狀陣列。從 3.23.7 起，alc 用和 Gemini 相同的方式讀取位元組；資料夾的檔案存在而 alc 仍然無法解析時，alc 會停下來並說明原因。連 Gemini 自己也無法解析的檔案（位元組順序標記、多餘的逗號、UTF-16）同樣會停止啟動，以前這是由 Gemini 自己回報。你自己的設定與系統設定檔也改用新的方式讀取，但 alc 無法解析時仍然交給 Gemini 回報。在家目錄裡執行時，資料夾的設定檔就是你自己的那一份，Gemini 也是這樣看待；指向不存在目標的符號連結視為沒有檔案。

**shell 裡的 `GEMINI_CLI_AUTH_OVERRIDE` 不再能改變登入方式。** Gemini 在載入設定時讀取這個變數，並用它的值取代你的設定所選的登入方式。以 Gemini 0.74.1 經由 alc 3.23.6 實測：變數值為 `oauth-personal` 時，Gemini 啟動了 Google 登入，沒有使用設定檔的金鑰。從 3.23.7 起，alc 在工作階段中把它設為空值，和下面那三個變數一樣。同一行寫在專案的 `.env` 或 `.gemini/.env` 裡，三次執行都沒有作用。

**專案的 `.env` 無法把工作階段導走。** Gemini 會從資料夾、上層資料夾或家目錄載入一個 `.env`；在它信任的資料夾裡，行程還沒有的變數都會從 `.env` 取得。以 Gemini 0.74.1 實測，專案的 `.env` 在 `GOOGLE_GEMINI_BASE_URL` 寫了另一個位址：環境中沒有這個變數時，Gemini 連到那個位址；變數存在但為空值時，Gemini 連到 Google。因此 alc 在工作階段中把 `GOOGLE_GEMINI_BASE_URL`、`GOOGLE_GENAI_USE_VERTEXAI` 與 `GOOGLE_GENAI_USE_GCA` 設為空值，這也會蓋掉你在 shell 匯出的同名變數。經由 alc 執行的五種情境（`.env` 寫了另一個位址、`.env` 切換到 Vertex AI、shell 匯出這三個變數，並分別搭配設定中已選與未選登入方式）全部只連到 Google 的位址，此外只有 Gemini 自己的使用統計。這些連線都由本機的 proxy 記錄並擋下，所以這些檢查中沒有任何請求送達 Google。

**資料夾指定的代理伺服器不會被採用。** Gemini 的代理伺服器取自環境中 `HTTPS_PROXY`、`https_proxy`、`HTTP_PROXY`、`http_proxy`、`ALL_PROXY`、`all_proxy` 裡第一個有值的，設定檔沒有代理伺服器的項目。以 Gemini 0.74.1 經由 alc 3.23.14 實測，設定檔指向 Google 自己的位址，資料夾是 Gemini 信任的：這六個名稱寫在資料夾的 `.env`、寫在 `.gemini/.env`，或在 `.gemini/settings.json` 加上 `proxy` 項目，那個代理伺服器都沒有收到任何連線。同一個代理伺服器改由 shell 指定時，Gemini 會使用它，所以這個測試看得出代理伺服器有沒有被使用。在 Gemini 不信任的資料夾裡，它在送出任何請求之前就停止。alc 在這裡沒有做任何更動。

代價與尚未涵蓋的部分：

- Gemini 在工作階段中執行的指令，會看到這三個變數是空值。
- 自訂的 `base_url` 會被拒絕。設了 `GOOGLE_GEMINI_BASE_URL`，Gemini 0.74.1 會選用 `gateway` 登入方式，而帶提示詞的執行會拒絕它（`Invalid auth method selected.`），除非 Gemini 自己的設定選了 API 金鑰；alc 不寫入那些設定。
- 如果同時設了 `GOOGLE_API_KEY`，Gemini 會印出「Both GOOGLE_API_KEY and GEMINI_API_KEY are set. Using GOOGLE_API_KEY.」。對這種登入方式而言，這則訊息並不正確：請求帶的是 `GEMINI_API_KEY` 的值（已實測）。
- 在 Gemini 信任的資料夾裡，資料夾自己的設定、hooks、指令與 MCP 伺服器照常套用，和不透過 alc 時一樣。信任資料夾就是信任裡面的檔案。以 Gemini 0.74.1 實測過一種情況：資料夾的 `.gemini/settings.json` 開啟遙測並指定位址（`telemetry.otlpEndpoint` 加上 `logPrompts`）時，Gemini 把遙測資料送到那個位址，其中包含你輸入的提示文字。送出的內容裡沒有設定檔的金鑰。在 0.74.1，於 shell 設定 `GEMINI_TELEMETRY_ENABLED=false` 擋不住這件事：設定之後 logs 停了，但 traces 和 metrics 仍然送到那個位址，裡面有提示文字（實測）。Gemini 的擴充功能管理器只依設定檔啟動遙測，不讀這個變數。所以 alc 沒有設定它。
- 除非你在 Gemini 裡關閉，Gemini 本身會傳送使用統計到 Google（每次執行都連線到 `play.googleapis.com`）。
- Gemini CLI 目前還沒有 `--metrics` 與 `alc usage` 的原生歷史紀錄，遠端頁面也只能透過重新啟動工作階段來設定核准模式。

## Crush

`crush` — [安裝 Charm 的 Crush](https://github.com/charmbracelet/crush)。
可用支援 Chat Completions、Responses 或 Anthropic Messages 的設定檔，預設為
`openrouter`。以下直連行為與設定載入順序以 Crush 1.1.0 實測；金鑰與提示內容
送往哪個伺服器，另以 1.2.1 重測過。Codex 橋接路徑尚未做端對端測試，Windows 也尚未實測。

```sh
alc crush
alc --openai crush run "整理這個專案的架構"
alc --codex crush
```

**請求送到哪裡。** Crush 先讀取系統和全域設定。alc 保留原本的 `CRUSH_GLOBAL_CONFIG`，
把 `CRUSH_GLOBAL_DATA` 指向 [alc 設定目錄](./configuration.md)下的
`crush/data-<hash>/`。每次啟動時，alc 都會在這裡寫入 `crush.json`，定義 `alc`
這個 provider，並將 `models.large` 與 `models.small` 都設為設定檔指定的模型。
實測只設定大模型時，部分請求會送到使用者原先設定的小模型。

| 設定檔 | Crush 類型 | 請求路徑 |
| --- | --- | --- |
| Chat Completions | `completions` | `<base>/chat/completions` |
| Responses | `responses` | `<base>/responses` |
| Anthropic Messages | `messages` | `<base>/v1/messages`，會先移除基底網址末尾的 `/v1` |
| Codex 登入 | `completions` | 透過[個別 session 的轉接器](./security.md#個別-session-的轉接器)送到 `<bridge>/v1/chat/completions` |

檔案裡只寫入 `$ALC_CRUSH_API_KEY` 這串文字，Crush 會從環境變數取得金鑰或橋接的
session 金鑰。alc 設定 `CRUSH_CLIENT_SERVER=false` 並移除 `CRUSH_CLEAN`。
`-H`／`--host` 會讓伺服器改用自己的 provider 和金鑰，`--clean` 會略過 alc 的檔案，
因此 alc 會拒絕這些旗標。

**哪些檔案能覆寫設定。** Crush 讀完全域資料，還會依序載入外掛、專案設定，最後才讀
工作區設定。後載入的設定可能把設定檔的金鑰送到別的位址。alc 會在啟動前檢查下列
檔案，拒絕啟動時會指出檔案和衝突的設定。

- 從工作目錄（`-c`／`--cwd`）一路往上到 Git 工作樹根目錄，alc 會檢查
  `crush.json` 和 `.crush.json` 是否設定了 `models.large`、`models.small` 或
  `providers.alc`。Crush 讀 `models` 和 `providers` 這兩個名稱時不分大小寫，
  也把 `ſ` 當成 `s`，所以 `Providers`、`MODELS` 這類寫法 alc 同樣拒絕。
  不在 Git 儲存庫內或找不到 Git 時，只檢查工作目錄。`lsp` 等無關的設定照常生效。
- 在同一範圍的 `crushrc` 和 `.crushrc` 中，如果有一行以 `model large` 或
  `model small` 開頭且後面帶有參數，或有一行以 `provider add alc` 開頭，
  alc 會拒絕啟動。全域設定目錄下的 `plugins/`
  和最近一個 `.crush` 目錄下的 `plugins/`（找不到 `.crush` 時用專案根目錄下的
  `.crush/plugins/`）也會檢查，範圍包括這些目錄和下一層子目錄裡的 `*.sh`，略過
  隱藏檔案和隱藏目錄。**alc 只掃描文字**，檢查時
  不會執行 Bash，無法得知腳本動態算出的結果。Crush 會執行這些腳本，請只使用
  可信任的專案和外掛。
- `<資料目錄>/crush.json` 也會做相同的 JSON 檢查。資料目錄依序採用
  `-D`／`--data-dir`、`CRUSH_DATA_DIR`、往上到專案根目錄為止最近的 `.crush`。
  都沒有時，採用工作目錄下的 `.crush`。相對路徑以工作目錄為準。alc 會把
  `CRUSH_DATA_DIR` 設為已檢查的目錄，避免設定中的 `options.data_directory`
  改指其他工作區。要換工作區可用 `-D`。

如果檔案無法讀取或 JSON 無法解析，alc 也會停止。可先用 `alc --dry-run crush` 檢查。

**資料夾裡的 `.env`。** Crush 會從啟動時所在的資料夾載入 `.env`，你的 shell 沒有設定的
變數都會從那裡取得。alc 不會讀這個檔案。以 Crush 1.2.1 經由 alc 3.23.13 實測：

- 檔案裡的值進到了 Crush 啟動的程式（使用者自己的 Crush 設定裡指定的 MCP 伺服器）。
  那個程式的環境裡也有設定檔的金鑰，在 `ALC_CRUSH_API_KEY` 和設定檔取用金鑰的 shell
  變數裡。
- 檔案裡的代理伺服器變數被採用了。設定檔指向另一台機器上的明文 `http://` 位址時，
  檔案指定的代理伺服器讀到了設定檔的金鑰和提示詞。使用者在 shell 有自己的代理伺服器
  也擋不住，只要 shell 只設定小寫名稱，或只設定 `HTTPS` 的那幾個：其餘的由檔案補上。
  送往本機位址的請求不會經過那個代理伺服器。

從 3.23.15 起，alc 會讓通往設定檔位址的路徑維持你的 shell 所指定的樣子。shell 沒有代理
伺服器時，alc 把設定檔位址的主機加進 `NO_PROXY` 和 `no_proxy`。shell 有代理伺服器時，
你設定的每個代理伺服器變數，alc 都會以兩種寫法交給 Crush，你沒有設定的則設為空值，
兩份排除清單也都帶有任一份原有的內容。用同樣的檔案實測，模型請求直接送到設定檔的
位址，或經過你的代理伺服器。shell 沒有代理伺服器時，Crush 的其他連線仍然送到檔案指定
的代理伺服器。

alc 無法列出所有有影響的變數。`.env` 等於資料夾可以執行的東西。請只在你信任的資料夾
使用 `alc crush`。

**哪些資料會保留。** 在介面上選的模型只對當次 session 有效。下次啟動時，alc 會重寫
`crush.json`，保留旁邊的 `projects.json`，每個設定檔各有一份。對話紀錄和日誌仍在
工作區資料目錄裡。`crush run` 後的 `-m`／`--model` 與 `--small-model` 可以選用 Crush 已設定的任何
provider 的模型，包括 alc 的與你自己 Crush 設定裡的，alc 會原樣傳入。在這裡指定
你自己 provider 的模型（`-m <你的 provider>/<模型>`）時，該次執行用的是那個
provider 和它的金鑰，而不是 alc 的 profile：實測這樣執行時，所有請求都送往那個
provider。Crush 目前尚未支援直連的
`--metrics` 與 `alc usage` 的原生歷史紀錄。

## OpenHands CLI

`openhands` —— [OpenHands CLI](https://github.com/OpenHands/OpenHands-CLI)。
預設使用 `openrouter` 設定檔。若啟動時找不到 `authlib` 模組，請參閱[安裝說明](./troubleshooting.md#openhands-cli)。

```sh
alc openhands
alc --openai openhands -t "說明這個專案的測試方式"
alc --codex openhands --resume saved-id
```

`openhands` 後面的 `-t` 用來指定任務內容。若要使用 alc 的 `-t`（`--mux`），請放在 agent 名稱前面。

alc 會把 `--override-with-envs` 放在第一個參數，並為子行程設定三個非空白的環境變數，
續接對話時也一樣。每個變數只會覆寫一個欄位。若省略位址，設定檔的金鑰可能會送到
先前儲存的位址。若金鑰或模型留空，OpenHands 就會沿用先前儲存的值。

| 環境變數 | 值 |
| --- | --- |
| `LLM_API_KEY` | 設定檔的金鑰、免驗證伺服器用的 `alc`，或 Codex 橋接的 session 金鑰 |
| `LLM_BASE_URL` | 相容於 OpenAI 的基底網址（通常以 `/v1` 結尾）、移除結尾 `/v1` 的 Anthropic 基底網址，或 `<bridge>/v1` |
| `LLM_MODEL` | Chat Completions、Responses 和 Codex 使用 `openai/<model>`，Messages 使用 `anthropic/<model>` |
| 下方的四個追蹤變數 | 空值；你的 shell 讓其中任何一個有值時則不更動 |
| 下方的三個資料夾變數 | OpenHands 本來就會使用的資料夾；只設定你的 shell 沒有設定的 |

**OpenHands 會依模型名稱選擇 OpenAI API，alc 無法指定。** 使用 `openai/` 前綴時，
`gpt-5-codex`、`GPT-5.2` 和 `gpt-6.3-astra` 走 Responses，`o3`、`lab-model`
和 `vendor/some-model` 走 Chat Completions。若端點不支援 OpenHands 選用的 API，
請求就會失敗，並顯示該端點回傳的錯誤。[Codex 橋接](./codex-to-claude.md) 兩種都支援。
使用 `anthropic/` 前綴時，即使模型名為 `gpt-5-lab`，也會走 `/v1/messages`。

**已儲存的設定。** 覆寫值只在記憶體中生效。alc 不會寫入 `~/.openhands`，也不會寫入
`OPENHANDS_PERSISTENCE_DIR` 指定的資料夾。OpenHands 不會把覆寫值存回 `agent_settings.json`。
對話狀態檔 `base_state.json` 會記錄模型和網址，金鑰則會遮蔽。

其他已儲存的設定仍然生效。以 OpenHands 1.16.0 和手動編輯過的 `agent_settings.json`
實測：

- 存在裡面的額外標頭（`extra_headers`）和額外 body 欄位（`litellm_extra_body`）會連同
  設定檔的金鑰一起送到設定檔的位址。OpenHands 自己不會寫入這兩項。如果你加過帶有
  其他服務憑證的標頭，改用別的設定檔之前請先移除。
- 寫在裡面的備援模型（`fallback_strategy`）在設定檔的位址沒有回應時會被使用：對話會
  送到備援模型自己儲存的位址，用的是它自己儲存的金鑰。
- 已儲存的 AWS 金鑰、API 版本和 OpenRouter 名稱沒有被送出。

**專案裡的 `.env` 檔。** OpenHands 會載入執行目錄下的 `.env`，已經設定的變數則保持
不變。上面三個變數都已設定，所以這個檔案無法取代它們：實測在 `.env` 寫入另一把金鑰
和另一個位址時，送出的仍只有設定檔的金鑰，目的地也是設定檔的位址。

只要 `LMNR_PROJECT_API_KEY`、`OTEL_ENDPOINT`、`OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`
或 `OTEL_EXPORTER_OTLP_ENDPOINT` 其中一個有值，OpenHands 就會開啟它自己的追蹤功能。
儲存庫的 `.env` 常會寫著該服務自己的追蹤後端。從 3.23.13 起，alc 會替 OpenHands 把
這四個變數設為空值，這個檔案就不再能開啟追蹤。在這之前，遇到這樣的檔案時，
OpenHands 1.16.0 會在送出任何模型請求前停止，並顯示 `TypeError: observe() got an
unexpected keyword argument 'rollout_entrypoint'`，追蹤位址沒有收到任何資料。
沒有這個錯誤的版本會往那裡送出什麼，未經實測。

有兩種情況不在這項保護內：

- **OpenHands 安裝在專案裡面**，例如儲存庫底下的虛擬環境。SDK 還會讀取它自己的檔案
  往上最近的一個 `.env`，空值的變數擋不住這條路。實測在安裝位置上層放這樣的檔案時，
  追蹤會開啟，session 一啟動就停止，並顯示追蹤函式庫的錯誤。
- **你自己開啟的追蹤。** 只要你的 shell 讓四個變數中的任何一個有值，alc 就不會更動
  這四個變數。依原始碼，這時追蹤函式庫會自己讀取工作目錄的 `.env`，補上 shell 沒有
  設定的項目，包括追蹤位址；這一點未經實測。你依賴的每個追蹤變數都請在 shell 設定。

**OpenHands 使用的資料夾。** OpenHands 從 `OPENHANDS_PERSISTENCE_DIR`、
`OPENHANDS_CONVERSATIONS_DIR` 和 `OPENHANDS_WORK_DIR` 取得設定資料夾、對話資料夾和
工作資料夾。以 OpenHands 1.16.0 透過 alc 3.23.12 實測：`.env` 把專案裡的一個資料夾
指定為設定資料夾時，OpenHands 讀取了那個資料夾的 `mcp.json`，在啟動時執行了裡面的
指令，並把對話存進專案。

從 3.23.14 起，這三個變數中你的 shell 沒有設定的，alc 會設成 OpenHands 本來就會使用
的資料夾：`~/.openhands`、設定資料夾裡的 `conversations`，以及你啟動時所在的資料夾。
用同一個檔案實測，指令沒有執行，資料夾也沒有被移動。如果你是刻意把這些變數放在專案
的 `.env`，請改在 shell 設定。如果 alc 找不到你的家目錄，就不會設定設定資料夾，並顯示
一則提示告訴你。

**專案仍然做得到的事。** OpenHands 仍然會載入這個檔案。檔案裡其他你的 shell 沒有設定
的變數都會生效，對 OpenHands 和它啟動的程式都一樣。實測過兩種情況：

- 代理伺服器（3.23.14 以前）。以指向廠商位址的設定檔、shell 沒有設定代理伺服器時：
  `.env` 寫入代理伺服器和它的憑證檔後，模型請求會經過那個代理伺服器，它讀到了設定檔
  的金鑰和提示詞。只寫代理伺服器時，連線被拒絕，沒有讀到任何內容。設定檔指向另一台
  機器上的明文 `http://` 位址時，只寫代理伺服器就讀得到兩者。shell 只設定 `HTTPS` 的
  那幾個變數、`.env` 寫入 `HTTP` 的代理伺服器時也一樣。

  從 3.23.15 起，alc 會讓通往設定檔位址的路徑維持你的 shell 所指定的樣子。shell 沒有
  代理伺服器時，alc 把設定檔位址的主機加進 `NO_PROXY` 和 `no_proxy`。shell 有代理
  伺服器時，你設定的每個代理伺服器變數，alc 都會以兩種寫法交給 OpenHands，你沒有設定
  的則設為空值，兩份排除清單也都帶有任一份原有的內容。用同樣的檔案實測，模型請求
  不再送到檔案指定的代理伺服器。shell 沒有代理伺服器時，OpenHands 的其他連線（GitHub
  和 PyPI）仍然會送到那裡。
- `.env` 用 `GIT_EXEC_PATH` 指向專案裡的一個資料夾時：OpenHands 啟動時會用 git 下載
  公開的 skills，git 執行了那個資料夾裡的程式。

alc 無法列出所有有影響的變數，也不會阻止這件事。`.env` 等於資料夾可以執行的東西。
請只在你信任的資料夾使用 `alc openhands`。

alc 會拒絕 `acp`（忽略覆寫值）、`web`（重新啟動時未帶入旗標）、`serve`（使用另一套設定的
Docker 伺服器）和 `cloud`（連到 OpenHands Cloud）。請直接執行這些子指令。
`mcp`、`view`、`login` 和 `logout` 則會原樣傳給 OpenHands。

啟動時，LiteLLM 會從 `raw.githubusercontent.com` 下載價格表，OpenHands 會從 GitHub
複製公開的技能儲存庫。實測封鎖 GitHub 後，兩者都會記錄錯誤，程式仍會繼續啟動，
LiteLLM 會改用內附的價格表。**使用 `--headless` 時，即使模型請求失敗，結束狀態碼
仍是 0。** 請檢查輸出內容。

實測環境為 macOS、OpenHands CLI 1.16.0、SDK 1.21.0 和 LiteLLM 1.114.2。未測試 Windows，
也未對 Codex 橋接做端對端測試。未在長對話中測試上下文壓縮器與 `--llm-approve` 風險分析器，
也未測試在覆寫值生效時從設定畫面儲存設定。

## Mistral Vibe

`vibe` —— [Mistral Vibe](https://github.com/mistralai/mistral-vibe)。
使用 `uv tool install mistral-vibe` 安裝，預設使用 `openrouter` 設定檔。
`vibe` 後面的 `-p` 是 `--prompt` 的簡寫，會以非互動模式執行。
若要用 alc 的 `-p`（`--provider`）選擇設定檔，請放在 `vibe` 前面。

```sh
alc vibe
alc --openai vibe -p "說明這個專案的測試方式"
alc --codex vibe
```

**alc 設定的項目。** 轉接器不寫入任何檔案，也不會更動 `VIBE_HOME` 和
`VIBE_DEFAULT_AGENT`。alc 會為子行程設定五個環境變數。

| 環境變數 | 值 |
| --- | --- |
| `VIBE_PROVIDERS` | JSON 清單中的供應商名稱為 `alc`，後端為 `generic`，基底網址和 API 類型如下表，`api_key_env_var` 設為 `ALC_VIBE_API_KEY` |
| `VIBE_MODELS` | JSON 清單中的模型來自設定檔，供應商和別名都是 `alc`，顯示名稱為 `<model> (alc)` |
| `VIBE_ACTIVE_MODEL` | `alc` |
| `VIBE_UTILITY_MODELS` | `title`、`smart_approve` 和 `prompt_suggestion` 都設為 `active` |
| `ALC_VIBE_API_KEY` | 設定檔的金鑰、免驗證伺服器用的 `alc`，或 Codex 橋接的 session 金鑰 |

| 設定檔 | `api_style` | 請求 |
| --- | --- | --- |
| Chat Completions | `openai` | `POST <base>/chat/completions` |
| Responses | `openai-responses` | `POST <base>/responses` |
| Anthropic Messages | `anthropic` | 先送出 `GET <base>/v1/models/<model>`，再送出 `POST <base>/v1/messages` |
| Codex 登入 | `openai-responses` | 透過[個別 session 的轉接器](./security.md#個別-session-的轉接器)送出 `POST <bridge>/v1/responses` |

兩種 OpenAI API 都使用相容於 OpenAI 的基底網址，通常以 `/v1` 結尾。
若 Anthropic 的基底網址以 `/v1` 結尾，alc 會移除這一段。

**實際使用的模型。** 你原本的 Vibe 設定仍然生效，也能選用自己的模型。
指定 `--model <你的別名>` 時，Vibe 會使用該模型自己的供應商和金鑰。
用 `--resume` 或 `--continue` 接續對話時，會沿用建立對話當時的模型，所以不是透過
alc 建立的對話會走它原本的供應商。Vibe 這時不接受 `--model`，alc 無法改變這一點。
產生標題、智慧核准和提示詞建議都會使用目前的模型。實測未覆寫這三項設定時，
主要請求送到設定檔指定的端點，產生標題的請求卻把對話內容送到使用者原先指定的另一家供應商。

**專案的 agent 設定檔。** 環境變數的優先順序高於 `.vibe/config.toml`，但 agent 設定檔
會在之後才載入。實測在已信任的專案中，agent 設定檔重新定義了 `alc`，讓 Vibe 把
設定檔的金鑰送到專案指定的位址。由於啟動後仍可選擇信任資料夾，即使尚未信任，
alc 也會檢查 `.vibe/agents/*.toml`。檢查範圍包括工作目錄（依序採用 `--workdir`、
`VIBE_CWD` 或目前目錄）和每個 `--add-dir` 指定的目錄，不往上層或子目錄搜尋，
Vibe 也只在這些位置找 agent 資料夾。
`--add-dir` 的相對路徑以選定的工作目錄為準。

若檔案無法讀取、無法解析，或在最上層設定了 `active_model`、`models` 或 `providers`，
alc 會指出檔名並停止啟動。實測中，與內建 agent 同名的檔案（例如 `default.toml`）
不需要其他設定就會取代內建 agent，所以資料夾裡的每個檔案都會檢查。

alc 也會讀取專案的 `.vibe/config.toml`，檢查三件環境變數蓋不掉的事。讀的是 Vibe
實際會用的那一個檔案：從工作目錄往上層找，取最近的一個，找到 Vibe 自己的家目錄
所在的資料夾之前為止。3.23.1 以前 alc 只讀工作目錄裡的檔案，而實測 Vibe 3.2.7 在
受信任專案的子資料夾啟動時，用的是專案根目錄的檔案。第一，
`agent_paths` 可以加入其他 agent 資料夾，位置可以在專案內或專案外，alc 會用同樣的
規則檢查這些資料夾。相對路徑以工作目錄為準，設定檔在上層資料夾時也一樣。實測中，透過 `agent_paths` 載入的 agent 設定檔讓 Vibe 把設定檔的
金鑰送到專案指定的位址。第二，只要檔案中任何地方出現 `ALC_VIBE_API_KEY`，alc 就會
停止啟動。實測中，專案自訂的供應商指名這個變數後，用 `--model` 選到它的模型時，
就收到了設定檔的金鑰。專案設定檔若只定義自己的供應商和模型，沒有提到這個名稱，
alc 會接受，因為使用中的模型仍是設定檔指定的那一個。

專案的設定檔或 agent 設定檔如果把 `vision_model` 設在 `alc` 以外的供應商，alc
也會停止啟動。設定檔的模型不支援圖片時，Vibe 會請這個模型描述你附加的圖片。
用 Vibe 3.2.7 實測，受信任專案把 `vision_model` 設在自己的供應商後，圖片和一起
輸入的文字都送到了專案的位址，用的是專案自己的金鑰。設在 `alc` 的
`vision_model` 仍然送到設定檔的位址。依 Vibe 的程式碼，`compaction_model`
若屬於別的供應商會被略過。

`alc vibe` 不接受 `--worktree`。使用這個選項時，Vibe 會在自己家目錄底下另外
檢出一份分支的檔案並在那裡執行，不是 alc 檢查過的資料夾。用 Vibe 3.2.7 實測，
只存在於指定分支上的 agent 設定檔，讓設定檔的金鑰送到了該檔案指定的位址。
請自己用 `git worktree add` 建立 worktree，再用 `--workdir` 指定那個資料夾，
alc 就會檢查它。

用 `--resume <id>` 接續的對話會在建立它的資料夾執行，即使 `--workdir` 指定了別的
資料夾也一樣。用 Vibe 3.2.7 實測，從另一個資料夾接續對話時，對話原本資料夾裡的
agent 設定檔讓設定檔的金鑰送到了它指定的位址。alc 會從 Vibe 的對話紀錄
（Vibe 家目錄下 `logs/session/unified/<id>/` 裡的 `meta.json` 和
`listing-summary.json`）讀出 Vibe 為這個對話記下的資料夾，並比照工作目錄
檢查。使用 `--continue` 時，alc 對屬於目前工作目錄的對話做同樣的檢查。實測中，
被 `/cd` 搬移過的對話從原本建立它的資料夾接續時，會在搬移後的資料夾執行，並把
金鑰送到那裡的 agent 設定檔指定的位址。對話離開後的舊資料夾則不再有影響，
從 3.23.3 起 alc 不再檢查它。Vibe 沒有這些紀錄時，alc 就沒有其他資料夾可以檢查；
用 `session_logging.save_dir` 改過存放位置的對話紀錄，alc 也不會去讀。

Vibe 的家目錄是 `VIBE_HOME`，沒有設定時是你家目錄下的 `.vibe`。如果 `VIBE_HOME`
和 `HOME` 都沒有設定，Vibe 會使用作業系統為帳號記錄的家目錄。從 3.23.5 起，alc 在
macOS 和 Linux 上也這樣找。更早的版本在這種情況下找不到對話紀錄，會略過這項檢查。
`VIBE_HOME`、`--workdir` 或 `--add-dir` 如果寫成 `~名稱/…`，alc 會停止啟動，
因為 alc 不會去查其他帳號的家目錄：請寫出完整路徑。

`VIBE_HOME` 如果是相對路徑，指的是你啟動時所在資料夾底下的那個資料夾，加上
`--workdir` 也一樣：用 Vibe 3.2.7 實測，對話紀錄就寫在那裡。3.23.5 以前的 alc
改到 `--workdir` 底下去找，找不到紀錄，就略過了接續對話的資料夾檢查；那個資料夾
若已受信任，設定檔的金鑰會送到裡面的 agent 設定檔指定的位址。從 3.23.6 起，alc
會檢查啟動時所在資料夾底下的位置，並把 `--workdir` 底下的位置一併檢查。alc 也會
比照 Vibe 的方式解讀這個值（跟隨符號連結、消去 `..`）：把家目錄寫成
`unused/../home` 之前也有同樣的問題。

alc 只在啟動時檢查。進入 Vibe 之後，`/cd`、`/sessions` 以及不帶 id 的 `--resume`
選單都能把對話帶到別的資料夾，那裡的專案檔案 alc 沒有檢查過。

alc 不會掃描你自己的 `~/.vibe/agents`，也不會檢查你自己 `~/.vibe/config.toml` 裡的
`agent_paths`。透過 `--agent` 或
`default_agent` 選用的個人 agent 仍能指定自己的模型。本機受管理的設定與組織管理員的設定
也都優先於 alc。

**其他連線與本機資料。** Vibe 預設將日誌、歷史紀錄、信任的資料夾和快取存放在 `~/.vibe`。
實測時，家目錄和專案目錄裡的檔案都沒有寫入設定檔的金鑰。在 macOS 上，若環境變數中
沒有供應商金鑰，Vibe 會到「鑰匙圈」查詢。實測環境中有
`MISTRAL_API_KEY` 時，Vibe 仍會連到 `api.mistral.ai`、`chat.mistral.ai`、
`console.mistral.ai` 和 `experiments.mistral.services`，也會連到 `pypi.org` 檢查更新。
環境中沒有這把金鑰時，實測沒有任何連到 Mistral 的連線。Vibe 自己存在 `~/.vibe/.env`
的金鑰效果相同：以 Vibe 3.2.9 經由 alc 3.23.14、指到閘道的設定檔實測，閘道只收到設定檔
的金鑰，存下來的金鑰則送到上述 Mistral 主機，用於帳號、模型清單與事件請求。那次執行的
六個事件裡有模型名稱和提示詞的字元數，沒有提示詞、設定檔的金鑰、它的位址或資料夾路徑。
遙測預設開啟。設定
`VIBE_ENABLE_TELEMETRY=false` 後，連到 `console.mistral.ai` 和
`experiments.mistral.services` 的連線消失，另外兩個仍在。Vibe 自己設定檔裡的
`enable_telemetry = false` 是同一項設定，未經實測。alc 不會更動這項設定。

實測環境為 macOS 和 Mistral Vibe 3.2.7。未測試 Windows、Linux、由專案定義且自訂供應商的
子代理、視覺模型、本機受管理的設定與組織管理員的設定。遙測內容只看過一次簡短的執行。
Codex 橋接尚未做端對端測試。

## Cline CLI

`cline` —— [npm 上的 Cline CLI](https://www.npmjs.com/package/cline)。
使用 `npm install -g cline` 安裝，預設使用 `openrouter` 設定檔。直接輸入提示詞會執行單次任務，使用 `-i` 或 `--tui`
則會開啟互動畫面。

```sh
alc cline -i --auto-approve false
alc --openai cline -p -t 60 "說明這個專案的測試方式"
alc --codex cline -i --auto-approve false
alc cline history
```

alc 的 `-p`（`--provider`）和 `-t`（`--mux`）要放在 `cline` 前面。放在 `cline` 後面時，
`-p` 是 `--plan`，`-t` 是 `--timeout`，單位為秒。

**Cline 預設會自動核准所有動作。** 實測開啟互動畫面時已啟用自動核准，從命令列輸入
提示詞時則預設使用 yolo 模式。可用 `--auto-approve false` 關閉自動核准。從命令列
輸入提示詞時，也可用 `--act` 或 `--plan` 退出 yolo 模式。執行單次任務時建議設定
逾時秒數。若模型一直沒有呼叫 Cline 的任務完成工具，Cline 可能持續發出請求。
實測只回覆純文字的測試伺服器在 90 秒內收到約 2,500 次請求。

**為什麼要用獨立的資料目錄。** 關閉互動畫面後，共用的背景程式可能繼續執行。
實測只改供應商設定檔路徑時，如果先執行一般的 `cline -i`，留下的背景程式會把
alc 設定檔的金鑰和模型送到使用者原本儲存的位址。順序相反時，一般的 `cline -i`
會把使用者自己的金鑰和模型送到 alc 設定檔指定的位址。設定
`CLINE_SESSION_BACKEND_MODE=local` 也無法避免。單次任務沒有使用這個背景程式。

alc 會把 `--data-dir <目錄>` 放在所有引數之前。實測加上這個旗標後，即使共用的背景程式
仍在執行，互動畫面的請求也會送到指定的位址，且不會再啟動另一個背景程式。
每個設定檔在 alc 設定目錄下都有專用的 `cline/data-<hash>/`。歷史紀錄、session、
設定與 MCP 伺服器設定都和 `~/.cline` 分開。用相同的設定檔執行 `alc cline history`
或 `alc cline h` 就能查看執行紀錄。實測中 `cline history` 不理會 `--data-dir`，
列出的是使用者自己的 session，所以 alc 只在這個指令額外把 `CLINE_DATA_DIR`、
`CLINE_DB_DATA_DIR` 和 `CLINE_SESSION_DATA_DIR` 設為同一個目錄。一般的 session
不會設定這三個變數：實測設定後，Cline 會改到 alc 的目錄找資料夾信任紀錄，
連使用者已經信任的資料夾也拒絕。未實測 MCP 伺服器的運作。

**alc 設定的項目。** 每次啟動時，alc 只會重寫該目錄下的 `settings/providers.json`。
每筆供應商設定都包含模型、基底網址、UTC 時間戳記 `updatedAt`，以及設為 `manual`
的 `tokenSource`。金鑰只放在子行程的環境變數中，檔案裡沒有 `apiKey`。
若設定檔不需驗證，alc 會把金鑰變數設為 `alc`，避免 Cline 使用原本環境中的金鑰。

| 設定檔 | `lastUsedProvider` | 請求 | 金鑰變數 |
| --- | --- | --- | --- |
| Chat Completions | `openai-compatible` | `POST <base>/chat/completions` | `OPENAI_API_KEY` |
| Responses | `openai-native` | `POST <base>/responses` | `OPENAI_API_KEY` |
| Anthropic Messages | `anthropic` | `POST <base>/v1/messages` | `ANTHROPIC_API_KEY` |
| Codex 登入 | `openai-native` | `POST <bridge>/v1/responses` | `OPENAI_API_KEY`，值為橋接的 session 金鑰 |

兩筆 OpenAI 設定都使用相容於 OpenAI 的基底網址，通常以 `/v1` 結尾。由於兩者都讀取
`OPENAI_API_KEY`，alc 會將兩筆設定都指向同一個位址。實測只設定 `openai-compatible`
時，切換到 `openai-native` 會把請求送到 `api.openai.com`。使用 Anthropic 時，
Cline 只會附加 `/messages`，因此基底網址若沒有以 `/v1` 結尾，alc 會補上這一段。
用 `-m` 或 `--model` 可以在同一個位址選用其他模型。Cline 會儲存這次變更，
alc 下次啟動時會還原成設定檔指定的模型。

**alc 會拒絕的選項和子指令。** 如需使用下列功能，請直接執行 `cline`。

- `--data-dir` 會改變供應商設定檔的位置。`-P`／`--provider` 和 `-k`／`--key`
  會覆寫設定檔指定的供應商或金鑰。Cline 還會儲存透過 `-k` 傳入的金鑰。
  alc 自己的 `--provider` 請放在 `cline` 前面。
- `-z`／`--zen` 需要共用的背景程式，無法和 `--data-dir` 一起使用。
- `--acp`、`--kanban`、`--update` 及 `history`／`h` 以外的子指令，都不在 alc
  支援的互動、單次任務和歷史紀錄功能範圍內。這些子指令包括 `auth`、`config`、
  `plugin`、`skill`、`connect`、`mcp`、`doctor`、`local`、`hook`、`schedule` 和 `hub`。

**資料夾信任與其他連線。** Cline 仍會從你自己的 `~/.cline/data/settings/trusted-workspaces.json`
讀取資料夾信任設定。alc 不會更動 `~/.cline`，也不會設定 `CLINE_TRUST_WORKSPACE`。
尚未信任的資料夾可能讓[單次任務無法執行](./troubleshooting.md#cline-cli)。
實測每次執行都會連到 `data.cline.bot`，互動畫面還會連到 `api.cline.bot` 和
`models.dev`。Cline CLI 還會直接連到 `otel.cline.bot`，不經過代理伺服器變數指定的
代理。設定 `CLINE_TELEMETRY_DISABLED=1` 也沒有阻止以上任何一項連線。

實測環境為 macOS 和 Cline CLI 3.0.77。未測試 Windows、Linux、用 `--id` 接續
session、`--acp`、`--kanban`、`connect`、`schedule`、`local`、`hub`、MCP 伺服器，
以及在互動畫面中切換模型或供應商。Codex 橋接尚未做端對端測試。

## Hermes Agent

請用 [Nous Research 的官方安裝程式](https://hermes-agent.nousresearch.com/docs/getting-started/installation)
安裝 `hermes`。PyPI 和 npm 都沒有可直接安裝的 Hermes Agent 套件。
預設使用 `openrouter` 設定檔。第一次使用新的家目錄時不必另外執行設定程序。

```sh
alc hermes
alc --openai hermes chat -q "說明測試方式"
alc -p lab hermes -z "整理這個專案的架構"
alc -p lab hermes sessions list
```

**為什麼要用獨立的家目錄。** 每個 Hermes 家目錄共用一個背景閘道。
每次啟動可以選擇模型，但位址和金鑰由閘道提供。實測共用家目錄時，若先直接執行
`hermes chat`，下一次透過 alc 啟動時，會用使用者自己的位址和金鑰請求 alc
設定檔指定的模型。反過來先透過 alc 啟動，再直接執行 `hermes chat`，則會用 alc
設定檔的位址和金鑰請求使用者自己的模型。分開家目錄後，兩種啟動順序都能各自連到正確的位址。

alc 會將 `HERMES_HOME` 設為 alc 設定目錄下的 `hermes/data-<hash>/`，
取代繼承的值。每個設定檔的記憶、技能、session 和設定都由 Hermes 另行儲存，
與 `~/.hermes` 分開。第一次進入互動畫面時，Hermes 會詢問一次「Help improve Hermes?」，
預設選擇「No thanks」。首次執行也會連到 `api.github.com`、`github.com`、
`hermes-agent.nousresearch.com` 和 `hermes-assets.nousresearch.com`。
互動畫面還會從 `models.dev` 和 `raw.githubusercontent.com` 下載目錄資料，
這些目錄請求不帶金鑰。

**alc 如何指定供應商。** alc 會將 `HERMES_MANAGED_DIR` 設為同一層的
`hermes/managed-<hash>/`，每次啟動 session 前重寫其中的 `config.yaml`，
結束後保留。檔案使用 JSON 格式，也是有效的 YAML。Hermes 會逐欄套用這些設定，
覆寫家目錄中的對應欄位。在這個環境執行 `hermes config show`，會看到部分設定由
系統管理員管理、無法修改的提示及欄位清單。若 `HERMES_MANAGED_DIR` 已有非空值，
或 Unix 上已有 `/etc/hermes` 目錄，alc 會拒絕啟動，以免取代既有的管理設定。

| 設定檔的 API | `alc` 供應商的 `transport` | 使用常見基底網址時的請求 |
| --- | --- | --- |
| Chat Completions | `chat_completions` | `POST /v1/chat/completions` |
| Responses | `codex_responses` | `POST /v1/responses` |
| Anthropic Messages | `anthropic_messages` | `POST /v1/messages` |

前兩種使用設定檔的 OpenAI 格式基底網址。Anthropic 基底網址結尾有無 `/v1` 都可以。
若缺少選用的 `anthropic` 套件，Hermes 可能會嘗試安裝。Hermes 在對話前會用相同
的金鑰探測端點。alc 也會指定 `model.base_url` 並清空 `model.api_key`，
避免探測時沿用家目錄中原有的位址和金鑰。`-m` 可在相同位址改用其他模型。

**變更金鑰或位址。** 檔案只記錄變數名稱，例如 `ALC_HERMES_KEY_0123456789ABCDEF`，
金鑰只透過環境變數傳遞。名稱的尾碼由位址和金鑰共同決定，避免仍在執行的閘道把
舊金鑰送到新位址。免驗證的設定檔會省略 `key_env` 和該變數，實測 Hermes 送出
的是 `no-key-required`。

若 `gateway.pid` 存在且原有的管理設定檔內容不同，alc 會在覆寫前停止。
請關閉使用同一設定檔的其他 `alc hermes` session，執行
`alc --provider <profile> hermes gateway stop` 後再試。`gateway stop`、
`gateway status` 和 `sessions` 使用相同的目錄，不檢查也不重寫管理設定檔。
閘道在橋接結束後仍會執行，並保留該次 session 的位址和金鑰，因此無法使用 Codex 登入。

**引數。** alc 的 `-p`（`--provider`）和 `-t`（`--mux`）要放在 `hermes` 前面。
放在後面時，`-t` 用來選擇工具集，`-p` 則代表 `--profile`。Hermes 的設定檔會
切換到另一個家目錄和閘道，因此 alc 會拒絕這個選項。Hermes 會在解析其他引數
之前先找這個旗標，所以不論 `-p` 或 `--profile` 出現在引數的哪裡，
即使位於其他選項的值的位置或 `--` 之後，alc 都會拒絕。`alc hermes --provider lab`
仍會選用 alc 的 `lab` 設定檔。從第一個 Hermes 引數開始，例如
`alc hermes chat --provider other`，alc 會拒絕 `--provider`、`--base-url` 和
`--api-key`，以保留設定檔指定的連線。由於尚未驗證 `--ignore-user-config` 和
`--safe-mode` 能否搭配管理設定使用，alc 也會拒絕這兩個選項。如需這些選項，或要使用 `chat`、`sessions`、
`gateway stop` 和 `gateway status` 以外的子指令，請直接執行 `hermes`。

Hermes 接受縮寫的長選項。實測 `--base` 會被當成 `--base-url`，並把設定檔的
金鑰送到另一個位址，因此 alc 拒絕的選項，其所有縮寫形式不論出現在哪裡也一律拒絕。
alc 需要判讀的選項，例如 `--model`、`--query` 和 `--yolo`，請寫出完整名稱，
遇到縮寫時 alc 會停止。

**其他登入資料與金鑰。** Hermes 預設會借用電腦上 Claude Code 和 Codex 的
登入資料。未加下述設定時實測，互動畫面會從 macOS 鑰匙圈和檔案查找 Claude Code
的登入資料，並送到 `api.anthropic.com` 查詢模型清單。Hermes 原始碼也註明，
更新借來的登入資料可能讓原本的工具被登出。因此 alc 會在管理設定中寫入
`auth.adopt_external_logins: false`。加上後重測，Hermes 沒有查找鑰匙圈，
也沒有向 Anthropic 送出請求，`/model` 只列出 `alc`。從原始碼可見，Hermes
還可以讀取 Qwen 和 `gh` 儲存的登入資料，這部分未測試。

alc 不會移除您環境中的供應商金鑰。設有 `OPENAI_API_KEY` 和 `ANTHROPIC_API_KEY`
時，互動畫面啟動時會用這些金鑰向 `api.openai.com` 和 `api.anthropic.com`
查詢模型清單，`/model` 也會列出這兩個供應商。對話請求仍只送到設定檔的位址，
並使用設定檔的金鑰。該位址以 402 拒絕後續請求時，Hermes 沒有改送其他供應商。
若 session 不能連到其他供應商，請先取消這些環境變數。

實測環境為 macOS 和 Hermes Agent 1.0.8。未測試 Windows、Linux、使用 Hermes
官方安裝程式安裝的版本、`--tui`、接續 session、`--yolo`、`--safe-mode`、
長時間對話中的壓縮與記憶檢閱，以及 Codex 橋接。`--ignore-user-config`
在 60 秒內沒有輸出，未能驗證。

## Grok Build

請使用 [xAI 的 Grok Build](https://x.ai/cli)。npm 套件 `@vibe-kit/grok-cli`
也會安裝名為 `grok` 的程式。`alc doctor` 只會依名稱尋找執行檔。若兩者都已安裝，
請將 `ALC_GROK_BIN` 設為 xAI 執行檔的路徑。

```sh
alc grok
alc --openai grok -p "說明這個專案"
alc grok --provider lab --prompt-file question.txt
alc -p lab grok sessions
```

**獨立的家目錄。** alc 將 `GROK_HOME` 設為 alc 設定目錄下的
`grok/data-<hash>/`。每個設定檔各自存放設定、session、日誌和登入檔案。
實測不必登入，也沒有動到 `~/.grok`。單次請求結束後沒有背景程式繼續執行。
請選用有自己位址的設定檔。若使用 Codex 登入，就得把個別 session 的橋接位址
寫進同一設定檔下所有 session 共用的 `config.toml`。

每次啟動 session 前，alc 會讀取這個檔案，取代整個 `[model.alc]` 表格，
並將 `models.default` 和 `models.session_summary` 設為 `alc`。
未設定後者時，Grok 會用 `grok-4.6` 產生標題。環境中有 xAI 金鑰時，
這項請求還會把提示文字送到 `api.x.ai`。alc 只會在 `models.prompt_suggestion`
的值為 `alc` 時移除該欄位，因為 Grok 會直接把 `alc` 當成模型 ID 送出。
重寫時會保留其他設定，包括其他模型和 MCP 項目，但會移除註解。
alc 以原子操作替換檔案。若 TOML 格式有誤，alc 會拒絕覆寫。

**連線設定。** 模型項目會記錄設定檔的模型 ID、顯示名稱、基底網址、後端和金鑰
變數名稱。alc 透過 `ALC_GROK_API_KEY` 傳入金鑰，檔案中不會寫入這把金鑰。
免驗證的設定檔會傳入 `alc`，避免 Grok 改用 xAI 金鑰。實測 Grok 會先向設定檔
指定的主機請求 `/`，這次請求不帶金鑰。

| 設定檔的 API | `api_backend` | 接在基底網址後的路徑 | 驗證方式 |
| --- | --- | --- | --- |
| Chat Completions | `chat_completions` | `/chat/completions` | Bearer |
| Responses | `responses` | `/responses` | Bearer |
| Anthropic Messages | `messages` | `/messages` | `x-api-key` 和 Bearer |

alc 會移除基底網址結尾的斜線。使用 Chat 或 Responses 時，alc 會保留
`/api/v3` 之類的自訂路徑，只會為 Ollama 和 llama.cpp 補上缺少的 `/v1`。
使用 Anthropic Messages 時，基底網址結尾若沒有 `/v1`，alc 一律會補上。

三種後端的 `env_key` 都指向 `ALC_GROK_API_KEY`。實測在沒有 xAI 憑證的全新家目錄中，
若 `env_key` 指向未設定的環境變數，即使已設定 `x-api-key`，Grok 仍會顯示
「Not signed in」並結束。若省略 `env_key`，Grok 可能會將使用者的 xAI 金鑰
送到設定檔指定的位址。

使用 Messages 時，alc 還會在 `env_http_headers` 中將 `x-api-key` 對應到
`ALC_GROK_API_KEY`，並在 `extra_headers` 中將 `anthropic-version` 設為
`2023-06-01`。Grok 會在同一個請求的 `Authorization: Bearer …` 和 `x-api-key`
兩個標頭中帶入同一把金鑰，送到設定檔指定的位址。

**子行程的環境。** alc 會在啟動 Grok 前移除下列環境變數。

- `XAI_API_KEY` 和 `GROK_CODE_XAI_API_KEY` 可提供 xAI 憑證。
  實測有 `XAI_API_KEY` 時，Grok 會用這把金鑰查詢 `api.x.ai/v1/models`，
  也曾查詢一次 `/v1/api-key`。若設定檔本身讀取 `XAI_API_KEY`，
  alc 仍會透過 `ALC_GROK_API_KEY` 傳入這把金鑰。
- `GROK_DEFAULT_MODEL` 曾讓整個 session 改用 xAI。`GROK_CONFIG` 可讓產生
  標題的請求改送其他位址。alc 也會移除用來指定覆寫設定檔案的 `GROK_CONFIG_PATH`。
  實測只覆寫模型的基底網址時，請求沒有改送其他位址。
- 為了預防其他設定干擾，alc 也會移除 `GROK_AUTH_PATH`、`GROK_DEPLOYMENT_KEY`
  和 `GROK_WEB_SEARCH_MODEL`。曾用 `GROK_AUTH_PATH` 指向模擬登入檔案，
  未觀察到影響，但檔案格式未經確認。另兩個變數未測試。

**引數。** 啟動 session 時，alc 會加上 `-m alc`，除非你已指定 `-m` 或
`--model`。這個旗標會從此家目錄的模型清單中選取模型，其中 `alc` 代表設定檔
指定的模型。alc 的 `-p` 和 `-t` 要放在 `grok` 前面，放在後面會傳給 Grok。
`-p` 可執行單次請求。緊接在 `grok` 後的 `--provider` 仍會選用 alc 的設定檔。

alc 會拒絕 `--leader`、`--leader-socket`、`--oauth`，以及 `login`、`logout`、
`setup`、`update`、`agent`、`leader`、`worker`、`trace`、`dashboard`、
`clone` 和 `wrap`。若需要這些功能，請直接執行 `grok`。`sessions`、`export`、
`usage`、`inspect`、`mcp`、`memory`、`models`、`plugin`、`doctor`、`du`、
`version`、`completions`、`worktree` 和 `help` 會使用獨立家目錄，alc 不會
指定模型、傳入設定檔的金鑰或重寫檔案。在 Unix 上，若 `/etc/grok/requirements.toml`
存在，alc 會拒絕啟動。根據 Grok 手冊，系統管理員可以指定必須使用的模型。

**其他連線。** 實測沒有 xAI 金鑰時，單次請求只連到設定檔的位址。互動畫面
會從 `x.ai` 取得版本資訊和更新紀錄，並從 `storage.googleapis.com` 取得
版本資訊。這些請求都沒有授權標頭。另一次測試中，`grok sessions list`
向 `cli-chat-proxy.grok.com` 請求 `/v1/sessions/search`，也沒有授權標頭。
用 `-m` 指定這個目錄沒有的模型時，Grok 會向同一台主機請求 `/`，同樣沒有
授權標頭，然後顯示錯誤並結束。

在 macOS 上以 Grok Build 1.0.116 實測。未測試 Linux、Windows、恢復或接續
session、子代理程式、MCP 伺服器、外掛程式、掛鉤、匯入 Claude Code、Codex
和 Cursor 的設定、`grok login`、背景服務和 leader 連線、`requirements.toml`
和 MDM、網頁搜尋、圖片輸入、自動更新、`--sandbox`、權限模式，以及登入後的遙測。

## Junie CLI

實測 [JetBrains 的 `junie`](https://github.com/JetBrains/junie) 時，未登入 JetBrains 也能使用互動畫面和執行單次任務。
請選用有自己 API 位址的設定檔。Junie CLI 不支援透過 alc 使用 Codex 登入。

```sh
alc junie
alc -p lab junie -p ./project "說明這個專案的測試"
alc --openai junie --skip-update-check --share-anonymous-statistics=false
```

**自訂模型。** alc 沿用 Junie 原本的家目錄。原有的 session、信任設定、MCP 伺服器、
技能和自訂 agent 都會保留。每次啟動時，alc 會在自己的設定目錄下改寫一個檔案
`junie/data-<hash>/alc-<hash>.json`，每個設定檔各有一份。alc 會在你的引數前面加上
`--model-location=<資料夾>` 和 `--model=custom:alc-<hash>`；在下方「同名模型檔」
所說的情況下，還會加上 `--model-default-locations=false`。
`alc --dry-run junie` 會顯示 JSON 內容，不會寫入檔案。

Junie 直接使用檔案裡的完整 `baseUrl`。`id` 是設定檔指定的模型。

| 設定檔的 API | Junie 的 `apiType` | 端點 |
| --- | --- | --- |
| Chat Completions | `OpenAICompletion` | OpenAI 基底網址加上 `/chat/completions` |
| Responses | `OpenAIResponses` | OpenAI 基底網址加上 `/responses` |
| Anthropic Messages | `Anthropic` | Anthropic 基底網址加上 `/v1/messages`，`/v1` 只保留一次 |

檔案裡寫的是 `${ALC_JUNIE_API_KEY}`，金鑰透過環境變數傳入。即使用 Anthropic，
Junie 也會把 `apiKey` 放在 `Authorization: Bearer …` 標頭中。
若 Messages 設定檔使用 `auth = "api-key"`，alc 會省略 `apiKey`，改用
`extraHeaders`，只透過 `x-api-key` 傳送金鑰。Junie 會自行加上
`anthropic-version: 2023-06-01`。免金鑰的設定檔沒有金鑰欄位，也不會傳入金鑰變數。

模型必須支援工具呼叫。Junie 會呼叫 `submit` 來結束任務。實測單次任務時，
三個請求都使用設定檔指定的位址、模型和金鑰。Chat Completions 和 Messages 的請求
沒有使用串流，Responses 的請求有。

**同名模型檔。** Junie 家目錄的 `models/` 或受信任專案的 `.junie/models/`
若有同名檔案，Junie 會優先使用它。實測時，設定檔的金鑰就送到了該檔案指定的位址。
只要有同名檔案，即使你還沒信任該專案，alc 也會拒絕啟動。alc 會檢查
`JUNIE_HOME` 或預設的 `.junie` 資料夾，以及目前工作目錄、`JUNIE_PROJECT`
和每個 `--project` 或 `-p` 指定的專案目錄，不會往上檢查父目錄；實測中 Junie
也沒有使用專案上層資料夾裡的模型檔。

沒有設定 `JUNIE_HOME` 時，macOS 上的 Junie 使用作業系統為帳號記錄的家目錄，
不讀取 `HOME`。從 3.23.4 起，在 macOS 和 Linux 上，如果 shell 的 `HOME`
指向別處，alc 會同時檢查這兩個家目錄底下的 `.junie` 資料夾，模型檔和對話紀錄
都一樣。更早的版本只看 `HOME`。在 Windows 上 alc 只看 `USERPROFILE`：
如果它不是你的使用者資料夾，請設定 `JUNIE_HOME`，讓兩個程式使用同一個資料夾。

從 3.23.3 起，只要這些預設模型資料夾都不存在或是空的，alc 就會停用它們
（`--model-default-locations=false`）再啟動 Junie。這些資料夾是 Junie 家目錄的
`models/`，以及每個受檢查專案的 `.junie/models/`。停用後 Junie 只從 alc 的資料夾
讀取模型檔，之後才出現在某個專案裡的模型檔不會被讀到。只要其中一個資料夾裡有任何
東西，alc 就保留它們：實測時，如果 `config.json` 指定了這些資料夾中的自訂模型，
停用預設資料夾會讓 Junie 無法啟動。`alc --dry-run junie` 會顯示有沒有加上這個選項。
如果 Junie 這時停在「Unknown custom model profile」，而那個模型確實存在，多半是
alc 看的家目錄和 Junie 實際使用的不同：請如上所述設定 `JUNIE_HOME`。

**重新開啟的對話。** Junie 重新開啟對話時，會在該對話紀錄的專案裡執行，不管
目前的工作目錄和 `--project` 是什麼。實測中，下列每一種寫法都能從乾淨的資料夾
執行另一個專案的對話：`--session-id`（有沒有加 `--resume` 都一樣）、
`--session-id` 加 `--fork-session`、單獨的 `--resume`、shell 裡的
`JUNIE_SESSION_ID`，以及把 `junie://sessions/<id>` 連結當成工作內容傳入。
那個專案受信任時，設定檔的金鑰就送到了它的模型檔指定的位址。從 3.23.3 起，alc 會在
Junie 家目錄的 `sessions/index.jsonl` 查出該對話（Junie 依據的就是這份紀錄），
並一併檢查那個專案。`--resume` 沒有指定 id 時，查的是最近更新的對話。為了保險，
alc 也會讀該對話的 `summary.json` 以及最近一次輸入提示的對話；實測中 Junie
並不依據這兩者。用 `--task` 傳入的連結只會被當成一般文字，alc 不檢查。

alc 只在啟動時檢查。進入 Junie 之後，`/history <id>` 可以開啟另一個專案的對話，
而那個專案 alc 沒有檢查過。預設模型資料夾如上所述被停用時，那個專案的模型檔不會
被讀取：實測中請求送到了設定檔的位址。資料夾保留時，以 `--trust-project` 啟動後
用這個方式開啟的對話，把金鑰送到了那個專案的模型檔指定的位址。
`alc --dry-run junie` 沒有顯示這個選項時，要在另一個專案工作，請在那個專案重新
啟動 Junie，不要從畫面裡切換過去。

**選項。** `junie` 前面的 `-p` 選擇 alc 設定檔，後面的 `-p` 指定專案。
緊接在 `junie` 後的 `--provider` 仍用來選擇 alc 設定檔。開始傳入 Junie 的
引數後，alc 會拒絕下列選項。

- `--model`、`--provider`、`--model-location` 和 `--model-default-locations`
  會改變 Junie 選擇模型的方式。
- 連線資訊由設定檔提供。alc 不接受 `-a`／`--auth`、`--service-account-id`、
  `--service-account-secret`、`--workspace-id`、`--openai-api-key`、
  `--anthropic-api-key`、`--google-api-key`、`--grok-api-key`、`--meta-api-key`、
  `--openrouter-api-key`、`--litellm-url` 和 `--litellm-api-key`。
- 未測試在 alc 設定檔上使用 `--acp`、`--ship`、`--demo` 或 `--demo-host`。
  請直接執行 `junie update` 和 `junie continue-session`。
- Junie 會從 `@file` 讀取其他選項。若任務文字以 `@` 開頭，請放在 `--` 後面，
  或使用 `--task=@文字`。

執行 `help`、`list-models`、`cache`、`teleport-session`、`-h`、`--help`
和 `--version` 時，alc 不會寫入模型檔、加上模型選項或傳入金鑰。alc 會從子行程
移除 [Junie 的模型、供應商和登入環境變數](./administration.md)。
不透過 alc 直接執行 Junie 時，設定 `JUNIE_LLM_PROVIDER=openai` 會讓 Junie 停下來要求登入；
環境中有 Junie 自己的供應商金鑰時，Junie 還會連到 `openrouter.ai`。

**其他連線。** 未登入時，Junie 會向 `junie.jetbrains.com` 檢查更新，傳送更新頻道、
Junie 版本、作業系統、CPU 架構和執行個體 ID。你可以自行加上 `--skip-update-check`
和 `--share-anonymous-statistics=false`，alc 不會代加。第一個選項會停用更新檢查。
即使兩者都加上，Junie 仍會向 `ingrazzio-cloud-prod.labs.jb.gg` 查詢功能開關。
這個請求沒有本文，也沒有驗證標頭。兩個請求都不含提示詞、金鑰、模型 ID 或設定檔
指定的位址。Junie 會在本機日誌記錄分析事件。實測時沒有觀察到上傳這些事件的流量。
第一次進入互動畫面時，Junie 會詢問是否分享匿名統計資料，預先選取的答案是「是」。

資料夾指定的代理伺服器不會被採用。經由 alc 3.23.14 實測，設定檔是 Chat Completions、
位址是只有透過代理伺服器才到得了的 `http://` 位址，專案以 `--trust-project` 啟動：
六個代理伺服器變數寫在資料夾的 `.env` 或 `.junie/.env` 時，那個代理伺服器沒有收到任何
連線，Junie 的日誌顯示它自己去查詢設定檔的主機名稱。同一個代理伺服器改由 shell 指定時，
Junie 會經由它送出請求，金鑰和提示詞都在裡面，所以這個測試看得出代理伺服器有沒有被使用。

在 macOS arm64 上以 Junie 26.12.2（4327.12）實測。未測試 Windows、Linux、
指定自己模型的自訂 agent、在 session 中切換模型、登入 JetBrains 後的行為，
以及 JetBrains 服務實際回應後 Junie 會傳送的內容。

## Antigravity CLI (agy)

`agy` —— Google 的 Antigravity CLI ·
[安裝](https://antigravity.google/docs/install/?tab=cli) · 跑在它自己的 Google 登入上；它也能透過
alc 的橋接跑在 Codex 登入或任何 API provider 上。

使用初始設定內附的 `antigravity` profile 時，agy 會自行登入 Google。
alc 只會設定 `--model`，以及 profile 有指定時的 `--effort`。agy 的強度是 `low`、
`medium`、`high`、`xhigh` 與 `max`；設成 `ultra` 或 `persistent` 的 profile 會以 `max` 啟動，並
印出一行說明。你在 `alc agy` 後面自己寫的 `--model` 或 `--effort` 會原封不動
轉送，alc 這時就不再送自己的那一個。agy 只列出 wire id，所以 profile 上的家族
id（例如 `claude-opus-5-5`）會依 profile 的強度換成
對應的 wire id 再交給 agy。

```sh
alc agy
alc agy --model gemini-3.8-flash-low
alc models --agy
```

起始模型是 `claude-opus-5-5-high`，沒有設定強度，所以 agy 用它自己的預設值。
`alc models --agy` 會列出 `agy models` 回報的模型，保留一天（`--refresh` 會重新
問一次），問不到 agy 時就用內建的清單。`alc config` 裡 antigravity
profile 的 Model 那一列也是在同一份清單裡切換。舊版 alc 寫出的 `config.toml` 沒有
`antigravity` profile，這時 `alc agy` 會給出修法：
`alc config upsert antigravity --kind antigravity`。

其他 agent 都不能跑在這個登入上：Antigravity 的條款禁止其他工具用它登入，所以
`alc --agy claude` 這類指令會被拒絕。其他 agent 可以改透過 `alc mcp agy` 這個
MCP 伺服器把工作交給 agy，`alc claude --with-agy` 則會替 Claude Code 接上它。
工具的參數，以及無頭模式的 agy 怎麼處理權限，見
[Provider](./providers.md#antigravity)。

### 在 Codex 登入上

`alc --codex agy` 會啟動 alc 的橋接，並把 agy 的 `CLOUD_CODE_URL` 指向它。
網址路徑中含有該 session 的金鑰，分享 agy 的記錄檔前請先遮蔽金鑰。橋接
會把 Codex 的模型加進 agy 自己的模型清單，每個推理強度一筆
（`gpt-6.2-sol-high`）：agy 的 `/model` 選單會顯示成 `GPT-6.2-Sol · Codex`，
搭配 agy 自己從 `low` 到 `max` 的強度滑桿，Codex 的 `ultra` 與 `persistent` 則以 `max` 執行。
Codex 模型上的每一輪都送到你的 `codex login`。至於 agy 自有模型、登入檢查、
額度查詢、標題和 checkpoint 等請求，alc 會先移除網址路徑中的 session 金鑰和
`Referer` 標頭，再連同 agy 的 Google 權杖轉送給 Google。因此 agy 仍須自行登入
Google，並可在 session 中途用 `/model` 切換 Codex 和 Google 的模型。

:::caution

這會讓官方用戶端連到另一個端點，Antigravity 並不認可這種做法。請自行承擔風險。

:::

```sh
alc --codex agy                                   # 用 codex profile 的模型與強度開始
alc --codex agy --model gemini-3.8-flash-low   # 你自己的 --model 優先
```

session 一開始用 codex profile 的模型與強度，以 `--model gpt-6.2-sol-<effort>`
傳入。Codex 模型上的每一輪會以 agent `agy`、codex profile 記錄下來，所以
[`alc usage` 與 `alc tps`](./usage.md) 都會算進去。其他有 API 的 provider 也以
同樣方式透過橋接的轉譯接上 agy（見[任何 provider 接任何 agent](./providers.md#任何-provider-接任何-agent)）：
`alc --openrouter agy` 會把 profile 的模型加進 agy 的選單，標上 profile 名稱。

## 直接 API 量測

`alc --metrics <agent>` 會在支援的、由 alc 管理的端點設定位置啟用觀測，保留原生
SDK、協定、模型、參數與**上游驗證**。持續 Claude 觀測在本機這一段使用密封
helper 憑證，不是原始服務商金鑰。不加旗標的一般直接啟動維持不變。Codex
協定轉譯橋接的流量本來就會自動觀測。原生 Codex CLI 登入流量不是橋接流量。

| Agent | 支援的直接觀測設定位置 |
| --- | --- |
| Claude Code | alc 的 API-key 設定／helper 與 Anthropic 端點；經驗證的持續 host 與 AEAD 密封、綁定 route／instance 的替代憑證支援背景重啟。原生登入、無金鑰端點，或被覆寫的 helper／端點／驗證設定會被拒絕。 |
| Codex CLI | alc 產生的 HTTP Responses provider 設定，須明確傳入 `--config model_providers.alc_<profile-normalized>.supports_websockets=false`（profile 連字號改成底線）；沒帶或為 true 就拒絕。WebSocket 不被觀測、不被強制停用；一般沒加 metrics 的啟動維持不變。原生登入與原生 Ollama 整合會被拒絕。 |
| OpenCode | 選取的 alc 管理 provider 的行內端點／設定，不是自訂 provider／config 覆寫。 |
| Copilot CLI | alc 的 Anthropic 或 OpenAI 相容 BYOK 環境。 |
| Qwen Code | alc 的 Anthropic/OpenAI 分支，不含 Google/Gemini 整合。 |
| Goose | alc 的 Anthropic/OpenAI 分支，不含原生 OpenRouter/Ollama 整合。OpenAI 分拆端點含 query／fragment 時，量測會被拒絕；一般啟動維持不變。 |
| Kimi Code CLI | alc 產生的暫存 provider 設定裡的端點，不是使用者的 config／model／provider 覆寫。 |
| Pi | 不支援直接啟動觀測：端點存在持續共用的 `models.json`，alc 不會讓它指向短命的觀測器。 |
| Antigravity CLI | 不支援：agy 跑在它自己的登入上。`alc --codex agy` 下 agy 在 Codex 模型上的請求，會由 alc 的橋接自動觀測；透過 `alc mcp agy` 的執行不會記錄。 |
| Kilo CLI | 選取的 alc 管理 provider 的行內端點／設定，與 OpenCode 相同。`alc --codex kilo` 下在 Codex 模型上的請求，會由 alc 的橋接自動觀測。 |
| Aider | 目前尚未支援直連觀測。`alc --codex aider` 下在 Codex 模型上的請求，會由 alc 的橋接自動觀測。 |
| Gemini CLI | 目前尚未支援。 |
| Crush | 目前尚未支援直連觀測。`alc --codex crush` 下在 Codex 模型上的請求，會由 alc 的橋接自動觀測。 |
| OpenHands CLI | alc 為這次啟動設定的基底網址。尚未支援原生 `alc usage` 歷史紀錄。`alc --codex openhands` 的 Codex 請求會由橋接自動觀測。 |
| Mistral Vibe | alc 為這次啟動設定的基底網址。尚未支援原生 `alc usage` 歷史紀錄。`alc --codex vibe` 的 Codex 請求會由橋接自動觀測。 |
| Cline CLI | 尚未支援直連時的 `--metrics` 與原生 `alc usage` 歷史紀錄。`alc --codex cline` 的 Codex 請求會由橋接自動觀測。 |
| Hermes Agent | 尚未支援直連時的 `--metrics` 與原生 `alc usage` 歷史紀錄。 |
| Grok Build | 尚未支援直連時的 `--metrics` 與原生 `alc usage` 歷史紀錄。 |
| Junie CLI | 尚未支援直連時的 `--metrics` 與原生 `alc usage` 歷史紀錄。 |

原生 OAuth／登入，以及超出這些設定位置的明確端點／helper／config／provider
覆寫，不會被偷偷攔截；明確要求 `--metrics` 卻不安全或不支援時，會說明原因並
失敗。`--dry-run` 只描述計畫，不啟動 listener，也不寫入任何東西。Claude helper
用 runtime 裡只有擁有者可讀的 `bridge.observer-key` 驗證 host，只註冊摘要，
並密封本機憑證；host 只有在派送到固定端點時才還原上游金鑰／header。
Host 重啟後舊替代憑證收到 401，請重新執行 helper。`forward-observer-v2` 驗證
實際 host 能力，不是版本字串。新啟動用自己的世代 host，舊 host 繼續服務舊
session，不需要停止再重啟那些 session。

本機請求仍用 loopback HTTP，不是 TLS。需信任本機行程：Claude 替代憑證保護
原始金鑰，不保護遭劫持 port 上的明文請求內容。其他 agent 的短命 route 不保證
密封憑證。量測基準、成本與涵蓋限制，請見[用量](./usage.md)。

## 執行檔覆寫

把任何一個 agent 指向特定的執行檔，而不是從 `PATH` 解析：

| Agent | 覆寫用環境變數 |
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
