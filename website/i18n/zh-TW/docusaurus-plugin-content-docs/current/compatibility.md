---
id: compatibility
title: 相容性
sidebar_position: 9
description: alc 發布的執行檔、CI 測試範圍，以及 Codex CLI、pairmux 與其他 agent 的版本需求。
---

# 相容性

請先確認**實際執行 alc 的機器**用哪種作業系統和處理器。[安裝程式](./administration.md)
會據此選擇壓縮檔。各個 agent 要另外安裝。

## 發布版本與 CI 測試範圍

| 作業系統 | x86-64 編譯目標 | Arm64 編譯目標 | 發布時的建置環境 |
| --- | --- | --- | --- |
| macOS | `x86_64-apple-darwin` | `aarch64-apple-darwin` | 分別用 `macos-15-intel` 和 `macos-15`，打包成 tar.gz |
| Linux | `x86_64-unknown-linux-musl` | `aarch64-unknown-linux-musl` | 在 `ubuntu-24.04` 和 `ubuntu-24.04-arm` 上建置，靜態連結，打包成 tar.gz |
| Windows | `x86_64-pc-windows-msvc` | `aarch64-pc-windows-msvc` | 在 `windows-latest` 和 `windows-11-arm` 上用 MSVC 建置，打包成 zip |

[CI](https://github.com/treeleaves30760/all-code/blob/main/.github/workflows/ci.yml)
在 `ubuntu-latest`、`macos-latest` 和 `windows-latest` 的預設主機上執行 Clippy
與 Rust 測試，包括實際啟動 pairmux 的測試。Unix 安裝程式在 Ubuntu 和 macOS
上測，Windows 則用本機建置的 x64 執行檔，在 Windows PowerShell 5.1 和
PowerShell 7 各測一次。網頁的 JavaScript 測試與隨附資源的完整性檢查都在 Ubuntu 上跑。

[發布流程](https://github.com/treeleaves30760/all-code/blob/main/.github/workflows/release.yml)
會在同類型的機器上建置以上六種執行檔，發布前先從壓縮檔取出並啟動一次，發布後
再用兩種 PowerShell 實際測試 Windows 安裝程式。啟動就只是啟動：上面的測試沒有在
Linux Arm64、Windows Arm64 上跑，也沒有拿 musl 執行檔來跑；主機名稱也不代表最低
作業系統版本。從原始碼建置需要 **Rust 1.88** 以上。CI 在 Ubuntu 上用 1.88 檢查編譯，測試則用穩定版 Rust。

## Codex 與 pairmux

| 功能 | 版本需求 | 版本較舊時的行為 |
| --- | --- | --- |
| Codex CLI | **0.177.3** 以上 | `alc doctor` 讀到較舊的版本會警告，alc 仍會啟動 Codex。內建的 GPT-6.3 Astra 模型清單以這一版為準。 |
| `--share --mux`（也接受 `--tmux`） | **pairmux 1.10.0** 以上 | alc 會檢查 `pairmux version`。找不到程式、讀不出版本或版本太舊，`--mux` 就無法啟動。單用 `--share` 不需要 pairmux。 |
| alc 3.8.0 的活動指示器 | **pairmux 1.12.0** 以上 | 若 agent 的 CLI 有回報狀態，遠端網頁的 session 清單會顯示使用 `--mux` 的 agent 是「工作中」、「等待核准」或「閒置中」。使用 pairmux 1.10.x 或 1.11.x 時，`--mux` 仍可正常運作，只是不會顯示活動狀態。 |

請在啟動 agent 的同一個環境裡執行 `alc doctor` 和 `pairmux version`。安裝程式會檢查
PATH 上第一個找到的 pairmux。若有設定 `ALC_PAIRMUX`，也要確認該執行檔的版本。
最低版本的預發行版仍算太舊，例如 `1.10.0-rc.1` 就不符合 1.10.0 的要求。

## 各 agent 的 CLI

[Agent 指南](./agents.md)列出了能搭配使用的 provider。只有 Codex 明訂整體最低版本。
在團隊換用新版 CLI 之前，請先確認實際要用的功能。

| Agent | 專案記載的版本或功能需求 |
| --- | --- |
| Claude Code（`claude`） | 透過 `--settings` 傳入設定，由 alc 管理憑證時會用 `apiKeyHelper`。[模型選單](./codex-to-claude.md)採用 2.1.243 加入的 `modelPicker`，舊版仍可選取啟動時的預設模型。 |
| Codex CLI（`codex`） | 支援 0.177.3 以上。透過橋接使用 ChatGPT 帳號需要 `codex login` 寫入的 `auth.json`。原生的 `alc codex` 能處理 `persistent` 推理強度。另外在 macOS 上用 0.180.0 檢查過：在 Responses 設定檔上執行一次 `codex exec`，送出的請求和 0.177.3 相同，都只有一個；alc 為共享 session 傳入的沙箱與核准選項，Codex 也都接受。沒有用 0.180.0 測試透過橋接使用 ChatGPT 帳號。 |
| OpenCode（`opencode`） | alc 會檢查主要版本號。一般 session 從第 2 版起會加上 `--standalone`，讓這次啟動的環境獨立運作。第 1 版不接受這個參數。 |
| Kilo CLI（`kilo`） | 已以 7.10.0（`@kilocode/cli`）實測。透過 `KILO_CONFIG_CONTENT` 設定，並一律設定 `KILO_NO_DAEMON=1`，避免執行中的 Kilo daemon 接手 session 而忽略設定檔。搭配 alc 3.22.1，已在 macOS 以 7.11.3 重新檢查金鑰和提示文字送往何處。 |
| Aider（`aider`） | 以 0.86.2（`aider-chat`）實測。透過 LiteLLM 支援 Chat Completions 與 Anthropic Messages。alc 會用命令列參數和自己的模型設定檔指定端點，專案的 `.env`、`.aider.conf.yml` 或 `.aider.model.settings.yml` 都無法改變請求的去向；代價見 [Aider](agents.md#aider)。 |
| Gemini CLI（`gemini`） | 已以 0.74.1（`@google/gemini-cli`）核對。僅支援指向 Google 自身位址的 `google` 設定檔；目前尚未支援自訂 `base_url`。啟動前會讀取使用者、工作區與系統設定檔，若選用或強制了 `gemini-api-key` 以外的登入方式就會拒絕啟動。 |
| Crush（`crush`） | 以 1.1.0 實測 API 直連與設定載入順序。尚未測試 Windows，也未對 Codex 橋接路徑做端對端測試。啟動前的檢查請見 [Crush](./agents.md#crush)。 |
| [OpenHands CLI](./agents.md#openhands-cli)（`openhands`） | 在 macOS 上以 CLI 1.16.0、SDK 1.21.0、LiteLLM 1.114.2 實測直連請求、已儲存的設定和續接對話。未測試 Windows，也未對 Codex 橋接做端對端測試。 |
| [Mistral Vibe](./agents.md#mistral-vibe)（`vibe`） | 在 macOS 上以 3.2.7 實測直連請求、設定優先順序、資料夾信任和標題請求。未測試 Windows、Linux，也未對 Codex 橋接做端對端測試。 |
| [Cline CLI](./agents.md#cline-cli)（`cline`） | 在 macOS 上以 npm 套件 `cline` 3.0.77 實測直連請求、隔離背景程式、資料夾信任與歷史紀錄。未測試 Windows、Linux，也未對 Codex 橋接做端對端測試。 |
| [Hermes Agent](./agents.md#hermes-agent)（`hermes`） | 在 macOS 上以 1.0.8 和獨立家目錄實測三種 API 格式及閘道隔離。未測試 Windows、Linux 和透過 Hermes 官方安裝程式安裝的版本。不支援 Codex 登入。 |
| [Grok Build](./agents.md#grok-build)（`grok`） | 在 macOS 上以 1.0.116 和獨立家目錄實測單次請求和互動式 session。未測試 Linux 和 Windows。不支援 Codex 登入。 |
| [Junie CLI](./agents.md#junie-cli)（`junie`） | 在 macOS arm64 上以 26.12.2（4327.12）實測。未登入 JetBrains 也能執行單次任務和使用互動畫面。未測試 Windows 和 Linux。 |
| Pi（`pi`） | 使用 `models.json`、`--provider`、`--model`，設定推理強度時還會用 `--thinking`。使用 Codex 帳號時，Pi 會從環境變數讀取 session 權杖，並在 `authHeader: true` 時以 Bearer 權杖送出。搭配 alc 3.22.1，已在 macOS 以 0.74.2、1.11.0 和 1.12.0 檢查金鑰和提示文字送往何處。 |
| Copilot CLI（`copilot`） | 透過 `COPILOT_PROVIDER_*` 和 `COPILOT_MODEL` 環境變數傳入 provider 金鑰並選擇模型。 |
| Goose（`goose`） | 使用 `GOOSE_PROVIDER`、`GOOSE_MODEL` 和對應 provider 的環境變數。 |
| Qwen Code（`qwen`） | 使用 `--auth-type` 和對應的 OpenAI、Anthropic 或 Gemini 環境變數。搭配 alc 3.22.1，已在 macOS 以 0.31.0 和 0.32.0 檢查金鑰和提示文字送往何處。 |
| Kimi Code CLI（`kimi`） | 透過 `KIMI_MODEL_*` 環境變數在該次執行時設定（不寫檔，`~/.kimi-code/config.toml` 維持原樣）。傳入 `-m`／`--model` 會改用自己設定檔裡的別名並繞過 alc profile。不支援已封存的 `kimi-cli`，macOS 與 Linux 上會拒絕啟動。 |
| Antigravity CLI（`agy`） | 使用自己的 Google 帳號登入。橋接時，RPC 和資源請求都必須保留 `CLOUD_CODE_URL` 的網址路徑，已在 1.5.32 確認。MCP 的 `stream-json` 範例來自 1.5.18。這兩個版本都沒有列為最低版本。 |

測試新版 agent 時，請透過 alc 啟動新的 session。用戶端必須使用啟動時取得的
[session 金鑰](./security.md#個別-session-的轉接器)。若已儲存的 provider 設定或執行中的
伺服器覆寫了憑證，請見 [Session 橋接程式回傳 401](./troubleshooting.md#session-橋接程式回傳-401)。
