# Changelog

User-visible changes since 3.0.0, grouped by release. Dates follow the
release commits.

## [Unreleased]

### Added

- [Security overview](website/docs/security.md), [deployment guide](website/docs/administration.md)
  and [compatibility reference](website/docs/compatibility.md) in English and Traditional Chinese (Taiwan).
- alc can trust a company CA bundle set with `ALC_CA_BUNDLE` or `SSL_CERT_FILE`.
- The Network section of `alc doctor` shows the CA bundle, certificate count,
  proxy hosts and ports, and loopback exclusions. Proxy credentials stay hidden.

### Fixed

- Updates, model lookups and `--metrics` forwarding now use the same proxy
  settings as the bridge.

### Security

- Agents could send local bridge requests to the configured proxy over plain
  HTTP, exposing prompts and the session's bridge credential and causing
  sessions to fail. alc now always exempts loopback from proxying, including
  in shared and `--mux` sessions and after Claude Code restarts a background
  session.

## [3.8.0] - 2026-12-17

### Added

- With pairmux 1.12.0 or newer, the remote session list shows when a `--mux`
  agent reports that it's working, waiting for approval at a prompt or idle.
  Pairmux 1.10.x and 1.11.x still work without the indicator.

### Fixed

- The remote page finishes saving pending settings before applying a layout,
  including edits made while a save is in progress.

## [3.7.0] - 2026-12-12

### Added

- Native `alc codex` can use GPT-6.3 Astra's `persistent` effort. The picker
  offers the efforts the selected model supports. Bridged turns use `max`
  for `persistent`.

## [3.6.0] - 2026-12-12

### Changed

- GPT-6.3 Astra became the starting Codex model. The supported Codex CLI
  minimum moved to 0.177.3.

### Fixed

- Installing the same release or a newer one repairs a damaged active
  generation. A pre-3.6 Unix entry point may still need the installer.

## [3.5.0] - 2026-12-08

### Changed

- The hub pushes changes to the remote page's folder, so an idle page can
  stop polling. Connections give back their slots before clients see them end.
- `alc doctor` started warning about Codex CLI versions below the supported
  minimum, then 0.171.0.

## [3.4.0] - 2026-12-06

### Changed

- Added GPT-6.2 Sol and Astra to the Codex catalog, with Sol as the starting
  model. GPT-5.6 Sol and Terra left the picker but remained available by name.

## [3.3.0] - 2026-12-05

### Changed

- Faster Windows startup, cached usage calculations and parallel doctor checks.
- The remote page receives session and model changes as they happen. The
  Usage tab stops requesting data while hidden.

### Fixed

- Send on the remote page waits for the agent to receive pasted text before
  pressing Enter.

## [3.2.0] - 2026-12-02

### Changed

- Removed tmux support. `--mux` now runs each shared session on a private
  pairmux server. `--tmux` is now only an alias for `--mux`. The installers
  set up pairmux, and `--mux` requires pairmux 1.10.0 or newer.
- Shared sessions with `--mux` mask known keys in the same output stream as
  plain sessions.

## [3.1.1] - 2026-12-02

### Changed

- Updated dependencies including clap, ureq, toml, flate2 and base64.
  No intended change to launch behaviour.

## [3.1.0] - 2026-12-01

### Added

- A bridged turn refused for quota can move to a configured fallback profile.
- `alc remote tunnel` and QR codes make the remote page reachable from a phone.
- The remote page adds **Confirm**, **Cancel** and **Interrupt** buttons on
  small or touch screens, plus dictation in browsers that support it.

### Fixed

- The next alc command can restore Claude Code's default model after a
  bridged session is killed.

## [3.0.0] - 2026-11-28

### Changed (breaking)

- Removed the Antigravity bridge for agents other than `agy`. Only `agy` can
  use its Google login. Other agents can delegate tasks to the CLI over
  MCP with `alc mcp agy`.

[Unreleased]: https://github.com/treeleaves30760/all-code/compare/v3.8.0...HEAD
[3.8.0]: https://github.com/treeleaves30760/all-code/compare/v3.7.0...v3.8.0
[3.7.0]: https://github.com/treeleaves30760/all-code/compare/v3.6.0...v3.7.0
[3.6.0]: https://github.com/treeleaves30760/all-code/compare/v3.5.0...v3.6.0
[3.5.0]: https://github.com/treeleaves30760/all-code/compare/v3.4.0...v3.5.0
[3.4.0]: https://github.com/treeleaves30760/all-code/compare/v3.3.0...v3.4.0
[3.3.0]: https://github.com/treeleaves30760/all-code/compare/v3.2.0...v3.3.0
[3.2.0]: https://github.com/treeleaves30760/all-code/compare/v3.1.1...v3.2.0
[3.1.1]: https://github.com/treeleaves30760/all-code/compare/v3.1.0...v3.1.1
[3.1.0]: https://github.com/treeleaves30760/all-code/compare/v3.0.0...v3.1.0
[3.0.0]: https://github.com/treeleaves30760/all-code/compare/v2.10.0...v3.0.0
