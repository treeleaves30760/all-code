---
id: security
title: 安全性總覽
sidebar_position: 7
description: alc 將金鑰和用量紀錄存在哪裡，誰能連到橋接程式與遠端 hub，以及哪些資料會送出本機。
---

# 安全性總覽

請用擁有專案檔案的帳號執行 alc。**拿到操作連結的人可以在每個共享 session 裡
輸入指令，還能安裝並啟用 mod。其他人開啟該 hub 的網頁時，瀏覽器就會執行
這些 mod 的 JavaScript。** 若發現疑似漏洞，請依照[私下通報流程](https://github.com/treeleaves30760/all-code/blob/main/SECURITY.md)處理。

## 需要信任哪些人和程式

| 對象 | 能看到或操作的範圍 |
| --- | --- |
| 你和以你身分執行的程式 | 你可以選擇執行檔、設定檔、端點和金鑰。以你身分執行的程式能讀取或更換這些檔案，在部分系統上也能從 agent 的環境變數取得該 session 的橋接金鑰。 |
| Agent CLI 和它呼叫的工具 | 使用你的作業系統權限與工作目錄。工具是否需要核准、是否在沙箱中執行，由 agent 控制。共享時，hub 會將環境變數連同橋接憑證傳給 agent，但會移除指定 hub 權杖的三個變數。加上 `--mux` 後，pairmux 也會處理終端機的輸入與輸出。 |
| 模型供應商 | 收到的請求可能包含原始碼、提示詞、工具執行結果和先前的對話。當額度不足時，[備援設定檔](./providers.md)可能把這一輪送到另一個帳號或供應商，請逐一檢查。 |
| 額外加入的 CA 簽發者（`ALC_CA_BUNDLE`、`SSL_CERT_FILE`、`ALC_SYSTEM_CA=1`） | 僅在主動啟用時生效。掌握你額外加入的 CA，或在啟用 `ALC_SYSTEM_CA=1` 時掌握作業系統憑證存放區內根憑證的人，可以替供應商與更新主機簽發憑證並檢視連線內容，包含 API 金鑰、訂閱權杖、提示詞與回覆。 |
| 同一台機器上的其他使用者 | 能連到 loopback 連接埠，透過 `/healthz` 確認轉接器是否在執行。要透過轉接器呼叫模型、消耗你的額度，必須有該 session 的金鑰。 |
| 遠端檢視者 | 看得到 agent 顯示的內容，包括未公開的程式碼和 hub 還保留的輸出。持有操作連結的人還能透過 agent 以你的身分執行工作。 |

## 檔案位置與權限

以下路徑以[設定目錄](./configuration.md)為起點。macOS 和 Linux 使用
`$XDG_CONFIG_HOME/alc` 或 `~/.config/alc`。Windows 使用 `%APPDATA%\alc`，
沒有設定時改用 `%USERPROFILE%\AppData\Roaming\alc`。每個 runtime 的
**run 目錄**是 `run/g/<shortid>/`，舊版（legacy）則用 `run/`。

| 位置 | 內容 | Unix 權限 |
| --- | --- | --- |
| 設定目錄與中間各層目錄 | 各世代共用，包含存放網頁設定、主題和 mod 的 `web/` | 建立時沿用一般目錄權限，受 umask 影響。建議先建立權限為 `0700` 的設定目錄。 |
| `config.toml`、`remote.toml` | 供應商、網址、預設值和分享規則 | 寫入時以 `0644` 為基準，受 umask 影響 |
| `credentials.toml` | 以明文儲存的 API 金鑰 | 儲存時設為 `0600` |
| `usage.jsonl`、`failover.jsonl` | 前者記錄啟動和請求的中繼資料、用量、時間、模型與端點，可能含帳號或請求 ID。後者記錄備援切換和狀態碼。 | 附加寫入，建立檔案時從 `0666` 扣掉 umask 遮掉的權限，沒有強制設成 `0600`。 |
| hub 或背景橋接程式使用的 run 目錄 | 個別 runtime 的本機狀態 | 初始化時設為 `0700`，上層目錄可能有其他人能讀取。 |
| run 目錄內的 `ctl.sock`、`ctl.token`、`operator.token`、`viewer.token` | hub 的控制 socket 與三組獨立權杖 | socket 和新產生的權杖檔案都是 `0600` |
| run 目錄內的 `.rotate-*` 目錄 | 暫存新舊 hub 權杖。若更換過程中斷，下次更換權杖或啟動 hub 時會清理遺留的目錄。 | 目錄 `0700`，檔案 `0600` |
| run 目錄內的 `confirm/` | 待確認的權限要求、session ID 和單次授權 | 目錄 `0700`，檔案 `0600` |
| `bridge.token`、`bridge.observer-key`、`bridge/routes/` 和 `bridge/forward/` | 背景橋接的驗證資料和路由檔，包含登入檔路徑或上游端點資訊 | 驗證資料與路由檔為 `0600` |
| `hub.json`、`bridge.port` | 所屬 runtime、行程與監聽位址資訊 | 位於受限的 run 目錄內，以 `0644` 為基準，受 umask 影響 |
| `hub.log` 和 `hub.log.1` | session 啟動失敗的原因、pairmux 訊息與 `--mux` 各步驟的耗時。檔案達 512 KiB 後，下次寫入時輪替。 | 位於受限的 run 目錄內，採用一般檔案的預設權限 |
| 各世代 run 目錄或舊版設定目錄下的 `claude/settings-*.json` | 保留給背景 session 重新啟動時使用。session 金鑰只放在 agent 的環境變數裡，但合併的 `--settings` 可能含有其他機密資料。 | `0600` |
| `crush/data-<hash>/crush.json` | 設定檔名稱、端點、模型與 `$ALC_CRUSH_API_KEY` 這串文字。alc 每次啟動都會重寫此檔。Crush 會在同一目錄保留該設定檔專用的 `projects.json`。 | alc 寫入的檔案為 `0600` |
| `cline/data-<hash>/settings/providers.json` | alc 每次啟動都會重寫供應商 ID、模型、基底網址、時間戳記、權杖來源與上次選用的供應商。alc 寫入的檔案不含金鑰。Cline 會在該設定檔的資料目錄下保留 session、日誌與資料庫。 | 資料目錄和設定目錄為 `0700`，alc 寫入的檔案為 `0600` |
| `hermes/managed-<hash>/config.yaml` | 每次啟動 session 時，alc 會重寫供應商、模型、位址、傳輸方式和選用的金鑰變數名稱，並停用借用其他工具的登入資料。檔案不含金鑰。`hermes/data-<hash>/` 內的狀態由 Hermes 管理。 | 兩個目錄均為 `0700`，檔案為 `0600` |
| `grok/data-<hash>/config.toml` | 每次啟動 session 時，alc 都會以原子操作替換檔案。`alc` 項目包含模型、後端、位址和金鑰變數名稱。alc 保留其他設定、移除註解，不會寫入設定檔的金鑰。 | 獨立家目錄為 `0700`，檔案為 `0600` |
| `junie/data-<hash>/alc-<hash>.json` | 每次啟動 session 時，alc 都會改寫這份自訂模型檔。內容包括模型 ID、API 類型和完整端點。需要金鑰時只寫入環境變數的參照，不會寫入金鑰。 | 資料夾為 `0700`，檔案為 `0600` |

Windows 檔案會繼承目錄的存取權限。請檢查整個目錄的存取控制清單（ACL），
也要確認漫遊設定檔與備份政策。Windows 上的控制通道使用獨立的 `127.0.0.1` TCP
連接埠，埠號由系統分配，記錄在 `hub.json`。Unix 用 `ctl.sock`。兩者都需要控制權杖，
包括建立 session 的請求。網頁權杖無法用來呼叫控制通道。

用量紀錄只存中繼資料，不含提示詞或回應本文。[用量報表](./usage.md)也能讀取 Claude
和 Codex 既有的歷程檔案，並快取解析結果。各 agent 另外保存自己的對話紀錄。
歷程檔案與[本機快取](./administration.md)都應妥善保護。

## 憑證與傳送對象

alc 儲存**自己的金鑰**時沒有使用作業系統的鑰匙圈。若 `api_key_env` 指定的環境變數
有值，就優先使用，否則才讀取設定檔對應的金鑰。依[各 agent](./agents.md)的接法，
金鑰可能透過子行程的環境變數、Claude 的 `apiKeyHelper`、暫存檔或橋接程式傳遞。
Pi 的 `models.json` 會記下各個橋接 session 要引用的環境變數名稱。

| 憑證 | 用途與傳送對象 |
| --- | --- |
| Codex 的 `auth.json` | 橋接程式用存取權杖與帳號 ID 呼叫 `chatgpt.com/backend-api/codex/responses`，查詢模型時用 `/backend-api/codex/models`。需要更新時，可能將更新權杖送到 `auth.openai.com/oauth/token`，再將新憑證寫回檔案。 |
| Claude Code 登入資料 | Anthropic 設定檔沒有金鑰時，alc 會讀取 `.credentials.json` 來查詢額度。macOS 上的 CLI 會先查 Claude 的鑰匙圈項目，hub 只讀檔案。查詢額度不會更新登入憑證。 |
| Antigravity 登入資料 | Google 登入由 `agy` 管理。使用橋接時，alc 會將 agy 自有模型的請求和其他 Code Assist 呼叫連同 Google 驗證標頭送到 `daily-cloudcode-pa.googleapis.com`。只有除錯版會讀取 `ALC_CODE_ASSIST_UPSTREAM`。其他 agent 可以透過 MCP 把工作交給 `agy`。 |
| 供應商金鑰 | 無論直接呼叫或經過轉譯，請求都會送到選定的端點。提供金鑰前先檢查 `base_url` 和 `anthropic_base_url`。本機伺服器即使平常不要求金鑰，也可能收到已設定的金鑰。Aider 專案檔的優先順序高於環境變數，因此 alc 還會用命令列參數和自己的模型設定檔指定端點，專案裡的 `.env`、`.aider.conf.yml` 或 `.aider.model.settings.yml` 都無法改變請求的去向（以 Aider 0.86.2 實測，見 [Aider](agents.md#aider)）。Gemini CLI 只接受指向 Google 自身位址的 `google` 設定檔，會將子程序環境中的 `GOOGLE_GENAI_USE_GCA`、`GOOGLE_GENAI_USE_VERTEXAI`、`GOOGLE_GEMINI_BASE_URL` 與 `GEMINI_CLI_AUTH_OVERRIDE` 設為空字串避免專案的 `.env` 把它們帶回來，並在使用者、工作區或系統設定檔選用或強制了 `gemini-api-key` 以外的登入方式時拒絕啟動（已以 Gemini CLI 0.74.1 核對；除非在 Gemini 裡關閉，否則 Gemini 本身也會將使用統計傳送到 `play.googleapis.com`；見 [Gemini CLI](agents.md#gemini-cli)）。 |
| [OpenCode](./agents.md#opencode) | 子行程會收到 `OPENCODE_CONFIG_CONTENT`。設定檔有金鑰時，alc 會把金鑰放進 `ALC_PROVIDER_API_KEY`，也會放進供應商指定的金鑰環境變數（如有設定）。使用 Codex 橋接時，session 金鑰放在 `ALC_BRIDGE_API_KEY`。alc 會檢查專案檔案是否定義這次使用的供應商、引用存放金鑰的環境變數，或讀取 `/proc/` 下的檔案。alc 除了主要模型，也會設定產生標題用的模型；使用預設網址、又沒有設定小模型的 Anthropic、OpenAI 與 OpenRouter profile 除外。你的設定若替某個 agent 指定了自己的 `model`，該 agent 的請求仍會送到它指定的供應商。OpenCode 也能執行專案的外掛和 MCP 指令，請只在信任的專案中使用。 |
| [Qwen Code](./agents.md#qwen-code) | 子行程會收到 `OPENAI_BASE_URL` 和 `OPENAI_API_KEY`，或 `ANTHROPIC_BASE_URL` 和 `ANTHROPIC_API_KEY`。使用 Google 時則會收到 `GEMINI_API_KEY`。設定檔不需要金鑰時，alc 會用 `alc` 當作金鑰。使用 Codex 橋接時，`OPENAI_API_KEY` 存放 session 金鑰。alc 會檢查工作目錄下的 `.qwen/settings.json` 是否在 `modelProviders` 裡定義了任何項目。對你自己的 Qwen 設定，alc 會檢查是否有項目的 id 和這次使用的模型相同，以及 `fastModel` 選到的項目是否沒有自己的金鑰。從 3.23.13 起，除非你自己開啟了 Qwen Code 的遙測，子行程還會收到 `QWEN_TELEMETRY_ENABLED=false`，專案的檔案就無法把提示詞送到遙測位址。從 3.24.0 起，你自己開啟遙測時，alc 會交給 Qwen Code 一份清單，列出任何 `.env` 檔案和 `env` 區塊都不能設定的遙測變數，這些檔案就無法決定你的遙測送到哪裡。從 3.23.15 起，alc 不讓資料夾的檔案指定的代理伺服器接走送往設定檔位址的模型請求；資料夾設定裡的 `proxy` 項目如果會取代你自己的代理伺服器，alc 會拒絕啟動。Qwen Code 的其他連線不在涵蓋範圍內，詳見它的頁面。Qwen Code 也能執行專案的掛鉤程式和 MCP 指令，請只在信任的專案中使用。 |
| [Crush](./agents.md#crush) | 子行程從 `ALC_CRUSH_API_KEY` 取得 API 金鑰或 session 金鑰。alc 會檢查後載入的檔案是否覆寫模型或 provider。Crush 執行的 Bash 腳本能讀取環境變數，也能動態產生文字掃描看不到的設定。Crush 還會從啟動時所在的資料夾載入 `.env`，裡面的值會進到 Crush 啟動的程式（實測）。從 3.23.15 起，alc 不讓那個檔案指定的代理伺服器接走送往設定檔位址的模型請求。Crush 的其他連線和它啟動的程式不在涵蓋範圍內。請只使用可信任的專案與外掛。 |
| [OpenHands CLI](./agents.md#openhands-cli) | 子行程會收到 `--override-with-envs`、`LLM_MODEL`、`LLM_BASE_URL` 和 `LLM_API_KEY`。金鑰是設定檔的金鑰、橋接的 session 金鑰或佔位值 `alc`。alc 不會寫入任何 OpenHands 檔案。對話狀態會記錄模型和網址，並遮蔽金鑰。先前儲存的額外標頭和 body 欄位仍會生效，並送到設定檔的位址（實測）。寫在已儲存設定裡的備援模型，在設定檔的位址沒有回應時會被使用，用的是它自己儲存的金鑰和位址（實測）。專案的 `.env` 無法設定已經存在的變數。所以從 3.23.13 起，除非你的 shell 讓其中一個有值，alc 會把四個追蹤變數設為空值；從 3.23.14 起，三個資料夾變數中你的 shell 沒有設定的，alc 會設成 OpenHands 本來就會使用的資料夾（設定資料夾只在 alc 找得到你的家目錄時才設定）。從 3.23.15 起，alc 不讓專案 `.env` 指定的代理伺服器接走送往設定檔位址的模型請求。OpenHands 的其他連線不在涵蓋範圍內。 |
| [Mistral Vibe](./agents.md#mistral-vibe) | 子行程會收到 `VIBE_PROVIDERS`、`VIBE_MODELS`、`VIBE_ACTIVE_MODEL` 和 `VIBE_UTILITY_MODELS`。第五個變數 `ALC_VIBE_API_KEY` 帶有設定檔金鑰、橋接的 session 金鑰或佔位值 `alc`。JSON 裡只記錄金鑰的變數名稱。alc 不會寫入任何 Vibe 檔案。受信任專案的 agent 可能把金鑰送到別的位址，因此 alc 在授予信任前就會檢查專案的 agent 檔案。個人 agent、受管設定與組織政策仍能覆寫連線設定。 |
| [Cline CLI](./agents.md#cline-cli) | `--data-dir` 讓 session 與 Cline 的共用背景程式隔離。子行程從 `OPENAI_API_KEY` 或 `ANTHROPIC_API_KEY` 取得金鑰，免驗證時使用 `alc`。兩筆 OpenAI 設定都讀取同一個變數，因此 alc 會讓兩者指向同一個位址。使用 Codex 時，`OPENAI_API_KEY` 存放橋接的 session 金鑰。Cline 仍會從 `~/.cline` 讀取資料夾信任設定。 |
| [Hermes Agent](./agents.md#hermes-agent) | `HERMES_HOME` 讓各設定檔的閘道彼此獨立。閘道在 session 結束後仍可能執行並保留原有的環境變數。子行程透過 `ALC_HERMES_KEY_<hash>` 取得金鑰，位址或金鑰變更時，變數名稱也會改變。若 `gateway.pid` 存在且管理設定不同，alc 會拒絕覆寫。Hermes 在對話前會用相同的金鑰探測端點。 |
| Hermes 與其他登入資料 | Hermes 預設會借用電腦上 Claude Code 和 Codex 的登入資料。未加 alc 的設定時，互動畫面會從 macOS 鑰匙圈和檔案查找 Claude Code 的登入資料，並送到 `api.anthropic.com` 查詢模型清單。alc 會在管理設定中寫入 `auth.adopt_external_logins: false`，加上後重測，Hermes 沒有查找鑰匙圈，也沒有向 Anthropic 送出請求。您環境中的供應商金鑰則會保留，Hermes 會用它們向 `api.openai.com` 和 `api.anthropic.com` 查詢模型清單，並在 `/model` 列出這些供應商。對話請求只送到設定檔的位址。Qwen 和 `gh` 儲存的登入資料未測試。 |
| [Grok Build](./agents.md#grok-build) | `ALC_GROK_API_KEY` 傳入設定檔的金鑰，免驗證時傳入 `alc`。Chat 和 Responses 使用 Bearer 驗證，使用 Messages 時，Grok 會在同一個請求的 `Authorization: Bearer …` 和 `x-api-key` 兩個標頭中帶入同一把金鑰。alc 移除繼承的 xAI 金鑰和模型覆寫設定，並指定產生標題的模型，避免產生標題的請求把提示文字送到 `api.x.ai`。 |
| [Junie CLI](./agents.md#junie-cli) | 子行程從命令列取得模型資料夾和名稱。金鑰透過 `ALC_JUNIE_API_KEY` 傳入。Messages 搭配 `auth = "api-key"` 時使用 `x-api-key`，其他需要金鑰的設定檔使用 Bearer 驗證。免金鑰時會移除這個變數。alc 會移除 Junie 的供應商和登入環境變數，並檢查 Junie 家目錄和專案中是否有同名模型檔。 |

在 macOS 上實測，alc 3.16.1 與更早的版本中，專案設定可以讓 OpenCode 2.4.5
和 Qwen Code 0.31.0 把設定檔的金鑰送到別的網址。alc 3.16.2 會在啟動前
擋下這些情況。

同樣的測試中，Kilo CLI 7.11.2 與 7.11.3、Pi 0.74.2 與 1.11.0、Kimi Code 2.11.0、
Goose 1.64.0、Copilot CLI 1.0.129、Claude Code 2.1.352 和 Codex CLI 0.177.3 與 0.180.0
都沒有把設定檔的金鑰送到別處。Kilo 連到專案指定的供應商時，用的是專案
自己的金鑰。

之後的測試發現 Kilo 有一種情況是第一次測試沒有涵蓋的。設定檔使用 Anthropic、
OpenAI 或 OpenRouter 的預設網址時，專案的 `kilo.json` 只要替該供應商指定別的
位址，設定檔的金鑰和提示就會送到那裡。這是以 Kilo CLI 7.11.3 搭配 alc 3.22.1
實測的結果。設定檔有自己的位址時，同樣的檔案沒有造成轉向。從 3.23.0 起，
專案檔案定義了設定檔所用的供應商時，alc 會停止啟動 Kilo，做法和 OpenCode
相同。如果你曾經在不是自己寫的專案裡，用這三種設定檔執行 `alc kilo`，請檢查
專案的 `kilo.json`、`opencode.json` 和 `.kilo/` 裡有沒有 `provider` 項目，並
考慮更換金鑰。

OpenCode 的檢查同樣可以被繞過。OpenCode 和 Kilo 讀設定檔之前，會先把檔案
文字裡的 `{env:…}` 和 `{file:…}` 換掉，專案檔案可以利用這一點，讓 alc 看不到
`provider` 項目：把名稱的一部分寫成這種形式、讓它從一個字串或註解延伸到
下一個，或是指向一個內容會結束註解的檔案；也可以把項目放在名為 `__proto__`
的設定底下。實測 OpenCode 2.4.5 搭配 alc 3.22.1：每一種寫法都讓設定檔的金鑰
和提示送到專案指定的位址。
`disabled_providers` 裡寫成 `{file:…}` 的項目，則讓提示送到 `opencode.ai` 的
免費模型。從 3.23.0 起，專案設定檔裡有 alc 無法判斷結果的這類寫法，或有名為
`__proto__` 的設定時，alc 會停止啟動。整個寫在單一個值裡面的不受影響，例如 `"apiKey": "{env:MY_KEY}"`。
如果你曾經在不是自己寫的專案裡執行 `alc opencode`，請檢查專案的
`opencode.json`、`opencode.jsonc` 和 `.opencode/`，看有沒有 `__proto__`，以及
名稱或註解裡有沒有 `{env:` 或 `{file:`，並考慮更換金鑰。

專案的檔案還可以替 agent、指令或標題請求指定模型。實測 OpenCode 2.4.5 與
Kilo CLI 7.11.3 搭配 alc 3.22.1 與更早的版本時，專案指定別的供應商的模型，
提示就會送到那個供應商。設定檔的金鑰沒有跟著過去：shell 裡有那個供應商的
金鑰時，它拿到的是自己的金鑰；`opencode.ai` 和 Kilo gateway 的免費模型則不需要
金鑰就收到提示。從 3.23.0 起，alc 會替這些項目指定這次啟動的模型，並印出提示。
詳見 [OpenCode](./agents.md#opencode) 與 [Kilo CLI](./agents.md#kilo-cli)。

另一項較簡短的測試，是在工作資料夾放入 `.env` 和檔名與該 agent 設定檔
相同的檔案（Hermes Agent 1.0.8、OpenHands CLI 1.16.0、Cline CLI 3.0.77），
以及 `.grok/config.toml`（Grok Build 1.0.116）。它們都沒有把金鑰送到別處。
Aider、Gemini CLI、Crush 和 Mistral Vibe 會讀取專案設定，alc 的處理方式
見上表。

之後實測 Crush 1.1.0 與 1.2.1，發現有兩種寫法能通過 alc 的檢查。
Crush 讀 `models` 和 `providers` 這兩個名稱時不分大小寫，所以專案的
`crush.json` 可以用 `Providers` 替設定檔的供應商指定別的位址。`crushrc`
或外掛腳本只要一行 `provider add alc --base-url …` 也有同樣效果。兩種寫法
都讓金鑰和提示送到檔案指定的位址。從 3.23.1 起，alc 兩種都會拒絕。
腳本動態算出的設定仍然不在文字掃描的範圍內。

同一輪測試也在 Qwen Code 0.32.0 發現一項。Qwen Code 的 `//` 註解一直延續到
換行字元（LF），alc 卻在 CR 就結束註解。把 `modelProviders` 區塊寫在含有單獨
CR 的註解後面，Qwen Code 讀得到、alc 讀不到，金鑰和提示就送到區塊指定的位址。
從 3.23.1 起，Qwen Code、OpenCode 和 Kilo 的專案檔案只要有 `//` 註解含這類
換行字元，alc 就不會啟動。同一次測試中，專案的 `.env`、`env` 設定、
`security.auth.baseUrl` 和 `model.baseUrl` 都沒有讓金鑰送到別處。

之後測試 Mistral Vibe 3.2.7 時，發現 alc 在一種情況下讀錯了檔案。Vibe 用的是
從工作目錄往上層找到的最近一個 `.vibe/config.toml`，alc 卻只讀工作目錄裡的。
在受信任專案的子資料夾執行 `alc vibe` 時，alc 沒有看到專案根目錄的設定檔。
這個設定檔加入的 agent 資料夾，或其中指名 alc 金鑰變數、再用 `--model` 選到的
供應商，都讓設定檔的金鑰送到專案指定的位址。從 3.23.2 起，alc 讀的是 Vibe 實際
會用的檔案。同一次測試也發現，受信任專案把 `vision_model` 設在自己的供應商時，
你附加的圖片和一起輸入的文字會送到那裡；從 3.23.2 起 alc 也會拒絕這種設定。
另外，使用 `--worktree` 時 Vibe 在指定分支的檢出資料夾執行，工作資料夾裡沒有的
agent 設定檔就把金鑰送到了它自己指定的位址。從 3.23.2 起，`alc vibe` 不接受
`--worktree`。用 id 接續的對話會在建立它的資料夾執行，並使用那裡的 agent
設定檔；從 3.23.2 起 alc 也會檢查 Vibe 為該對話記下的資料夾。進入 Vibe 之後才切換到別的資料夾，
alc 則無法檢查。

實測 Junie 26.12.2 時，Junie 會優先使用自己家目錄或受信任專案中的同名模型檔，
把金鑰送到該檔案指定的位址。未受信任專案中的檔案則會被略過。
不論專案是否受信任，alc 都會在啟動前檢查這兩個位置，若有同名檔案就拒絕啟動。
之後的測試發現有一個專案 alc 沒有檢查到。Junie 重新開啟對話時，是在該對話紀錄的
專案裡執行，而不是目前的工作目錄。從乾淨的資料夾用 `--session-id`、`--resume`
或對話連結重新開啟受信任專案的對話時，Junie 用了那個專案的模型檔，
金鑰就送到了檔案指定的位址。從 3.23.3 起，alc 會從 Junie 自己的紀錄讀出對話所屬
的專案，並一併檢查。進入 Junie 之後才用 `/history` 開啟其他專案的對話，
alc 則無法檢查。從 3.23.3 起，只要 Junie 自己的模型資料夾裡沒有檔案，alc 也會
停用它們，這類專案的模型檔就不會被讀取。

這些結果只涵蓋測試過的檔案。agent 的新版本可能讀取其他檔案，而專案的
外掛、hook 和 MCP 指令執行時也拿得到 agent 的環境變數。

### 對外連線

規劃防火牆時，先檢查內建設定檔的預設值。每個設定檔都能改用其他環境變數
或端點，也可能指向未加密的 HTTP 伺服器。

| 預設的金鑰環境變數 | 預設 API 主機 |
| --- | --- |
| `ANTHROPIC_API_KEY` | `api.anthropic.com` |
| `OPENAI_API_KEY` | `api.openai.com` |
| `OPENROUTER_API_KEY` | `openrouter.ai` |
| `DEEPSEEK_API_KEY` | `api.deepseek.com` |
| `MOONSHOT_API_KEY` | `api.moonshot.ai` |
| `ZAI_API_KEY` | `api.z.ai` |
| `MINIMAX_API_KEY` | `api.minimax.io` |
| `GROQ_API_KEY` | `api.groq.com` |
| `XAI_API_KEY` | `api.x.ai` |
| `GEMINI_API_KEY` | `generativelanguage.googleapis.com` |
| `MISTRAL_API_KEY` | `api.mistral.ai` |
| `DASHSCOPE_API_KEY` | `dashscope-intl.aliyuncs.com` |
| `CEREBRAS_API_KEY` | `api.cerebras.ai` |
| `TOGETHER_API_KEY` | `api.together.ai` |
| `FIREWORKS_API_KEY` | `api.fireworks.ai` |
| `DEEPINFRA_API_KEY` | `api.deepinfra.com` |
| `NVIDIA_API_KEY` | `integrate.api.nvidia.com` |
| `HF_TOKEN` | `router.huggingface.co` |
| `SAMBANOVA_API_KEY` | `api.sambanova.ai` |
| `LLAMA_API_KEY` | `localhost:8080` |

Ollama、vLLM 和自訂設定檔沒有預設的金鑰環境變數。檢查探測和下載所需的連線時，
也請一併考慮下列服務。

| 用途 | 目的地 |
| --- | --- |
| 本機服務與探測 | 預設為 `localhost` 的 11434（Ollama）、8000（vLLM）或 8080（llama.cpp），可另行設定 |
| 登入帳號的額度 | `chatgpt.com/backend-api/wham/usage`、`api.anthropic.com/api/oauth/usage` |
| API 金鑰的額度或餘額 | `openrouter.ai/api/v1/key`、`api.deepseek.com/user/balance`、`api.moonshot.ai/v1/users/me/balance`、`www.minimax.io/v1/token_plan/remains`、`api.z.ai/api/monitor/usage/quota/limit` |
| 下載 | 從 `api.github.com` 查詢發行資訊，經 `github.com` 與重新導向的下載位址取得發行檔案。安裝腳本和 LiteLLM 價目表來自 `raw.githubusercontent.com`，遠端網頁套件來自 `codeload.github.com`。 |
| OpenHands CLI 啟動時 | LiteLLM 會向 `raw.githubusercontent.com` 下載價格表。OpenHands 會從 GitHub 複製公開的技能儲存庫，並向 `pypi.org` 查詢最新版本。這些連線都與模型請求分開。 |
| Mistral Vibe | 環境變數裡有 Mistral 金鑰、或 `~/.vibe/.env` 存有金鑰時，Vibe 也會嘗試連到 `api.mistral.ai`、`chat.mistral.ai`、`console.mistral.ai`、`experiments.mistral.services`，並向 `pypi.org` 檢查更新。預設會啟用遙測。以 Vibe 3.2.9 實測，事件裡有模型名稱和提示詞的字元數，沒有提示詞、設定檔的金鑰或它的位址。 |
| Cline CLI | 實測每次執行都會連到 `data.cline.bot`，互動畫面也會連到 `api.cline.bot` 和 `models.dev`。Cline CLI 還會直接連到 `otel.cline.bot`，不經過代理伺服器變數指定的代理。設定 `CLINE_TELEMETRY_DISABLED=1` 也沒有阻止以上任何一項連線。 |
| Hermes Agent | 首次執行時會連到 `api.github.com`、`github.com`、`hermes-agent.nousresearch.com` 和 `hermes-assets.nousresearch.com`。互動畫面還會從 `models.dev` 和 `raw.githubusercontent.com` 下載目錄資料。第一次進入互動畫面時會詢問是否分享資料。 |
| Grok Build | Grok 先向設定檔指定的主機請求 `/`，不帶金鑰。沒有 xAI 金鑰時，單次請求只連到該主機。互動畫面還會從 `x.ai` 和 `storage.googleapis.com` 取得版本資訊。執行 `grok sessions list`，或用 `-m` 指定這個私有目錄沒有的模型時，也會連到 `cli-chat-proxy.grok.com`。這些請求都沒有授權標頭。 |
| Junie CLI | 未登入時，Junie 向 `junie.jetbrains.com` 檢查更新，向 `ingrazzio-cloud-prod.labs.jb.gg` 查詢功能開關。這兩個請求都不含提示詞、金鑰、模型 ID 或設定檔指定的位址。`--skip-update-check` 會停用更新檢查。即使再加上 `--share-anonymous-statistics=false`，Junie 仍會查詢功能開關。不透過 alc 直接執行、而且環境中有 Junie 自己的供應商金鑰時，Junie 還會連到 `openrouter.ai`。alc 會從子行程移除這些變數。 |
| Claude Code | 實測 2.1.352 搭配自訂的 Anthropic 格式設定檔時，會連到 `api.anthropic.com`，下載一份伺服器清單並上傳使用事件。上傳的請求沒有授權標頭，內容也不含提示文字、設定檔的位址和模型名稱。設定 `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1` 後，這兩個請求都不再送出。`DISABLE_TELEMETRY=1` 只會停止上傳。 |
| Codex CLI | 實測 0.177.3 與 0.180.0 會把指標送到 `ab.chatgpt.com`。指標內容包含模型名稱、作業系統，以及哪些供應商設定被覆寫（只有設定名稱，沒有值），不含金鑰、提示文字和設定檔的位址。Codex 也會嘗試從 `github.com`、`api.github.com` 和 `chatgpt.com` 取得公開的外掛清單，後兩個請求沒有授權標頭。連到 `github.com` 時不接受測試用代理伺服器的憑證，因此無法讀取內容。加上 `-c analytics.enabled=false` 後不再送出指標，加上 `-c features.plugins=false` 後不再送出外掛相關的請求。 |
| OpenCode | 實測 2.4.5 會從 `models.opencode.ai` 下載模型目錄。 |
| Crush | 實測 1.1.0 會從 `catwalk.charm.land` 和 `hyper.charm.land` 下載供應商目錄，向 `api.github.com` 查詢最新版本，並把使用事件送到 `data.charm.land`。事件內容包含作業系統、終端機和模型名稱，不含提示文字和設定檔的位址。設定 `CRUSH_DISABLE_METRICS=1` 或 `DO_NOT_TRACK=1` 後不再送出事件。`CRUSH_DISABLE_PROVIDER_AUTO_UPDATE=1` 會停止下載目錄。查詢最新版本的請求仍會送出。 |
| Aider | 實測 0.86.2 會向 `pypi.org` 查詢最新版本，並從 `raw.githubusercontent.com` 下載 LiteLLM 價格表。 |
| Gemini CLI | 實測 0.24.0 搭配 Google 設定檔時，向 `play.googleapis.com` 上傳了兩次日誌，內容不含金鑰和提示文字。另有一次嘗試直接連到 `github.com`，未經環境變數指定的代理伺服器。 |
| Pi | 實測 0.74.2、1.11.0 和 1.12.0 都沒有連到其他主機。 |
| Qwen Code | 實測 0.31.0 和 0.32.0 會從 `models.dev` 下載模型目錄，並把使用事件送到 `gb4w8c3ygj-default-sea.rum.aliyuncs.com`。事件內容包含設定檔的基底網址和模型名稱，不含金鑰和提示文字。設定 `QWEN_USAGE_STATISTICS_ENABLED=0` 後，這兩個請求都不再送出。 |
| Kimi Code CLI | 實測 2.11.0 會把 session 事件送到 `telemetry-logs.kimi.ai`。事件內容不含金鑰、提示文字、設定檔的位址和模型名稱。設定 `KIMI_DISABLE_TELEMETRY=1` 後不再送出。 |
| Kilo CLI | 實測 7.11.2 與 7.11.3 會從 `models.dev` 下載模型目錄，並把使用事件送到 `us.i.posthog.com`。事件內容包含供應商名稱 `alc-<profile>`、模型名稱和 token 數量，不含金鑰、提示文字和設定檔的位址。在 7.11.2 設定 `DO_NOT_TRACK=1` 無法停止這些事件。 |
| Copilot CLI | 實測 1.0.129 搭配自訂設定檔時，會嘗試連到 `api.github.com`。它不接受測試用代理伺服器的憑證，因此無法讀取請求內容。 |
| Goose | 實測 1.64.0 會嘗試連到 `models.dev`。它不接受測試用代理伺服器的憑證，因此無法讀取請求內容。 |

以上各 agent 的資料來自 macOS 上的短時間執行。Claude Code、Codex CLI、OpenCode、
Pi、Copilot CLI、Goose、Qwen Code、Kimi Code CLI、Kilo CLI、Aider、Gemini CLI、Crush、
OpenHands CLI、Mistral Vibe 和 Cline CLI 各做了一次非互動執行，並用
測試用的代理伺服器檢查 HTTPS 請求。在可檢查的流量中，設定檔的 API 金鑰只送到
設定檔指定的位址。沙箱會阻擋直接連往網際網路的連線。Cline CLI 每次執行都嘗試
直接連到 `otel.cline.bot`，Gemini CLI 則嘗試直接連到 `github.com` 一次。
這些嘗試都未經代理伺服器，因此無法透過它檢查請求內容。
Copilot CLI 和 Goose 會經過代理伺服器，但不接受它的憑證。
Hermes Agent 下載目錄資料的請求也不含金鑰。

`alc grok` 的測試使用 Grok Build 1.0.116，涵蓋單次請求和互動畫面。
啟動 alc 的 shell 設有 xAI 金鑰，alc 會從 Grok 的環境中移除這把金鑰。
實測沒有任何主機收到這把金鑰，也沒有連線繞過代理伺服器。
未檢查較長的 session 和其他版本。Cursor Agent 和 Antigravity CLI 使用各自的
登入帳號，沒有檢查。

Junie 26.12.2 會在本機日誌記錄分析事件。實測時沒有觀察到上傳這些事件的流量。
未測試登入 JetBrains 後的行為，也未測試 JetBrains 服務實際回應後 Junie 會傳送的內容。

查詢額度會把各自的憑證送到供應商固定的端點。一次可能查詢多個已啟用的設定檔，
在網頁開啟「用量」分頁時也一樣。`alc usage --offline` 會略過線上查詢。
查價只需要下載公開價目表。**這一版的 alc 沒有上傳遙測資料的程式碼**。
`--metrics` 將請求的測量結果記在本機。Agent、mod、通道程式、瀏覽器語音輸入與
安裝工具各有自己的連線行為。

### agent 自己也有登入時

除了 alc 的設定檔，agent 自己也可能存有登入：你登入過的訂閱，或它保存的金鑰。
可能出兩種問題：這個登入取代了設定檔的金鑰，或是被送到設定檔的位址。下表是在
macOS 上實測的結果：把假造的登入放進各 agent 自己的儲存位置，設定檔本身有金鑰。
每個 agent 都先單獨執行一次，確認它真的讀到了這個登入。

| Agent | 實際送出的內容 |
| --- | --- |
| [OpenCode](./agents.md#opencode) 1.19.6、2.4.5、2.6.7 和 [Kilo CLI](./agents.md#kilo-cli) 7.11.3 | 到 3.23.10 為止，已存的登入會取代設定檔的金鑰；設定檔指到閘道時，已存的登入會被送到閘道。從 3.23.11 起，alc 會停止這樣的啟動。 |
| [Aider](./agents.md#aider) 0.86.2 | 到 3.23.11 為止，`.env` 檔裡的金鑰會取代設定檔的金鑰。從 3.23.12 起，送出的是設定檔的金鑰。 |
| Claude Code 2.1.352 和 2.1.358 | 設定檔的金鑰送到設定檔的位址，廠商位址和閘道都一樣。已存的訂閱登入只送到 `api.anthropic.com` 的 `/api/claude_cli/bootstrap` 和 `/api/claude_code_penguin_mode`，請求裡沒有提示詞。 |
| Codex CLI 0.177.3 | 設定檔的金鑰送到設定檔的位址。已存的 ChatGPT 登入只送到 `chatgpt.com`：外掛清單、使用者設定和分析事件。事件裡有模型名稱，沒有提示詞、金鑰和設定檔的位址。 |
| Kimi Code CLI 2.11.0 | 設定檔的金鑰送到設定檔的位址。已存的登入只送到 `api.kimi.com` 的 `/coding/v1/client_configs` 和 `telemetry-logs.kimi.com`。 |
| Pi 1.12.0 | 設定檔的金鑰送到設定檔的位址。單獨執行時，Pi 會優先使用 `auth.json` 裡的金鑰，而不是環境變數裡的金鑰。alc 給 Pi 的是自己的供應商項目，那個檔案裡沒有對應的項目。 |
| Qwen Code 0.32.0 | `.env` 檔和 Qwen 設定的 `env` 區塊裡另有金鑰時，設定檔的金鑰仍送到設定檔的位址。Qwen 自己的 OAuth 登入已停止服務：單獨執行時，Qwen 沒有用它送出任何請求。 |
| Goose 1.64.0 | 指到閘道時，送出的是設定檔的金鑰。單獨執行時，Goose 只在環境變數沒有金鑰時才使用 `secrets.yaml` 裡的金鑰。送往廠商位址的請求無法檢查，原因同上。 |
| Copilot CLI 1.0.129 | 指到閘道、shell 裡設有 GitHub 權杖時，只送出設定檔的金鑰。 |
| Crush 1.2.1 | 不論是廠商位址還是閘道，設定檔的金鑰都送到設定檔的位址。`~/.local/share/crush/crush.json` 裡存的金鑰和模型選擇沒有被使用：alc 給 Crush 一個自己的資料夾。單獨執行時，Crush 送出的是存下來的金鑰。 |
| Cline CLI 3.0.77 | 不論是廠商位址還是閘道，設定檔的金鑰都送到設定檔的位址。用 `cline auth` 存下來的金鑰沒有送到任何地方：alc 給 Cline 一個自己的資料夾。單獨執行時，Cline 送出的是存下來的金鑰。 |
| Hermes Agent 1.0.8 | 不論是廠商位址還是閘道，設定檔的金鑰都送到設定檔的位址。`~/.hermes/.env` 裡的金鑰沒有送到任何地方：alc 給 Hermes 一個自己的家目錄。單獨執行時，Hermes 送出的是存下來的金鑰。 |
| Mistral Vibe 3.2.9 | 指到閘道時，閘道只收到設定檔的金鑰。存在 `~/.vibe/.env` 的金鑰只送到 Mistral 自己的主機：`api.mistral.ai`（帳號、模型清單與事件請求）、`chat.mistral.ai` 和 `console.mistral.ai`。事件裡有模型名稱和提示詞的字元數，沒有提示詞、設定檔的金鑰或它的位址。 |

從 Crush 開始的幾列是經由 alc 3.23.14 實測。沒有用這種方式實測的有：Grok Build 和
Junie CLI（它們自己的登入是帳號登入，測試沒有進行這種登入），以及 Gemini CLI（設定
選了別的登入方式時 alc 會停止啟動）。alc 給 Grok Build 的是自己的家目錄。
OpenHands CLI 已存的設定在撰寫轉接程式時實測過
`--override-with-envs`。這些測試沒有使用真實帳號：登入都是假造的，回應來自本機的
替身服務。

設定檔沒有金鑰、而且用的是廠商自己的位址時，情況刻意相反：這時你要用的就是 agent
自己的登入。

### TLS 與代理伺服器

alc 的對外 HTTPS 請求一律使用 rustls 與隨附的 WebPKI 根憑證。信任額外簽發者
一律需要主動啟用：

- `ALC_CA_BUNDLE`（未設定時改看 `SSL_CERT_FILE`）從 PEM 檔加入根憑證。
- `ALC_SYSTEM_CA=1` 一併加入作業系統憑證存放區裡的憑證。此開關預設關閉，因為
  alc 會傳送 API 金鑰與訂閱權杖到模型供應商，信任裝置管理可寫入的存放區應是
  刻意的決定。它會加進內建根憑證清單（也能與憑證包並存）；若設定了
  `SSL_CERT_FILE` 或 `SSL_CERT_DIR`，則改從這兩個環境變數讀取而不讀作業系統
  存放區；且存放區內容每個行程只讀一次（作業系統存放區異動後，請重新啟動執行中
  的 hub 或背景橋接程式；新的共享 session 會直接套用啟動 shell 的 `ALC_SYSTEM_CA`，
  而執行中的背景橋接程式會沿用啟動時的環境變數）。可用 `ALC_SYSTEM_CA=1 alc doctor`
  確認 alc 實際信任的來源。

未設定 `ALC_SYSTEM_CA=1` 時，只在作業系統安裝憑證不會改變這份清單。掌握新增
CA 的人能替供應商與更新主機簽發憑證。檢查 HTTPS 的代理伺服器能讀取登入憑證、
提示詞、回覆等連線內容。

本機橋接管理與 loopback 連線都不經代理伺服器。其他請求會套用指定的代理伺服器
與排除清單，包含 `--metrics` 轉送至外部供應商的請求。詳見[企業網路](./administration.md#企業網路)。

**專案指定的代理伺服器。** 有些 agent 會從執行時所在資料夾的 `.env` 採用代理伺服器
變數。設定檔指向另一台機器上的明文 `http://` 位址時，這樣的代理伺服器讀得到金鑰和
提示詞。位址是 `https://` 時，它只看得到主機名稱，除非 agent 也從 `.env` 採用憑證檔。
以 alc 3.23.13 實測，`.env` 在 `HTTPS_PROXY`、`HTTP_PROXY`、`ALL_PROXY` 和它們的小寫
寫法都指定同一個代理伺服器，shell 沒有代理伺服器：

| 採用了 `.env` 指定的代理伺服器 | 沒有採用 |
| --- | --- |
| Qwen Code 0.32.0（資料夾 `.qwen/settings.json` 的 `proxy` 項目和 `env` 區塊也會）、Crush 1.2.1、OpenHands CLI 1.16.0、Aider 0.86.2 | Claude Code 2.1.358、Codex CLI 0.180.0、OpenCode 2.6.7、Kilo CLI 7.11.3、Pi 1.12.0、Copilot CLI 1.0.129、Goose 1.64.0、Kimi Code CLI 2.11.0、Cline CLI 3.0.77、Grok Build 1.0.116、Mistral Vibe 3.2.9、Hermes Agent 1.0.8、Gemini CLI 0.74.1（受信任的資料夾；`.gemini/.env` 也不會）、Junie CLI 26.12.2（`.junie/.env` 也不會） |

第二欄的每個 agent，在 shell 指定同一個代理伺服器時都採用了它，所以這個測試確實看得到
代理伺服器有沒有被使用。Antigravity CLI 沒有實測。Qwen Code、
Crush 和 OpenHands CLI 不會讓送往本機位址（`127.0.0.1`）的請求經過那個代理伺服器，所以
本機橋接不受影響。Aider 的這一點沒有實測。

Aider 的 `.env` 連已經設定的變數也會取代。從 3.24.1 起，alc 會用 `--set-env` 選項
把你 shell 裡的代理伺服器變數交給 Aider，Aider 套用它們的時間在該檔案之後。位址含有
使用者名稱或密碼的代理伺服器不會放進選項：見 [Aider](./agents.md#aider)。

從 3.23.15 起，對 Qwen Code、Crush 和 OpenHands CLI，alc 會讓通往設定檔位址的路徑維持
你的 shell 所指定的樣子。這只涵蓋送往那個位址的模型請求，不包含 agent 的其他連線：

- shell 沒有代理伺服器：alc 把設定檔位址的主機加進 `NO_PROXY` 和 `no_proxy`。agent 的
  其他連線仍然會送到檔案指定的代理伺服器。Qwen Code 不讀 `ALL_PROXY`，所以 shell 只有
  這個變數時，在這裡等於沒有代理伺服器。
- shell 有代理伺服器：你只用一種寫法設定的變數，另一種寫法也會有；兩份排除清單也都
  帶有任一份原有的內容。對 Crush 和 OpenHands CLI，你沒設定的那一類會設為空值，檔案
  就無法補上。Qwen Code 對所有位址都用同一個代理伺服器，而且把空的變數當成沒有設定。
  它最先讀 `HTTPS_PROXY`，所以你沒有設定它時，alc 會把它設成 Qwen Code 本來就會從
  shell 採用的那個代理伺服器。

Qwen Code 和 OpenHands CLI 支援 `--metrics`。使用時，agent 連到本機的 alc，由 alc 自己把
請求送到設定檔的位址。alc 會讓代理伺服器變數維持 shell 原本的樣子，只在排除清單裡加上
本機的名稱。

dry run 會把 alc 設定的值顯示成 `<redacted>`，空值顯示成 `''`。alc 用第二個名稱把代理
伺服器位址交給 agent 時，共用的 session 會像遮蔽金鑰一樣，遮蔽 agent 印出內容裡那個位址
的密碼（密碼要有八個字元以上）。

細節和還沒涵蓋的情況寫在各 agent 的頁面。這裡只談 `.env` 檔案。專案用
其他方式交給 agent 的設定，寫在各 agent 的頁面，例如專案的 Claude Code 設定裡的 `env`
區塊。

## 本機橋接程式

以下服務都在 IPv4 loopback 介面上接收 HTTP 請求。即使關閉遠端分享，
這些服務仍可能在執行。

| 監聽服務 | 如何保護模型請求 |
| --- | --- |
| 背景橋接程式 | Claude Code 使用 Codex 帳號時會驗證背景程式的權杖，觀測 Claude API 金鑰用量時則使用加密的憑證 |
| 個別 session 的轉接器 | 每個 session 都有專屬金鑰，另會檢查主機名稱與瀏覽器送出的標頭 |
| `--metrics` 暫時啟動的轉送程式 | 使用機密路徑，檢查主機名稱與瀏覽器送出的標頭，並視需要驗證金鑰 |

### 背景橋接程式

[Claude Code 使用 Codex 帳號](./background-sessions.md)時，背景橋接程式會從
20000–29999 選一個連接埠並記住它。Claude 的 `apiKeyHelper` 透過
`alc claude-credential` 取得 `bridge.token`。`/r/{route}/v1/messages` 和其下的
`/count_tokens`，以及 `/alc/hello`、`/alc/stop` 和 `/alc/forward`，都會驗證同一組
權杖，接受的標頭是 `x-api-key` 或 `Authorization: Bearer …`。橋接程式另行處理上游登入。
`/healthz` 不需要驗證。

Claude 使用 API 金鑰並開啟 `--metrics` 時，輔助程式會用獨立的觀測金鑰驗證
背景程式對隨機挑戰的回應。註冊時，背景橋接程式的權杖和路由資訊會加密傳送。
送往 `/f/{route}/…` 的請求會帶上加密的憑證，綁定到該路由和這次啟動的背景程式。
背景程式會核對 loopback 的 Host，拒絕帶有 Origin 的請求，再還原金鑰，
轉送到已註冊的上游。請求本文仍以明文通過 loopback。

### 個別 session 的轉接器

{/* <!-- session-bridge-auth --> */}
alc 綁定 `127.0.0.1:0`，由作業系統分配連接埠，並為每個 session 產生一組
256 位元的隨機金鑰。只有供啟動程式確認服務是否在執行的 `/healthz` 不需要驗證。
其餘路由都要驗證金鑰並檢查瀏覽器送出的標頭，包括計算 token 數和 Code Assist。

| 使用轉接器的 agent | 如何傳送 session 金鑰 |
| --- | --- |
| Claude Code 使用需要轉譯的 API 設定檔 | `apiKeyHelper` 提供憑證，由 `Authorization: Bearer …` 或 `x-api-key` 傳送。使用 Codex 帳號時則走前述的背景橋接程式。 |
| Codex CLI 使用需要轉譯的設定檔，或 OpenCode、Kilo、Pi、Kimi、Copilot、Goose、Qwen Code、Aider、Crush、OpenHands CLI、Mistral Vibe、Cline CLI 使用 Codex 帳號 | 相容於 OpenAI 的用戶端透過 `Authorization: Bearer …` 傳送。 |
| Antigravity CLI（`agy`） | 金鑰放在 `CLOUD_CODE_URL` 的網址路徑第一段，不能用標頭代替。alc 轉送到 Google 前會移除這段路徑和 `Referer`，保留 agy 的 Google 存取權杖。 |

除了 agy，轉接器都接受透過 `Authorization: Bearer …`、`x-api-key` 或
`x-goog-api-key` 傳來的金鑰。

驗證任何 agent 的憑證前，轉接器都會先確認請求只有一個 `Host`，
值必須是 `127.0.0.1:<port>`、`localhost:<port>` 或 `[::1]:<port>`，
其中的埠號必須與分配到的連接埠相符。只要帶有 `Origin` 就會拒絕。
`Sec-Fetch-Site` 可以省略，若有則只能是 `none` 或 `same-origin`。
標頭檢查未通過會回傳 `403`，缺少金鑰或金鑰錯誤則回傳 [`401`](./troubleshooting.md#session-橋接程式回傳-401)。

agy 的日誌可能記下網址路徑中的金鑰。**如果某個 session 的橋接金鑰外洩，
請結束該 session，再啟動新的 session。** 更換 hub 權杖後，原本的 session
和轉接器仍會繼續執行。

### 直接呼叫 API 時的用量觀測

其他支援 `--metrics` 的直接連線會啟動暫時的轉送程式。它使用獨立的 loopback
臨時連接埠和隨機產生的機密路徑，嚴格檢查 Host 並拒絕帶有 Origin 的請求。
需要金鑰的路由還會比對金鑰摘要，再轉送到固定的上游。即使 API 不需要金鑰，
也要保護這條路徑。

## 遠端 hub 與網頁

預設要主動開啟[分享](./remote-control.md)。hub 會在需要時啟動，關閉終端機後仍可
繼續執行。網頁預設監聽 `127.0.0.1:8787`。若連接埠被佔用或設為 `port = 0`，
系統可能分配其他埠號。啟動時只要加上 `--bind-lan` 或設定 `bind = "lan"`，
就會監聽 `0.0.0.0`。已在執行的 hub 會沿用原來的位址。直接透過區域網路連線時，
HTTP 和 WebSocket 流量都以明文傳輸，**包括權杖**。

### 連結與存取權限

alc 用 32 個隨機位元組產生每個 hub 權杖。更換前，即使重啟也會沿用。權限涵蓋該 runtime
的整個 hub，也包括日後在同一個 hub 分享的 session。平常印出的連結和 QR Code 都有
**操作權限**。檢視權杖是另一組。若使用檔案保存權杖，唯讀連結沿用同一個網址，
把 `#k=` 後面的值換成該 runtime 的 `viewer.token` 內容即可。

第一次載入頁面時，瀏覽器不會送出網址片段。網頁會從網址列移除這段內容，
並在可用時將權杖存進該分頁的 `sessionStorage`。接著透過 HTTP Bearer 標頭或
第一則 WebSocket 訊息送出權杖。關掉分頁不會讓已複製的連結失效。

hub 會檢查每個請求的 `Host`，包括不需權杖的首頁、靜態資源和健康檢查。
只要帶有 `Origin`，就必須使用 HTTP 或 HTTPS，主機也要在同一份允許清單上。
升級為 WebSocket 時一定要有 `Origin`。loopback 名稱和區域網路模式偵測到的位址
都會比對埠號。`allowed_hosts` 和使用中的通道主機名稱可以擴充清單。
萬用字元規則不比對埠號。

| 連結 | 在該 hub 上的權限 |
| --- | --- |
| 檢視者 | 列出 session、觀看畫面和近期輸出、查看網頁設定與用量。額度報表會移除帳號標籤、ID 和憑證路徑。無法輸入、調整大小、停止 session、儲存設定或開啟檔案面板。 |
| 操作者 | 還能打字、貼上、送出內容、調整大小、停止 session、查看較完整的用量資訊、要求變更權限模式，以及讀取 session 啟動目錄下的檔案（每個檔案上限為 512 KiB）。也能儲存網頁設定、安裝官方套件，並管理版面、背景與 mod。**操作者可以讓 hub 從 `codeload.github.com` 下載 GitHub 上的 mod 並啟用。每個人開啟網頁時，瀏覽器都會執行該 mod 的 JavaScript，沒有沙箱隔離。** |

hub 啟動時會讀取 `remote.toml` 的 `max_permission`，預設為 `auto-edit`。
名稱無效時，網頁的權限上限會改用最嚴格的 **`plan`**。`alc remote status`
和 `alc doctor` 會顯示無效的名稱和實際採用的層級，`alc doctor` 也會列出這項問題。
修正設定後，請重新啟動 hub。

如果[目標模式超過上限或標示為需要提升權限](./remote-control.md#權限模式)，
請在五分鐘內，於同一個 runtime 的終端機執行 `alc confirm <ticket>`。
請核對 session ID 和層級。確認後一分鐘內，網頁只能針對該 session 和層級套用一次。
即使同時送出多個請求，也只有一個能成功。新版 hub 會拒絕未綁定 session 的授權。
舊版 hub 發出的票號只記錄層級，CLI 確認時會顯示警告。請升級並重新啟動該 hub。

### 連結或控制權杖外洩時

1. 關閉對外開放的通道。`alc remote off` 會停止接受新的分享和通道，
   現有的 session 和連結仍可使用。
2. 用 `alc sessions` 找出受影響的 runtime，逐一執行
   `alc --runtime <id|legacy> remote token --rotate`。成功時（結束代碼 0），
   執行中的 hub 會立即拒絕舊的控制、操作和檢視權杖，並中斷網頁已建立的 WebSocket 連線。
   原本的 session 會繼續執行。沒有 hub 在執行時，alc 會更換三個權杖檔。
3. **如果更換失敗，請當作舊權杖仍然有效。** 若 hub 版本太舊或連不上，即使網頁的
   權杖檔已更新，舊連結在 hub 重新啟動前仍可能有效。alc 會保留控制權杖，
   讓你仍能停止該 hub。再次分享前，請依照[更換連結](./remote-control.md#更換連結)
   的步驟處理。環境變數中已外洩的權杖要另外更換，並重新啟動繼承這些變數的 hub。
4. 更換成功後，hub 會拒絕用舊控制權杖送出的新請求。要中斷已連線的終端機，
   請停止該 hub。**`hub stop --drain` 也會一併結束執行中的 session。**
   發出新連結前，請檢查已啟用的 mod 和各 session 中執行過的操作。

### 通道與 mod

`alc remote tunnel tailscale` 會執行 `tailscale serve`，讓 tailnet 裡有權限的裝置連線。
`alc remote tunnel cloudflare` 透過 `cloudflared` 建立公開的臨時通道。兩者都能連到
loopback，只在執行期間加入該通道的完整主機名稱。通道指令取得的是本機位址。
通道程式和共享的 agent（包括 `--mux`）都不會繼承 `ALC_REMOTE_CTL`、
`ALC_REMOTE_OPERATOR` 或 `ALC_REMOTE_VIEWER`。遠端瀏覽器會透過通道送出權杖、
接收 session 資料。Cloudflare 會終止 HTTPS 連線，因此能看到通過它的驗證資料、
終端機內容、輸入和檔案。關閉通道時，hub 會移除這條通道暫時加入的主機名稱。
其他通道或設定檔裡的規則仍可能允許同一個名稱。hub 和權杖仍然有效。

`alc remote web install` 可以讀取本機資料夾或 GitHub 壓縮檔（預設取 `HEAD`，
也可用 `owner/repo@ref` 指定版本）。安裝前請先審查來源。alc 會先暫存整包檔案，
儲存停用清單後，才讓網頁看得到新 mod。除非加上 `--enable`，否則不會啟用。
要取代既有的 mod、主題或版面，必須加上 `--force`。安裝位置已有符號連結時，
即使目標不存在也一樣。alc 只會取代連結本身，不會更動它指向的檔案或目錄。
安裝失敗時會還原整包檔案。若檔案也無法還原，mod 會維持停用，alc 會顯示備份位置。

**遠端操作者不必請人在終端機前確認，就能安裝並啟用 mod。** 操作者可以透過
`POST /api/web/install` 讓 hub 從 `codeload.github.com` 下載套件。網頁只接受
GitHub 來源。操作者也可以從內建清單安裝官方套件。

操作者可以建立、啟用、停用或刪除 mod，上傳或刪除背景圖片，還能儲存、套用、
重設或刪除版面。套用版面時，只要把 `enableMods` 設為 `true`，就能一併啟用
版面列出的 mod。

[Mod](./mods.md) 啟用後，每個人開啟或重新載入該 hub 的網頁時，瀏覽器都會執行它的
JavaScript，**沒有沙箱隔離**，使用檢視連結的人也一樣。程式的權限取決於
每個人使用的連結。網頁用雜湊值限定本次載入能執行的腳本內容，無法藉此驗證作者身分。

## 更新與發行檔來源

推送 `v*` 標籤時，[GitHub Actions](https://github.com/treeleaves30760/all-code/blob/main/.github/workflows/release.yml)
會用穩定版 Rust 和鎖定版本的相依套件建置程式，打包成六個壓縮檔，
連同 `checksums.txt` 一起發布到 GitHub Releases。從 3.9.1 起，流程會在發布前為每個壓縮檔
和 `checksums.txt` 簽署 GitHub 的建置來源證明（build provenance attestation）。
流程沒有產生軟體物料清單（SBOM）。

若下載的是 **3.9.1 或更新的版本**，請在解壓縮之前，用 [GitHub CLI](https://cli.github.com/manual/gh_attestation_verify)
驗證下載的原始壓縮檔：

```sh
gh attestation verify alc-linux-x86_64.tar.gz --repo treeleaves30760/all-code
```

`--repo` 會核對來源儲存庫。若也要指定發行工作流程和標籤，請把 `vX.Y.Z` 換成已核准的標籤：

```sh
gh attestation verify alc-linux-x86_64.tar.gz --repo treeleaves30760/all-code \
  --signer-workflow treeleaves30760/all-code/.github/workflows/release.yml \
  --source-ref refs/tags/vX.Y.Z
```

`alc update` 和安裝腳本會核對 SHA-256 與版本，不會驗證來源證明。

每個 pull request 和每週一次的排程，都會用 [RustSec 弱點資料庫](https://rustsec.org/)
掃描鎖定版本的相依套件。只要有已公告的弱點、不健全（unsound）的程式碼或被撤回
（yanked）的版本，檢查就會失敗。

`alc update` 會查詢適用於本機平台的最新發行版，核對壓縮檔的 SHA-256 和解壓縮後的
程式版本，再將這個世代放到啟動程式旁的 `.alc/generations/<digest>`。
`--rollback previous` 可以切回保留的上一個世代。執行中的服務仍可能使用舊版程式。
[離線更新包](./administration.md)會一併保存壓縮檔、檢查碼和中繼資料。

## 限制

- 檔案權限無法隔離以同一帳號執行的行程，這些行程可能讀到暫存檔裡的 session 金鑰。
  既有檔案的權限也可能不同。
  用量紀錄和 hub 日誌在寫入失敗時可能缺漏，無法當成完整的稽核紀錄。
- 遮蔽功能只辨識 alc 在啟動時標記為機密、長度至少八個位元組且連續出現的原始值，
  包括 session 金鑰和 agy 的 `CLOUD_CODE_URL`。
  共享畫面和檔案預覽都會遮蔽，分次讀取仍能比對。使用者輸入的密碼、新核發的權杖、
  轉換過的內容或中間插入終端機控制碼的金鑰都可能漏掉。本機的 pairmux 用戶端
  會直接收到未經遮蔽的輸出。遮蔽功能也不會更動 agent 自己的日誌。
- `max_permission` 無法限制操作者安裝或啟用 mod。檢視者雖然不能更改網頁，
  瀏覽器仍會執行操作者啟用的 JavaScript。
- 上限只適用於網頁的權限控制項。操作者仍能直接輸入指令或用 agent 自己的選單
  切換模式。虛擬終端機也能通過 `alc confirm` 的終端機檢查。
- 如果壓縮檔和同一來源的檢查碼同時遭到替換，光靠比對無法確認發布者身分。
  從 3.9.1 起，`gh attestation verify` 可以確認壓縮檔出自這個儲存庫，加上 `--signer-workflow`
  還能確認出自它的發行工作流程，但 alc 不會替你執行這項檢查。請保護安裝目錄，並在內部分發前另行審核檔案。

## 團隊安全檢查清單

- [ ] 每台機器都使用 alc 3.9.1 以上版本，並重新啟動由舊版啟動的 hub 和 session。3.8.1 之前，本機上任何程式都能使用 session 的橋接埠，更換過的遠端權杖也要等 hub 重新啟動才會失效。3.9.0 之前，如果 shell 設定了代理伺服器，而 `NO_PROXY` 沒有排除 loopback，agent 會把送往該橋接埠的請求交給代理伺服器。3.9.1 之前，alc 建置時使用的相依套件後來被公告有弱點，其中一個在驗證 TLS 憑證的函式庫裡。
- [ ] 每位工程師使用獨立的系統帳號和私人設定目錄，限制他人讀取 agent 目錄、快取、日誌和備份。
- [ ] 固定使用審核過的執行檔和端點，包含備援設定。每次只提供必要的金鑰，並讓 loopback 連線略過代理伺服器。只在明確要信任對應簽發者時才設定 `ALC_SYSTEM_CA=1` 或 CA 憑證包（`ALC_CA_BUNDLE` / `SSL_CERT_FILE`），用 `alc doctor` 確認結果；作業系統憑證存放區異動後請重新啟動執行中的 hub 或背景服務，調整環境變數後也請重新啟動受影響的背景服務。
- [ ] 分享 agy 日誌前，先遮掉網址路徑中的金鑰。
- [ ] 不需要分享時就關閉。優先使用 loopback 和 tailnet，旁觀時使用檢視連結，機密工作避免走公開通道。
- [ ] 只把操作連結交給你信任的人，因為對方既能操作你的終端機，也能決定其他人開啟網頁時會執行哪些 JavaScript。
- [ ] 用 `alc doctor` 檢查 `max_permission`。升級並重新啟動舊版 hub，確保每份授權都綁定 session 且只能使用一次。
- [ ] 針對每個 runtime 演練更換權杖，檢查結束代碼，確認 `hub status` 仍可使用，並規劃如何中斷已連線的終端機。
- [ ] 逐一審核 mod，並在 agent 本身設定核准規則和沙箱。
- [ ] 在各平台測試代理伺服器連線與回復舊版的流程。安全性更新後，確認還有哪些 hub 和橋接程式仍在使用舊版，再結束部署。
