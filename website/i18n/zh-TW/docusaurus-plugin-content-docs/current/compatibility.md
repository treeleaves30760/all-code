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
| Linux | `x86_64-unknown-linux-musl` | `aarch64-unknown-linux-musl` | 在 `ubuntu-latest` 上交叉編譯，打包成 tar.gz |
| Windows | `x86_64-pc-windows-msvc` | `aarch64-pc-windows-msvc` | 在 `windows-latest` 的 x64 主機上用 MSVC，Arm64 採交叉編譯，打包成 zip |

[CI](https://github.com/treeleaves30760/all-code/blob/main/.github/workflows/ci.yml)
在 `ubuntu-latest`、`macos-latest` 和 `windows-latest` 的預設主機上執行 Clippy
與 Rust 測試，包括實際啟動 pairmux 的測試。Unix 安裝程式在 Ubuntu 和 macOS
上測，Windows 則用本機建置的 x64 執行檔，在 Windows PowerShell 5.1 和
PowerShell 7 各測一次。網頁的 JavaScript 測試與隨附資源的完整性檢查都在 Ubuntu 上跑。

[發布流程](https://github.com/treeleaves30760/all-code/blob/main/.github/workflows/release.yml)
會建置以上六種執行檔，發布後再用兩種 PowerShell 實際測試 Windows 安裝程式。
測試主機並未涵蓋每一種組合。光看建置清單，無法認定 Linux 和 Windows 都在 Arm64
實機上測過、每個 musl 執行檔都跑過測試，也無法推算最低作業系統版本。從原始碼
建置需要 **Rust 1.88** 以上。CI 在 Ubuntu 上用 1.88 檢查編譯，測試則用穩定版 Rust。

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
| Codex CLI（`codex`） | 支援 0.177.3 以上。透過橋接使用 ChatGPT 帳號需要 `codex login` 寫入的 `auth.json`。原生的 `alc codex` 能處理 `persistent` 推理強度。 |
| OpenCode（`opencode`） | alc 會檢查主要版本號。一般 session 從第 2 版起會加上 `--standalone`，讓這次啟動的環境獨立運作。第 1 版不接受這個參數。 |
| Pi（`pi`） | 使用 `models.json`、`--provider`、`--model`，設定推理強度時還會用 `--thinking`。 |
| Copilot CLI（`copilot`） | 透過 `COPILOT_PROVIDER_*` 和 `COPILOT_MODEL` 環境變數傳入 provider 金鑰並選擇模型。 |
| Goose（`goose`） | 使用 `GOOSE_PROVIDER`、`GOOSE_MODEL` 和對應 provider 的環境變數。 |
| Qwen Code（`qwen`） | 使用 `--auth-type` 和對應的 OpenAI、Anthropic 或 Gemini 環境變數。 |
| Kimi Code CLI（`kimi`） | 透過 `--config-file` 讀取 alc 產生的 TOML 檔案。若自行傳入 `--config` 或 `--config-file`，alc 就會略過合併。 |
| Antigravity CLI（`agy`） | 使用自己的 Google 帳號登入。MCP 轉接器以 1.5.18 的 `stream-json` 輸出為範例，程式沒有要求一定要用這一版。 |
