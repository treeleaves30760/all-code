# all-code (`alc`)

**用你已經在付錢的 Codex／ChatGPT 訂閱跑 Claude Code**，同一次登入還能讓
包括 Crush、OpenHands CLI、Mistral Vibe 和 Cline CLI 在內的另外十四個 coding agent 使用。每個 agent 都能選擇自己的 provider。任何 session
都能鏡像到網頁，從手機操作；每個登入還剩多少、每個請求花了多少，也都看得到。

[![CI](https://github.com/treeleaves30760/all-code/actions/workflows/ci.yml/badge.svg)](https://github.com/treeleaves30760/all-code/actions/workflows/ci.yml)
[![Latest release](https://img.shields.io/github/v/release/treeleaves30760/all-code?logo=github)](https://github.com/treeleaves30760/all-code/releases/latest)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](../LICENSE)
[![Platforms](https://img.shields.io/badge/platforms-macOS%20%7C%20Linux%20%7C%20Windows-lightgrey)](#安裝)

📖 **[完整文件](https://treeleaves30760.github.io/all-code/zh-TW/)** ·
🇬🇧 **[English](https://treeleaves30760.github.io/all-code/)**

[安全性總覽](https://treeleaves30760.github.io/all-code/zh-TW/security) · [部署與管理](https://treeleaves30760.github.io/all-code/zh-TW/administration) · [相容性](https://treeleaves30760.github.io/all-code/zh-TW/compatibility)

## 快速開始

```sh
curl -fsSL https://raw.githubusercontent.com/treeleaves30760/all-code/main/install.sh | sh
codex login
alc --codex claude
```

Windows PowerShell：`irm https://raw.githubusercontent.com/treeleaves30760/all-code/main/install.ps1 | iex`

沒有設定這個步驟：初始設定編在執行檔裡。alc 需要的是 `codex login` 寫下的
`auth.json`，以及 PATH 上的 `claude` —— alc 負責啟動 coding agent，本身不附帶
它們 —— 不需要 API key。

**接下來往哪走：**
[用 Codex 方案跑 Claude Code](#用-codexchatgpt-方案跑-claude-code) ·
[任何 provider 或本機模型](#任何-provider或本機模型) ·
[從手機操作](#從手機或瀏覽器操作) ·
[背景 session](#背景-session) ·
[用量、TPS 與成本](#用量tps-與成本) ·
[安裝](#安裝)

## 用 Codex／ChatGPT 方案跑 Claude Code

Claude Code 會以 `gpt-6.3-astra`、`medium` 強度啟動 —— 或是你自己的
`~/.codex/config.toml` 裡寫好的模型 —— 帶著該模型在 Codex 上真正的 context
window（GPT-6.2 Sol、GPT-6.1 Sol 與 Terra 是 500K，其他模型——包括 GPT-6.3 Astra——是 272K），而且 Codex 提供的每個 GPT 模型
都會出現在它自己的 `/model` 選單裡。Claude 的每個別名都會落在 Codex 模型上，
所以沒有任何請求會送到 Claude 模型。之後你直接跑 `claude`，還是會連到
Anthropic：選單寫進 `~/.claude/settings.json` 的預設模型，alc 會放回去；就算
session 來不及放回去就被砍掉，你下一次執行的 `alc` 指令也會補上。

```sh
alc --codex claude --model gpt-6-luna --effort low   # 只有這一次
alc --codex claude --context max                     # 最大 872K；消耗方案額度較快
alc --codex opencode                                 # 或 pi、copilot、goose、qwen、kimi、kilo、aider、crush、openhands、vibe、cline
alc codex                                            # Codex CLI 本身，用它自己的登入
```

十九個 agent 中，有十五個可以共用一次 `codex login`。Gemini CLI 使用 Google 的
API。Hermes Agent 的背景程式在 Codex 橋接結束後仍會執行，因此需要有自己位址的設定檔。
Grok Build 也需要這類設定檔，否則就得把個別 session 的橋接位址寫進共用的 `config.toml`。
Junie CLI 也需要有自己 API 位址的設定檔。
Claude Code 與 Antigravity CLI 有 Codex 模型選單，OpenCode、Pi、Copilot CLI、
Goose、Qwen Code、Kimi Code CLI、Kilo CLI、Aider、Crush、OpenHands CLI、Mistral Vibe 與 Cline CLI 則在啟動時取得一個 Codex 模型。

alc 支援 Codex CLI **0.177.3 以上**的版本，並隨 Codex 為新模型更新而跟進，不為
舊版保留相容；升級只要 `codex update`。已安裝的 Codex 比這個版本舊時，
`alc doctor` 會提出警告；仍然可以啟動。

→ [Codex 橋接](https://treeleaves30760.github.io/all-code/zh-TW/codex-to-claude)：
模型表、推理強度、context window，以及轉接器拿你的憑證做了什麼。

## 任何 provider，或本機模型

把任何一個 agent 指向 Anthropic、OpenAI API、OpenRouter、本機的 Ollama、
llama.cpp 或 vLLM 伺服器、DeepSeek、Moonshot、Z.ai、MiniMax、Groq、xAI、
Google、Mistral、阿里雲 Model Studio、Cerebras、Together、Fireworks、DeepInfra、
NVIDIA、Hugging Face、SambaNova，或自訂端點 —— 單次執行用一個旗標就能換。

```sh
alc config                 # 金鑰與各 agent 的預設值都在這裡
alc claude                 # 每個 agent 用它設定好的預設值
alc --openrouter codex
alc --deepseek pi
alc --openai crush run "整理這個專案的架構"
alc --openai openhands -t "說明這個專案的測試方式"
alc --openai vibe -p "說明這個專案的測試方式"
alc --openai cline -i --auto-approve false
alc --openai hermes
alc --openai grok -p "說明這個專案"
alc --openai junie "說明這個專案的測試"
alc --ollama claude
alc -p local-vllm opencode
```

alc 會在啟動前檢查每一組 agent／provider 的組合；agent 講不了 provider 的 API
時，就由它自己的橋接逐輪轉譯。Auto 模式在每個 provider 上都能用。在本機伺服器
上，alc 會把每個模型別名都釘在載入的模型上、讀出真正的 context window，並把第一
個 token 的逾時拉長到三十分鐘。

**自動切換備援。** 經過橋接的 session 所用的 provider 額度用完時，alc 會把同一個
回合交給備援 profile，讓 session 繼續進行，等額度重置後再切回來。要有 profile
指定備援才會啟用：

```toml
[providers.codex]
kind = "codex"
fallback = ["openrouter", "ollama"]
```

Google 的 Antigravity CLI 以它自己的身分執行：`alc agy` 用它自己的 Google 登入
啟動它，alc 從不讀取那個登入。Antigravity 的條款禁止其他工具用那個登入登入，
所以其他 agent 用它都會被拒絕；`alc claude --with-agy` 則讓 Claude Code 透過
MCP 把任務交給 agy。Gemini CLI（`alc gemini`）則在指向 Google 自身位址的 `google`
profile 上執行。

[Crush](https://treeleaves30760.github.io/all-code/zh-TW/agents#crush)（`alc crush`）
支援 Chat Completions、Responses 與 Anthropic Messages。alc 把金鑰放在
`ALC_CRUSH_API_KEY`，每次啟動都會重設大小模型。可先用 `alc --dry-run crush`
檢查專案設定和外掛是否衝突。

[OpenHands CLI](https://treeleaves30760.github.io/all-code/zh-TW/agents#openhands-cli)
（`alc openhands`）只在記憶體中套用設定檔指定的模型、位址和金鑰，保留原本儲存的設定。
使用相容於 OpenAI 的端點時，OpenHands 會依模型名稱選擇 Chat Completions 或 Responses。

[Mistral Vibe](https://treeleaves30760.github.io/all-code/zh-TW/agents#mistral-vibe)
（`alc vibe`）透過環境變數取得設定檔的連線資訊。alc 會在啟動前檢查專案的 agent 設定檔，
並讓產生標題、智慧核准和提示詞建議的請求都使用目前的模型。

[Cline CLI](https://treeleaves30760.github.io/all-code/zh-TW/agents#cline-cli)
（`alc cline`）為每個設定檔使用獨立的資料目錄，避免共用的 Cline 背景程式混用連線設定。
用 `alc cline history` 查看該設定檔的執行紀錄。Cline 預設會自動核准所有動作，
可用 `--auto-approve false` 關閉。

[Hermes Agent](https://treeleaves30760.github.io/all-code/zh-TW/agents#hermes-agent)
（`alc hermes`）為每個設定檔使用獨立的家目錄和閘道。變更金鑰或位址後，
請先關閉使用該設定檔的 session，再執行 `alc --provider <profile> hermes gateway stop`，
然後重新啟動。

[Grok Build](https://treeleaves30760.github.io/all-code/zh-TW/agents#grok-build)
（`alc grok`）為每個設定檔使用獨立的 `GROK_HOME`。alc 會指定對話和產生標題使用的
模型，並透過 `ALC_GROK_API_KEY` 傳入金鑰。

[Junie CLI](https://treeleaves30760.github.io/all-code/zh-TW/agents#junie-cli)
（`alc junie`）使用 alc 資料夾中的自訂模型檔。金鑰透過環境變數傳入。
Junie 沿用原本的家目錄、session 和信任設定。

→ [Provider](https://treeleaves30760.github.io/all-code/zh-TW/providers) ·
[Agent](https://treeleaves30760.github.io/all-code/zh-TW/agents) ·
[本機模型](https://treeleaves30760.github.io/all-code/zh-TW/local-models)

## 從手機或瀏覽器操作

任何 session、任何 agent、任何 provider —— 全都鏡像到一個網頁，任何連得到這台
機器的地方都能打開它。你自己的終端機完全照舊。

```sh
alc --share claude         # 印出頁面連結
alc sessions               # 再找一次連結，然後是有哪些在跑
alc attach 7QK2            # 從任何終端機接回某個 session

alc remote tunnel tailscale    # 只限你的 tailnet：印出 QR code 給手機掃
alc remote tunnel cloudflare   # 公開連結，行動網路也能用；按 Ctrl-C 關閉
alc remote qr                  # 再顯示一次連結，附 QR code
```

![打開一個 session 的遠端頁面](../website/static/img/remote/session.png)

頁面給你即時畫面、一列手機鍵盤沒有的按鍵、一個把整段提示詞一次送出的輸入框、
唯讀的檔案面板，以及 mods 可以擴充的用量、工作室與設定分頁。Session 由背景的
hub 擁有，所以活得比啟動它的終端機久（`ctrl-\` 然後 `d` 卸離）。在手機上，有
大顆的確認、取消、中斷按鈕和語音輸入可以回應 agent。它只綁在 loopback 上，直到
你允許更多：自己的 Wi-Fi 用 `--bind-lan`，或是開一條 tunnel —— hub 只有在
tunnel 執行期間才認得它的名字。

使用 `--mux` 搭配 pairmux 1.12.0 以上版本時，session 清單會顯示各個 agent 是
「工作中」、「閒置中」還是「等待核准」。這項功能只採用 agent 的 CLI 回報的狀態，
不會儲存 agent 說的任何內容。

連結本身就是憑證：拿到的人就能對 session 輸入。被共享的 Claude Code、Codex、
OpenCode 與 agy session 會以 **ask** 模式啟動，而要把 session 放寬到超過你設定的
上限，必須在主機的終端機上輸入 `alc confirm <ticket>`。

→ [遠端控制](https://treeleaves30760.github.io/all-code/zh-TW/remote-control)：
從手機連上、`--mux`、權限與威脅模型 ·
[Mods 與主題](https://treeleaves30760.github.io/all-code/zh-TW/mods)

## 背景 session

Claude Code 的 agent view —— `claude agents`、`claude --bg`、在空的提示列上按
`←` —— 會跑在 alc 給那個 session 的 provider 上：

```sh
alc --codex claude agents                     # 每一次派出都跑在 Codex 上
alc --codex claude --bg "fix the flaky test"  # 直接送到背景
alc bridge                                    # 背景橋接：在不在跑，以及在哪裡
```

alc 用一份不含金鑰的設定檔把 provider 交給 Claude Code，而 Codex 橋接是一個
獨立的小行程，閒著一小時沒事做就會停掉。

→ [背景 session](https://treeleaves30760.github.io/all-code/zh-TW/background-sessions)

## 用量、TPS 與成本

```sh
alc usage                  # 每個登入還剩多少，加上每日 token 與估算成本
alc usage weekly --chart   # 這個日曆週，附一張 PNG 圖表
alc usage yearly --wrapped # 一張橫跨所有 agent 與 provider、可以分享的圖
alc tps                    # 最近請求的首個 token 時間與每秒 token 數
```

```text
Accounts
     PROFILE     ACCOUNT          PLAN  LEFT        REMAINING
  ✓  anthropic   ~/.claude        max   ▰▰▰▰▰▰▰▰▱▱  5h 97% left, resets in 2h 53m — week 79% left, resets in 6d 4h
  ✓  codex       you@example.com  pro   ▰▰▰▰▰▰▰▱▱▱  week 66% left, resets in 5d 9h — no credits
```

alc 會向每個登入自己的服務商詢問還剩多少，從不把憑證寫回去。token 與成本統計
來自 alc 自己的帳本，以及這台機器上 Claude Code 與 Codex 的歷史紀錄，依內建的價格快照計價。
金額是以 API 計價的估算，不是帳單。在終端機上，`alc usage`、`alc tps` 與
`alc doctor` 會開啟互動式儀表板；遠端頁面的用量分頁也有同樣的統計。

→ [用量](https://treeleaves30760.github.io/all-code/zh-TW/usage)：量測的是什麼、
涵蓋範圍、成本與 JSON 報告

## 安裝

```sh
curl -fsSL https://raw.githubusercontent.com/treeleaves30760/all-code/main/install.sh | sh   # macOS、Linux、WSL
```

```powershell
irm https://raw.githubusercontent.com/treeleaves30760/all-code/main/install.ps1 | iex   # Windows PowerShell
```

安裝器會驗證下載內容，把 `alc` 放進 `~/.local/bin`（Windows：
`%USERPROFILE%\.local\bin`）並加進 PATH。缺少 pairmux 1.10.0 以上時，它也會幫你
補裝（有 `uv` 時）—— 不過只有 `--mux` 需要它；`ALC_NO_PAIRMUX_INSTALL=1` 與 `ALC_NO_PATH_UPDATE=1`
可以停用這些處理。你打算用的 agent 請自己安裝。

```sh
alc doctor                 # 執行檔、憑證、相容性；每個問題都附修法
alc update                 # 驗證並啟用最新版本
alc update --rollback previous
```

從原始碼建置需要 Rust 1.88 以上：`cargo build --release --locked`。要解除安裝，
等沒有 session 在用之後，移除 `alc` 及旁邊的 `.alc` 目錄，需要的話再刪掉
`alc config path` 顯示的目錄 —— 這也會刪掉你存下的 API key。

→ [快速上手](https://treeleaves30760.github.io/all-code/zh-TW/getting-started)：
各平台、pairmux 補裝、停用自動處理、更新、建置、解除安裝 ·
[指令一覽](https://treeleaves30760.github.io/all-code/zh-TW/getting-started#指令一覽) ·
[設定](https://treeleaves30760.github.io/all-code/zh-TW/configuration) ·
[疑難排解](https://treeleaves30760.github.io/all-code/zh-TW/troubleshooting)

## 第三方軟體與條款

Codex 橋接是第三方相容層，不是 OpenAI 或 Anthropic 的官方整合；把訂閱憑證交給
它之前，請先看過 [THIRD_PARTY.md](../THIRD_PARTY.md) 與你的 provider 條款。
`alc --codex agy` 會把 Google 官方的 Antigravity 用戶端指向 alc 的本機橋接，
Antigravity 並不認可這種做法：請自行承擔風險。

## 授權

`alc` 採用 MIT 授權。隨附的第三方授權聲明請見
[THIRD_PARTY.md](../THIRD_PARTY.md)。
