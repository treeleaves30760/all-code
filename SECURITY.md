# Security policy

## Supported versions

Security fixes target the latest minor series of alc (`alc --version`).
Use the newest patch in that series. Older series do not receive routine
backports. See the [changelog](CHANGELOG.md) for release details.

## Report a vulnerability privately

Use [Report a vulnerability on GitHub](https://github.com/treeleaves30760/all-code/security/advisories/new)
for `treeleaves30760/all-code`. Keep the details out of public issues, pull
requests and discussions while the report is being assessed.

Include the alc version, OS and architecture, the agent and its version, the
features in use, what access someone needs, steps to reproduce with dummy
data, and the impact. Remove keys, login files, session links, QR codes and
private terminal output from any attachments.

Reports about alc's installers, updater, credential handling, local bridges,
remote hub, bundled web page and mod installer are in scope. For a flaw in an
agent, provider, pairmux, tunnel client or third-party mod, contact that
project privately too if it is affected. Explain how alc is involved.

Expect a best-effort acknowledgement and follow-up in the private report.
Reproduction and fixes may take time. There is no guaranteed response or
release date. Please coordinate disclosure there.

See the [security overview](website/docs/security.md) for what alc stores,
what crosses the network and who can reach a shared session.

## 繁體中文

安全性修正以最新的次版本系列為主，請使用該系列最新的修補版本。
如發現漏洞，請透過 [GitHub 私下通報](https://github.com/treeleaves30760/all-code/security/advisories/new)，
在釐清問題前先別公開細節。請附上版本、作業系統、重現步驟與影響範圍，並移除金鑰、
登入資料、連結、QR Code 和終端機裡的機密內容。維護者會盡力回覆，無法保證處理時程。
詳見[安全性總覽](website/i18n/zh-TW/docusaurus-plugin-content-docs/current/security.md)。
