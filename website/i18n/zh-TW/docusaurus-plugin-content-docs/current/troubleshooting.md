---
id: troubleshooting
title: 疑難排解
sidebar_label: 疑難排解
sidebar_position: 8
description: alc 會印出哪些錯誤，以及各自要做什麼才會消失 —— 找不到 agent、provider 不相容、Codex 登入、Ollama 逾時，還有留在 Claude Code 設定裡的 GPT 模型。
keywords:
  - alc doctor
  - claude code error
  - codex login
  - ollama timeout
  - model not found
  - 中文
---

# 疑難排解

先跑 `alc doctor`。它會回報每個 agent 的執行檔、憑證狀態、每個 provider profile
以及它各自的 agent 相容性欄位、解析後的預設值、Codex 的登入狀態，還有
Antigravity CLI 的執行檔與 profile。

在終端機上它會開啟互動式檢視：側欄列出各個區塊，每個區塊依它找到的最差狀況
標上 `✓`、`!` 或 `✗`，最前面是 Summary —— 所有問題，以及各自的修正指令。每項
檢查一完成，對應區塊就會填上；`r` 重新執行檢查，`?` 列出所有按鍵（見[互動式
檢視](./usage.md#互動式檢視)）。導向管線或檔案、`--plain` 或 `ALC_NO_TUI=1` 則
改印文字報告，兩種情況的結束碼都一樣：有問題時為非零。

要給腳本讀，或一次檢查很多台機器，請用 `--json`：

```sh
alc doctor --json | jq '.ok, .issues'
```

沒有需要處理的事時，`ok` 是 true。`issues` 的每一項都有 `subject` 與 `problem`，
alc 知道怎麼修時還有 `fix`。`agents` 列出每個 agent 會啟動的程式與設定檔，沒有就是
`null`。`profiles` 只說金鑰從哪裡來（`env`、`saved`、`missing`），不含金鑰本身。
`config.toml` 讀不了時不會有 JSON：錯誤訊息會寫到 stderr，結束碼是 1。

alc 內建的設定檔在沒人使用時不算問題。等你改過它、把它設成預設或備援，或是裝了
預設使用它的 agent，缺金鑰或 Ollama 伺服器沒有執行才會列為問題。

## agent 啟動了，但一直沒有回應

金鑰被拒、位址錯誤或模型不存在時，許多 agent 會不斷重試，卻不顯示錯誤。請直接問
供應商：

```sh
alc config test <設定檔>
```

它會印出供應商回傳的錯誤，詳見[測試設定檔](./configuration.md#測試設定檔)。

## TLS 憑證的簽發者不受信任（unknown issuer）

若公司會檢查 HTTPS 流量，且公司根憑證已經安裝在這台機器上，可設定
`ALC_SYSTEM_CA=1` 讓 alc 一併信任作業系統的憑證存放區（此功能預設關閉，因為
alc 會將 API 金鑰與訂閱權杖送往模型供應商，信任裝置管理可以寫入的作業系統憑證
存放區應由使用者或公司主動決定）。用 `ALC_SYSTEM_CA=1 alc doctor --plain`
檢查：`System store` 那一列會顯示加入了幾張憑證（以及略過的張數，或改由
`SSL_CERT_FILE` / `SSL_CERT_DIR` 而非作業系統存放區讀取的說明）。

如果你改用網管提供的 PEM 憑證包，或作業系統存放區裡沒有該簽發者，請用
`ALC_CA_BUNDLE` 或 `SSL_CERT_FILE` 指向 PEM 檔，再執行 `alc doctor --plain`
確認路徑與憑證張數。兩種方式都會加進 alc 內建的根憑證清單，也可以同時使用。

alc 每個行程只讀取一次系統憑證存放區，執行中的 hub 或背景橋接程式會保留最初
讀到的內容；作業系統憑證存放區變更後，請等 session 結束再重新啟動它們。共享
session 的 `ALC_SYSTEM_CA` 由啟動該 session 的 shell 環境決定（因此新啟動的
共享 session 不需重啟 hub 就會套用），但已執行中的背景橋接程式會沿用啟動時的
環境變數。若只有 agent 連線失敗，請檢查它自己的 CA 設定，例如 Claude Code 的
`NODE_EXTRA_CA_CERTS`。詳見[企業網路](./administration.md#企業網路)。

## `'claude' is not installed or not on PATH`

alc 只啟動已經裝好的 agent。請先安裝那個 agent，或用[覆寫變數](./agents.md#執行檔覆寫)把
alc 指向某個執行檔。

## `provider '…' cannot be used with claude; Claude Code needs Anthropic Messages`

Claude Code 會透過 alc 的橋接接上 OpenAI 形式的 profile（見[任何 provider 接任何
agent](./providers.md#任何-provider-接任何-agent)），所以這個訊息代表那個 profile 沒有可以轉譯的對象：它沒有
base URL，或已經被關閉。`alc config show` 會告訴你是哪一種；對照表在
[Provider 相容性](./providers.md)。

## `provider '…' is turned off`

這個 profile 存在，但被停用了 —— 內建的 `vllm` 範本出廠就是這樣。用
`alc config upsert <profile> --enable` 把它打開；如果它還沒有模型，再加上
`--model <id>`。

## `provider '…' has no API key`

用 `alc config key <profile>` 存一把，或設定那個 profile 的 `api_key_env` 指名的
環境變數。

## Session 橋接程式回傳 401

若訊息以 `alc's session bridge requires a valid credential.` 開頭，表示請求缺少
session 金鑰或金鑰錯誤，[本機轉接器](./security.md#個別-session-的轉接器)已拒絕請求，
尚未連到供應商。先拿掉額外傳給 agent 的參數，用 alc 重新啟動一個 session。
若能正常使用，再檢查是哪項設定或啟動腳本覆寫了憑證。請勿把金鑰貼進 shell
啟動檔、設定檔或問題回報。

| Agent | 檢查項目 |
| --- | --- |
| Claude Code | 使用需要轉譯的 API 設定檔時，請保留 alc 產生的 `--settings`，讓輔助程式繼承 `ALC_CLAUDE_BRIDGE_TOKEN`。alc 會覆寫使用者和專案設定中的 `apiKeyHelper`、`ANTHROPIC_AUTH_TOKEN` 與 `ANTHROPIC_API_KEY`，不必刪除這些設定。`alc --codex claude` 另走背景橋接程式。 |
| Codex CLI | 檢查 `-c model_providers.alc_bridge.…`、`--config` 參數和 `config.toml` 的 `[model_providers.alc_bridge]`，確認是否另指定了 `env_key`、Bearer 權杖或驗證標頭。alc 設定的 `env_key` 是 `ALC_BRIDGE_API_KEY`。 |
| OpenCode | 拿掉 `--attach` 再試一次。已在執行的伺服器可能讀不到這次啟動的 `OPENCODE_CONFIG_CONTENT` 和 `ALC_BRIDGE_API_KEY`。 |
| Kilo CLI | 保留環境中的 `KILO_NO_DAEMON=1`、`KILO_CONFIG_CONTENT` 與 `ALC_BRIDGE_API_KEY`。執行中的 Kilo daemon 會忽略這次啟動的環境變數。 |
| Aider | 檢查專案的 `.env` 是否設定了 `OPENAI_API_KEY` 或 `ANTHROPIC_API_KEY`：它會換掉設定檔的金鑰，端點就會拒絕。端點本身一律來自設定檔，不受專案檔影響；可以用 `alc --dry-run aider` 查看。 |
| Gemini CLI | 若 Gemini 的使用者、工作區或系統設定檔選用或強制了 `gemini-api-key` 以外的登入方式，`alc gemini` 會拒絕啟動。請將 `security.auth.selectedType`（或 `enforcedType`）改為 `"gemini-api-key"`，或直接執行 `gemini`。 |
| Crush | 在同一目錄下用相同的 `-c` 和 `-D` 旗標執行 `alc --dry-run crush`。檢查訊息指出的檔案是否指定了模型或設定了 `providers.alc`。移除衝突的設定，或直接執行 Crush。詳見 [Crush](./agents.md#crush)。 |
| [OpenHands CLI](./agents.md#openhands-cli) | 執行 `alc --dry-run openhands`，保留 `--override-with-envs` 和三個 `LLM_` 環境變數。請檢查已儲存的額外標頭和備援模型，備援模型仍會使用自己的憑證。 |
| [Mistral Vibe](./agents.md#mistral-vibe) | 用相同的 `--workdir` 和 `--add-dir` 選項執行 `alc --dry-run vibe`。確認 `VIBE_ACTIVE_MODEL=alc`，並查看 `VIBE_PROVIDERS` 裡的 API 格式。`--model` 指定的別名或個人 agent 可能選用不同的供應商。 |
| [Cline CLI](./agents.md#cline-cli) | 執行 `alc --dry-run cline`，查看 `--data-dir` 和 `settings/providers.json` 的路徑。用相同的設定檔執行 `alc cline history` 就能查看執行紀錄。 |
| [Hermes Agent](./agents.md#hermes-agent) | 用 `alc --dry-run hermes` 確認兩個專用目錄和已遮蔽金鑰的變數。變更金鑰或位址後，請[停止原有的閘道](#hermes-agent)。 |
| [Grok Build](./agents.md#grok-build) | 用 `alc --dry-run grok` 查看獨立家目錄、模型項目和移除的變數。若無法啟動，請參閱 [Grok Build](#grok-build)。 |
| [Junie CLI](./agents.md#junie-cli) | `alc --dry-run junie` 會顯示完整的模型端點；設定檔有金鑰時，也會顯示金鑰變數的參照。同名檔案和任務引數的處理方式請見 [Junie CLI](#junie-cli)。 |
| Pi | 拿掉自行指定的 `--provider`，讓 alc 選用這個 session 的 `alc-codex-<port>`。請確認 `models.json` 的 `apiKey` 引用的環境變數 `ALC_BRIDGE_API_KEY_<port>` 使用相同的連接埠號。 |
| Copilot CLI | 檢查啟動腳本是否覆寫了 `COPILOT_PROVIDER_API_KEY`。alc 已移除繼承的 `COPILOT_PROVIDER_BEARER_TOKEN` 和 `COPILOT_PROVIDER_API_KEY_COMMAND`。 |
| Goose | 保留 alc 設定的 `OPENAI_API_KEY`。檢查 alc 清除 `OPENAI_CUSTOM_HEADERS` 後，啟動腳本是否又加了驗證標頭。 |
| Qwen Code | 拿掉自行指定的 `--auth-type`，讓 alc 選用 `openai` 並傳入該 session 的 `OPENAI_API_KEY`。 |
| Kimi Code CLI | 拿掉 `-m`／`--model`（這會改選 `~/.kimi-code/config.toml` 裡的別名並繞過 alc profile），並確認安裝的是 Kimi Code CLI（`@moonshot-ai/kimi-code`），而非已封存的 `kimi-cli`。 |
| Antigravity CLI（`agy`） | 保留 `CLOUD_CODE_URL` 的網址路徑第一段，不能用標頭代替。分享 agy 的日誌前，請先遮蔽這段路徑。 |

## OpenCode

- **`defines provider.<id>`** — 從訊息指出的專案檔案移除該供應商的設定。
  即使只替某個模型指定網址，也可能覆寫設定檔的網址。
- **`references <key variable>`** — 移除引用訊息中金鑰變數的 `{env:...}`。
  其他供應商可能在產生標題或處理對話時收到這把金鑰。
- **`references {file:/proc/...}`** — 移除這個檔案引用。`/proc/` 下的檔案
  可能包含行程的環境變數。
- **`cannot check a non-UTF-8 OpenCode directory in --dir`** — 請把路徑當成
  獨立參數傳入，寫成 `--dir <path>`。

OpenCode 也會讀取 Git 儲存庫上層目錄的設定，請確認訊息中的完整路徑。
如果想沿用專案的設定，請在信任的專案中直接執行 `opencode`。

## Qwen Code

**`defines modelProviders`** — 移除工作目錄下 `.qwen/settings.json` 的
`modelProviders` 項目，或在信任的專案中直接執行 `qwen`。
`fastModel` 選用的其他模型也可能收到金鑰。實測 Qwen Code 0.31.0
即使加上 `--openai-base-url`，仍會使用專案指定的網址。

**`has a modelProviders entry for <model>`** — 你自己的 Qwen 設定定義了
Qwen Code 啟動時要用的模型，Qwen Code 會改用該項目的網址，而不是設定檔
的網址。請替該項目改名、改用該項目沒有定義的模型，或直接執行 `qwen`。

**`has a modelProviders entry that fastModel selects`** — `fastModel`（寫在
你的設定或專案的設定都算）把快速模型的請求交給你的某個項目，而該項目
沒有自己的金鑰。實測 Qwen Code 0.31.0 會把設定檔的金鑰送到該項目的網址。
請讓該項目的 `envKey` 指向放有它自己金鑰的環境變數、移除 `fastModel`，
或直接執行 `qwen`。變數裡放的若是設定檔的金鑰，不算它自己的金鑰。

## alc 無法檢查 OpenCode 或 Qwen Code 的設定檔

**`cannot resolve`** — 請確認工作目錄和參數指定的專案目錄仍然存在，
且你有權限存取。

**`cannot check <path>`** — 請確認訊息中的路徑指向可讀取的一般檔案，
且 JSON 格式正確。兩種檢查都允許註解，只有 OpenCode 允許在最後一項
後面加上逗號。請在同一個目錄，用相同的設定檔和參數重新執行
`alc --dry-run opencode` 或 `alc --dry-run qwen`。

## Pi

如果你用的是 alc 3.16.0 或更早的版本，搭配低於 0.77.0 的 Pi，供應商可能會
回傳 HTTP 401。這時 Pi 會把 `$ALC_PROVIDER_API_KEY` 這串文字當成金鑰送出。
請升級 alc。

## Junie CLI

**`… would replace the model profile alc supplies`。** Junie 會優先使用自己家目錄
或受信任專案中的同名模型檔，金鑰可能因此送到該檔案指定的位址。
請移除錯誤訊息中列出的檔案，或直接執行 `junie`。即使專案尚未受信任，alc 也會檢查。

**cannot pass `@file` through `alc junie`。** Junie 會從該檔案讀取其他選項。
若任務文字以 `@` 開頭，請用 `alc junie -- @文字` 或 `alc junie --task=@文字`。

**`Environment variable … is not set`。** 自訂模型引用的環境變數沒有設定時，
Junie 會顯示這則訊息。alc 的模型檔若引用 `ALC_JUNIE_API_KEY`，alc 就會設定它，
你不必自行設定。

**`The model returned an unexpected response format`。** 模型回應時沒有呼叫工具。
請選用支援工具呼叫的模型。Junie 會呼叫 `submit` 來結束任務。

## Grok Build

**啟動了其他 `grok` 程式。** npm 套件 `@vibe-kit/grok-cli` 使用相同的執行檔名稱。
請將 `ALC_GROK_BIN` 設為 xAI 的 Grok Build 路徑。用 `alc -p lab grok -p "你好"`
選用 `lab` 設定檔並送出單次請求。

**啟動遭拒。** 如果 alc 指出 `config.toml` 格式有誤，請修正該路徑下的 TOML。
alc 會保留原檔。在 Unix 上，`/etc/grok/requirements.toml` 可以指定必須使用
的模型。若要沿用組織的設定或使用[遭拒的選項或指令](./agents.md#grok-build)，
請直接執行 `grok`。若要使用 Codex 登入，請改用其他 agent。Grok 需要有自己位址的設定檔。

## Hermes Agent

**背景程式仍保留原本的設定。** 變更設定檔後，alc 發現 `gateway.pid` 仍存在，
且原有的 `config.yaml` 與新內容不同。請先關閉使用此設定檔的其他 `alc hermes`
session，將下列指令中的 `lab` 換成設定檔名稱，停止閘道後再試。

```sh
alc --provider lab hermes gateway status
alc --provider lab hermes gateway stop
alc --provider lab hermes
```

若程式異常結束後留下 PID 檔案，也可以用同一個停止指令清除。alc 不會自行終止背景程式。

**旗標遭拒。** `alc hermes --provider lab` 會選用 alc 的設定檔。
在 `alc hermes chat --provider lab` 中，這個旗標則屬於 Hermes。
請將設定檔選項移到 `hermes` 前面，簡寫為 `alc -p lab hermes`。
若需要 Hermes 自己的 `--profile`、`--base-url`、`--api-key` 或
[其他遭拒的選項](./agents.md#hermes-agent)，請直接執行 `hermes`。
縮寫的選項（例如 `--base` 或 `--mod`）同樣會被拒絕，請寫出完整名稱。

**看到「Managed by your administrator」。** 在 alc 指定 `HERMES_MANAGED_DIR`
的專用家目錄中，這段提示指的是 alc 寫入的管理設定。如果組織已設定
`HERMES_MANAGED_DIR`，或 Unix 上已有 `/etc/hermes` 目錄，alc 會拒絕取代
既有的管理設定。請直接執行 `hermes` 以沿用組織的設定。

## Cline CLI

**資料夾尚未受信任。** 即使 alc 指定了資料目錄，Cline 仍會讀取
`~/.cline/data/settings/trusted-workspaces.json`。若信任這個專案，請先在終端機
切換到該目錄，直接執行 `cline`，確認信任提示後再重試單次任務。
alc 不會設定 `CLINE_TRUST_WORKSPACE=1`。

**alc 拒絕旗標。** 請把 alc 的 `-p <設定檔>` 或 `--provider <設定檔>` 放在
`cline` 前面。放在後面時，`-p` 代表規劃模式，`-t` 設定逾時秒數。
`-P`／`--provider` 和 `-k`／`--key` 會覆寫設定檔的連線資訊。重複指定
`--data-dir` 會改變設定檔位置。若需要這些選項或[其他不支援的指令](./agents.md#cline-cli)，
請直接執行 `cline`。

**Anthropic 回報路徑錯誤。** Cline 只會附加 `/messages`。請確認產生的 `anthropic`
設定中，`baseUrl` 結尾有且只有一個 `/v1`。若缺少這一段，alc 會自動補上。
請修改 alc 設定檔，因為下次啟動時 alc 會重寫這個檔案。

**任務持續發出請求。** 模型可能只回覆純文字，沒有呼叫 Cline 的任務完成工具。
可用 `-t 60` 或 `--timeout 60` 將執行時間限制在 60 秒內。

## Mistral Vibe

**alc 指出專案的 agent 檔案有問題。** 請檢查訊息指出的 `.vibe/agents/*.toml`，
檔案可能在工作目錄或額外加入的目錄中。請修正讀取或 TOML 格式錯誤。若要讓 agent
使用設定檔指定的模型與供應商，請移除最上層的 `active_model`、`models` 或 `providers`。
檔案也可能位於專案的 `.vibe/config.toml` 用 `agent_paths` 列出的資料夾。
拿掉 `--trust` 也不會略過檢查，因為在 session 途中選擇信任資料夾後，Vibe 就能載入檔案。

**alc 指出 `.vibe/config.toml` 提到 `ALC_VIBE_API_KEY`。** 專案自訂的供應商會因此
收到設定檔的金鑰。請從專案的設定檔移除這個名稱，或讓專案的供應商改用自己的金鑰變數。

**請求失敗。** 實測 Vibe 3.2.7 在模型請求失敗時回傳結束狀態碼 2，設定錯誤時回傳 1，
成功時回傳 0。請確認端點支援選用的 API。Responses 的格式名稱是 `openai-responses`。
使用 Anthropic 時，Vibe 會先向 `/v1/models/<model>` 查詢模型，再送出 `/v1/messages` 請求。

## OpenHands CLI

**找不到 `authlib`。** 2026-12-22 在 macOS 上以 `uv tool install openhands --python 3.12`
全新安裝 OpenHands CLI 1.16.0 後，啟動時出現
`ModuleNotFoundError: No module named 'authlib'`。實測改用以下指令安裝後即可啟動。

```sh
uv tool install openhands --python 3.12 --with authlib
```

**請求失敗，結束狀態碼卻是 0。** 實測模型端點回傳 HTTP 400 時，OpenHands CLI 1.16.0
在 `--headless` 模式下仍以狀態碼 0 結束。自動化腳本判斷執行結果時，也要檢查輸出中
是否有模型錯誤。

**端點不支援選用的 API。** OpenHands 會依 `openai/` 後面的模型名稱選擇 Chat Completions
或 Responses。實測 `o3` 走 `/chat/completions`，`GPT-5.2` 走 `/responses`。
若端點只支援另一種 API，就會顯示端點回傳的錯誤。請用 `alc --dry-run openhands`
檢查 `LLM_MODEL` 和 `LLM_BASE_URL`，選擇彼此相容的模型和端點。只在設定檔中切換
`openai-chat` 和 `openai-responses`，無法強制 OpenHands 改用另一種 API。

## `Codex credentials were not found`

執行 `codex login`，然後再試一次。設定檔若指定了 `codex_home`，登入時要把
`CODEX_HOME` 設成那個資料夾。[`alc usage`](./usage.md) 和 `alc doctor` 會告訴你哪些登入還有效。

## `provider profile or kind 'antigravity' was not found for agy`

你的 `config.toml` 是 Antigravity CLI 出現之前的 alc 寫的，所以裡面沒有
`antigravity` profile。把它加上，`alc agy` 就能跑：

```sh
alc config upsert antigravity --kind antigravity
```

在你加上之前，`alc doctor` 會以警告的形式給出同一個提示，`alc config` 的
Agent defaults 畫面也會。

## `is not compatible with agy`

agy 原生跑在 `antigravity` 這個 kind 上，也能透過 alc 的橋接跑在其他任何有 API
的 provider 上（見[任何 provider 接任何 agent](./providers.md#任何-provider-接任何-agent)）。這個訊息代表那個
profile 沒有可以轉譯的對象 —— 沒有 base URL，或已經被關閉。`alc config show` 會
告訴你是哪一種。

如果你自己已經有一個名叫 `antigravity` 的 profile，請保留它：
`alc config upsert antigravity` 會把它改寫成新的 kind，base URL 和模型都會不見，
所以這時 alc 不會建議這個指令。改用別的名字加上這個登入，並把它設成 agy 的預設：

```sh
alc config upsert google-agy --kind antigravity
alc config set-default agy google-agy
```

## `provider 'antigravity' is agy's own Google login, which only the Antigravity CLI may use`

你在 `antigravity` profile 上啟動了 agy 以外的 agent —— `alc --agy claude`、
`alc --agy opencode`、`alc -p antigravity pi`，或是舊版 alc 存下的 `[defaults]`
設定。Antigravity 的[服務條款](https://antigravity.google/terms)禁止其他工具用
agy 的 Google 登入，所以 alc 不再讓其他 agent 經由它連線（見
[Antigravity](./providers.md#antigravity)）。請用 `alc agy` 執行 agy 本身，或讓那個
agent 留在其他 provider 上，再把工作交給 agy：

```sh
alc claude --with-agy                  # Claude Code，把 agy 當成 MCP 工具
claude mcp add agy -- alc mcp agy      # 或把這個伺服器加進任何 MCP 用戶端
```

要讓已存的預設值不再指向那裡，請替那個 agent 換一個 provider，例如
`alc config set-default claude codex`。

## `agy was denied: Bash`

`alc mcp agy` 的工具結果最後附上「agy was denied: Bash. Headless agy cannot ask
for permission; the user can allow it under permissions.allow in agy's
settings.json」。agy 在那裡以無頭模式執行（`agy --print`），沒辦法在執行 shell
指令前詢問，所以會拒絕。請在 agy 自己的 `settings.json` 的 `permissions.allow`
底下，允許你要讓 agy 執行的指令；alc 從不傳入 `--dangerously-skip-permissions`。

## `--with-agy hands tasks to the Antigravity CLI, but 'agy' is not installed`

`alc claude --with-agy` 需要 `agy` 在 `PATH` 上。請安裝 Antigravity CLI，並執行
一次 `agy` 登入。缺少 agy 時，`alc mcp agy` 的 `agy` 工具也會以錯誤回傳同樣的建議。

## Antigravity 上的背景 session 被拒絕

舊版 alc 替 Antigravity 登入寫下的背景橋接路由已經無法解析，所以停在這種路由上的
session 會被拒絕。請在其他 provider 上重新開始那個 session。

## Auto 模式說伺服器端檢查無法使用

升級 alc 並開啟新的 session。不需要額外旗標；已在執行的背景 session 會保留啟動時
的設定。除了 `anthropic` 這個 kind，alc 在每個 provider 上都會讓 Claude Code 的
本機分類器跑在 profile 的模型上，所以 Auto 模式仍然可用，分類器請求使用的是那個
provider 的額度 —— 經過橋接時就是 Codex 額度。如果訊息仍然出現，請檢查你自己的
`--settings` 是否覆寫了 alc 的預設值，例如設定了 `ANTHROPIC_DEFAULT_SONNET_MODEL`
或 `CLAUDE_CODE_AUTO_MODE_SERVER`。[Auto 模式在每個 provider
上都能用](./providers.md#auto-模式在每個-provider-上都能用)與
[Auto 模式與提示快取](./codex-to-claude.md#auto-模式與提示快取)說明這個備援方式。

## `CACHED` 是零或 `—`

`0` 是上游實際回報的數值；`—` 表示 alc 無法判定。快取重用會自動設定，但仍是盡力
而為；可重用的提示前綴改變或到期時，未命中是正常的。詳情請見
[用量](./usage.md#各-provider-與-agent-的用量)與
[Auto 模式與提示快取](./codex-to-claude.md#auto-模式與提示快取)。

## Ollama profile 出現 `API Error: Request timed out`（或 `500`）

模型沒能在 Claude Code 放棄之前，讀完那個 25k 到 40k tokens 的第一個請求。alc 會為
Ollama、llama.cpp 與 vLLM profile 設定 `API_FORCE_IDLE_TIMEOUT=0`、
`API_TIMEOUT_MS=1800000` 與 `CLAUDE_STREAM_IDLE_TIMEOUT_MS=1800000`，讓它
願意等下去；而重試本來就會從 Ollama 的 prompt cache 接續，所以不管走哪一條路，
session 通常在第二次嘗試就會開始。

想讓第一輪不只是撐得過去，而是真的快，請看[本機模型](./local-models.md)。先看
`alc doctor` 的 **Ollama** 區塊：模型必須已經 pull 下來、能呼叫工具，而且 context
至少 64k。

## llama.cpp 或 vLLM 回傳 `500 System message must be at the beginning`

模型的 chat template 拒絕了一則不在最前面的 system 訊息，而 Claude Code 碰到它不
認得的模型就會送出這種訊息。alc 會替 `llamacpp` 與 `vllm` profile 關掉這個行為；
會看到這個錯誤，表示 Claude Code 是用別的方式跑在這種伺服器上，或是跑在 `custom`
profile 上。請改用 `llamacpp` 或 `vllm` profile，或自己設定
`CLAUDE_CODE_MODEL_CAPABILITIES=-mid_conv_system,-mid_conv_tool_change`。
細節見[本機模型](./local-models.md#為什麼多了兩個設定)。

## Ollama 回傳 `404 model 'claude-…' not found`

Claude Code 向伺服器要了一個它自己的 model ID，通常是透過它拿來做背景工作的
`haiku` 別名。alc 會把 Ollama profile 的每個別名都釘在 profile 的模型上；請把那個
profile 的 `small_model` 設成一個你真的 pull 下來的模型。

## 模型清單看起來過期了

模型清單每天向你的 ChatGPT 帳號同步一次，Codex 一升級也會立刻再同步一次。要現在
同步：

```sh
alc models --refresh
```

`alc models` 會說出這份清單是從哪裡來的。出現 `fallback:` 那一行，代表帳號這一
關問不到，改由已安裝的 Codex CLI 回答——舊版 Codex 看得到的模型比你的帳號實際跑
得動的少，所以那一行要先看。標示為來自 `the catalog alc ships` 的模型，是回答的
那一方沒有列出、由 alc 補回去的：alc 內建的清單是底線，所以某一方回答得不完整，
只會讓清單不夠新，不會讓你少一個模型。

## `the model may not exist or you may not have access to it`

有兩種成因。

**留在 Claude Code 設定裡的 GPT 模型。** 一個 session 最後落在哪個模型，就會被寫進
`~/.claude/settings.json`，成為你之後新 session 的預設值，而之後直接跑的 `claude`
前面並沒有轉接器。alc 會在轉接過的 session 結束時把那個欄位放回去；session 被直接
砍掉時，下一個 `alc` 指令會把你原本的值放回去。你現在還找得到的，是手動設進去的值、
1.8.0 以前的 alc 留下的值，或是在另一個 `--config-dir` 底下跑的 session 留下的值。

```sh
alc doctor            # repairs a killed session's leftover and says so; names any other
alc --codex claude    # clears it on exit; alc passes the model itself
```

**還在跑舊版本的 hub。** hub 的設計本來就是比終端機活得久，所以它也會比一次升級活
得久，而 alc 寧可拒絕，也不會把需要轉接的 session 交給版本不同的 hub。`alc doctor`
會指出落後的那一個：

```sh
alc hub stop
```

## Your apiKeyHelper script is failing

alc 產生的設定檔指定了 `alc claude-credential` 作為憑證輔助程式。
如果輔助程式沒有印出憑證就結束，Claude Code 就會顯示這則訊息。

- **缺少 session 金鑰。** 使用需要轉譯的 API 設定檔時，請透過 alc 重新啟動
  Claude Code，讓輔助程式取得啟動時的環境變數。
- **沒有登入 Codex。** 執行 `codex login`，然後再試一次。
- **一把只有某個 shell 知道的 key。** key 放在環境變數裡的 profile，只有從那個
  shell 啟動的 session 讀得到，別的都讀不到，所以之後才開始跑的背景 session
  問了也拿不到東西。請用 `alc config key <profile>` 把它存起來。
- **橋接起不來。** `alc bridge serve` 會在這個終端機裡直接跑它，並印出它為什麼
  起不來。
- **一條不見了的 route。** 橋接手上那個 Codex profile 的紀錄被刪掉了；跑一次
  `alc --codex claude` 就會重新寫回去。

`alc doctor` 一次就會回報登入狀態、存下來的金鑰與橋接。這個 helper 永遠不會退
回去用你的 Claude 登入：一個由 alc 設定好的 session，要嘛連上你指定的那個
provider，要嘛直接說它做不到。

## 橋接換了位置之後，背景 session 連不上

世代橋接記住的 port 是固定設定／origin 的一部分。Host 關著時若被無關的程式
佔走，alc 會失敗，不輪替 token 或改寫 origin。請解決衝突的 listener，不要只
為了更新停掉另一個執行中的 alc 世代。第一次分配可以用 ephemeral port，
`alc sessions` 會顯示不同 owner 與各自的連結。

Legacy 保留舊的 port 遷移行為；legacy 橋接若改用新 port，只需讓受影響的
legacy session 讀到新位置：

```sh
claude respawn <id>
```

alc 更新本身不搬動舊 session，也不要求重啟它們。

## 我派出的 session 是 Anthropic 在回答，不是 Codex

agent view 屬於你當初從哪一個 Claude Code 打開它。從一個普通的 `claude agents`
派出工作，拿到的就是用你 Anthropic 登入的普通 Claude Code session，不管 alc
在另一個終端機裡做著什麼。請改成透過 alc 打開 agent view：

```sh
alc --codex claude agents
```

那些 session 帶著 alc 寫出來的那份設定檔，而且 Claude Code 每一次重新啟動它們
時都還帶著。其餘的都在[背景 session](./background-sessions.md)。

## 每一次 Codex 或本機伺服器執行都出現的兩則提示

每一次在 Codex profile，或在 Ollama、llama.cpp、vLLM profile 上以 print 模式執行，
都會往 stderr 寫兩行：一行是
`CLAUDE_CODE_DISABLE_1M_CONTEXT is set, but the 200K limit isn't enforced for <model>`，
另一行是 `[claude-code:unrecognized_model]`。兩行都是 Claude Code 在告訴你，它
不認得 alc 交給它的那個 model id —— 而這正是重點：那是一個 Codex 或本機模型。它們是
診斷訊息，不是錯誤；session 是好的。

有兩種記載過的解法，alc 兩種都不用。一筆 `modelOverrides` 設定會讓 Claude Code
在算 context 預算時把那個 Codex id 當成 Claude 模型，反而毀掉 alc 以
`CLAUDE_CODE_MAX_CONTEXT_TOKENS` 傳給它的、真正的 Codex window。
`CLAUDE_CODE_AUTO_COMPACT_WINDOW` 則會把 session 釘在 200K 來讓第一行閉嘴，
然後狀態列上的那個百分比就不再有任何意義。

## `/model` 說 `ANTHROPIC_MODEL` 蓋過我的選擇

在一個 alc 的 session 裡挑模型，會回你兩行，第二行是一個警告：

```text
Set model to GPT-6-Astra and saved as your default for new sessions
ANTHROPIC_MODEL is set to GPT-5.6-Sol — new sessions use that while it is set
```

兩行都是真的。你挑的那個只對你正在用的這個 session 有效，而 alc 會替它啟動的
每一個 session 把模型釘住，所以之後再跑一次 `alc --codex claude`，起點又會是
alc 的模型，而不是你挑的那一個。要改的是 alc 從哪一個模型起跑：

```sh
alc --codex claude --model gpt-6-astra
alc --codex claude --model gpt-6-astra --save
```

## 用腳本盯著一個背景 session

`claude agents --json --all` 同時帶有 `state` 與 `status`，而會告訴你工作做完了
沒有的是 `state`：`working` 會變成 `done`。`status` 只會從 `busy` 變成 `idle`。

一段你用 `←` 送到背景的對話，最後會停在 `state: "blocked"` —— 卡片上寫的是
「Needs input」—— 而不是 `done`，因為它是一個還活著、正在等你下一句話的
session。

## `alc update` 找不到釋出的壓縮檔

1.4.0 之前裝好的版本，會找已不再發布的第二個執行檔。請用 2.0.1 以上的安裝器遷移到
穩定入口；Windows 若鎖住舊執行檔，請延後或並排安裝，不要停止執行中的工作。
見[首次遷移](./getting-started.md#從舊-alc-首次遷移)。

## `alc tps` 沒有量測列，或舊列全部 `N/A`

舊 v1/v2 turn、啟動、原生歷史與累計 checkpoint 沒有實際觀測的請求時間。
它們不是速度為零的請求，也無法事後還原 TTFT/TPS。CLI 更新後，重用的舊橋接
仍可能繼續寫這類 turn。

預設報告在排序／limit 前先選有 timing 的 `Request`，涵蓋計數說明排除的歷史。
要查看它們：

```sh
alc tps --include-unmeasured --source all --json
```

後續量測請在新世代開新 session，host 必須宣告 `request-metrics-v3`。既有舊
host／session 可以繼續跑。即使是有量測的失敗／取消或沒有 usage 的請求，個別
數字仍可能無法計算；見[時間定義](./usage.md#ttft-與每秒-token-數)。

## Windows 遷移是待處理，不是完成

舊 2.0.0 自我更新使用退出後 finalizer；新 payload 不能追溯改變舊 updater。
請用 2.0.1 以上的安裝器建立穩定入口。舊入口被鎖住時會明確失敗，保留已驗證 payload
供重試，不排程新 finalizer、不殺行程，也不切換 active。等舊行程自然結束，
或改用另一個 `ALC_INSTALL_DIR` 並排安裝，明確呼叫該路徑。完成首次建立後，
更新只啟用 manifest，不替換入口；Windows 上新世代第一次執行時才把入口換成自己的
副本（見[更新](./getting-started.md#更新)）。

## 本機更新 bundle 驗證失敗

請完整保留 `alc update --download-only BUNDLE_DIR` 產生的目錄；目標須為新建或
空目錄，各 bundle 分開保存。
`alc update --from BUNDLE_DIR --offline` 不查 GitHub、不連網，啟用前以有界驗證
核對中繼資料、壓縮檔檢查碼、平台與包內執行檔版本。不繞過不符的驗證，也不執行
bundle 裡的腳本；請為此平台取得新的已驗證 bundle。驗證失敗不改 active 世代。
回滾需要保留的世代，不回滾設定／憑證，也不重啟 host。

## 停止 host 或 session 前綴有歧義

`alc sessions` 列出 legacy 與各世代的 owner 及其頁面 URL。請用完整 session ID，
或全域 `--runtime <id|legacy>` 指定目標 owner。多個 owner 執行中時，`hub stop`
與 `bridge stop` 要明確指定目標。停止橋接可能中斷長請求；`hub stop --drain`
會結束它的 session。不要把它們當作更新步驟。

## 在 `alc config` 裡找不到共享設定

它在第三個畫面 —— `Tab`、`Shift+Tab` 或直接按數字鍵，就能在 `1 Providers`、
`2 Agent defaults` 與 `3 Sharing & remote` 之間切換。預設共享、綁定位址與權限上限
都在那裡。

在 TUI 之外，`alc remote auto-share on` 設定的是同一個東西，`alc remote status`
會回報它。某一列顯示 `on (inactive)`，代表共享本身是關的：請執行 `alc remote on`。

## `alc doctor` 顯示 `max_permission` 無效

`plan (invalid max_permission "everything")` 表示 hub 啟動時會採用最嚴格的權限上限。
請將 `remote.toml` 的 `max_permission` 設為 `plan`、`ask`、`auto-edit`、`auto`
或 `full`。省略時預設採用 `auto-edit`。用 `alc remote status` 檢查設定，
等 session 結束後再重新啟動該 hub。詳見[權限模式](./remote-control.md#權限模式)。

## `alc remote token --rotate` 的結束代碼為 1

請先查看失敗原因。在確認更換成功前，請當作舊權杖仍然有效。若 alc 顯示無法更新
執行中的 hub，只更換了網頁的權杖檔，hub 仍會接受舊連結、拒絕新連結。
請關閉對外開放的通道，用 `alc sessions` 找出該 runtime。等 session 結束後，
執行 `alc --runtime <id|legacy> hub stop`，
再用該 runtime 的執行檔更換一次權杖，然後重新啟動 hub。
若用環境變數指定權杖或遇到檔案錯誤，請見[更換連結](./remote-control.md#更換連結)。

## `alc supports Codex 0.177.3 or newer`

已安裝的 Codex CLI 比 alc 支援的最舊版本還舊時，`alc doctor` 會在 **codex**
那一列標出警告：
`` (0.177.2) · alc supports Codex 0.177.3 or newer · run `codex update` ``。
alc 隨 Codex 為新模型更新而跟進，不為舊版保留相容，所以解法是升級：
`codex update`。alc 不會拒絕：較舊的 Codex 仍然可以啟動，這一列也不算進摘要裡的
問題。Codex 沒有印出版本，或印出 alc 讀不懂的版本時，這一列只顯示它找到的內容，
不會猜測。

## `--mux needs pairmux 1.10.0 or newer`

`--mux` 讓 agent 跑在 pairmux 裡，需要 PATH 上有 **1.10.0 以上**的 pairmux，或
`ALC_PAIRMUX` 指定的執行檔。完全找不到時，alc 會直接說，並附上安裝指令；找到的版本
太舊時，它會說 `` `--mux` needs pairmux 1.10.0 or newer, and the pairmux alc found is X.Y.Z, at … ``，
後面接著能修好這個安裝的那一個指令：用 uv 裝的是 `uv tool upgrade pairmux`，Homebrew
cask 是 `brew upgrade --cask pairmux`，其他來源是 `uv tool install --force pairmux`；
若是 `ALC_PAIRMUX` 指定的，則是把 `ALC_PAIRMUX` 指向較新的版本。安裝或升級後，開一個
新的終端機：

```sh
uv tool install pairmux                                  # or: uv tool upgrade pairmux
brew install --cask treeleaves30760/pairmux/pairmux      # macOS (or: brew upgrade --cask pairmux)
```

或使用 [pairmux.treeleaves30760.com](https://pairmux.treeleaves30760.com) 上的安裝器。
`alc doctor` 的 **pairmux** 那一列會告訴你找到哪一版、在哪裡，以及同樣的修法，`alc --dry-run --share --mux <agent>`
則會印出一行 `mux:`，說明 session 能不能啟動。不想裝的話，拿掉 `--mux` 就好，
[遠端控制](./remote-control.md)不靠它也能用，只是尺寸會是你終端機的，頁面則把 agent
的畫面縮放到放得下。

## `the running hub (alc …) predates --mux`

這個 hub 是較舊、還不認得 `--mux` 的 alc 啟動的。等它的 session 都結束後執行
`alc hub stop` 再試一次，或拿掉這個旗標。

## `--mux` session 很久才出現，或一直沒出現

`--mux` 啟動的每一步都在等某個 pairmux 指令——`pairmux version`、`pairmux new`
（它同時會啟動這個 session 的伺服器）、hub 自己的 attach，以及失敗時的
`pairmux kill`——而每一步都有上限：短的 30 秒，`pairmux new` 90 秒，停止 60 秒。
超過上限的那一步會被停掉，`alc --share --mux` 會印出是哪一步，而不是一直等下去。
等了五秒之後，alc 會說它在等，並說 hub 的日誌在哪裡：runtime 的 run 目錄裡的
`hub.log`（訊息裡有完整路徑）。hub 會在那裡為 `--mux` 啟動的每一步寫一行花了多久，
五秒後還在跑的步驟也寫一行，每次失敗的啟動和原因也都寫下來——所以很慢或卡住的
啟動事後可以讀回來。日誌只有 alc 和 pairmux 自己的訊息，絕不包含啟動的環境變數或
參數。`hub.log` 達 512 KiB 後，下次寫入時會先把舊檔改名為 `hub.log.1`，
再開始寫入新的日誌。

## 輸出裡的機密資料

`alc --dry-run` 會遮蔽 API key 與 auth token，`alc config show` 只會顯示某個 profile
有沒有金鑰，而 `alc usage` 不管哪一種憑證都不會印出來。hub 會遮蔽共享畫面中的
session 金鑰。agy 自己的日誌可能會記下網址路徑中的金鑰，分享前請先遮蔽這段路徑。

## `alc doctor` 檢查哪些項目

`alc doctor` 會回報環境與憑證路徑、全部十九個 agent 的執行檔（包括 Codex 的版本；
比 [alc 支援的最舊版本](#alc-supports-codex-01773-or-newer)還舊時會提出警告）、每個 provider
profile 對照全部十九個 agent 的結果、解析後的各 agent 預設值、殘留在
`~/.claude/settings.json` 裡被釘住的 GPT 模型、Codex 橋接的模型、推理強度、
context window 選擇與 `codex login` 狀態，以及 Antigravity CLI：agy 執行檔、
profile、模型清單來源、一行說明其他 agent 透過 `alc mcp agy` 把任務交給 agy，
以及一行暗色警告：`alc --codex agy` 會改動官方用戶端的端點，Antigravity 並不
認可。alc 從不讀取 agy 的登入，所以沒有登入那一列。

它也會把已啟用的 Ollama、llama.cpp 或 vLLM profile 拿去對照執行中的伺服器（見
[本機模型](./local-models.md)），檢查 `--mux` 會用到的 pairmux，以及遠端控制的
現況 —— 最後印出一份問題摘要，每一項都附上修法；只要找到其中一個問題，就會以
非零狀態結束。

較慢的檢查（Codex 的版本與登入、每台本機模型伺服器、pairmux）會同時進行，報告仍
依上述順序印出，所以 `doctor` 花的時間約等於最慢的那一項，而不是全部加總。
沒在執行的本機伺服器，查一下幾乎不花時間：在 Windows 上，連到本機一個沒人監聽的
連接埠，通常要重試兩秒才會被拒絕；alc 詢問時不做這些重試，答案約一毫秒就回來。
有在執行、只是回應慢的伺服器，仍有完整的逾時時間。用本機設定檔啟動 agent 時會先向
伺服器詢問 context window，也是一樣。
`doctor` 也會完整重新雜湊執行中的 alc 執行檔：一般指令最多採信已記錄的雜湊一天，
而且只在檔案大小、各時間戳與識別都沒變的期間（見[更新](./getting-started.md#更新)），
而 `doctor` 與 `alc update`、`--rollback` 一樣，是從頭檢查是否不符的地方。不符時，
「Agent binaries」底下的 `alc` 會是失敗列並附上處理方式，`doctor` 以 1 結束。

## `provider '…' falls back to '…', which cannot be used`

你啟動的 profile 列了一個 alc 在這個 shell 裡用不了的[備援](./configuration.md#備援-profile)：
它沒有 API 金鑰、沒有指定模型、找不到它的 Codex 登入，或它是和這個 session 同一個
登入的 `codex` profile。冒號後面的訊息會說明是哪一種。請修好那個 profile，或用
`alc config upsert` 加上 `--fallback ''` 把它從清單拿掉。

`alc bridge status` 印出 `fallback  codex's fallback … could not be set up`，是背景
橋接針對它自己的環境說同一件事：通常是金鑰只存在於背景橋接從沒看到的環境變數裡。
用 `alc config key` 把它存起來，再執行 `alc bridge stop`，讓下一個 session 啟動的
橋接能讀到它。
