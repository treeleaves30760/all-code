---
id: codex-to-claude
title: Codex 橋接
sidebar_label: Codex 橋接
sidebar_position: 3
description: 一次 codex login，透過內建橋接就能讓 Claude Code 和另外十三個 coding agent 共用同一個帳號 —— Claude Code 與 Antigravity CLI 有 session 內的 GPT 模型選單，其他 agent 則是每個 session 用一個橋接過的模型。
keywords:
  - claude code with gpt
  - codex subscription
  - chatgpt plan coding agent
  - gpt-6.3-astra
  - gpt-6.2-sol
  - gpt-6.2-astra
  - gpt-6.1-terra
  - gpt-6.1-sol
  - gpt-6-astra
  - gpt-6-sol
  - gpt-6-luna
  - reasoning effort
  - 中文
---

# Codex 橋接

十九個 agent 裡有十五個能共用一次 `codex login`。Gemini CLI 使用 Google 的 API。
[Hermes Agent](./agents.md#hermes-agent) 的背景閘道在 session 結束後仍會執行，
會保留橋接原本的位址和金鑰。請為 Hermes 選用有自己位址的設定檔。
[Grok Build](./agents.md#grok-build) 也需要這類設定檔，否則就得把個別 session
的橋接位址寫進共用的 `config.toml`。
[Junie CLI](./agents.md#junie-cli) 也需要有自己 API 位址的設定檔。
Codex CLI 直接使用這個登入。執行 `alc --codex <agent>` 時，Claude Code 會連到背景橋接程式，
其餘十三個 agent 的每個 session 都有自己的 loopback 轉接器。Antigravity CLI
自己的模型仍用它自己的 Google 登入，再在旁邊多出 Codex 的模型（見[在 Codex
登入上](./agents.md#在-codex-登入上)）。那個 Google 登入仍只屬於 agy，其他
agent 都不能跑在上面（見 [Antigravity](./providers.md#antigravity)）。

```sh
codex login
alc --codex claude
alc --codex opencode      # or pi, copilot, goose, qwen, kimi, kilo, aider, crush, openhands, vibe, cline
alc --codex agy           # the Codex models in agy's own /model picker
```

| Agent | 橋接提供給它的協定 | 它怎麼選模型 |
| --- | --- | --- |
| Claude Code | Anthropic Messages | `/model` 選單，session 中途也能換 |
| OpenCode、Kilo CLI、Pi、Kimi Code CLI、[Mistral Vibe](./agents.md#mistral-vibe)、[Cline CLI](./agents.md#cline-cli) | OpenAI Responses | 一個模型，啟動時選定 |
| Copilot CLI、Goose、Qwen Code、Aider、[Crush](./agents.md#crush) | OpenAI Chat Completions | 一個模型，啟動時選定 |
| [OpenHands CLI](./agents.md#openhands-cli) | OpenHands 依模型名稱選擇 Chat Completions 或 Responses | 一個模型，啟動時選定 |
| Antigravity CLI | 它自己的 Code Assist API，與它的 Google 模型並列 | `/model` 選單，session 中途也能換 |

Claude Code 與 Antigravity CLI 能在 session 中途切換，因為它們每次請求都會指明
模型與推理強度，所以 alc 兩者都不必釘在轉接器上。agy 是透過 `CLOUD_CODE_URL`
指向轉接器，每個強度列出一筆 Codex 模型；不是 Codex 模型的請求就繼續送往
Google。讓官方用戶端改連其他端點並不是 Antigravity 認可的做法，所以
`alc --codex agy` 請自行承擔風險。其他用戶端則沿用各自的
[OpenAI 供應商設定](./agents.md) 連上轉接器。

## 模型

Claude Code 會把這幾個列進它自己的 `/model` 選單：

| 模型 | 適合的情境 | Codex 預設強度 |
| --- | --- | --- |
| `gpt-6.3-astra` | GPT-6.3 Astra。能力最強、也最懂你的意思，建議從這個開始 | `medium` |
| `gpt-6.2-sol` | GPT-6.2 Sol。快速、適合寫程式與日常工作，有 500K 視窗 | `low` |
| `gpt-6.2-astra` | 上一代，複雜的程式與專業工作 | `low` |
| `gpt-6.1-terra` | GPT-6.1 Terra。有效率，擅長視覺理解與 computer use，同樣有 500K 視窗 | `low` |
| `gpt-6.1-sol` | 上一代，寫程式與日常工作，有 500K 視窗 | `low` |
| `gpt-6-astra` | 上一代，複雜的程式與專業工作 | `medium` |
| `gpt-6-sol` | 舊版，日常寫程式與代理式工作 | `medium` |
| `gpt-5.6-luna` | 上一代，快、便宜 | `medium` |
| `gpt-6-luna` | GPT-6。快、最便宜，適合快速修正與大量的例行工作 | `medium` |

上游的最新細節可參考 OpenAI 的
[GPT-6.3 Astra 說明](https://developers.openai.com/api/docs/models/gpt-6.3-astra)與
[GPT-6 Luna 說明](https://developers.openai.com/api/docs/models/gpt-6-luna)。

橋接本身不保留任何允許清單：收到什麼 slug 就往上游送，由 chatgpt.com 決定，
所以 alc 沒有追蹤的模型，一樣可以用 `--model` 指名使用。這正是為什麼一個新模型
在 Codex 推出的那天就能用，而不是等 alc 追上的那天。

## 每一個 Claude 模型都變成 Codex 模型

在 `alc --codex claude` 底下，沒有任何一個請求會送到 Claude 模型：`/model`
選單列出上面這些，以及同步時新增的模型。Claude Code 所有的別名 —— `opus`、
`sonnet`、`haiku`、`fable`、`best`、`opusplan` —— 都會落在 Codex 模型上，而
指名完整名稱的 Claude 模型，則由同一級的 Codex 模型來回答。`opus` 與 `fable`
使用 GPT-6.3 Astra；`haiku` 與 small-fast 工作維持 GPT-6 Luna；`sonnet` 跟著
session 的起始模型。Claude Code 自己的背景工作也走同一條路，所以一個標題或
一份摘要花掉的是 Codex 的額度，而不是一個送去 Anthropic
的請求。[背景
session](./background-sessions.md#每一個-claude-模型都變成-codex-模型)有整張
表，一個別名一個別名地列出來。

## 推理強度

`/model` 畫面的左右方向鍵可以移動強度滑桿，`/effort` 則能直接指定一個等級。
每個模型都接受 `low`、`medium`、`high`、`xhigh` 或 `max`。強度越高，模型思考的
空間越大，也越吃你的額度。

除了兩個 Luna 之外，每個模型都另外提供 `ultra`：原生的 `alc codex` 用得到，橋接
則不行。alc 會在啟動時把它降到 `max` 並明說，而不是讓請求在 session 進行到一半
才被拒絕。

GPT-6.3 Astra 另外提供 `persistent`，用於長時間執行的工作。它是 Codex 用戶端的
一種模式，而不是更深的推理強度：Codex 會加上要模型持續工作的指示，以及每 12 小時
更新一次的期限，讓一個回合可以連續工作好幾個小時。從 3.7.0 起，原生的 `alc codex`
會把它原樣交給 Codex：

```sh
alc config upsert codex --effort persistent             # Codex profile 的預設值
alc codex -c model_reasoning_effort='"persistent"'     # 只有這一次
```

[設定用的 TUI](./configuration.md#設定用的-tui) 裡引導式的模型與強度選單也提供它：
強度清單只列出所選模型接受的等級。

橋接的 session 沒有 Codex 的 agent 迴圈可以讓它持續下去，所以 `persistent` 在那裡
以 `max` 開始，並印出和 `ultra` 相同的說明。

## Context window

每個模型一開始用的是 Codex 自己給它的 window：GPT-6.2 Sol、GPT-6.1 Sol 與
GPT-6.1 Terra 是 500K token，其他模型（包括 GPT-6.3 Astra）是 272K。它們每一個都能用到 872K，`--context max` 就是要這個：

```sh
alc --codex claude --context max         # 只有這一次
alc config upsert codex --context max    # Codex profile 的預設值
```

超過標準 window 之後，每一輪消耗方案額度的速度會變快。OpenAI 在 Codex 裡也把
較大的 window 寫成要自己選擇開啟（Codex 自己設定裡的 `model_context_window`），
alc 也照同樣的方式處理：`standard` 是預設值，永遠不會寫進設定；`max` 會以
`context = "max"` 存在 Codex profile 上，[設定用的 TUI](./configuration.md#設定用的-tui)
裡緊接在 Reasoning effort 後面也有一個 **Context** 欄位可以切換。

`alc models` 會印出兩個數字 —— `Codex context: 500K (max 872K)` —— 而 profile
設成 max 時，`alc doctor` 會在那個 profile 的橋接那一列加上 `/ max context`。
profile 的選擇會套用到橋接上的每一個 agent，不只 Claude Code。單次執行用的
`--context` 跟 `--effort` 一樣只屬於 `alc claude`，provider 不是 Codex
時會被拒絕。

## 換一個起點

沒有設定過的 session 會以 GPT-6.3 Astra、`medium` 強度啟動。你已在 alc profile 或
Codex 設定裡選好的模型與強度仍然優先。

```sh
alc --codex claude --model gpt-6-luna --effort low
alc --codex claude --model gpt-6.2-sol --effort low --save
alc --codex claude --context max --save
```

`--save` 會把模型、強度與 context 選擇一起存進 provider profile。沒有這些參數
時，session 的起始值依序取自 profile 的設定、選定的 Codex profile，最後是模型
自己的預設值；context 選擇只看 `--context` 與 profile，兩者都沒有時就是標準
window。放在 `--` 之後的參數可以覆寫 agent 的模型選擇。若覆寫 provider 或憑證，
可能導致 [session 橋接程式回傳 401](./troubleshooting.md#session-橋接程式回傳-401)。

用 `/model` 選的模型只對那一次 session 有效；下次啟動又會從 profile 的值開始。

## 你原本的 `claude` 仍然連得到 Anthropic

Claude Code 會把你最後停在的那個模型寫進 `~/.claude/settings.json`，當成之後
新 session 的預設值，而這台機器上每一個 session 都會讀那個檔案 —— 包含不是
alc 啟動的那些：它們前面沒有轉接器，卻會拿一個 GPT 模型去向 Anthropic 要。

alc 會在啟動前把那一個欄位讀下來，並在 session 結束時放回去。檔案裡其他東西
一概不動；而且除非它讀到的值只有轉接器服務得了，否則根本不會寫。

你在 session 中途自己切到某個真正的 Claude 模型時，它刻意不碰：那是你對自己
預設值做的決定，就該算數。

session 被直接砍掉時（`kill -9`、當機、斷電），任何收尾都不會跑，所以 alc 在
session 執行期間，還會在自己的設定目錄底下留一份小紀錄，記下啟動前那個欄位的值
（只有檔案路徑與模型 id，沒有任何機密）。你接下來執行的任何一個 `alc` 指令，不論
是哪個指令、哪個 agent，只要發現某份紀錄的 session 已經不在了，就會把你原本的值
放回去；`alc doctor` 也會這麼做，並告訴你它修了什麼。如果同一個檔案上還有另一個
經過橋接的 session 在跑，那份紀錄會等那個 session 結束時再一併處理。在任何 `alc`
指令執行之前，直接跑的 `claude` 仍然會看到那個殘留的值。

不要想用 `CLAUDE_CONFIG_DIR` 來隔離這件事：那會把 Claude Code 的整個設定家目錄
搬走，連登入資訊也一起搬走。

## 模型目錄

直接向你的 ChatGPT 帳號同步——也就是轉接器每一輪請求送去的同一方——所以只要那個
帳號跑得動的模型，即使已安裝的 Codex CLI 沒聽過，也照樣會出現。抓不到時才退回
`codex debug models`，而執行檔內建的那份清單是兩者都不能低於的底線：同步回來的
清單只能新增模型，不能拿掉。同步每天一次，Codex 一升級就會立刻再同步一次。

alc 宣告的 Codex client 版本至少是 `0.177.3`，也就是擷取內建模型目錄時所用的
client 版本；已安裝的版本更新時，則使用那個版本。這是 alc 告訴 chatgpt.com 的
版本；從 3.6.0 起，它也是 alc 支援的最舊 Codex CLI（`0.177.3`，第一個自己的
模型清單就有 GPT-6.3 Astra 的版本）
（[Agents](./agents.md#codex-cli)）。這個運作上的版本底線，與上游
模型那一列實際填的 `minimal_client_version` 值 `0.153.0` 是兩件事；不必只為了
看見內建的模型就升級 Codex。

```sh
alc models
alc models --refresh
alc models --json
```

profile 選定的 window —— 模型的標準 window，或 `context = "max"` 時的最大
window —— 會以
[`CLAUDE_CODE_MAX_CONTEXT_TOKENS`](https://code.claude.com/docs/en/env-vars)
傳給 Claude Code，讓 GPT 模型依 Codex 的實際上限壓縮對話，而不是照 Claude Code
對不認得的 ID 假設的 200k。其他 agent 會在各自的 window 欄位拿到同一個數字，
`alc --codex --dry-run claude` 也會在它要傳入的設定裡顯示這個值。

## Auto 模式與提示快取

不用額外設定或旗標。

**Auto 模式仍然可用。** Codex 無法執行 Claude Code 的伺服器端檢查，因此 Claude Code
會改用自己的分類器，跑在這次 session 的模型上。分類器請求會經過 Codex，也會使用
Codex 額度。除了 `anthropic` 這個 kind，其他每個 provider 也都是這樣運作 —— 見
[Auto 模式在每個 provider 上都能用](./providers.md#auto-模式在每個-provider-上都能用)。

**提示快取路由會自動設定。** alc 會讓同一個 Claude Code session 保持穩定的 Codex
快取路由。快取重用仍需要相同的提示前綴；切換模型或 effort、修改工具或提示、壓縮
對話、快取到期，以及 Claude Code 升級都可能造成未命中。

用 [`alc usage`](./usage.md) 查看 Codex 實際重用了多少輸入。`CACHED` 是從快取讀取的
輸入 token 數，`CACHE %` 是它占總輸入的比例，不是請求命中率。快取重用也不保證
減少額度消耗或費用。

升級 alc 後請開啟新的 session，才能取得這些預設值；已在執行的背景 session 會保留
啟動時的設定。你自己的 `--settings` 仍可覆寫 alc 的 Claude Code 預設值。

## 運作方式

Claude Code 使用 Codex 登入時，橋接會以獨立的背景行程執行，綁在
一個它會一直留著的 loopback port 上（`alc bridge`），因為一個被移到背景的
session，活得比啟動它的那個 `alc` 還久 —— 見[背景
session](./background-sessions.md#背景橋接)。背景橋接會驗證 Claude Code
透過憑證輔助程式取得的權杖。

每個 session 的轉接器都在 `alc` 行程內執行，只監聽本機回送位址（loopback）
上的隨機連接埠，並在 session 結束時關閉。轉接器會核對主機名稱與連接埠，
拒絕帶有 `Origin` 的請求。若有 `Sec-Fetch-Site`，則只接受 `none` 或
`same-origin`。除了 `/healthz`，所有請求都必須帶有該 session 專屬的隨機金鑰。
agy 會把金鑰放在網址路徑中。轉接器會在把請求轉送給 Google 前移除金鑰，
但 agy 自己的記錄檔可能會留下金鑰。分享記錄檔前，請先遮蔽金鑰。

橋接會讀取 `~/.codex/auth.json`，並在必要時更新。alc 不會把 Codex 憑證複製到
自己的設定裡。新 helper 與 host 都釘住 runtime 世代；更新保留既有 host／session
route，新啟動使用新世代。新版 alc-managed 更新會跨行程鎖住正規 auth 路徑，
鎖定後再讀一次。舊 host 與外部 Codex CLI 不配合這把鎖，共用登入輪替仍可能
影響它們。

:::caution[這是第三方相容層]

這個轉接器不是 OpenAI 或 Anthropic 的官方整合。在把訂閱憑證交給它之前，請先
看過專案的 `THIRD_PARTY.md` 與你的 provider 條款。

:::

## 它需要什麼，又會留下什麼

`alc --codex claude` 需要 `codex login` 寫下的 `auth.json`，以及 PATH 上的
`claude` —— alc 負責啟動 coding agent，本身不附帶它們。它不需要 API key、alc 的
設定檔，或啟動時的 `codex` 執行檔；那個執行檔是用來跑 `codex login` 本身，以及
讓[模型目錄](#模型目錄)保持新鮮的。alc 會先檢查登入，再去找 agent，所以兩樣都缺
的人會先被告知 `codex login`。

它不會寫出 `config.toml`：初始設定編在執行檔裡，本來就帶著一組 Codex profile，
在記憶體裡讀取。它會留下的是模型清單快取、純中繼資料用量紀錄，以及讓[背景
session](./background-sessions.md) 持續運作的 runtime 與設定檔。

alc 啟動時什麼都不印 —— 只有一種例外：你的 Codex 設定要的 `ultra` 或
`persistent` 強度被降到 `max` 時會說一句 —— 所以你看到的就是 Claude Code。

## 選單

alc 會透過 Claude Code 的
[`modelPicker`](https://code.claude.com/docs/en/settings-reference#modelpicker)
設定傳入模型清單，這個設定自 Claude Code 2.1.243 起提供。選單只會顯示這些 GPT
模型與 Default 一列，因為 Claude 自家的模型無法經由轉接器服務；舊版的 client
會忽略這個設定，仍可拿到啟動時的預設模型作為可選項目。Default 一列跟著 alc 的
預設值。

## 其他 agent 怎麼接上

OpenCode、Kilo CLI、Pi、Kimi Code CLI、Mistral Vibe 和 Cline CLI 使用 OpenAI Responses。OpenCode 與 Kilo 行內設定的
`alc-codex` provider 會讀取 `ALC_BRIDGE_API_KEY`。Pi 的 `models.json` 裡，
每個 session 都有一筆 `alc-codex-<port>`，各自從環境變數 `ALC_BRIDGE_API_KEY_<port>` 讀取金鑰。
Kimi 則從 `KIMI_MODEL_API_KEY` 環境變數讀取 session 金鑰。

啟動 Mistral Vibe 時，alc 在 `VIBE_PROVIDERS` 裡指定 `generic` 後端，將 API 格式設為
`openai-responses`，基底網址設為 `<bridge>/v1`。Vibe 從 `ALC_VIBE_API_KEY` 讀取
session 金鑰。這條路徑尚未做端對端測試。

啟動 Cline CLI 時，alc 會在設定檔專用的 `settings/providers.json` 中，把 `openai-native`
和 `openai-compatible` 都指向 `<bridge>/v1`，選用 `openai-native` 送出 Responses
請求，並將 `OPENAI_API_KEY` 設為橋接的 session 金鑰。這條路徑尚未做端對端測試。

Copilot CLI、Goose、Qwen Code、Aider 和 Crush 使用 OpenAI Chat Completions。alc 會透過
`COPILOT_PROVIDER_API_KEY` 把 session 金鑰傳給 Copilot，透過 `OPENAI_API_KEY`
傳給 Goose、Qwen 和 Aider，並透過 `ALC_CRUSH_API_KEY` 傳給 [Crush](./agents.md#crush)。
Crush 的橋接路徑尚未做端對端測試。

[OpenHands CLI](./agents.md#openhands-cli) 會收到 `LLM_MODEL=openai/<model>`、
`LLM_BASE_URL=<bridge>/v1`，並從 `LLM_API_KEY` 取得 session 金鑰。
同一個連接埠同時提供 `/v1/chat/completions` 和 `/v1/responses`，
OpenHands 可以選用其中任一種 API。這條路徑尚未做端對端測試。

## 上游參考

上游的最新細節可參考 OpenAI 的
[模型選擇指南](https://developers.openai.com/api/docs/guides/latest-model)。
因為橋接不保留任何允許清單，alc 沒被教過的模型在 Codex 推出的當天就叫得到：
1.5.0 的 `gpt-6-astra` 就是這樣能用起來的 —— 當時 alc 所依賴的那個橋接裡寫死的
清單，落後了一個版本。
