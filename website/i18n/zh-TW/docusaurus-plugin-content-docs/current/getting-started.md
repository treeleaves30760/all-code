---
id: getting-started
title: 快速上手
sidebar_label: 快速上手
sidebar_position: 2
description: 安裝 alc、用你的 Codex 登入跑 Claude Code、把 agy 以外的任何 agent 指向別的 provider、傳遞參數、啟動前先預覽，以及更新。
keywords:
  - alc install
  - alc update
  - launch claude code
  - switch llm provider
  - 中文
---

# 快速上手

安裝、登入 Codex 一次、啟動。這一頁其餘的內容都是選用的。

## 安裝

### Windows PowerShell

```powershell
irm https://raw.githubusercontent.com/treeleaves30760/all-code/main/install.ps1 | iex
```

### macOS

```sh
curl -fsSL https://raw.githubusercontent.com/treeleaves30760/all-code/main/install.sh | sh
```

### Linux / WSL

```sh
curl -fsSL https://raw.githubusercontent.com/treeleaves30760/all-code/main/install.sh | sh
```

安裝器會把 `alc` 放進 `~/.local/bin`（Windows 是
`%USERPROFILE%\.local\bin`），並在做得到的時候把那個目錄加進你的 User
PATH；做不到時，就印出你該自己加入的目錄。macOS／Linux 請重開終端機，
或 `source` 提示的設定檔；PowerShell 會同時更新 User PATH 與目前的 session。
`ALC_INSTALL_DIR` 可以指定別的目錄：macOS／Linux 不會自動將自訂目錄加入
PATH，Windows 則會。支援 Windows PowerShell 5.1 與 PowerShell 7，包含
64 位元 Windows 上執行的 32 位元 PowerShell。

安裝器驗證 payload，再執行 alc 內部安裝交易。`alc` 仍是完整執行檔的穩定入口，
旁邊的 `.alc/active.json` 選定 `.alc/generations/<digest>/alc`（Windows 為
`alc.exe`）。完成首次遷移後，後續啟用只切換 manifest，不替換 Windows 鎖住的
入口（之後由新啟用的世代把它移開、換成自己的副本，見[更新](#更新)）。請把旁邊的
`.alc` 目錄與入口一起保留。

### 選用的 pairmux 補裝

下載 alc、通過 SHA-256 驗證並完成安裝後，安裝器會用 `pairmux version` 檢查是否為
**1.10.0 以上**。已有相容版本就不更動；否則若 PATH 上有 `uv`，會執行
`uv tool install --upgrade pairmux`；沒有的話，就印出讓你自己執行的指令。安裝器
不會自動安裝 uv。

**只有 `--mux` 需要 pairmux，一般 alc 與普通 `--share` 都不需要。**缺少 uv、安裝
失敗，或舊 PATH 項目遮住新版時，都只會警告並提供手動指令，不會讓 alc 安裝失敗。
安裝之後會再次檢查版本，不會直接假設安裝成功。若仍找不到 pairmux，請重開終端機
（uv 的工具目錄可能要先執行 `uv tool update-shell` 才會在 PATH 上），並檢查
`pairmux version` 與 `alc doctor`。手動安裝：

```sh
uv tool install pairmux                                  # or: uv tool upgrade pairmux
brew install --cask treeleaves30760/pairmux/pairmux      # macOS, alternatively
```

或使用 [pairmux.treeleaves30760.com](https://pairmux.treeleaves30760.com) 上的安裝器。
要用不在 PATH 上的 pairmux，把 `ALC_PAIRMUX` 設成那個執行檔。

### 停用自動處理

`ALC_NO_PAIRMUX_INSTALL=1` 跳過自動 pairmux 補裝（舊的 `ALC_NO_TMUX_INSTALL=1`
仍然有效）。`ALC_NO_PATH_UPDATE=1` 則獨立停用 **alc 安裝器本身**的 PATH 修改與
session PATH 刷新。若要同時避免補裝依賴的副作用與安裝器修改 PATH，請**兩個都設**：

```sh
curl -fsSL https://raw.githubusercontent.com/treeleaves30760/all-code/main/install.sh | ALC_NO_PAIRMUX_INSTALL=1 ALC_NO_PATH_UPDATE=1 sh
```

```powershell
$env:ALC_NO_PAIRMUX_INSTALL = '1'
$env:ALC_NO_PATH_UPDATE = '1'
irm https://raw.githubusercontent.com/treeleaves30760/all-code/main/install.ps1 | iex
# 選用：清除覆寫，讓此 session 之後的安裝恢復預設行為。
Remove-Item Env:ALC_NO_PAIRMUX_INSTALL, Env:ALC_NO_PATH_UPDATE
```

從原始碼建置需要 Rust 1.88 以上：`cargo build --release --locked`。Codex
橋接就編在執行檔裡，不需要額外安裝橋接元件。原始碼建置若要搭配 `--mux`，
請另行安裝 pairmux。

## 第一次執行

```sh
codex login
alc --codex claude
```

沒有「先設定」這一步。起始設定已編譯進執行檔，`alc --codex claude`
直接在記憶體裡讀它。它只需要 `codex login` 寫下的 `auth.json`，以及 PATH
上的 `claude`；少了哪一個，它都會直接說是哪一個：

```text
error: Codex credentials were not found at ~/.codex/auth.json; run `codex login` and retry
error: 'claude' is not installed or not on PATH; install it from https://code.claude.com/docs/en/setup, then retry `alc claude`
```

Claude Code 會以 `gpt-6.3-astra` 搭配 `medium` 推理強度啟動 —— 或是你自己
`~/.codex/config.toml` 裡指定的那一組 —— 用的是該模型在 Codex 上真正的
context window，而 `/model` 選單裡會列出每一個 GPT 模型。模型、推理強度
分級，以及同一個登入上的其他 agent，都在 [Codex 橋接](./codex-to-claude.md)。
Antigravity CLI 也能跑在它自己的登入上：`alc agy`（見 [Antigravity
CLI](./agents.md#antigravity-cli-agy)），而 `alc --codex agy` 會替它加上 Codex 的
模型（請自行承擔風險）。那個 Google 登入只屬於 agy；`alc claude --with-agy` 則讓
Claude Code 改把工作交給 agy（見 [Antigravity](./providers.md#antigravity)）。

## 其他 provider

```sh
alc config                 # keys and per-agent defaults
alc claude                 # each agent on its configured default
alc --openrouter codex
alc --deepseek pi
alc --ollama claude
alc --llamacpp claude
alc -p local-vllm opencode
```

`--provider`（`-p`）接受 profile 名稱；當某個 kind 只有一個 profile
時，也可以直接寫 kind。`--anthropic`、`--openai`、`--openrouter`、`--codex`、
`--ollama`、`--vllm`、`--llamacpp`、`--deepseek`、`--moonshot`、`--zai`、
`--minimax`、`--groq`、`--xai`、`--google`、`--mistral`、`--alibaba`、`--cerebras`、
`--together`、`--fireworks`、`--deepinfra`、`--nvidia`、`--huggingface`、
`--sambanova`、`--agy`（只用於 `alc agy`）則是捷徑。金鑰可以存在本機，也可以從環境變數
讀取；環境變數優先。各個 kind 講的是什麼協定見 [Provider
相容性](./providers.md)，檔案放在哪裡見[設定](./configuration.md)。

## 參數傳遞

除了 Claude 專用、屬於 alc 的 `--model`、`--effort`、`--context`、`--save`
之外，agent 名稱後面的參數都會原封不動傳給 agent：

```sh
alc --codex codex exec "review this repository"
alc --openrouter claude --print "summarize the diff"
alc claude -- --model sonnet      # `--` hands even those names to Claude
```

alc 自己的旗標 —— `--metrics`、`--runtime`、`--share`、`--no-share`、`--bind-lan`、
`--name`、`--permission`、`--mux`、`-t` —— 要寫在 agent 名稱前面。寫在後面，alc
會直接停下來，而不是把它們交給 agent —— 除非你在 agent 名稱後面緊接著寫上
`--`，那就表示你指的是 agent 自己的旗標：

```text
error: `--share` is alc's own flag but it came after the agent's arguments, where it would be passed to claude instead; put it before the agent name, or put the agent's own flags after `--`, as in `alc claude -- <args>`
```

## 預覽與檢查

```sh
alc --codex --dry-run claude   # the resolved command, secrets redacted; says when a launch would be refused
alc doctor                     # binaries, credentials, compatibility, defaults, bridge, remote state
```

`alc doctor` 只要發現問題就會以非零狀態碼結束，並逐項說明該怎麼修。在終端機上
它會開啟互動式檢視，Summary 排在最前面；`--plain` 則印出文字報告（見[互動式
檢視](./usage.md#互動式檢視)）。錯誤訊息本身收在[疑難排解](./troubleshooting.md)。

## 更新

```sh
alc update --check
alc update
alc update --download-only "$HOME/alc-bundle"
alc update --from "$HOME/alc-bundle" --offline
alc update --rollback previous --offline
```

`alc update` 會選擇符合這台機器作業系統與 CPU 的發行包，核對公開 SHA-256 與
包內執行檔版本，發布不可變世代，再原子啟用。完整執行檔的穩定入口讀取旁邊的
`.alc/active.json`，將新呼叫轉到 `.alc/generations/<digest>/alc[.exe]`。
執行中的世代不會跟著新的 active 選擇走；helper 與 daemon 使用雜湊釘住的
執行檔路徑。

Windows 上啟動行程的成本高，因此入口會保持為目前啟用世代的副本，由
`.alc/front.json` 記錄是哪一個；這樣的入口直接以該世代的身分執行指令，不再多啟動
第二個行程。更新或 rollback 之後的第一個指令仍經過舊入口；接著新啟用的世代會把
入口換成自己的副本，仍在執行中的舊入口則移到 `.alc/trash`，等沒有行程在用之後由
後續指令清掉。入口無法替換時（例如被掃毒程式佔住），指令仍經由第二個行程正常運作，
一天後再重試。比這個行為更舊的世代不會替換入口，所以 rollback 到這種世代之後，
指令又會是兩個行程。macOS 與 Linux 本來就每個指令只有一個行程（入口以 `exec` 轉到
世代）；在那裡改由更新替換入口檔案（見下文），一般指令從不讀取或核對入口。

每個指令都會用 SHA-256 摘要核對選定的執行檔。結果記在 `.alc/verified.json`，以
檔案大小、寫入時間、檔案識別，以及 Windows 上的 NTFS 變更時間（一般工具改不回去）
為鍵；之後的指令在這些都沒變、而且紀錄未滿一天之前直接採信，滿一天就重新完整雜湊。
常駐好幾天的行程（例如 hub）也遵守同一條規則。`alc update`、`--rollback` 與
`alc doctor` 一律完整雜湊，`doctor` 會把不符顯示為失敗列並說明處理方式。這份紀錄防
的是損毀與不小心的改寫，不是本來就能寫入安裝目錄的程式：連所有時間戳都改回去的竄
改，會在一天內的下一次完整雜湊被發現，而不是下一個指令。

:::note
以下關於損毀安裝的行為從 3.6.0 開始提供。3.5.0 及更早的版本遇到損毀的安裝時，會停在
`generation executable checksum mismatch`；重新執行安裝程式即可修復。macOS 與 Linux
上替換入口的行為從 3.11.0 開始提供；3.10.1 及更早的版本，入口一直是第一次安裝時放上的
那個執行檔。
:::

在 macOS 與 Linux 上，由 3.11.0 或更新版本執行的更新（`alc update`、`--from`，或它的
安裝程式）會把入口換成所啟用世代的副本。更新是由已安裝的 alc 執行的，所以用
`alc update` 更新**到** 3.11.0 時還不會替換入口；下一次更新才會，執行 3.11.0 的安裝
程式也會。副本先在入口所在的資料夾準備好，再改名蓋過入口，所以正從舊入口執行的指令不受
影響，接著才更新 `.alc/front.json`。只有仍是 `front.json` 所記錄副本的入口才會被替換；
不相符的入口和以前一樣被拒絕（`stable front checksum mismatch`）。`PATH` 上的 `alc`
若是符號連結，它指向的檔案才是入口（`.alc` 資料夾就在它旁邊），被替換的是那個檔案，
連結本身不變。入口無法替換時（例如資料夾唯讀），更新仍會完成，並用一行說明入口維持
原樣與原因；下一次更新會再試。rollback 不會動入口：它啟動的永遠是目前啟用的世代。

目前啟用的世代若已損毀（執行檔被改動、截斷或不見，或 manifest 不見、讀不懂、與執行
檔不符），在任何平台上重新執行安裝程式都能修復。`alc` 指令本身怎麼反應，取決於它的
入口，也就是 `PATH` 上那個 `alc` 檔案：

- **Windows：** 入口會保持為啟用世代的副本，所以只要更新到 3.6.0 或更新的版本就生效。
  其他指令會拒絕啟動並提示執行 `alc update`（或安裝程式）；`alc update` 與
  `alc doctor` 仍可從入口執行。`alc update --check` 也會回報損毀，並說明
  `alc update` 接著會怎麼做。
- **macOS 與 Linux：** 由 3.11.0 或更新版本執行的每次更新都會替換入口（見上文）。
  入口已這樣替換過一次，或是用 3.6.0 或更新版本首次安裝的，反應和 Windows 相同。用
  3.5.0 或更早版本首次安裝、又在任何由 3.11.0 或更新版本執行的更新之前就已損毀的安裝，
  入口仍是第一次安裝時放上的執行檔：它只會停在原始錯誤
  （`generation executable checksum mismatch`），也無法替你執行 `alc update`；請重新
  執行安裝程式，它會修復安裝並替換入口。

安裝同一版本（或更新的版本）時，核對失敗的世代會被換成完整驗證過的新副本：新副本先在
旁邊完整準備好，再把損毀的資料夾改名移開、新副本改名就位。若安裝的是更新的版本，損毀
的世代會被移開，`--rollback` 仍保留它之前的世代。核對通過的世代一律不動，下載與核對的
方式和一般更新完全相同。仍在執行損毀執行檔的行程（hub、session）不受影響，被移開的副本
在沒有行程使用後，由該次或之後的更新清掉。更新絕不降版：最新發行版比損毀的版本舊時，
請用該版本的安裝程式或 `alc update --from <該版本的 bundle> --offline`。`--rollback`
不會從損毀的安裝切走；請先修復。

既有前景／背景／共享 session 與舊 host 不會被重啟或 drain。新啟動使用自己
世代的 hub／橋接。Runtime 檔放在 `<config>/run/g/<shortid>` 命名空間，legacy
保留 `<config>/run`。真實 provider 設定、憑證、共享政策與用量帳本仍共用。
舊世代保留，不自動回收；不要刪掉仍被 session 或 helper 使用的世代。

| 選項 | 作用 |
| --- | --- |
| `--check` | 在線上檢查，不套用。 |
| `--force` | 即使目前版本相同，也重新安裝選定發行包。 |
| `--download-only BUNDLE_DIR` | 保存已驗證 bundle，不套用；最新版本已安裝時也一樣會下載。 |
| `--from BUNDLE_DIR --offline` | 驗證並套用完整本機 bundle，**不查 GitHub、不連網**；啟用前有界核對中繼資料、壓縮檔檢查碼、平台與包內執行檔版本。 |
| `--rollback previous` 或 `--rollback <digest>` | 啟用保留的世代，不回復設定、憑證或用量紀錄；可以加 `--offline`。 |

Download-only 永遠不啟用，目標須為新建或空目錄；各 bundle 各自保存。
Bundle 或驗證失敗不切換 active 世代。回滾仍保留其他
世代，不重啟 host。Self-update 只改 alc：**`alc --codex update` 仍是 alc 自我
更新，不是更新 Codex CLI**。不更新 agent、pairmux 或 PATH。外部套件更新與共用
驗證憑證輪替不在此保證內；舊 host 與外部 Codex 不使用新版 alc 的更新鎖。

### 管理舊 owner

`alc sessions` 彙整 legacy 與各世代 owner，每個 owner 各有瀏覽器 URL。
`attach`、`kill`、`rename` 會跨 owner 找到真正擁有者；ID 前綴有歧義就拒絕。
`--runtime <id|legacy>` 是全域的 owner 選取參數：

```sh
alc sessions
alc attach 7QK2
alc --runtime legacy bridge stop
alc --runtime legacy hub stop --drain
```

多個 owner 執行中時，`hub stop` 與 `bridge stop` 要明確指定 runtime。停止橋接
可能中斷長請求，hub drain 會結束該 owner 的 session；兩者都不是零中斷，
也不是更新步驟。各 owner 的頁面只列自己的 session，不是瀏覽器的合併檢視。

### 從舊 alc 首次遷移

舊 2.0.0 updater，尤其 Windows 的退出後 finalizer，無法被下載的 2.0.1 payload
追溯修復。請用 2.0.1 以上的安裝器建立穩定入口。Unix 的首次操作可以原子替換舊入口；
Windows 若鎖住入口，新交易會以錯誤結束，保留驗證過的 payload 供重試，不啟用、
不殺使用者行程，也不排程新的 finalizer。後續切換 manifest 不覆寫入口；Windows 上
之後由啟用的世代把它移開再替換，見[更新](#更新)。

等舊行程自然結束後重試，或用不同的 `ALC_INSTALL_DIR` 並排安裝，明確呼叫該路徑。
待處理不等於完成；不要只為了更新而停止執行中的工作。

## 解除安裝

等使用保留世代的 session／helper 都結束，再刪除 `alc` 與旁邊的 `.alc` 安裝
目錄。設定目錄的位置由 `alc config path` 告訴你；刪掉它的同時，也會刪掉本機
儲存的 API key，且無法復原。

## 從原始碼建置

需要 Rust 1.88 以上：

```sh
cargo build --release --locked
```

Codex 橋接是 alc 自己的程式碼（`src/bridge/`），直接編進執行檔裡，所以從
原始碼建置就是完整的建置 —— 什麼都不用再裝，`alc --codex <agent>` 就能
用。發行包也因為同樣的理由只放一個執行檔 `alc`，旁邊附上授權聲明
（`LICENSE`、`THIRD_PARTY.md`、`THIRD_PARTY_LICENSES/`）。

常用的開發檢查：

```sh
cargo fmt -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-targets
```

## 指令一覽

| 指令 | 作用 |
| --- | --- |
| `alc claude`、`codex`、`opencode`、`pi`、`copilot`、`goose`、`qwen`、`kimi`、`agy`、`kilo`、`aider`、`gemini`、`crush`、`openhands`、`vibe`、`cline`、`hermes`、`grok`、`junie` | 用該 agent 設定好的 provider 啟動它 |
| `alc config` | 設定用的 TUI；另有 `init`、`show`、`path`、`upsert`、`key`、`set-default`、`remove`（見[設定](./configuration.md)） |
| `alc doctor` | 執行檔、憑證、相容性、預設值，以及橋接與遠端狀態；在終端機上是互動畫面，`--plain`（見[`alc doctor` 檢查哪些項目](./troubleshooting.md#alc-doctor-檢查哪些項目)） |
| `alc models` | Codex 橋接提供的 GPT 模型，加上 `--agy` 則是 Antigravity CLI 的模型；`--refresh`、`--json` |
| `alc mcp agy` | stdio MCP 伺服器，唯一的工具會把任務交給 `agy --print`（見[把工作交給 agy](./providers.md#把工作交給-agy)）；`alc claude --with-agy` 會把它接進 Claude Code |
| `alc usage [weekly\|monthly\|yearly]` | 帳號／額度、相容帳本與每日 token／成本統計；在終端機上是分頁儀表板；`--timezone`、`--chart[=PATH]`、`--wrapped[=PATH]`、`--daily`、`--monthly`、`--details`、`--offline`、`--pricing-file`、`--no-tui`（`-nt`）、`--json`（見[用量](./usage.md)） |
| `alc tps` | 用戶端觀測的 TTFT 與估算／E2E 每秒 token 數；在終端機上是儀表板；預設最新 20 筆有 timing 的請求（儀表板為 200 筆），`--include-unmeasured`、`--limit`、`--no-tui`（`-nt`）、`--json` |
| `alc update` | 驗證並啟用不可變的 alc 世代；`--check`、`--force`、`--download-only`、`--from ... --offline`、`--rollback`（見[更新](#更新)） |
| `alc share <agent>` | 啟動 agent，並把 session 鏡像到網頁（見[遠端控制](./remote-control.md)） |
| `alc sessions` | 跨世代與 legacy 的共享 session，以及各 owner 的頁面連結 |
| `alc attach <id>` | 把這個終端機接回某個共享的 session |
| `alc rename <id> <name>` | 替頁面上某個 session 的卡片改名 |
| `alc kill <id>` | 停掉一個共享的 session |
| `alc hub` | `status`、`start`、`stop --drain`、`stop -a`／`--all`（所有 owner 與其 session）；否則多個 owner 時停止須指定 `--runtime <id\|legacy>` |
| `alc bridge` | Claude 的持續 Codex／量測 host；`status`、`stop`；多個 owner 時停止須指定 `--runtime <id\|legacy>`（見[背景 session](./background-sessions.md)） |
| `alc remote` | `status`、`url`、`on`/`off`、`auto-share`、`allow-host`、`token --rotate`、`web` |
| `alc confirm <ticket>` | 核准某個共享 session 提出的權限變更 |

各指令有哪些旗標，`alc <command> --help` 會告訴你。

除了 `--model`、`--effort`、`--context`、`--save` 之外，`--with-agy` 也是 Claude
專用、屬於 alc、不會被轉送的旗標。你自己傳給 Claude Code 的 `--settings` 會被合併
進 alc 那一份，衝突時以你的為準，因為 Claude Code 只讀一份。其他參數傳遞的例子：

```sh
alc --ollama opencode run "fix the failing test"
alc --codex claude -- -p "fix the flaky test"
alc --codex claude -- --bg --name nightly "run the slow suite"
```

`--` 要緊接在 agent 名稱後面，排在它所有旗標之前；寫得比那更後面，它就會
變成一個參數本身，被傳到 agent 手上。

所以 `claude -p "提示"` 要寫成 `alc claude -- -p "提示"`：少了 `--`，`-p` 是用來選
alc 的 provider。Vibe、Junie、Cline、Hermes 和 Grok 是例外，寫在它們名稱後面的
`-p` 會直接交給 agent。

`alc --codex --dry-run claude` 會印出解析後的 agent 與 provider、機密已遮蔽的
指令、啟動有用到內建轉接器時的那一行，以及它會寫入的每一個檔案。加上
`--share` 時，指令裡會帶著真正共享時會加上的權限旗標，每個 agent 都一樣；打錯的
`--permission` 也會讓 dry-run 失敗，就跟真正啟動時一樣。Dry-run 不啟動
listener，也不寫入任何東西，包含加了 `--metrics` 的情況。
