---
id: administration
title: 在組織內部署 alc
sidebar_label: 部署與管理
sidebar_position: 8
description: 固定 alc 版本、準備離線更新包、設定代理伺服器和個人目錄，以及收集診斷資料。
---

# 在組織內部署 alc

先確認各台機器的[平台與 agent 版本](./compatibility.md)。執行檔和旁邊的 `.alc`
目錄要放在一起。每位使用者都應有獨立的設定目錄和 agent 登入帳號。
開放 session 分享前，請先閱讀[安全性總覽](./security.md)。

## 安裝與指定版本

| 來源 | 部署方式 |
| --- | --- |
| 安裝程式 | macOS 和 Linux（含 WSL）使用 `install.sh`，Windows 使用 `install.ps1`。未指定版本時，腳本會下載 GitHub 上最新的發行版。 |
| 發行版壓縮檔 | 從[同一個發行版](https://github.com/treeleaves30760/all-code/releases)取得符合平台的 tar.gz 或 zip 和 `checksums.txt`。先用核准的 SHA-256 摘要核對壓縮檔，再取出 `alc` 或 `alc.exe`。從 3.9.1 起，還可以用 `gh attestation verify ARCHIVE --repo treeleaves30760/all-code` 確認檔案出自這個儲存庫的工作流程（[更嚴格的檢查](./security.md#更新與發行檔來源)）。分發時請保留授權聲明。 |
| 原始碼 | 取出審核過的標籤版本，用 Rust 1.88 以上執行 `cargo build --release --locked`。產出的 `target/release/alc`（Windows 為 `alc.exe`）已內建橋接程式。 |

集中管理時，除了指定要下載的版本，安裝腳本也要取自核准的標籤。執行前請先檢查內容。
以下假設已將 [install.sh](https://github.com/treeleaves30760/all-code/blob/v3.23.16/install.sh)
或 [install.ps1](https://github.com/treeleaves30760/all-code/blob/v3.23.16/install.ps1)
存到本機，並由管理員另行管理 PATH 和 pairmux。

```sh
ALC_VERSION=v3.23.16 ALC_NO_PATH_UPDATE=1 ALC_NO_PAIRMUX_INSTALL=1 sh ./install.sh
```

```powershell
$env:ALC_VERSION = 'v3.23.16'
$env:ALC_NO_PATH_UPDATE = '1'
$env:ALC_NO_PAIRMUX_INSTALL = '1'
.\install.ps1
```

PowerShell 的環境變數會保留到這個工作階段結束。兩個腳本都會在安裝前核對壓縮檔
的檢查碼與執行檔的版本，也會移除目的目錄裡舊版留下的 `claude-codex` 輔助程式。
**指定的版本只對安裝程式有效**，之後執行 `alc update` 仍會查詢最新版。
要固定版本，請控管安裝目錄的寫入權限，並只分發核准的更新包。
若要讓新舊兩版並存，請將舊版裝到另一個目錄。

| 平台 | 預設目錄 | PATH 裡沒有這個目錄時 |
| --- | --- | --- |
| macOS 和 Linux | `~/.local/bin` | 僅在使用預設安裝位置時，腳本才會把 PATH 設定附加到 `.zshrc`、`.bashrc` 或 `.profile`。請重新開啟終端機。 |
| Windows | `%USERPROFILE%\.local\bin` | PowerShell 可以更新使用者和目前工作階段的 PATH，自訂安裝目錄也適用。 |

### pairmux 會另外安裝

除非明確停用，兩個安裝程式都會先檢查 PATH 上第一個找到的 `pairmux`。
若版本符合需求就保留。否則，只要找得到 `uv`，就會執行
`uv tool install --upgrade pairmux`，從 uv 設定的套件索引（預設為 PyPI）
另外下載，沒有固定版本。若未安裝 uv 或安裝過程失敗，腳本會顯示警告，alc 仍可使用。
腳本不會安裝 uv 或各個 agent CLI。若要自行提供核准的 pairmux，
請設 `ALC_NO_PAIRMUX_INSTALL=1`。只設 `ALC_NO_PATH_UPDATE=1` 仍會下載。

一般分享不需要 pairmux。使用 `--share --mux` 時，每個 session 各自啟動一個
pairmux 內建伺服器，帶有 `--no-log` 和獨立的 `XDG_CONFIG_HOME`。
**平常設定的 pairmux 核准政策不會套用到這次啟動。** 請在 agent 和作業系統上
一併落實必要的控管。

## 離線安裝與更新

1. 找一台可上網、作業系統和處理器架構都與目標機器相同的電腦，用已安裝的 alc
   準備一個全新或空白目錄。每種平台各準備一份。

   ```sh
   alc update --download-only "$HOME/alc-bundle"
   ```

2. 核准前先確認版本。即使已安裝最新版，這個指令仍會下載最新發行版，現有安裝維持原狀。
   請透過可信任的管道搬移**整個目錄**，包括該平台的壓縮檔、`checksums.txt`、
   `release.json` 和 `bundle.json`。四個檔案要一起保護，沒有獨立的簽章可供驗證。

3. 目標機器若已安裝 alc，請用該機器的啟動程式讀取複製過來的目錄。`--from`
   會在本機檢查平台、中繼資料、檢查碼、執行檔摘要與版本，不會連到 GitHub。

   ```sh
   alc update --from "$HOME/alc-bundle" --offline
   alc --version
   ```

4. 若要在離線機器上**首次安裝**，請另外提供可信任的 alc 執行檔，或從核准且
   已驗證的壓縮檔取出。把執行檔以原名放到預定安裝目錄，在該目錄執行下列指令。
   加上 `--force` 後，即使版本相同也會建立存放各世代的目錄結構。

   ```sh
   ./alc update --from "$HOME/alc-bundle" --offline --force
   ```

   ```powershell
   .\alc.exe update --from "$HOME\alc-bundle" --offline --force
   ```

請自行把目錄加入 PATH，另行準備 agent 和選用的 pairmux。這裡的 `--offline`
只適用於這次更新。之後啟動 agent 時仍可能連到供應商。

### 啟用新版與回復舊版

`alc update --check` 會連線查詢。`alc update` 驗證後會把新世代放進
`.alc/generations/<digest>/`，再透過 `.alc/active.json` 選用它。既有 session、
hub 和橋接程式可以繼續使用舊世代。即使加了 `--force`，更新也不會降版。
若要切回保留且完好的世代，請用 `alc update --rollback previous --offline`，
也可指定摘要或短 ID。設定、憑證和用量紀錄會維持原狀。

若目前的世代損壞，切回舊版前請先以同版或新版修復。Unix 上較早安裝的啟動程式
可能得靠安裝腳本修復。若有尚未完成的啟用作業，請見[更新與修復](./getting-started.md#更新)。

## 企業網路

從 alc 3.9.0 起，可指定 CA 憑證包，loopback 連線也會自動略過代理伺服器。

### 信任公司的 CA 憑證

如果代理伺服器會檢查 HTTPS 流量並重新簽發憑證，可以讓 alc 信任作業系統的憑證
存放區，也可以指定網管提供的 PEM 憑證包。

若裝置管理已經把公司根憑證裝進作業系統存放區，請設定 `ALC_SYSTEM_CA=1`（也接受
`true`、`on`、`yes`；`0`、`false`、`off`、`no` 或空值代表關閉；其他值會直接
報錯）：

```sh
export ALC_SYSTEM_CA=1
ALC_SYSTEM_CA=1 alc doctor --plain
```

在 PowerShell 中，請用 `$env:ALC_SYSTEM_CA = '1'`。信任作業系統存放區**預設關閉**：
alc 會將 API 金鑰與訂閱權杖送到模型供應商，信任裝置管理能新增憑證的存放區應由
使用者或公司明確選擇。`ALC_SYSTEM_CA=1` 會把機器的憑證加入 alc 內建的 WebPKI
根憑證清單（不會取代內建清單），也能與 PEM 憑證包同時使用。如果行程環境變數中
設定了 `SSL_CERT_FILE` 或 `SSL_CERT_DIR`，憑證只會從這兩個環境變數指向的位置
讀取。在 macOS 與 Windows 上，這代表**不會**讀取鑰匙圈或 Windows 憑證存放區，
`alc doctor` 會註明；想使用平台本身的存放區，請在執行 alc 時取消這個環境變數。
在 Linux 上，這兩個環境變數本來就是指定系統憑證位置的慣用方式。
alc 每個行程只讀取一次系統存放區，
執行中的 hub 或背景橋接程式會沿用最初讀到的存放區內容，因此在作業系統存放區
異動後須重新啟動它們。共享 session 會套用各自啟動 shell 的 `ALC_SYSTEM_CA`
設定（從設有 `ALC_SYSTEM_CA=1` 的 shell 啟動新 session 時，不需重啟 hub）；
但執行中的背景橋接程式與 hub 本身的請求則沿用啟動時的環境變數。

若改用（或同時使用）網管核准的 PEM 格式 CA 憑證包，請把檔案放在只有受信任的
管理員或使用者本人能修改的位置，並建議使用絕對路徑，從不同專案啟動時才會讀到
同一份檔案：

```sh
export ALC_CA_BUNDLE="$HOME/certs/company.pem"
export HTTPS_PROXY=http://proxy.example.com:8080
export HTTP_PROXY="$HTTPS_PROXY"
alc doctor --plain
alc update --check
```

在 PowerShell 中，請用 `$env:ALC_CA_BUNDLE = 'C:\certs\company.pem'` 指定檔案，
再用同樣的方式設定代理伺服器。不需要走代理的通訊協定可略過。

alc 只讀**一份** PEM 憑證包，優先採用 `ALC_CA_BUNDLE`，未設定時才看 `SSL_CERT_FILE`。
若未指定憑證包且未啟用 `ALC_SYSTEM_CA=1`，就只使用隨附的 WebPKI 根憑證。指定
憑證包或啟用系統存放區後，alc 會把憑證加入原有的信任清單，仍會驗證伺服器名稱和
憑證鏈。憑證包檔案必須能讀取、大小在 4 MiB 以內，並至少含有一張有效的 PEM 憑證。
檔案有問題或 `ALC_SYSTEM_CA` 的值無法辨識時，alc 會回報錯誤。若不再使用，請取消
設定該環境變數，不要把路徑設成空字串。

`alc doctor` 的「Network」區塊會列出 `CA bundle` 列（採用的變數、路徑與載入的
憑證張數，或 `none`）和 `System store` 列（關閉時顯示
`not used (set ALC_SYSTEM_CA=1 to trust it)`，開啟時顯示 `N certificates added`、
略過無法解析憑證時的 `, M skipped`，以及是否改從 `SSL_CERT_FILE` 或 `SSL_CERT_DIR`
而非作業系統存放區讀取）。這裡也會列出生效的代理伺服器變數名稱、主機名稱與連接埠，
隱去帳號密碼，並顯示 loopback 是否排除；若因設定了 `REQUEST_METHOD` 而忽略代理
伺服器，也會說明原因。憑證只在本機檢查，可再用 `alc update --check` 測試能否連上
發行版 API。

### 代理伺服器與本機連線

alc 對 HTTPS 使用 `HTTPS_PROXY`，對 HTTP 使用 `HTTP_PROXY`，缺少對應設定時
才用 `ALL_PROXY`。也可以用小寫，每組變數都先看大寫，再取小寫，略過空值。
請填入 HTTP 或 HTTPS 代理伺服器網址。代理伺服器可以透過 HTTP 接受連線，
再用通道傳送 HTTPS 流量。若有設定 `REQUEST_METHOD`，alc 會忽略代理伺服器
變數，以免 CGI 請求透過標頭指定代理伺服器。

alc 會依序合併 `NO_PROXY`、`no_proxy` 的內容。項目用逗號分隔，可填主機名稱、
網域尾碼、IP 位址或 CIDR 網段。`*` 代表所有連線都不經代理伺服器。loopback
連線一律留在本機，包含本機模型探測和橋接管理。橋接程式、權杖更新、Code Assist
轉送、`--metrics` 的上游請求、模型清單、額度、價目表、網頁套件與更新下載，
對外連線時都使用相同的代理伺服器與 CA 設定。

agent 連到橋接程式、本機供應商或用量測量服務時，alc 會在子行程中**同時設定兩種寫法**。
重複項目只保留第一次出現的位置，再依序補上缺少的 `127.0.0.1`、`localhost` 和 `::1`。
`--share` 和 `--mux` 也一樣。即使 shell 未指定代理伺服器，agent 仍可自行設定，
因此 alc 一律補上這些項目。原本 shell 的環境變數不受影響。

啟動 Claude Code 時，alc 也會合併使用者在 `--settings` 中指定的排除項目，
把兩種寫法都存進該次 session 的設定檔。Claude Code 在背景重新啟動 session 時，
仍會略過代理伺服器，直接連到本機橋接程式。alc 不會把 shell 中的代理伺服器網址寫進設定檔。

常駐的背景橋接程式與 hub 本身的請求沿用啟動時的環境。變更設定後，請等進行中的 session 結束，
再從已設定好的 shell 重新啟動受影響的服務。

### Agent 自己的連線

Agent 也可能直接連到供應商、登入服務和工具。alc 會保留 `SSL_CERT_FILE`、
`NODE_EXTRA_CA_CERTS`、`REQUESTS_CA_BUNDLE` 等環境變數。
`NODE_EXTRA_CA_CERTS` 留給支援它的執行環境讀取，以免只打算讓 Node 信任的
憑證也套用到 alc 更新。若要讓 Claude Code 使用同一份憑證包，可在啟動前執行
`export NODE_EXTRA_CA_CERTS="$ALC_CA_BUNDLE"`。

| Agent | 需要另外確認的設定 |
| --- | --- |
| [Claude Code](https://code.claude.com/docs/en/network-config) | 支援 HTTP(S) 代理伺服器變數和 `NO_PROXY`。文件明確指出 WebSocket 連到 loopback 時會自動略過代理伺服器。若尚未信任公司根憑證，可設定 `NODE_EXTRA_CA_CERTS`。 |
| [Codex](https://github.com/openai/codex/blob/main/codex-rs/http-client/src/custom_ca.rs) | HTTP 用戶端先看 `CODEX_CA_CERTIFICATE`，再看 `SSL_CERT_FILE`。請依安裝版本和傳輸方式確認代理伺服器與 loopback 行為。 |
| [OpenCode](https://opencode.ai/docs/network/) | 支援 HTTP(S) 代理伺服器變數和 `NODE_EXTRA_CA_CERTS`。CLI 會自動排除 loopback。若另有背景服務，也要設定並重新啟動。 |
| [Kilo CLI](https://github.com/Kilo-Org/kilocode) | OpenCode 分支；支援 HTTP(S) 代理伺服器變數與 `NODE_EXTRA_CA_CERTS`。alc 一律設定 `KILO_NO_DAEMON=1`，避免附掛到另外啟動的背景 daemon。 |
| [Aider](https://aider.chat/docs/config/options.html) | Python／LiteLLM 用戶端；支援 HTTP(S) 代理伺服器變數與 `SSL_CERT_FILE`／`REQUESTS_CA_BUNDLE`。 |
| [Gemini CLI](https://github.com/google-gemini/gemini-cli) | Node 用戶端；支援 HTTP(S) 代理伺服器變數與 `NODE_EXTRA_CA_CERTS`。`alc gemini` 只支援指向 Google 自身位址的 `google` 設定檔，並將子程序環境中的 `GOOGLE_GENAI_USE_GCA`、`GOOGLE_GENAI_USE_VERTEXAI`、`GOOGLE_GEMINI_BASE_URL` 與 `GEMINI_CLI_AUTH_OVERRIDE` 設為空字串，避免專案的 `.env` 把它們帶回來。除非在 Gemini 裡關閉，否則 Gemini 本身會將使用統計傳送到 Google（`play.googleapis.com`）。 |
| [Crush](./agents.md#crush) | alc 設定 `CRUSH_CLIENT_SERVER=false`，讓本機行程使用啟動時的環境。請確認這個行程的代理伺服器與 CA 設定。 |
| [OpenHands CLI](./agents.md#openhands-cli) | 啟動時也會連到 GitHub。LiteLLM 從 `raw.githubusercontent.com` 下載價格表，OpenHands 用 `git clone` 取得公開的技能。實測阻擋這些連線後，程式會記錄錯誤並繼續啟動，LiteLLM 改用內附的價格表。 |
| [Mistral Vibe](./agents.md#mistral-vibe) | 設有 `MISTRAL_API_KEY` 時，即使使用其他供應商，Vibe 仍會嘗試連到 Mistral 的服務與 `pypi.org`。限制存取前，請先查看[對外連線](./security.md)。設定 `VIBE_ENABLE_TELEMETRY=false` 即可關閉遙測。 |
| [Cline CLI](./agents.md#cline-cli) | 規劃網路存取時，請留意 Cline 會連到 `data.cline.bot`，互動畫面還會連到 `api.cline.bot` 和 `models.dev`。Cline CLI 還會直接連到 `otel.cline.bot`，不經過代理伺服器變數指定的代理。實測設定 `CLINE_TELEMETRY_DISABLED=1` 也沒有阻止以上任何一項連線。 |
| [Hermes Agent](./agents.md#hermes-agent) | 使用新家目錄時會連到 `api.github.com`、`github.com`、`hermes-agent.nousresearch.com` 和 `hermes-assets.nousresearch.com`。互動畫面還會從 `models.dev` 和 `raw.githubusercontent.com` 下載目錄資料。環境中有供應商金鑰時，也會向 `api.openai.com` 和 `api.anthropic.com` 查詢模型清單。Anthropic Messages 需要選用的 `anthropic` 套件，若缺少此套件，Hermes 可能會嘗試安裝。 |
| [Grok Build](./agents.md#grok-build) | Grok 先向設定檔指定的主機請求 `/`，不帶金鑰。沒有 xAI 金鑰時，單次請求只連到該主機。互動畫面還會從 `x.ai` 和 `storage.googleapis.com` 取得版本資訊。`grok sessions list` 也會連到 `cli-chat-proxy.grok.com`。這些請求都沒有授權標頭。 |
| [Junie CLI](./agents.md#junie-cli) | 未登入時，Junie 向 `junie.jetbrains.com` 檢查更新，向 `ingrazzio-cloud-prod.labs.jb.gg` 查詢功能開關。`--skip-update-check` 只會停用更新檢查。 |
| [Antigravity CLI（agy）](https://antigravity.google/docs/cli/reference/) | 請確認 CLI 能登入並直接連到 Google。編輯器的代理伺服器和 CA 設定是否適用於 CLI，尚未確認。 |
| [Pi](https://github.com/earendil-works/pi/blob/main/packages/coding-agent/docs/settings.md) | agent 目錄中的 `httpProxy` 設定會替 Pi 管理的用戶端設定 `HTTP_PROXY` 和 `HTTPS_PROXY`。請依供應商確認 CA 信任與 loopback 行為。 |
| [Copilot CLI](https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-config-dir-reference) | HTTP(S) 代理伺服器變數優先於 `proxyUrl`。需另行確認沙箱的 CA 和目的地規則，沙箱代理伺服器仍可能過濾本機請求。 |
| [Goose](https://github.com/aaif-goose/goose/blob/main/documentation/docs/guides/environment-variables.md) | 支援 `HTTP_PROXY`、`HTTPS_PROXY` 與 `NO_PROXY`。請依供應商確認 CA 信任與本機排除項目。 |
| [Qwen Code](https://qwenlm.github.io/qwen-code-docs/en/users/support/troubleshooting/) | 文件列出 `--proxy`、`proxy` 設定與 `NODE_EXTRA_CA_CERTS`。若明確指定代理伺服器，請確認本機連線仍可通行。 |
| [Kimi Code CLI](https://moonshotai.github.io/kimi-code/en/configuration/env-vars.html) | 文件列出 HTTP(S) 代理伺服器變數、`ALL_PROXY`、`NO_PROXY`，並說明會自動排除 loopback。請另行確認 CA 信任設定。 |

以上依各家文件整理，仍需核對安裝版本和另外啟動的服務。安裝程式、curl、wget、
PowerShell 與 uv 也各有自己的代理伺服器和信任設定。

### 透過代理伺服器或內部鏡像站更新

請讓代理伺服器放行[發行版 API、下載位址和重新導向的目的地](./security.md)。
`alc update --check` 會查詢最新發行資訊。線上更新會依 `browser_download_url`
下載 `checksums.txt` 和對應平台的壓縮檔，比對壓縮檔的 SHA-256，再執行解壓縮後的
程式，以 `--version` 核對發行標籤。

**正式版會忽略 `ALC_UPDATE_API_URL`。** 除錯版也只會更改查詢發行資訊的網址。
測試用鏡像站必須回傳 GitHub 格式的 JSON，含 `tag_name`、`html_url` 和 `assets`，
每筆檔案資料都要有 `name` 和 `browser_download_url`。alc 會照原網址下載，
若要讓檔案也從內部取得，兩個下載網址都要指向鏡像站。

部署正式版時，可用 `alc update --download-only DIR` 製作[完整的離線更新包](#離線安裝與更新)，
放到內部鏡像站。將整個目錄複製到本機，再執行 `alc update --from DIR --offline`。
即使省略 `--offline`，`--from` 也不會連網。alc 會核對目標平台、資訊清單、發行資訊、
壓縮檔檢查碼、執行檔的 SHA-256 與版本。請保護鏡像站，並透過獨立管道比對核准的摘要。
能同時替換壓縮檔和檢查碼的人，也能換掉執行檔。從 3.9.1 起，請在壓縮檔放上鏡像站之前，
先執行 [`gh attestation verify`](./security.md#更新與發行檔來源)。

## 設定與狀態

`alc config path` 會列出設定檔和憑證檔的路徑，`alc config show` 可查看設定。
沒有 `config.toml` 時，alc 會使用內建預設值。要把預設值寫入檔案，
請執行 `alc config init`。範例請見[設定指南](./configuration.md)。

| 項目 | 優先順序，由高到低 |
| --- | --- |
| 設定目錄 | `--config-dir DIR`、`ALC_CONFIG_DIR`、平台預設值 |
| 供應商 | `--provider NAME` 或 `--codex` 等捷徑擇一，再依序看 agent 在 `[defaults]` 的設定和內建預設值。優先用名稱完全相符的設定檔。若以類型查找，只能有一個符合的選項。 |
| 金鑰 | `api_key_env` 指定且有值的環境變數，接著才是 `credentials.toml` 中該設定檔對應的非空白金鑰 |
| 橋接使用的 Codex 登入資料 | 設定檔的 `codex_home/auth.json`、`CCP_CODEX_AUTH_FILE`、`$CODEX_HOME/auth.json`、`~/.codex/auth.json` |
| Claude 登入目錄 | 設定檔的 `claude_config_dir`、`CLAUDE_CONFIG_DIR`、`~/.claude` |
| Claude 使用 Codex 帳號時 | 本次指定的模型與推理強度、alc 設定檔、指定 Codex profile 時的 `<codex_home>/<profile>.config.toml`、`<codex_home>/config.toml`、預設值。Context window 優先採用本次指定的值，其次是設定檔的值，最後用模型的標準 window。 |
| 分享 | `--no-share` 可取消本次分享。明確要求分享時，必須有終端機且允許分享。其餘情況由 `remote.toml` 的 `auto_share` 決定，預設關閉。 |

### 使用者檔案的位置

| 平台 | 預設設定目錄 | 預設用量快取 |
| --- | --- | --- |
| macOS | `$XDG_CONFIG_HOME/alc` 或 `~/.config/alc` | `~/Library/Caches/alc/cache` |
| Linux | `$XDG_CONFIG_HOME/alc` 或 `~/.config/alc` | `$XDG_CACHE_HOME/alc/cache` 或 `~/.cache/alc/cache` |
| Windows | `%APPDATA%\alc` 或 `%USERPROFILE%\AppData\Roaming\alc` | `%LOCALAPPDATA%\alc\cache` 或 `%USERPROFILE%\AppData\Local\alc\cache` |

設定目錄也存放 `remote.toml`、`web/`、`usage.jsonl`、`failover.jsonl`、
選用的 `pricing.toml`、模型清單和價目表快取，以及 `run/g/<shortid>/`（舊版為 `run/`）。
獨立執行檔可能在 `runtime/.alc/` 留下供背景程式固定使用的版本。
`--runtime <id|legacy>` 可指定要管理哪一個 runtime 的服務。

要搬移設定，請先準備只有本人能存取的絕對路徑，讓使用舊路徑的 session 結束，
再停止相關服務。只複製審核過的設定和必要資料，讓程式在新位置重新產生執行狀態。
背景輔助程式可能記住原先的絕對路徑。換用不同的設定目錄後，用量快取會移到該目錄下
的 `cache/`。各 agent 的目錄和 alc 安裝目錄仍各自獨立。alc 會更新 Pi 在
`PI_CODING_AGENT_DIR` 或 `~/.pi/agent` 下的 `models.json`。若 session 結束時
Pi 的預設供應商仍是這次橋接用的供應商，alc 會還原 `settings.json` 裡的預設供應商和模型。
Kimi Code CLI 透過 `KIMI_MODEL_*` 環境變數在該次執行時設定端點，不會更動
`~/.kimi-code/config.toml`。OpenHands CLI 會繼續使用 `~/.openhands` 或你指定的
`OPENHANDS_PERSISTENCE_DIR`。alc 不會搬移這個目錄，也不會更動已儲存的 `agent_settings.json`。
Mistral Vibe 會繼續使用 `~/.vibe` 或 `VIBE_HOME` 指定的目錄。alc 不會更動
`VIBE_HOME` 和 `VIBE_DEFAULT_AGENT`。若未指定 `--workdir` 但有設定 `VIBE_CWD`，
alc 會用這個目錄檢查 Vibe 的專案 agent 檔案。

Cline CLI 會將每個設定檔的歷史紀錄、session、設定和日誌存放在 alc 設定目錄下的
`cline/data-<hash>/`。請將這些資料納入保留政策。alc 會傳入 `--data-dir`，
不會更動 `CLINE_TRUST_WORKSPACE`。Cline 仍從使用者的 `~/.cline` 讀取信任的資料夾。

每個 Hermes 設定檔在 alc 設定目錄下有兩個目錄。Hermes 將記憶、技能、session 和設定
存放在 `hermes/data-<hash>/`。每次啟動 session，alc 都會重寫
`hermes/managed-<hash>/config.yaml`。請將兩者納入資料保留政策。若組織已透過
`HERMES_MANAGED_DIR` 或 Unix 上的 `/etc/hermes` 目錄管理 Hermes，
請直接執行 `hermes`。alc 會拒絕取代既有的管理設定。

Grok Build 將每個設定檔的設定、session、日誌和登入檔案存放在 alc 設定目錄
下的 `grok/data-<hash>/`。請將此家目錄納入資料保留政策。在 Unix 上，
若 `/etc/grok/requirements.toml` 存在，alc 會拒絕啟動 Grok，因為系統管理員
可以指定必須使用的模型。請在這種環境中直接執行 `grok`。

Junie 沿用自己的家目錄和信任設定。每次啟動 session 時，alc 都會改寫設定目錄下的
`junie/data-<hash>/alc-<hash>.json`。檔案包含完整端點和模型 ID。需要金鑰時，
檔案會引用存放金鑰的環境變數。

```sh
alc --config-dir "$HOME/private/alc" config path
```

指定 `--config-dir` 時，alc 會直接從該目錄載入設定，不會查詢 `ALC_CONFIG_DIR`
或系統預設目錄。沒有家目錄的服務帳號也能載入設定。未指定時，alc 會先查
`ALC_CONFIG_DIR`，再依平台查詢 Unix 的 `XDG_CONFIG_HOME` 或 `HOME`，
或 Windows 的 `APPDATA` 或 `USERPROFILE`。各 agent 仍可能需要自己的家目錄。

多人共用主機時，請先為每位使用者建立權限為 `0700` 的設定目錄，
並採用較嚴格的 umask，例如 `077`。Windows 請限制 ACL 並檢查漫遊設定檔和備份政策。
安裝目錄只開放給負責維護的人寫入。其他帳號仍可連到 loopback 服務，但透過
[個別 session 的轉接器](./security.md#個別-session-的轉接器)呼叫模型需要專屬金鑰。
請為每位使用者建立獨立的系統帳號，以同一帳號執行的行程可能讀到 agent 的環境變數。

pairmux 的狀態放在該 runtime 的 `mux-state/<id>/`。socket 目錄通常位於 `mux/`。
若路徑太長，Unix 會改用 `/tmp/alc-<uid>-mux`，Windows 則使用系統暫存目錄下的 `alc-mux`。

## 環境變數

### 安裝程式與正式版執行檔

| 環境變數 | 用途 |
| --- | --- |
| `ALC_VERSION` | 安裝程式要下載的版本，例如 `3.23.16` 或 `v3.23.16`。預設為 `latest`。 |
| `ALC_INSTALL_DIR` | 安裝程式放置執行檔的目錄。 |
| `ALC_NO_PATH_UPDATE` | 設為 `1`，安裝程式就不會修改 PATH。 |
| `ALC_NO_PAIRMUX_INSTALL`、`ALC_NO_TMUX_INSTALL` | 任一項設為 `1` 就會略過 pairmux 安裝。第二項是舊版保留的名稱。 |
| `ALC_SYSTEM_CA` | 主動啟用的開關（`1`/`true`/`on`/`yes`，預設關閉），用來一併信任作業系統的憑證存放區。若設有 `SSL_CERT_FILE`/`SSL_CERT_DIR` 則改讀該處而非作業系統存放區。存放區內容每個行程只讀一次，存放區異動後須重新啟動執行中的 hub 或背景服務。 |
| `ALC_CA_BUNDLE`、`SSL_CERT_FILE` | alc 額外信任的 PEM 根憑證包。取第一個已設定的變數，檔案上限 4 MiB。 |
| `HTTP_PROXY`、`HTTPS_PROXY`、`ALL_PROXY` | HTTP、HTTPS 代理伺服器網址與通用設定。也接受小寫。 |
| `NO_PROXY`、`no_proxy` | 用逗號分隔的排除清單。alc 會合併兩者並一律排除 loopback。 |
| `NODE_EXTRA_CA_CERTS`、`REQUESTS_CA_BUNDLE`、`CODEX_CA_CERTIFICATE` | 保留給子行程中的 agent 使用，alc 自己的連線不採用。 |
| `ALC_CONFIG_DIR` | 未指定 `--config-dir` 時使用的設定目錄。 |
| `ALC_SHARE` | 對應 `--share` 的布林值。設為 `true` 代表明確要求分享。 |
| `ALC_REMOTE_CTL` | 指定本機控制權杖，優先於 `ctl.token`。 |
| `ALC_REMOTE_OPERATOR` | 指定網頁操作權杖，優先於 `operator.token`。 |
| `ALC_REMOTE_VIEWER` | 指定唯讀權杖，優先於 `viewer.token`。 |
| `ALC_PAIRMUX` | 指定執行時使用的 pairmux 執行檔。若找不到指定的程式，啟動就會失敗。 |
| `ALC_CLAUDE_BIN`、`ALC_CODEX_BIN`、`ALC_OPENCODE_BIN` | 依序指定 `claude`、`codex` 和 `opencode` 的執行檔。 |
| `ALC_PI_BIN`、`ALC_COPILOT_BIN`、`ALC_GOOSE_BIN` | 依序指定 `pi`、`copilot` 和 `goose` 的執行檔。 |
| `ALC_QWEN_BIN`、`ALC_KIMI_BIN`、`ALC_AGY_BIN`、`ALC_KILO_BIN`、`ALC_AIDER_BIN`、`ALC_GEMINI_BIN`、`ALC_CRUSH_BIN` | 依序指定 `qwen`、`kimi`、`agy`、`kilo`、`aider`、`gemini` 和 `crush` 的執行檔。 |
| `ALC_OPENHANDS_BIN` | 指定 `openhands` 的執行檔。 |
| `ALC_VIBE_BIN` | 指定 `vibe` 的執行檔。 |
| `ALC_CLINE_BIN` | 指定 `cline` 的執行檔。 |
| `ALC_HERMES_BIN` | 指定 `hermes` 的執行檔。 |
| `ALC_GROK_BIN` | 指定 `grok` 執行檔。請使用 xAI 的 Grok Build 路徑。 |
| `ALC_JUNIE_BIN` | 指定 `junie` 執行檔。 |
| `ALC_NO_TUI` | 只要有設定，doctor、usage 和 tps 就不開啟互動式報表。 |
| `ALC_ASCII` | 只要有設定，doctor 就會採用 ASCII，終端機也不會繪製 QR Code。 |

用三個 `ALC_REMOTE_*` 環境變數指定 hub 權杖時，請分別使用不同、可放在網址中的
隨機值，去掉頭尾空白後至少要有 16 個位元組。有值的環境變數優先於權杖檔。
舊版（legacy）直接使用指定值，各世代會用指定值和 runtime 識別碼
推導出各自的權杖。啟動 hub 和執行本機管理指令時要使用相同設定。
alc 會從共享的 agent（包括 `--mux`）和通道程式的環境中移除這三個變數。

如果檔案裡的 hub 權杖外洩，請[針對每個受影響的 runtime 更換權杖](./security.md#連結或控制權杖外洩時)
並檢查執行結果。要中斷已連線的終端機，請停止該 hub。

若用環境變數指定 hub 權杖，`alc remote token --rotate` 會拒絕更換。
請在服務和 CLI 的環境中分別更換已外洩的值，並重新啟動受影響的 hub。
要改用檔案，請先用現有憑證停止 hub，從兩邊移除這些變數，執行更換指令後再啟動 hub。

### 由 alc 為 agent 設定的環境變數

以下變數由 alc 設定，請勿自行指定。如果[個別 session 的橋接金鑰](./security.md#個別-session-的轉接器)
外洩，請結束該 session，再啟動新的 session。更換 hub 權杖不會更動橋接憑證。

| 環境變數 | 用途 |
| --- | --- |
| `ALC_PROVIDER_API_KEY` | Codex、OpenCode、Kilo 和 Pi 直連供應商時使用的金鑰。請在設定檔指定金鑰來源。 |
| `ALC_BRIDGE_API_KEY` | Codex CLI、OpenCode 和 Kilo 使用橋接時的 session 專屬金鑰。 |
| `ALC_CRUSH_API_KEY` | Crush 直連時使用的供應商金鑰，或透過 Codex 橋接時使用的 session 金鑰。 |
| `LLM_API_KEY`、`LLM_BASE_URL`、`LLM_MODEL` | 啟動 OpenHands CLI 時，alc 會搭配 `--override-with-envs` 設定這三個變數。子行程會收到設定檔的金鑰或橋接的 session 金鑰（免驗證時使用 `alc`）、基底網址和含前綴的模型 ID。 |
| `VIBE_PROVIDERS`、`VIBE_MODELS`、`VIBE_ACTIVE_MODEL`、`VIBE_UTILITY_MODELS` | alc 設定供應商和模型，選用 `alc` 別名，並讓標題、智慧核准和提示詞建議都使用目前的模型。 |
| `ALC_VIBE_API_KEY` | Mistral Vibe 從這個變數讀取設定檔金鑰或 Codex 橋接的 session 金鑰。免驗證的設定檔使用 `alc`。 |
| `OPENAI_API_KEY`、`ANTHROPIC_API_KEY` | 啟動 Cline CLI 時，alc 會依 API 選擇對應的變數，設為設定檔的金鑰，免驗證時則設為 `alc`。使用 Codex 時，`OPENAI_API_KEY` 存放橋接的 session 金鑰。執行 `alc cline history` 時，alc 還會把 `CLINE_DATA_DIR`、`CLINE_DB_DATA_DIR` 和 `CLINE_SESSION_DATA_DIR` 設為該設定檔的資料目錄。 |
| `HERMES_HOME`、`HERMES_MANAGED_DIR` | alc 會取代繼承的家目錄並指定管理目錄。若繼承的 `HERMES_MANAGED_DIR` 已有非空值，alc 會拒絕啟動。 |
| `ALC_HERMES_KEY_<hash>` | 需要驗證的 session 透過此變數取得金鑰。alc 依序串接基底網址、換行字元和金鑰，計算 SHA-256，取前八個位元組轉成 16 個大寫十六進位數字。 |
| `GROK_HOME` | alc 以 `grok/data-<hash>/` 取代繼承的值。每次啟動 session 前會將模型設定合併到 `config.toml`。 |
| `ALC_GROK_API_KEY` | 將設定檔的金鑰傳給 Grok Build，免金鑰的設定檔則傳入 `alc`。 |
| `XAI_API_KEY`、`GROK_CODE_XAI_API_KEY`、`GROK_DEFAULT_MODEL`、`GROK_CONFIG`、`GROK_CONFIG_PATH` | alc 解析設定檔後，會從子行程的環境中移除這些變數。 |
| `GROK_AUTH_PATH`、`GROK_DEPLOYMENT_KEY`、`GROK_WEB_SEARCH_MODEL` | 為了預防其他設定干擾，alc 會移除這些變數。詳見[測試範圍](./agents.md#grok-build)。 |
| `ALC_JUNIE_API_KEY` | 需要金鑰時，Junie 的模型檔會引用這個變數。免金鑰或執行維護指令時，alc 會移除這個變數。 |
| `JUNIE_HOME`、`JUNIE_PROJECT` | alc 會檢查這些位置是否有同名模型檔，保留變數原有的值。 |
| `JUNIE_MODEL`、`JUNIE_MODEL_LOCATIONS`、`JUNIE_MODEL_DEFAULT_LOCATIONS`、`JUNIE_MODEL_CONFIG`、`JUNIE_SLOW_MODEL` | alc 會從子行程移除這些模型設定。 |
| `JUNIE_LLM_PROVIDER`、`JUNIE_PROXY_CONFIG`、`JUNIE_LITELLM_URL`、`JUNIE_TBE_BEDROCK_BASE_URL`、`JUNIE_STAGING`、`JUNIE_LOCAL_MODEL_TEST_MODE` | alc 會從子行程移除這些供應商和連線設定。 |
| `JUNIE_API_KEY`、`JUNIE_OPENAI_API_KEY`、`JUNIE_ANTHROPIC_API_KEY`、`JUNIE_GOOGLE_API_KEY`、`JUNIE_GROK_API_KEY`、`JUNIE_META_API_KEY`、`JUNIE_OPENROUTER_API_KEY`、`JUNIE_LITELLM_API_KEY` | alc 會先讀取設定檔指定的金鑰，再從子行程移除這些變數。 |
| `JUNIE_SERVICE_ACCOUNT_ID`、`JUNIE_SERVICE_ACCOUNT_SECRET`、`JUNIE_WORKSPACE_ID`、`JUNIE_SECRETS_JSON` | alc 會從子行程移除這些登入設定。 |
| `ALC_BRIDGE_API_KEY_<port>` | Pi 的 session 專屬金鑰。尾端是轉接器的埠號，對應 `models.json` 裡的 `alc-codex-<port>`。 |
| `ALC_CLAUDE_BRIDGE_TOKEN` | Claude Code 使用需要轉譯的 API 設定檔時，由 `apiKeyHelper` 讀取的 session 專屬金鑰。 |

### 建置、除錯與測試用的名稱

部署環境請勿設定下列項目。有些名稱只在測試程式或註解出現。
使用除錯版時，更改端點可能把憑證送到其他主機。

| 環境變數 | 用途 |
| --- | --- |
| `ALC_UPDATE_API_URL`、`ALC_VERSION_TIMEOUT_SECS` | 除錯版可更改發行版 API 網址與檢查執行檔版本的逾時秒數。 |
| `ALC_CODEX_API_BASE`、`ALC_USAGE_API_BASE` | 除錯版可分別更改 Codex 模型查詢和額度查詢的目的地。 |
| `ALC_CODE_ASSIST_UPSTREAM` | 僅限除錯版。更改 agy 的 Code Assist 轉送目的地，Google 驗證標頭也會一起送出。正式版會忽略此變數。 |
| `ALC_LITELLM_URL`、`ALC_WEB_ARCHIVE_BASE` | 除錯版可指定價目表與網頁套件壓縮檔的來源。 |
| `ALC_DISPATCH_TRACE`、`ALC_DISPATCH_PAUSE`、`ALC_DISPATCH_FILE_SYSTEM` | 除錯版用來追蹤或暫停程式分派，以及模擬 Windows 檔案系統。 |
| `ALC_PUBLISH_CRASH`、`ALC_RELINK_FAIL` | 除錯版用來模擬安裝世代時中斷或更換 Windows 啟動程式時失敗。 |
| `ALC_RUNTIME_ORIGIN`、`ALC_RUNTIME_SELECTOR`、`ALC_RUNTIME_SCOPE`、`ALC_RUNTIME_GENERATION`、`ALC_RUNTIME_ID`、`ALC_RUNTIME_INSTALL` | 舊版的 runtime 選擇方式，驗證與分派時會清除。請使用 `--runtime`。 |
| `ALC_BUILD_ID` | 由 `build.rs` 在編譯時產生，用來辨識快取版本。 |
| `ALC_REQUIRE_PAIRMUX`、`ALC_REQUIRE_SYSTEM_CA`、`ALC_TEST_OTHER_BINARY` | CI 要求實際啟動 pairmux 並執行真實系統憑證存放區測試。在 Unix 上還會用相同版本的原始碼另行建置一份執行檔，測試兩個世代能否同時運作。 |
| `ALC_TEST_RELEASE_DIR`、`ALC_PAIRMUX_FIXTURE`、`ALC_REAP_PAIRS` | Windows 安裝測試資料與測試行程清理。 |
| `ALC_TEST_REFRESH_AUTH`、`ALC_TEST_REFRESH_ENDPOINT` | 測試 Codex 更新權杖時使用的檔案與端點。 |
| `ALC_MUX_TIMING`、`ALC_MUX_PROBE_OUT`、`ALC_MUX_PROBE_VALUE`、`ALC_TEST_CODEX_LIKE_STUB` | 測試 session 耗時、pairmux 環境變數傳遞及模擬 Codex session。 |
| `ALC_TEST`、`ALC_MARKER`、`ALC_TEST_KEY`、`ALC_TEST_KEY_<pid>` | 測試啟動、環境變數與機密值遮蔽。 |
| `ALC_FAKE_ARGS`、`ALC_FAKE_ENV`、`ALC_FAKE_DONE` | 模擬 agent 的參數、環境變數和完成標記檔。 |
| `ALC_AGY_NO_KEYRING`、`ALC_AGY_CREDENTIAL_FILE` | 測試與效能測試環境仍會設定。目前的 CLI 不會透過這兩項讀取 agy 憑證。 |
| `ALC_BENCH_STUB_LOG`、`ALC_BENCH_STUB_MODE`、`ALC_BENCH_TICKS`、`ALC_BENCH_TICK_MS` | 效能測試的日誌、模擬 agent 模式和計時參數。 |
| `ALC_BRIDGE`、`ALC_MUX`、`ALC_TRACE` | 只在註解裡提到。要使用 pairmux 請加上 `--mux`。 |

`ALC_OWNED_FLAGS` 是 Rust 常數。`ALC_REMOTE_` 是效能測試清理環境時比對的前綴。
兩者都不是設定項目。

## 收集診斷資料

請以發生問題的使用者身分，在相同的設定目錄和 PATH 環境下執行。

```sh
alc --version
alc config path
alc doctor --plain
alc hub status
alc bridge status
pairmux version
```

在終端機執行 `alc doctor` 會開啟互動式報表，檢查安裝狀態、設定檔、金鑰、
執行檔、登入狀態和分享設定。過程中會啟動子行程，也會探測已啟用的模型伺服器。
若 `--mux` 無法啟動，請按 runtime 和發生時間，查看該 runtime 的 run 目錄裡的
`hub.log` 與 `hub.log.1`。日誌會記錄啟動失敗的原因、各步驟耗時、UTC 時間和
行程 ID。檔案達 512 KiB 後，下次寫入時會輪替。詳見[疑難排解](./troubleshooting.md)。

送出問題單前，請移除完整連結（含 `#k=`）、QR Code、權杖、agy 網址中含有金鑰的路徑、
內部網址、帳號 ID、個人路徑和原始碼。解析 TOML 失敗時，錯誤訊息可能引用有問題的原文。
請勿附上 `credentials.toml`、登入檔、整個 run 目錄或完整的環境變數清單。

### 一次檢查很多台機器

`alc doctor --json` 執行同樣的檢查，並把結果印成腳本能讀的格式。請以每位使用者的
身分執行，例如透過公司的裝置管理工具，再收集輸出：

```sh
alc doctor --json > "alc-doctor-$(hostname).json"
```

`ok` 是 true 時，結束碼為 0。要從收集到的檔案列出需要處理的項目：

```sh
jq -r '.issues[] | "\(input_filename): \(.subject): \(.problem)"' alc-doctor-*.json
```

檔案裡有使用者路徑、設定檔名稱和本機伺服器位址，但沒有金鑰或權杖。
各欄位的說明請看[疑難排解](./troubleshooting.md)。

## 解除安裝

1. 記下設定檔路徑並檢查每個 runtime。等 session 和背景工作結束，關閉通道，
   再用 `alc --runtime <id> hub stop` 和 `alc --runtime <id> bridge stop`
   停止已不用的服務。`hub stop --all` 會結束 session。停止橋接程式可能中斷處理中的請求。
2. 確認沒有輔助程式或 session 需要這份安裝後，移除 `alc` 或 `alc.exe` 啟動程式和
   旁邊的 `.alc` 目錄。只移除其他程式不再依賴的 PATH 設定。
3. 若也要清除本機資料，請先確認保存規定，再移除使用者的 alc 設定目錄和另外存放的
   alc 快取。這會刪除已存的金鑰、設定與用量紀錄。各 agent 的帳號與原生歷程、
   Pi 設定項目和另行安裝的 pairmux 需分別處理。
