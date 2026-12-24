---
id: remote-control
title: 遠端控制
sidebar_label: 遠端控制
sidebar_position: 5
description: 把任何 coding agent 的 session 鏡射到其 owner 的網頁，用手機操作；包含權限模式、pairmux 尺寸、跨世代 session 搜尋，以及連結本身就是憑證的安全模型。
keywords:
  - claude code on phone
  - remote coding agent
  - share terminal session
  - pairmux
  - tailscale cloudflare tunnel
  - 中文
---

# 遠端控制

把執行中的 session 鏡射到其 owner 的網頁，從另一台裝置操作；每個 agent、
provider 的介面都一樣，但各 runtime owner 各有自己的頁面。你的終端機照常
運作；分享是把 session 鏡射出去，不是把它拿走。

```sh
alc --share claude
alc share opencode -- --mini
```

```text
alc session claude-7QK2M9XB4T (claude@all-code)
  open  http://127.0.0.1:8787/#k=…
  hub   127.0.0.1:8787 · loopback only (pid 48213) · this link grants input; keep it to yourself
  phone loopback-only; `alc remote tunnel tailscale|cloudflare` or `--bind-lan` reaches it from a phone
  keys  ctrl-\ then d detaches; the session keeps running
  again `alc remote url` prints the link once the agent covers these lines
```

遠端控制在 macOS、Linux 與 Windows 10／11 上都能用，`--mux` 也一樣。

![開著一個 session 的遠端頁面：session 列、終端機、按鍵列與輸入框](/img/remote/session.png)

## 頁面

頁面有幾個分頁 ——「Session」「用量」「工作室」「設定」，以及任何 [mod](#mods) 加上的分頁。
寬螢幕時它們在標題列，手機上則變成底部列，打開的 session 會佔滿整個畫面。

- **Session** 是清單，旁邊是打開的 session：終端機、按鍵列（Esc、Tab、⇧Tab、
  黏著的 Ctrl、方向鍵）、寫長提示用的輸入框、[權限](#權限模式)列與唯讀的檔案面板。
  手機上還會多出大顆的確認、取消、中斷按鈕，瀏覽器支援時還有語音輸入 —— 見
  [從手機連上](#從手機連上)。
- **用量**是一張儀表板，列出這台機器上的 agent 花了多少 —— 見
  [頁面上的用量](#頁面上的用量)。
- **工作室**負責排列頁面：版面（一次換掉整個外觀，也能一鍵回到預設）、每個 mod
  的小工具放在哪裡、背景、浮動視窗與面板寬度 —— 見 [Mods 與主題](./mods.md#工作室)。
- **設定**是頁面與終端機的外觀，存在 hub 上 —— 見[設定與主題](#設定與主題)。

在 Mac 上按 `⌘K`，或在終端機以外的任何地方按 `Ctrl+K`，會開啟「指令面板」：跳到
某個 session 或分頁、切換主題或密度、開關檔案面板，或執行 mod 的指令。標題列的
搜尋按鈕也能打開它。

![指令面板](/img/remote/palette.png)

![在手機上：session 清單、用量與一個打開的 session](/img/remote/phone.png)

## 頁面上的用量

![「用量」分頁：數字卡、每日圖表、時段與模型](/img/remote/usage.png)

「用量」分頁畫的是 `alc usage` 印出的統計，範圍是最近 7、30 或 90 天，以你瀏覽器
的時區計算：

- token、估算成本、輸出、快取命中比例與 session 數的數字卡，前兩張附迷你走勢圖；
- 一張堆疊的每日圖表，分成輸入、快取讀取、快取寫入與輸出 —— 或改看成本 ——
  滑過或點一下就能看到那一天的數字；
- 你一天中工作的時段，以及模型、agent、provider 的排名；
- 再往下是每個登入的額度視窗與啟動帳本，和以前一樣。分頁在畫面上時，視窗的「後重置」
  倒數每秒更新。

hub 讀的是 alc 自己的 `usage.jsonl`，加上它那台機器上 Claude Code 與 Codex 的歷史，
用內建與快取的價格表離線計價，每個結果保留一分鐘。唯讀連結看得到什麼，見
[用量](./usage.md#在遠端控制頁面上)。

## 設定與主題

![「設定」分頁：主題卡片、強調色與密度](/img/remote/settings.png)

設定存在設定目錄的 `web/settings.json`，所以每台打開頁面的裝置看到的樣子都一樣。
唯讀連結會以唯讀方式顯示它們。

- **主題** ——「跟隨系統」（隨裝置）、「淺色」、「深色」、五個內建主題（Midnight、
  Daylight、Fjord、Ember、Paper），或 `web/themes/` 裡的任何檔案。主題也會替終端機
  換上配色。
- **強調色**與**密度**（「舒適」或「緊湊」）。
- **終端機** —— 字級（或依螢幕自動）、字型、行高、游標樣式與閃爍、捲動緩衝，
  附即時預覽。

![Fjord 主題](/img/remote/theme-fjord.png)

主題檔把顏色 token 疊在淺色或深色的底上，也可以設定終端機的調色盤：

```json
{
  "name": "Tidepool",
  "mode": "dark",
  "tokens": { "--bg": "#081214", "--surface": "#0d1b1e", "--accent": "#2dd4bf" },
  "terminal": { "background": "#061012", "foreground": "#d6f1ec", "cursor": "#2dd4bf" }
}
```

`web/AGENTS.md` 列出了每一個 token。值只能是顏色與長度 —— 不能有 `url()`、引號或
分號 —— 其他的 alc 都會丟掉。

## Mods

![「設定」分頁裡的 Mods](/img/remote/mods.png)

mod 會替頁面加東西：一個分頁、指令面板裡的指令、按鍵列上的按鈕、session 卡片上的
小標籤，或樣式。這個想法來自 herdr-app：頁面的行為是 agent 寫得出來的純文字檔案，
旁邊附一份寫給 agent 看的參考文件。

```text
<config dir>/web/
├── AGENTS.md          the reference; alc rewrites it to match the running version
├── settings.json
├── themes/<id>.json
├── mods/<id>/
│   ├── mod.json       {"name", "description", "version", "author"}
│   ├── mod.js         optional
│   └── mod.css        optional
└── examples/          never loaded; copy from here
```

[Mods 與主題](./mods.md)是完整的指南：怎麼寫一個 mod、API、把 mod 當成 GitHub
repository 發佈，以及安裝別人寫的 mod：

```sh
alc remote web install someone/alc-mod-standup   # arrives off; read it, then:
alc remote web enable standup
```

安裝程式會先把整包檔案放在暫存目錄，儲存停用清單後，才讓頁面看得到新 mod。
如果安裝失敗，會移除這次新增的檔案，並還原用 `--force` 取代的檔案。
安裝位置已有符號連結時，即使連結指向的檔案或目錄不存在，也必須加上 `--force`。
這樣只會取代連結本身，不會更動它指向的檔案或目錄。
只有在你已經信任這些程式碼時，才加上 `--enable`。

`alc remote web` 會印出這個資料夾。做出一個 mod 最快的方法，是請你正在跑的 agent
來做 ——「設定」的「Mods」區塊有一段可以複製的提示，開頭是「Read …/AGENTS.md, then
make me an alc page mod that」。或者複製一個範例：

```sh
cp -R "$(alc remote web)/examples/mods/scratchpad" "$(alc remote web)/mods/"
alc remote web check
```

| 範例 | 加上什麼 |
| --- | --- |
| `quick-prompts` | 按鍵列與指令面板上的 Continue、Run tests、Summarise 與 `/compact` |
| `scratchpad` | 一個存在 hub 上的 **Notes** 分頁，附一個把筆記送到打開的 session 的按鈕 |
| `session-age` | 在執行超過一小時的 session 上顯示時數小標籤 |
| `themes/tidepool.json` | 一個藍綠色的深色主題 |

mod 的腳本會用 `alc.define` 把自己包起來：

```js
alc.define('hello', (mod) => {
  mod.addPage({
    id: 'today',
    title: 'Today',
    icon: 'clock',
    render(root) {
      const running = alc.sessions().filter((card) => !card.exit).length;
      root.append(alc.h('div', { class: 'panel' }, `${running} sessions running`));
    },
  });
  mod.addKey({ label: 'Continue', run: () => alc.submit('continue') });
  mod.addSessionChip((card) => (card.viewers > 1 ? { text: 'shared', tone: 'accent' } : null));
});
```

![一個 mod 的分頁：scratchpad 範例](/img/remote/mod-page.png)

`alc` 還給 mod 這些東西：`on(event)`，事件有 sessions、attach、detach、page、usage
與 settings；`api('/api/…')`，呼叫頁面自己的 JSON 路由；`toast`、`type`、`key`、
`open`、`settings`、`theme`；以及 `mod.save(state)`，把狀態存進 `settings.json`。
完整參考見 `web/AGENTS.md`。

頁面會立刻注意到存檔的檔案：有頁面開著時 hub 會盯著這個資料夾，一有變動就通知每個
開著的頁面；在「設定」或工作室裡做的變更幾毫秒內就到，手動存檔的變更通常不到一秒。
設定、主題與樣式表直接套用，而腳本一改就會出現「重新載入」按鈕，因為腳本只能在 hub
送出頁面時算好的雜湊之下執行。在「設定」裡開關 mod 也是同樣的道理。放在背景的分頁
什麼都不問，切回來時再補上。頁面若無法與 hub 保持連線（例如代理伺服器不放行
WebSocket，或 hub 是舊版），就照以前的方式每四秒看一次。丟出例外的 mod 會在「設定」
裡標成「錯誤」並附上訊息，頁面其他部分照常運作。

## 從手機連上

預設只綁 loopback。在你開口之前，什麼都不會對外。

**一個指令搞定** —— `alc remote tunnel` 會在前景對這個 runtime 的 hub（不管它
拿到哪個 port）開一條 tunnel，印出連結和給手機相機掃的 QR code，按 Ctrl-C 就
關掉 tunnel：

```sh
alc --share claude               # 在一個終端機裡
alc remote tunnel tailscale      # 在另一個終端機：HTTPS，只限你的 tailnet
alc remote tunnel cloudflare     # 或是公開的 quick tunnel，在哪裡都連得到
```

```text
  open  https://quiet-river-blue-lamp.trycloudflare.com/#k=…
  （這個連結的 QR code）
  this link is on the public internet: anyone who has it can type into your sessions,
  with your permissions on this machine. Keep it to yourself.
  to replace this link, run `alc --runtime 3ab45de67890 remote token --rotate` and check the result.
  ctrl-c closes the tunnel; your sessions keep running.
```

- 需要先裝好 `cloudflared` 或 `tailscale`；缺哪一個，alc 會告訴你怎麼裝。
  沒有 hub 在跑就會啟動一個；同時有不只一個 runtime 的 hub 在跑時，用
  `--runtime <id|legacy>` 指定要哪一個。
- tunnel 只會把自己的完整主機名稱暫時加進 hub 的允許清單，不加萬用字元，
  也不寫入 `remote.toml`。關閉後，其他 tunnel 或原有的設定仍可能允許這個名稱。
  如果 hub 版本太舊，無法暫時加入主機名稱，指令會拒絕執行。
- **Tailscale** 跑的是 `tailscale serve`：只有你 tailnet 裡的裝置連得到，走
  HTTPS，中間沒有第三方。第一次執行時它可能會要你在 tailnet 上啟用 HTTPS；
  alc 會把它的訊息原樣轉給你看。
- **Cloudflare** 跑的是 quick tunnel：在哪裡都連得到，行動網路也行，主機名稱
  每次執行都隨機換新。TLS 連線由 Cloudflare 終止，quick tunnel 也沒有可用性保證；
  要長期使用，請自己跑具名 tunnel、在前面加上 Access，再自行允許它的名字。
- alc 在本機印出連結。啟動 tunnel 只需要本機位址，alc 會從 tunnel 程式的環境中
  移除指定遠端權杖的變數。之後瀏覽器會透過 tunnel 送出權杖，負責終止 TLS 連線的
  服務看得到這個權杖。拿到操作連結或 QR Code 的人都能輸入指令。

用 Ctrl-C 關閉時，`alc remote tunnel` 會以 0 結束。用其他方式停止 alc 也會一併
關閉 tunnel：收到 `kill`、服務管理程式的停止要求，或工作階段關閉（SIGTERM 或
SIGHUP）時，alc 會要求 tunnel 程式停止，10 秒後還在執行就強制結束，接著釋放
主機名稱的暫時允許，並以 0 結束。如果 tunnel 程式自行結束，alc 會釋放主機名稱的
暫時允許、在 stderr 回報失敗原因，並以 1 結束。所以 systemd 這類服務管理程式
可以分辨「自己要求的停止」（0）與「tunnel 掛掉」（1），只在後者重新啟動。

如果 alc 是被無法攔截的方式結束，在 Linux（`kill -9`、當機）與 Windows
（`taskkill /F`、工作管理員）上，tunnel 會跟著結束。macOS 做不到這一點：在
macOS 上對 alc 執行 `kill -9` 之後，請自行停止 `cloudflared` 或
`tailscale serve`。

**你自己的 Wi-Fi** —— 什麼都不必裝，但走的是純 HTTP，token 會以明文穿過網路。
在家沒問題；在咖啡廳的 Wi-Fi 上請改用 tunnel。頁面上的語音輸入也需要 HTTPS，
所以透過 tunnel 能用，在這裡不能用。

```sh
alc --share --bind-lan claude
```

啟動新 hub 時，只要加上 `--bind-lan` 或在 `remote.toml` 設定 `bind = "lan"`，
區域網路上的裝置就能連線。執行中的 hub 會沿用啟動時綁定的位址。
如果它只綁定 loopback，`--bind-lan` 會說明這次沒有套用。

**QR code** —— 只要 alc 在終端機上印出一條別的裝置開得了的連結（區網位址或
tunnel 的名字），就會在下面畫出它的 QR code，寬約 43 欄。loopback 連結不會有
QR code：它會說明手機開不了，並列出能拿到可用連結的方法。終端機太窄時會告訴你
需要多寬，畫不了顏色的主控台不畫 QR code，而輸出被導向管線時仍是原本那份純文字，
一個位元組都不變。

```sh
alc remote qr        # 執行中 hub 的連結，手機連得到的每一條都附上 QR code
```

**手動來** —— 想自己跑 tunnel 也行。port 請用目標 owner 頁面 URL 裡的那個，
不要假設是 8787。`alc remote allow-host` 會儲存主機名稱，並要求執行中的 hub
立即允許這個名稱，不會結束 session。舊版或連不上的 hub 要等下次啟動才會套用。

```sh
alc remote allow-host box.tail1a2b.ts.net && tailscale serve 8787
alc remote allow-host '*.trycloudflare.com' && cloudflared tunnel --url http://127.0.0.1:8787
```

**在手機上** —— 在窄螢幕或觸控螢幕上，頁面會在輸入框上方多出三顆大按鈕：
**確認**（Enter）、**取消**（Esc）與**中斷**（Ctrl-C）。它們就是單純的按鍵，
不管是哪個 agent 都一樣；連按兩下只算一次 —— 第二個 Enter 會在你還沒看到之前
就回答下一個提示，第二個 Ctrl-C 則會直接結束 Claude Code；真的要按第二次，
稍等一下再按。桌面版不會出現這一列，唯讀連結也永遠拿不到。瀏覽器支援語音辨識
時，**送出**旁邊會有一個麥克風，把你說的話寫進輸入框，讓你看過再送出。它用的是
瀏覽器自己的語音服務，音訊可能會送到瀏覽器廠商那裡；而且頁面必須是 HTTPS：
透過純 HTTP 的區網連結時，它會改為說明原因。

alc 只回應你允許過的名字：它拿 `Host` 標頭去比對一份清單，並且允許 host
落在同一份清單上的 `Origin`。攻擊者的網頁可以把 `evil.com` 指向 `127.0.0.1`，
借你自己的瀏覽器來操作你的 agent，而瀏覽器認定自己正在對話的那個名字，
正是它偽造不了的部分。

```sh
alc remote allow-host box.tail1a2b.ts.net   # exact
alc remote allow-host '*.trycloudflare.com' # any subdomain
alc remote status                           # 已儲存的主機名稱規則
```

## 把連結再找回來

agent 一畫出自己的介面，那個連結就捲走了。

```sh
alc remote url        # 列出 alc 找到的各個 hub 的連結
alc remote qr         # 同上，手機連得到的每條連結都附上 QR code
alc sessions          # 所有 owner、各自的連結與 session，也可以打 alc ls
```

```text
page  http://192.168.1.42:8787/#k=…
      https://box.tail1a2b.ts.net/#k=…

claude-7QK2M9XB4T      claude   running   ask        ~/src/all-code
codex-68B8XMJ6F5       codex    running   plan       ~/src/api
```

這裡印出的連結都有操作權限。用 `--runtime <id|legacy>` 可以指定單一 owner。
沒有指定時，`remote url` 和 `remote qr` 會列出所有找得到的 hub。
含萬用字元的規則沒有對應的單一連結。如果某個執行中 hub 的網頁權杖無法讀取，
`remote url` 和 `remote qr` 會在 stderr 警告並提供該 runtime 的
`alc --runtime <id|legacy> remote token --rotate` 指令；若完全沒有可印出的連結，
會以非零結束代碼離開。

### 更換連結

如果連結外洩，請先關閉 tunnel，再針對每個受影響的 runtime 執行
`alc remote token --rotate`。這個指令預設只會更換目前 runtime 的權杖。
要指定其他 runtime，請使用 `alc sessions` 列出的識別碼，例如
`alc --runtime legacy remote token --rotate`。

- **成功（結束代碼 0）。** 執行中的 hub 會立即拒絕舊的控制、操作和檢視權杖，
  並中斷網頁已建立的 WebSocket 連線。原本的 session 和其他 runtime 都會繼續運作。
  用 `alc remote url` 或 `alc remote qr` 取得新連結。沒有 hub 在執行時，
  alc 會更換檔案裡的三個權杖。
- **hub 版本太舊或連不上。** 如果只能更換兩個網頁用的權杖檔，alc 會顯示警告，
  結束代碼為 1。**hub 重新啟動前，舊連結仍然有效。** 新連結暫時無法使用。
  alc 會保留控制權杖，讓你仍能停止該 hub。等 session 結束後，先停止 hub，
  再用該 runtime 的執行檔更換一次權杖，然後重新啟動 hub。
- **寫入失敗。** alc 會還原原本的檔案，結束代碼為 1。若還原也失敗，錯誤訊息會
  列出哪些權杖沒有更換。負責更換權杖的 hub 會採用已寫入的新網頁權杖，
  中斷網頁連線，並停用未能更換的檢視權杖。請先修正檔案問題，再次更換權杖後才重新啟動。

若無法確認執行中的 hub 已完成更換，請當作舊權杖仍然有效。`ALC_REMOTE_CTL`、
`ALC_REMOTE_OPERATOR` 和 `ALC_REMOTE_VIEWER` 的優先順序高於權杖檔。
若用這些環境變數指定權杖，alc 會拒絕更換。請另外更換環境變數中已外洩的權杖，
再重新啟動 hub。要改用檔案，請先用現有憑證停止 hub，從 CLI 和 hub 的環境中
移除這些變數，執行更換指令後再啟動 hub。

成功更換後，hub 會拒絕用舊控制權杖送出的新請求。**已連線的終端機仍可繼續收發資料。**
要中斷這些連線，請停止該 hub。如果還有 session 在執行，
`alc --runtime <id|legacy> hub stop --drain` 也會一併結束這些 session。
詳見[安全性總覽](./security.md)。

## 預設就分享

```sh
alc remote auto-share on     # `alc claude` now behaves like `alc --share claude`
alc --no-share claude        # opt one launch out
```

`alc config` 的 **Sharing & remote** 畫面裡也有這個開關。被腳本呼叫的執行 ——
輸入或輸出被轉向的那種 —— 不管這裡設成什麼都不分享，所以一個長期留著的偏好，
不會讓某個 cron job 突然開始失敗。在那種情況下明確寫上 `--share`，仍然會直接
報錯停下來。

## 這個連結給出了什麼

一個能對 coding agent 打字的網頁，等於是在你的機器上遠端執行程式碼。

- **請把連結當成密碼保管。** 瀏覽器第一次請求頁面時不會傳送 `#k=…` 片段。
  之後網頁會把權杖放進 HTTP Bearer 標頭或第一則 WebSocket 訊息。
  操作者（operator）可以輸入指令，檢視者（viewer）只有唯讀權限。
- hub 會用同一份允許清單檢查 `Host` 和請求中出現的 `Origin`。
  升級為 WebSocket 時必須附上 `Origin`。完整名稱有指定連接埠時也會比對連接埠。
  萬用字元規則允許子網域使用任何連接埠。
- **分享出去的 session 就是分享螢幕。** alc 會遮蔽它自己放進環境裡的 API
  key，每一個畫面都遮，包括你自己的終端機（用了 `--mux` 時，除了你自己的終端機
  以外的畫面都遮，見下文）。agent 一次完整印出的金鑰，不管畫面怎麼折行都認得出來；
  agent 自己把它拆開印的 —— 例如全螢幕的 agent 把它排在好幾列上 —— 就認不出來。
  除此之外 agent 印出來的東西，看的人都看得到。
- **檔案面板只看得到 session 的資料夾。** 能打字的連結可以讀 agent 啟動時所在
  資料夾裡的檔案 —— 往上爬的路徑、指向外面的 symlink 都會被拒絕，`.git` 不會列出，
  檔案上限 512 KB，alc 放進去的 API key 在這裡一樣會被遮蔽。唯讀連結完全拿不到檔案。
- **Mods 是受信任的程式碼。** mod 以頁面的連結身分在頁面中執行，不在沙箱裡 ——
  開啟之前先讀過。頁面只執行每個已啟用 `mod.js` 的確切位元組：hub 送出頁面時會把
  它們的雜湊寫進 content-security policy。唯讀連結執行同樣的 mods，但無法透過它們
  存檔或打字，而且也會下載它們，所以永遠不要把秘密放進 mod。
- **alc 永遠不回應剪貼簿讀取**，所以 agent 印出來的一個惡意檔案，沒辦法把你
  上次複製的東西拉進模型的 context。
- **alc 不從工作中的 repository 讀取分享設定**，所以一個 checked-in 的檔案
  永遠不可能把分享打開。

## 權限模式

這十九個 agent 對「權限模式是什麼」、「那些模式叫什麼名字」、「啟動之後還能不能
改」，看法都不一樣。頁面畫出來的，是眼前這個 agent 真正做得到的事：可以直接
指定模式的給下拉選單；只能循環切換的，顯示目前模式的小標籤加一顆「循環」按鈕
（點一下標籤會展開循環的順序）；啟動後就不能改、或根本沒有這個概念的 agent，
只顯示模式標籤，旁邊註明原因。它會同時顯示 alc 的層級和 agent
自己的說法，因為共用一個標籤只會誤導人 —— `auto` 在 Goose 是最寬鬆的設定，
在 Claude Code 卻只是中間的一級。

| Agent | alc 傳出去的旗標 | session 進行中改變它 |
| --- | --- | --- |
| claude | `--permission-mode plan\|manual\|acceptEdits\|auto\|bypassPermissions` | 只能用 Shift+Tab 循環，所以頁面給的是「循環」 |
| codex | `-s read-only\|workspace-write\|danger-full-access` 與 `-a on-request\|never` | `/permissions` 會開啟 Codex 自己的選單 |
| opencode | inline config 的 `default_agent` plan\|build、`--auto` | Tab 在 build ↔ plan 之間切換 |
| goose | `GOOSE_MODE=chat\|approve\|smart_approve\|auto` | `/mode <name>` |
| qwen | `--approval-mode plan\|default\|auto-edit\|auto\|yolo` | `/approval-mode <name>` |
| kimi | `--plan`、`--yolo`（Ask when needed）、`--auto`（Never ask） | 只能重新啟動 |
| copilot | `--mode plan\|interactive`、`--allow-all-tools` | `/permissions` 會開啟它的選單 |
| pi | — | 不支援：Pi 刻意沒有權限模式，也沒有沙箱 |
| agy | `--mode plan`、`--mode accept-edits`、`--sandbox --dangerously-skip-permissions`、`--dangerously-skip-permissions` | 只能重新啟動 |
| kilo | inline config 的 `default_agent` plan\|code、`--auto` | 只能重新啟動 |
| aider | — | 不支援：Aider 沒有可供 alc 明確對應的權限模式 |
| gemini | `--approval-mode plan\|default\|auto_edit\|yolo` | 只能重新啟動 |
| crush | `--normal`（ask）、`-y`／`--yolo`（auto）、`--sysadmin`（full） | 只能重新啟動 |
| openhands | 預設（ask）、`--llm-approve`（auto）、`--always-approve`／`--yolo`（full） | 只能重新啟動 |
| vibe | `--approval-policy` 搭配 `ask`（ask）、`accept-edits`（auto-edit）、`smart-approve`（auto）或 `auto-approve`（full） | 只能重新啟動 |
| cline | `--plan`（plan）、`--auto-approve false`（ask）、`--auto-approve true`（full） | 只能重新啟動 |
| hermes | `ask`（不加旗標）、`--yolo`（full） | 只能重新啟動 |
| grok | `--permission-mode` 搭配 `plan`、`default`、`acceptEdits`、`auto` 或 `bypassPermissions`（full） | 只能重新啟動，未實測 |
| junie | — | 未測試權限模式。alc 不會變更 Junie 的權限設定。 |

[Grok Build](./agents.md#grok-build) 會沿用原有設定，除非你指定模式。
`bypassPermissions` 會提升權限。若已傳入 `--permission-mode`、
`--always-approve`（Grok 手冊也列出別名 `--yolo`）或 `--no-plan`，alc 就不會
加上權限旗標，網頁上也不會顯示目前模式。未實測遠端控制。

[Hermes Agent](./agents.md#hermes-agent) 選用 `ask` 時，alc 不加旗標。
選用完整權限時，alc 會把 `--yolo` 放在第一個引數，這屬於權限提升。
若你已自行指定 `--yolo`，alc 就不再加旗標，頁面也不會標示目前的模式。
未實測即時遠端操作。

[Cline CLI](./agents.md#cline-cli) 預設會自動核准所有動作，分享 session 時也一樣。
若要在啟動時關閉自動核准，請指定 `--permission ask`。alc 會把對應的旗標加在
`--data-dir <目錄>` 後面。若你已指定 `-p`／`--plan`、`--act`、`-y`／`--yolo`
或 `--auto-approve`，alc 就不加旗標，頁面也不會標示權限模式。切換到 `full`
算是提升權限。變更模式必須重新啟動。尚未實測遠端控制。

[Mistral Vibe](./agents.md#mistral-vibe) 預設採用你設定的 `default_approval_policy`。
只有明確指定 `--permission` 時，alc 才會加入 `--approval-policy`。
`smart-approve` 仍由分類器判斷動作是否有風險，只有 `auto-approve` 算是提升權限。
若你已指定 `--approval-policy`、`--auto-approve`、`--smart-approve` 或 `--agent`，
alc 就不加旗標，頁面也不會標示權限模式。`--agent <政策名稱>` 也能選擇核准政策。
變更模式必須重新啟動。尚未實測遠端控制。

[OpenHands CLI](./agents.md#openhands-cli) 預設每次執行動作前都會詢問。由於沒有旗標
能強制啟用這個模式，`--permission ask` 不會加入任何旗標。`--llm-approve` 只會在
模型將動作判定為高風險時詢問。`--always-approve`、`--yolo` 和 `--headless`
會核准所有動作，`--headless` 需要搭配 `-t` 或 `-f`。若你自行指定上述四個旗標中的任一個，
alc 不會再加入權限旗標，網頁也不會標示目前的模式。變更模式必須重新啟動。遠端操作尚未實測。

以互動模式執行 [Crush](./agents.md#crush) 時，只有明確指定 `--permission`，alc 才會加入
旗標。若你已指定模式，alc 會保留原本的旗標。[Crush 1.1.0](https://github.com/charmbracelet/crush/blob/v1.1.0/internal/cmd/root.go)
的 `--yolo` 會略過詢問，仍會封鎖危險指令。`--sysadmin`（`-yy`）連封鎖清單也會停用。
非互動式的 [`crush run`](https://github.com/charmbracelet/crush/blob/v1.1.0/internal/cmd/run.go)
會自動核准工具請求，因此 alc 不會在頁面上標示其權限模式。

alc 只對已經拿真實的 `--help` 核對過的 agent 注入權限旗標；其餘的，除非你用
`--permission` 開口，否則它什麼都不動。agy 核對過了，但它自己的預設本來就會先
問，所以它的 `ask` 層級不加任何旗標：沒有指定 `--permission` 的共享 agy，啟動起來
就跟直接跑 `agy` 一模一樣。共享的 `--dry-run` 會印出真正共享時會加上的旗標，每個
agent 都一樣。每張卡片都會說 alc 對自己顯示的模式知道多少。agent 自己的狀態列
寫出來的模式就是目前的模式，直接顯示。alc 只是在啟動時傳入的模式，會帶一個
**啟動時** 標記（`alc sessions --json` 寫成 `"confidence": "launched"`）：那是 agent 啟動時的模式，
而大多數 agent 的畫面上沒有任何東西能說明它現在是否仍是如此——在終端機裡按
Shift+Tab 或打 `/mode` 指令（在 `--mux` 下根本不經過 alc）都會在 alc 看不到的地方改掉它。
`?` 代表用猜的。狀態列一寫出模式，標籤就改成那個模式，開著的頁面也會立刻重畫。
狀態列原本寫著的模式名稱消失時——Claude Code 在預設模式下什麼都不寫，所以切回
`ask` 看起來就是這樣——標籤會保留最後看到的模式並加上 `?`，而不是繼續把它當成
目前的模式。模型也一樣：Claude Code 或 Codex
在畫面上說 `/model` 已經切換時，頁面標題和工作階段清單不必重新整理就會顯示新模型。

網頁權限控制項的上限由 `remote.toml` 的 `max_permission` 設定，hub 會在啟動時讀取。
省略時預設採用 `auto-edit`。名稱無效時改用最嚴格的 **`plan`**。
`alc remote status`、`alc remote --dry-run` 和 `alc doctor` 會顯示無效的設定值
和實際採用的層級。`alc doctor` 也會列出這項問題，結束代碼為 1。
設定變更後，必須重新啟動 hub 才會生效。

若目標模式超過上限，或標示為需要提升權限，每次都得用票號確認。

```text
$ alc confirm 7QK2M9XB4T
granted: auto for qwen-68B8XMJ6F5
the page can apply it once, within the next minute.
```

請在五分鐘內，於該 session 所屬的 runtime 執行 `alc confirm`。這個指令會檢查
標準輸入是否來自終端機，虛擬終端機也符合條件。確認後一分鐘內，網頁只能針對
同一個 session、同一個層級套用一次。即使同時送出多個請求，也只有一個能成功。

舊版 hub 發出的票號只記錄層級，CLI 確認時會顯示警告。請升級並重新啟動 hub，
讓授權綁定 session，並確保同一份授權只能使用一次。
新版 hub 會拒絕未綁定 session 的授權。

**上限只適用於網頁的權限控制項。** 操作者仍能直接輸入指令、循環切換模式，
或使用 agent 自己的選單。只需要觀看的人，請給他檢視連結。

## session 與 hub

共享 session 屬於其 runtime 世代的 **hub**。該世代第一次分享時會啟動 hub，
讓 session 活得比啟動它的終端機久。各 owner 提供自己的頁面；`alc sessions`
彙整 legacy 與各世代 owner，列出各自的頁面 URL。

```sh
alc --share claude            # 需要時啟動本世代的 hub
# ctrl-\ then d              # 卸離；session 繼續執行
alc sessions                 # 所有 owner 與其 session
alc attach 7QK2              # 從任何終端機接回去
alc kill 7QK2                # 到真正的 owner 停掉一個 session
alc rename 7QK2 review       # 到 owner 替卡片改名
alc hub status
alc --runtime legacy hub stop --drain # 明確結束該 owner 的 session
alc hub stop --all           # 停掉所有 owner 與它們全部的 session（-a）
```

id 長得像 `claude-7QK2M9XB4T`；任何不會有歧義的前綴，或者只寫後面那一段，
都可以，大小寫不拘。`attach`、`kill`、`rename` 會跨命名空間找到真正的 owner。
前綴符合多個 owner 就拒絕；請用完整 ID 或全域 `--runtime <id|legacy>` 指定 owner。

許多 agent 一啟動就會清除畫面，連結也會跟著消失。`alc remote url` 隨時可以再印
一次連結，`alc remote qr` 會再加上給手機掃的 QR code；卸離時也會印出連結：

```text
detached; the session is still running.
  back  `alc attach claude-7QK2M9XB4T`
  page  http://127.0.0.1:8787/#k=…
```

卸離時，alc 會關掉 agent 開啟的滑鼠、焦點與鍵盤模式，把終端機還原後交回給 shell。
`alc attach` 會先把終端機目前的內容捲進捲動紀錄，再畫出 session 的畫面。終端機如果
跟不上輸出（例如連線很慢），會直接跳到 session 目前的畫面。

新 runtime 檔放在 `<config>/run/g/<shortid>`；legacy 保留 `<config>/run`。
設定、憑證、用量紀錄與 `remote.toml` 共享政策仍共用。既有 listener 保留綁定的
位址／port；新世代可以選可用的 port，請用目標 owner 的連結，不要假設所有頁面
都在 8787。更新不重啟或 drain 舊 hub。多個 owner 執行中時，`hub stop` 與
`bridge stop` 須明確指定 runtime，或用 `--all`（`-a`）停掉所有 owner 並結束它們
全部的 session。`hub stop` 有 session 在跑就拒絕，除非加
`--drain`；drain 會結束那些 session，停止橋接則可能中斷處理中的請求。兩者都
不是零中斷，也不是更新的必要步驟。

共享 session 的 agent 會繼承啟動時 shell 的工作目錄與環境。alc 會從共享的
agent（包括 `--mux`）和 tunnel 程式的環境中移除 `ALC_REMOTE_CTL`、
`ALC_REMOTE_OPERATOR` 和 `ALC_REMOTE_VIEWER`。

如果強制結束 hub，agent 可能仍在背景執行。接手的 hub 會先取得 owner lock，
再清理自己的命名空間，不會動到其他世代的 session。

hub 會把 session 啟動失敗的原因和 `--mux` 各啟動步驟的耗時寫進 `hub.log`，
檔案就放在該 runtime 僅限本人存取的執行目錄。檔案達 512 KiB 後，下次寫入時會
先把舊檔改名為 `hub.log.1`，詳見[疑難排解](./troubleshooting.md)。
若 hub 無法啟動，可用 `alc hub start --foreground` 查看錯誤。

## 尺寸歸誰管

session 的尺寸歸最後一個動它的那一邊 —— 頁面靠「符合這個頁面」，你的終端機靠調整
大小。一般的 session 一開始是你啟動它的那個終端機的尺寸，所以在你要求之前，頁面不會
去改 agent 的尺寸：它把真正的字元格線在放得下的範圍內畫到最大、置中，比例對不上的
地方留黑，並跟著你調整終端機大小。

在寬螢幕上（900px 以上）開著某個 session 時，返回按鈕旁的「隱藏 session 清單」
按鈕能把 session 清單收起來，讓終端機用滿整個寬度，按「顯示 session 清單」就放
回來。頁面拿著尺寸的 session —— 下面的 `--mux` 預設就是 —— agent 會真的拿到多出來
的欄數；其他的只是畫得更大。這個選擇會記在那個瀏覽器裡。這個按鈕刻意沒有快捷鍵，因為
每一個按鍵都屬於終端機 —— `ctrl-b` 就是 pairmux 的 prefix。手機上什麼都沒變，它本來
就一次只顯示一個窗格。

當那個格線得縮小才放得下 —— 例如在手機上看 120 欄的終端機，或檔案面板旁的窄空間
—— 頁面會在終端機上方說明這件事，並提供兩個解法：**符合這個頁面**，讓這個頁面改變
session 的大小（檔案面板按鈕旁的按鈕也一樣，而設定或工作室裡的*一般 session* 會把它
設為預設），或複製指令 `alc share --mux <agent>`。符合頁面的 session，只要它的
終端機一調整大小、或頁面放手（**交還大小**）或關閉，就會回到終端機的大小。按提示上的 × 就能
把它關掉。

![手機上的一般 session，附上建議改用 --mux 的提示](/img/remote/size-note.png)

`--mux` 是給「你真正要用的其實是頁面那一邊」準備的。它讓 agent 跑在終端機多工器
[pairmux](https://pairmux.treeleaves30760.com) 裡，於是你的終端機和 hub 各自以獨立的 client 連上 —— 而這一次，頁面一打開就拿走
agent 的尺寸。調整你終端機的大小，或用 `alc attach` 接上一個，它就把尺寸拿回去；
頁面這時會把格線框起來顯示，並提供**符合這個頁面**再拿回來。關掉頁面，尺寸維持原樣。
開著兩個頁面時，最後拿走尺寸的那個拿著它。

```sh
alc --share --mux --codex claude    # or -t
```

`--tmux` 是 `--mux` 的舊名稱，仍然可以用。

| | 不用 `--mux` | 用 `--mux` |
| --- | --- | --- |
| 尺寸 | 你終端機的，直到頁面符合它 | 頁面的，直到你的終端機調整大小 |
| Detach | `ctrl-\` 然後 `d` | `ctrl-b` 然後 `d`（`ctrl-b ctrl-b` 送出一個 `ctrl-b`） |
| 你終端機上看到的 | 經由 hub 鏡射，金鑰已遮蔽 | 一個直接的 pairmux client，未遮蔽 |

最後一列很重要：用了 `--mux`，你的終端機顯示的是 agent 真正印出來的東西，
包括它自己回顯的金鑰。瀏覽器那邊看到的仍然是遮蔽過的：hub 收到的是 agent 原原本本
寫出來的輸出，從第一個位元組開始，pairmux 從不改送一份重新畫過的畫面 —— session
啟動時不會，調整大小時也不會 —— 所以金鑰的遮蔽和不用 `--mux` 時一樣。在 Windows 上，
主控台（ConPTY）會先把 agent 的輸出重新畫過，pairmux 才拿得到，所以在那裡較長的金鑰
可能被拆在好幾列上送來，因而未經遮蔽地出現在頁面上。

和不用 `--mux` 時一樣，agent 畫在一般畫面上時，頁面會保留捲動紀錄；調整大小後，
看到的是 agent 自己以新尺寸重畫的內容，而不是 pairmux 重畫的副本。

需要 pairmux 1.10.0 以上，而且只對分享出去的 session 有作用。可以用
`uv tool install pairmux` 安裝（macOS 也可以用
`brew install --cask treeleaves30760/pairmux/pairmux`），或用
[pairmux.treeleaves30760.com](https://pairmux.treeleaves30760.com) 上的安裝器；
alc 安裝器也會主動幫你裝（見[安裝與停用選項](./getting-started.md#選用的-pairmux-補裝)）。
alc 用的是 PATH 上的 `pairmux`，或 `ALC_PAIRMUX` 指定的執行檔。`alc doctor` 的
pairmux 那一列會告訴你找到了什麼，`alc --dry-run --share --mux <agent>` 則會印出一行
`mux:`，說明這樣跑行不行。

alc 會為每個 session 啟動一個私有的 pairmux server —— 有自己的 socket，目錄放在
alc 的 run 目錄底下，用內建 backend，不讀你任何 pairmux 設定 —— 所以你自己的
pairmux 完全不會被動到，這個 session 也不會出現在你的 `pairmux ls` 裡。餵畫面給
瀏覽器的那個 client 由 hub 拿著（`pairmux attach --stream`，它收到的是 agent 的
輸出，而不是重新畫過的畫面），而且只有它會設定 agent 終端機的尺寸；agent 的輸出會
等它接上才開始送（`pairmux new --hold-output`），所以 agent 最先印出的東西不會遺失。
你的終端機是以第二個 client 接上，從不設定尺寸（`pairmux attach --ignore-size`），
也沒辦法讓 agent 的輸出提早開始送。agent 的工作資料夾與環境變數和一般 `--share`
session 一樣。環境變數經由 stdin 傳給它，不會出現在參數列、檔案或 pairmux 自己的
環境裡。從 1.12.0 起，pairmux 可以替 Claude Code、Codex 和 agy 加上只在這次執行
時生效的參數，讓 session 清單顯示 agent 正在工作、閒置中，或正在等待核准。
alc 傳入的參數都會原樣保留。以 Claude Code 為例，pairmux 會加上 `--plugin-dir`，
而 `--settings` 仍指向原本的檔案，讓背景 session 日後可以重新讀取。pairmux
不會把 agent 印出的任何內容寫到磁碟上。

從頁面送出的按鍵直接送進 agent（`pairmux send --hex`），所以看頁面的人就算按了
`ctrl-b`，也沒辦法 detach 或控制任何東西；你自己的終端機是完整的 client，可以。
pairmux 是瀏覽器與 agent 之間的界線，不是 alc 與 agent 之間的界線：能跑 shell
指令的 agent，可以在 alc 的 run 目錄裡找到那個 socket。

session 卡片上的結束狀態或訊號來自 pairmux。`alc kill` 或頁面上的停止按鈕會先送給
agent 一個 hangup（卡片顯示 `signal hup`），它不理會的話再強制停掉；強制停止不會
留下結束狀態，而 Windows 沒有 hangup 訊號，所以一律是這種停法。收尾時會停掉這個
session 的私有 pairmux server（不留下任何程序、socket 或 lock 檔案），並移除它的
pairmux 狀態。如果 hub 在還有 `--mux` session 時意外結束，下一個在同一個 runtime
啟動的 hub 會清掉 agent 已經結束的那些 session 留下的東西，仍在執行的 agent 則不去動它。

## 它做不到的事

- **核准提示是以終端機文字出現的**，不是手機上的對話框。確認、取消、中斷這幾顆
  按鈕只負責按鍵，不會讀提示內容，所以按之前請先看清楚。
- **每一條 operator 連結都能同時打字。** 沒有「取得控制權」這種仲裁機制；
  不是你在操作的對象，請發唯讀連結給他們。
- **session 撐不過重開機**，而且 alc 接不上不是它自己啟動的 session。
- **大多數 agent 的權限狀態是相信，不是知道。** 每張卡片上的把握度標記會告訴
  你眼前是哪一種情況。
- **全螢幕的 agent 在瀏覽器裡沒有 scrollback。** `codex --no-alt-screen` 和
  `opencode --mini` 在手機上好用太多，頁面也會這樣提醒你。

## 指令

```sh
alc --share <agent>          # mirror this session
alc --share --mux <agent>    # ...and let the page take the agent's size
alc share <agent> -- <args>  # the unambiguous form
alc share <agent> --name x   # name the card (after `--` it is the agent's own)
alc --no-share <agent>       # never mirror, whatever the settings say

alc remote status
alc remote on | off
alc remote token --rotate    # 更換目前 runtime 的權杖，請查看執行結果
alc remote url
alc remote qr                # the link as a QR code, for a link a phone can reach
alc remote tunnel tailscale|cloudflare   # tunnel + link + QR code until Ctrl-C
alc remote auto-share on
alc remote allow-host <host>
alc remote web               # the page's settings, themes and mods folder
alc remote web check         # validate it
alc remote web list          # mods (on/off) and themes
alc remote web catalog       # official mods, layouts, themes and templates
alc remote web add <id>      # install an official one
alc remote web new <id> --template widget        # start a mod from a template
alc remote web layout [list | apply <id> [--enable-mods] | reset | remove <id>]
alc remote web install <owner/repo|url|folder>   # mods arrive off
alc remote web enable|disable|remove <id>

alc --share --permission plan <agent>
alc confirm <ticket>
```

`--share` 是 alc 自己的旗標，所以要寫在 agent 的參數前面；寫在後面，alc
會直接說，而不是把它傳下去。

## 設定

`remote.toml` 就放在 `config.toml` 旁邊。`alc remote status` 會印出它的路徑。
明確指定 `--config-dir` 時，即使找不到預設目錄也能使用。
它之所以是獨立的一個檔案，是因為 `config.toml` 會拒絕它不認得的鍵。

| 鍵 | 預設 | 作用 |
| --- | --- | --- |
| `enabled` | `true` | `alc remote off` 會停止接受新的分享和 tunnel。現有的 session 和連結仍可使用。 |
| `auto_share` | `false` | 不寫 `--share` 也分享每一個 session。 |
| `bind` | `"loopback"` | `loopback` 或 `lan`。 |
| `port` | `8787` | `0` 表示隨機挑一個 port；被佔用時會自動換一個。 |
| `allowed_hosts` | `[]` | 除了這台機器自己的名字，還要回應哪些名字。 |
| `max_permission` | `"auto-edit"` | 網頁權限控制項的上限。名稱無效時採用 `plan`。 |
| `scrollback_bytes` | `1048576` | 重新連上的觀看者能往回補多少內容。 |
| `max_connections` | `64` | 同時服務的連線數。頁面的工作階段清單連線另外計算，上限相同。 |

頁面自己的外觀與 mods 不放在 `remote.toml`，而是在它旁邊的 `web/` 裡 —— 見
[設定與主題](#設定與主題)與 [Mods](#mods)。

## 權限層級

alc 有五個層級，越後面越鬆：`plan`（只讀、只規劃，什麼都不寫）、`ask`（任何會改變
世界的動作都先問）、`auto-edit`（改檔案不問，執行指令還是要問）、`auto`（在 agent
自己那個沙箱的範圍內自行動作），以及 `full`（完全不設閘門）。`--permission <rung>`
決定 session 從哪一級開始。

沒有指定 `--permission` 的共享 session，在那六個 alc 拿真正的程式驗證過旗標的
agent 上 —— Claude Code、Codex、OpenCode、Kilo CLI，以及 agy 和 Kimi Code CLI（這兩個
自己的預設就會先問，所以 alc 不替它們加旗標）—— 會從 **ask** 開始，所以在手機上打開的
連結，看到的不會是一個自行其是的 agent。Pi、Copilot CLI、Goose、Qwen Code、Aider、Gemini CLI、Crush、OpenHands CLI、Mistral Vibe、Cline CLI、Hermes Agent、Grok Build 與 Junie CLI 則完全照
它們自己的預設啟動：
把一個沒驗證過的旗標名稱猜進 argv，換來的不是更緊的 session，而是一個根本起不來的
session。你還是可以用 `--permission` 指名層級，alc 就會照文件把旗標傳過去 —— Pi、Aider 與 Junie CLI
除外，alc 沒有對應的權限模式。session 執行時，網頁可以要求變更層級。
免確認的層級上限預設為 `auto-edit`，可在 `alc config` 的 **Sharing & remote**
畫面裡設定。

確認的期限和上限適用的範圍，請見[權限模式](#權限模式)。

alc 為每個 agent 都記下：旗標有沒有拿真正的 `--help` 驗證過、模式到底能不能在
session 中途改（Kimi、agy、Kilo、Gemini CLI、Crush、OpenHands CLI、Mistral Vibe、Cline CLI、Hermes Agent 與 Grok Build 只能重啟換；Pi 與 Aider 沒有對應的權限模式，也沒有沙箱），以及目前的
模式是啟動時設定的、從畫面上讀回來的，還是只是假設的。頁面會把 agent 自己的說法
擺在 alc 的層級旁邊（`auto-edit · Accept edits`）。一個被共享的 `alc --codex claude`，
跑的是和沒被共享的那一個同一個背景橋接。

## 威脅模型補充

- 瀏覽器走的 HTTP 平面，和真正建立行程的那條通道，是兩個不同的 socket，憑證也不
  同 —— 在 Unix 上，控制通道是放在 `0700` 目錄裡的 `0600` unix socket，所以瀏覽器
  的 token 碰不到 session 的建立。
- alc 要求 WebSocket 升級帶 `Origin`。這一點加上 `Host` 檢查，就是用來阻擋別的
  來源網頁透過你的瀏覽器操控你的 agent。
- `--share` 需要兩端都是真正的終端機，輸入或輸出被重導向時會拒絕，所以像
  `alc claude -p … > out.txt` 這種腳本用法，行為和沒有共享時完全一樣。

## 頁面與 pairmux 補充

標題列最右邊的按鈕會打開 session 資料夾的唯讀檔案面板：可以逐層瀏覽資料夾，點一個
檔案就在終端機旁邊閱讀；點另一個就換過去，開著的檔案有變動時會自動重新載入。

不加 `--mux` 的共享 session 是一個終端機、兩個觀看者，而一個終端機只有一種尺寸：
它一開始是你啟動時所在的終端機的尺寸 —— 它就在那裡，正用那個尺寸畫著畫面 —— 所以
頁面不會去動它，直到你讓頁面接手。

加了 `--mux`、尺寸在頁面手上時，比它更窄或更矮的終端機會看到畫面的左上角（超出
的部分被裁掉），比它大的終端機則會看到四周留白。沒辦法平移：想看到全部，就調整終端機
大小，尺寸也就跟著拿回來。手機進入睡眠時尺寸維持原樣；沒有瀏覽器接上時，尺寸就停在
啟動時的樣子。鍵盤也歸 pairmux 管：`ctrl-b` 然後 `d` 是 detach，`ctrl-b ctrl-b` 送出
一個 `ctrl-b`，沒有指令列。`alc doctor` 會告訴你裝的是哪一版 pairmux，而 `--mux`
只對被共享的 session 有意義 —— 沒有共享就傳這個旗標，它會直接說。
