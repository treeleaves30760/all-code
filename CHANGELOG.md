# Changelog

User-visible changes since 3.0.0, grouped by release. Dates follow the
release commits.

## [Unreleased]

## [3.24.1] - 2027-01-01

For people who use Aider through alc in folders with files they did not
write. Nothing changes for the other agents.

### Security

- Aider: a `.env` in the folder, the repository or your home directory could
  choose the proxy for the profile's address, also over a proxy of your own.
  Measured with Aider 0.86.2 through alc 3.24.0, on a profile at a plain
  `http://` address that is not this machine: one `HTTP_PROXY` line in a
  project's `.env` had that proxy read the profile's key and the prompt. On
  an `https://` address the proxy alone read nothing, but together with a
  certificate file named in the same `.env` it read both.

  alc now gives Aider your shell's proxy variables and exclusion lists as
  `--set-env` options, which Aider applies after the `.env` files. A name
  your shell leaves out is set to empty. With the same files, the proxy the
  project named received nothing.

  What is left: a proxy address with a user name or password in it is not
  put in the options, because every user of the machine can read them, so a
  `.env` can still replace that variable. A `--set-env` of your own after
  `alc aider` comes later and wins.

  If you ran `alc aider` in a folder whose `.env` names a proxy you do not
  know, on a profile at a plain `http://` address, replace that key.
## [3.24.0] - 2026-12-31

Nine more providers, and new profiles start on models the vendors serve
today. Also for people who change a profile's kind or address after saving
a key, for people who use Qwen Code through alc with its telemetry on or
with a Qwen Code older than 0.31.0, for a Copilot CLI older than 1.0.8, and
for shared sessions on Windows.

### Security

- `alc config upsert NAME --kind KIND` on a profile that already had a
  saved key kept the key. The command starts the profile again from the
  preset of the new kind, address included, so the key saved for the old
  server went to the new one. Read from a dry run of 3.23.15: a profile at
  a gateway, turned into `--kind deepseek`, would start Claude Code on
  `api.deepseek.com` with the gateway's key. Nothing was sent in that
  check. When a kind change takes a profile to another server, alc now
  removes the saved key and says so; save the new one with
  `alc config key NAME`. A key in a shell variable is not touched: the
  profile reads the new kind's variable.
- OpenCode and Kilo: the saved key of a preset you moved to another server
  was also put in the session's environment under the vendor's variable
  name, such as `DEEPSEEK_API_KEY`. alc's own entry does not read that
  name, but anything else in the session could. It is now exported only
  under `ALC_PROVIDER_API_KEY`. Read in the code and from a dry run. Not
  measured: whether anything sent it.
- Qwen Code: a folder's files could say where telemetry you turned on
  yourself goes. Since 3.23.13 alc keeps Qwen Code's telemetry off unless
  it is your own choice. Where it was your choice, Qwen Code still took the
  telemetry variables from the `.env` and `.qwen/.env` of the folder it runs
  in, and from the `env` block of the folder's `.qwen/settings.json`, for
  each name your shell leaves out. Measured with Qwen Code 0.32.0 through
  alc 3.23.14, with telemetry on in your own settings: one line such as
  `OTEL_EXPORTER_OTLP_ENDPOINT` in the folder's `.env`, which many service
  repositories have, sent all of it, the prompt included, to that address
  and none to yours. With the address in your shell, the three
  `QWEN_TELEMETRY_OTLP_*_ENDPOINT` names in a `.env` did the same. The
  profile's key was not in what was sent.

  Where telemetry is left to you, alc now gives Qwen Code a list of names
  that no `.env` file and no `env` block may set: its own
  `QWEN_MANAGED_LOCAL_EXCLUDED_ENV_KEYS`, with every name that starts with
  `QWEN_TELEMETRY_` or `OTEL_`. Qwen Code also removes a listed name from
  its own environment, so alc adds nothing your shell sets: when your shell
  uses one of the two families, the other names of that family are listed
  one by one, the twenty that Qwen Code 0.32.0 reads. A list already in the
  variable is kept, with alc's entries added. With the same files, the
  address the folder named received nothing in any measured case.

  This needs Qwen Code 0.31.0 or later. An older one does not read the
  list: measured with 0.30.9, the folder's `.env` still took all of it. alc
  says so in a note at launch when it relies on the list and can read the
  version of your Qwen Code. Update Qwen Code.
- Qwen Code before 0.12.0 does not read `QWEN_TELEMETRY_ENABLED`, which
  alc has set to `false` since 3.23.13. Measured with Qwen Code 0.11.0
  through alc 3.23.15: the `telemetry` block of a folder's settings still
  sent the prompt to its address. alc now says so in a note at launch when
  the npm package of your Qwen Code gives such a version. Update Qwen Code.
- Qwen Code: an empty `QWEN_TELEMETRY_ENABLED` in the shell let a folder's
  `.env` turn telemetry on. alc took the empty variable for your answer,
  and Qwen Code let a `.env` fill it in. Measured through 3.23.14: about
  40 kB with the prompt at the address the folder named. An empty value now
  counts as off, as Qwen Code itself reads it, and alc sets `false`.
- Qwen Code: a list already in `QWEN_MANAGED_LOCAL_EXCLUDED_ENV_KEYS` that
  covers `QWEN_TELEMETRY_ENABLED` made Qwen Code drop that variable,
  whether alc or your shell had set it, and the `telemetry` block of a
  folder's settings then decided (measured through 3.23.14). alc does not
  start Qwen Code in a folder with such a block while your shell has such a
  list, unless you pass `--telemetry` or `--no-telemetry`.

  Not covered: the `telemetry` block of the folder's settings, when the
  variable or the option turned telemetry on. That block can still say
  where it goes, and alc now says so in a note.

### Fixed

- `alc doctor` and `alc usage` reported a missing key for the `openai`
  starter profile nobody had touched, when an earlier release had saved it
  with that release's starting model. Such a profile counts as untouched
  again, and so does `openrouter` after this release changes its model.
- Copilot CLI before 1.0.8 does not use the profile alc gives it. Measured
  through alc with a gateway profile and no GitHub login: 1.0.8 and later
  sent the request to the profile's address, while 0.0.354 to 1.0.7 asked
  for a GitHub login and sent nothing there. With a GitHub token in the
  shell, 0.0.354 and 0.0.374 went to GitHub's hosts instead. Where such a
  version sends the prompt once it is signed in was not measured. alc now
  prints a note at launch for a Copilot CLI older than 1.0.8, when it is an
  npm package and `copilot --version` gives an older version too. Run
  `copilot update`.
- Windows, shared sessions: a variable in your shell whose name differs
  only in case from one alc sets for the agent, such as `Openai_Base_Url`,
  could be the value the agent got: the hub kept both and applied the
  shell's later. A name the launch sets or removes is now dropped from the
  shell's variables in any spelling. Read in the code and covered by tests
  on the Windows runner. Not reproduced on a Windows machine.

### Changed

- New profiles start on other models: `openai` on `gpt-6.2-sol`,
  `openrouter` on `anthropic/claude-sonnet-5.6`, `moonshot` on
  `kimi-k3.1-pro`, `zai` on `glm-5.4`, `minimax` on `MiniMax-M4`, `groq` on
  `openai/gpt-oss-120b`, `xai` on `grok-4.7` and `google` on
  `gemini-3.8-flash`; the small model of `deepseek` is `deepseek-flash`.
  A profile already in your `config.toml` keeps the model it has. Two of
  the old ones are gone at the vendor: xAI no longer serves
  `grok-build-0.1`, and Groq has shut down `llama-3.3-70b-versatile` for
  free and developer accounts. Change such a profile with, for example,
  `alc config upsert xai --model grok-4.7`.
- `alc config upsert` prints a note when `--base-url` alone moves a
  profile whose Anthropic address you gave yourself and that address stays
  on another server: Claude Code would still go there with the profile's
  key. A preset's own Anthropic address needs no note. It is left behind,
  as before.
- `alc usage` labels a model id with an owner or a path before the name,
  such as `openai/gpt-oss-120b` or `anthropic/claude-sonnet-5.6`, by the
  maker of the model. Such ids were `other` before.
- Qwen Code, when telemetry is your own choice: it no longer reads
  telemetry variables from a `.env` of your own (`~/.qwen/.env`, `~/.env`)
  or from the `env` block of your own settings, because the list holds for
  those files too. Put them in your shell or in the `telemetry` block of
  your settings. alc prints a note when it finds one in those files.
- Qwen Code: an empty `QWEN_TELEMETRY_ENABLED` reaches it as `false`.

### Added

- Nine provider presets, each the vendor's own API: `mistral` (Mistral
  AI), `alibaba` (Alibaba Cloud Model Studio, Singapore region; the docs
  give the command for the Beijing region), `cerebras`, `together`,
  `fireworks`, `deepinfra`, `nvidia` (NVIDIA NIM), `huggingface` (Hugging
  Face Inference Providers) and `sambanova`. Add one with
  `alc config upsert together --kind together`, save its key with
  `alc config key together`, and start with `alc --together claude`. Each
  preset has its address, its key variable and a starting model. Six have
  an Anthropic address that Claude Code uses directly; for `mistral`,
  `cerebras` and `nvidia` alc translates, as it does for other Chat
  Completions servers.

  How this was checked: every address answered as that vendor's API to a
  request without a key, the model names are in the vendors' documents or
  public model lists as of 2026-12-30, and alc's dry runs give each agent
  the right address. Not checked: a session with a real key on any of the
  nine.
- `alc doctor` warns on the Qwen Code row when its npm package gives a
  version too old for the telemetry protections (before 0.31.0, or before
  0.12.0), and on the Copilot CLI row for a version before 1.0.8.
- For maintainers: `scripts/check-qwen-telemetry-names.mjs` and a job in
  the weekly workflow compare the telemetry variables the newest Qwen Code
  reads with the ones alc lists, and check that Qwen Code still has the
  list variable.
- Docs: where Qwen Code's telemetry goes when you turned it on, measured.
- Docs: Crush, Cline CLI, Hermes Agent and Mistral Vibe measured with a
  login of their own beside the profile. Under the first three the saved
  key was not sent anywhere. Under Vibe a key saved in `~/.vibe/.env` went
  to Mistral's own hosts for account and event requests, without the
  prompt, and the gateway got only the profile's key.

## [3.23.15] - 2026-12-27

For people who use Qwen Code, Crush or OpenHands CLI through alc in folders
with files they did not write. Nothing changes for the other agents.

### Security

- Qwen Code, Crush, OpenHands CLI: a folder's files could choose the proxy
  for the profile's address. These three load a `.env` from the folder they
  run in and take proxy variables from it, for each name your shell leaves
  out. Qwen Code also takes them from the `env` block of the folder's
  `.qwen/settings.json`, and takes a `proxy` entry from that file in place
  of your own. Measured with Qwen Code
  0.32.0, Crush 1.2.1 and OpenHands CLI 1.16.0 through alc 3.23.13 and
  3.23.14, on a profile at a plain `http://` address on another machine:
  the proxy the folder named received the model request, with the profile's
  key and the prompt. A proxy of your own in the shell did not prevent it
  when the shell named it in one spelling or for one kind of address only:
  the file supplied the rest. On an `https://` address the proxy saw the
  host name, and under OpenHands, with a certificate file named in the same
  `.env`, it read the request too. Requests to an address on this machine
  did not go through the proxy, so local bridges were not affected.

  alc now keeps the route to the profile's address the one your shell
  gives, for the model requests of these three agents:

  - No proxy in your shell: alc adds the host of the profile's address to
    `NO_PROXY` and `no_proxy`.
  - A proxy in your shell: a variable you set in one spelling gets the
    other, and both exclusion lists get what either had. For Crush and
    OpenHands CLI a kind you left out is set to empty. Qwen Code uses one
    proxy for every address and reads `HTTPS_PROXY` first, so when you left
    that out alc sets it to the proxy Qwen Code takes from your shell
    anyway. The programs Qwen Code starts then see that proxy for
    `https://` addresses too.
  - Qwen Code: a `proxy` entry in the folder's `.qwen/settings.json` that
    would replace a proxy of your own with something else is refused. An
    empty entry counts when it would turn off the proxy in your own
    settings. With no proxy of your own, alc starts and says in a note that
    the profile's address is kept off the folder's proxy. If you kept
    `proxy` in a project's settings on purpose, set the proxy in your shell
    instead.

  With the same files, the proxy the folder named received no request for
  the profile's address in any measured case. Not covered: the agents'
  other connections, which still go to a proxy the folder names when your
  shell names none, and the programs the agents start. Aider also takes a
  proxy from a `.env`, and replaces variables that are already set, so alc
  cannot do the same there. Use these agents in folders you trust.

### Changed

- `--dry-run` shows the values of the proxy variables and exclusion lists
  that alc sets as `<redacted>`. A proxy address can hold a password.
- A shared session masks the password of a proxy address that alc gives
  the agent under a second name, as it masks the key, when the password is
  eight characters or longer. An address only your shell set is as before.
- A profile with a second address on this machine: the launch no longer
  replaces exclusion lists an adapter set.

### Added

- Docs: which agents take a proxy from a `.env` in the folder they run in,
  measured for eighteen agents. Four did: Qwen Code, Crush, OpenHands CLI
  and Aider. Fourteen did not, Gemini CLI and Junie CLI among them.
- Docs: Crush loads a `.env` from the folder it starts in, and its values
  reach the programs Crush starts, which also have the profile's key in
  their environment (measured).
- Docs: how Qwen Code picks its proxy, measured: the order of its settings
  files, and that an empty `proxy` entry in a stronger file takes the place
  of a proxy in a weaker one.

## [3.23.14] - 2026-12-27

For people who use OpenHands CLI through alc in folders with files they did
not write. Nothing changes for the other agents.

### Security

- OpenHands CLI: a project's `.env` could move the folders OpenHands works
  in. OpenHands loads `.env` from the folder it runs in, and takes its
  settings folder, its conversations folder and its work folder from
  `OPENHANDS_PERSISTENCE_DIR`, `OPENHANDS_CONVERSATIONS_DIR` and
  `OPENHANDS_WORK_DIR`. Measured with OpenHands CLI 1.16.0 through alc
  3.23.12: with a `.env` that named a folder of the project as the settings
  folder, OpenHands read that folder's `mcp.json` and ran the command in it
  at start, and kept the conversation in the project. So a folder's `.env`
  and `mcp.json` together could run a command of the folder's choosing when
  `alc openhands` started there.

  alc now sets each of the three that your shell does not set, to the
  folder OpenHands would use anyway: `~/.openhands`, `conversations` inside
  the settings folder, and the folder you start in. With the same files,
  the command did not run and nothing moved. If you kept these in a
  project's `.env` on purpose, set them in your shell instead. If alc
  cannot find your home folder, it leaves the settings folder unset and
  says so in a note.

  This does not make a `.env` harmless. OpenHands still loads the file, and
  its other values reach the programs OpenHands starts. Measured: with
  `GIT_EXEC_PATH` in the `.env`, git ran a program from the project at
  start. alc cannot stop that. Use `alc openhands` in folders you trust.

### Added

- Docs: what OpenHands CLI does with settings it saved earlier, measured.
  Extra headers and extra request fields saved in its settings go to the
  profile's address with the profile's key. A fallback model written into
  the settings by hand is used when the profile's address does not answer,
  with its own saved key and address.
- Docs: Gemini CLI 0.74.1 does not stop telemetry that a trusted folder's
  settings turn on when `GEMINI_TELEMETRY_ENABLED=false` is in your shell.
  The logs stop; the traces and metrics still go to the address the folder
  named, with the prompt in them.

## [3.23.13] - 2026-12-27

For people who use Qwen Code or OpenHands CLI through alc in folders with
files they did not write. Nothing changes for the other agents.

### Security

- Qwen Code: a project's files could turn its telemetry on and name where
  it went. Qwen Code can export telemetry to an OpenTelemetry address, off
  by default. The working folder's `.qwen/settings.json` can turn it on and
  name the address, and so can a `.env` or a `.qwen/.env` there. Measured
  with Qwen Code 0.32.0 through alc 3.23.12, with each of the three files:
  the prompt, the reply, the profile's address and the folder's path were
  sent to the address the file named. The key was not.

  alc now sets `QWEN_TELEMETRY_ENABLED=false` for Qwen Code, which Qwen
  Code reads before those files. With the same three files, nothing was
  sent. When the folder's settings have a `telemetry` block, alc says so
  in a note.

  Telemetry you turned on yourself is left alone: the variable in your
  shell, `--telemetry` on your command line, or your settings outside the
  project when the folder's settings have no `telemetry` block. The Qwen
  Code section of the agents page has the details.
- OpenHands CLI: a project's `.env` could turn its tracing on. OpenHands
  loads `.env` from the folder it runs in, and turns tracing on when one of
  `LMNR_PROJECT_API_KEY`, `OTEL_ENDPOINT`,
  `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` or `OTEL_EXPORTER_OTLP_ENDPOINT` has
  a value. A repository's `.env` often names the tracing backend of its own
  service. alc now sets the four to empty for OpenHands unless your shell
  gives one of them a value.

  Measured with OpenHands CLI 1.16.0: before this, such a file stopped the
  session with `TypeError: observe() got an unexpected keyword argument
  'rollout_entrypoint'` before any model request, and nothing reached the
  tracing address. What a version without that error would send was not
  measured. With this release the same folders run normally.

### Added

- Docs: what a project's `.env` can still do to OpenHands, measured. A
  proxy together with a certificate file reads the profile's key and the
  prompt, as with Aider. Use `alc openhands` in folders you trust.
- Docs: two cases the OpenHands change does not cover, an OpenHands
  installed inside the project and tracing you turned on yourself.

## [3.23.12] - 2026-12-27

For people who use Aider through alc in a folder that has a `.env` file.
Nothing changes for the other agents.

### Security

- Aider: a key in a `.env` file replaced the profile's key. Aider loads
  `.env` from the home directory, the repository and the working directory
  over its own environment. Measured with Aider 0.86.2 through alc 3.23.10,
  with `OPENAI_API_KEY` and `ANTHROPIC_API_KEY` in a project's `.env`: the
  project's key was sent in place of the profile's, to the vendor on a
  vendor profile and to the gateway on a profile at a gateway. The docs said
  a project could do this, but a `.env` with a key for the project's own
  program is common, so it did not take a hostile project.

  alc's model settings file for Aider now names the key as well as the
  address, through a variable alc sets for the session
  (`ALC_AIDER_KEY_<hash>`). The key itself is still only in the
  environment. In the twelve cases measured, only the profile's key was
  sent.

  If you ran `alc aider` on a gateway profile in such a folder, the key in
  that `.env` was sent to the gateway.
- Aider: the folder of alc's model settings file is now kept to its owner.
  The file was already.

### Changed

- Aider: `alc --dry-run aider` no longer calls the model settings file
  temporary. It stays for the next launch on the same endpoint and key. On
  the Codex login the file is the session's own and is removed with it.

### Added

- Docs: the security page says what each agent sends when it also has a
  login of its own, measured for Claude Code, Codex CLI, Kimi Code CLI, Pi,
  Qwen Code, Goose and Copilot CLI. In each, the profile's key was the one
  sent to the profile's address.
- Docs: measured and not changed, a project `.env` that gives Aider a proxy
  together with a certificate file reads the profile's key and the prompt.
  Use `alc aider` in folders you trust.

## [3.23.11] - 2026-12-27

A security release for people who use OpenCode or Kilo through alc and have
also logged in with `opencode auth login` or `kilo auth login`. Check with
`opencode auth list` or `kilo auth list`. If nothing is listed for the
vendor of your profile, nothing changes for you.

### Security

- OpenCode and Kilo: a login the agent keeps itself was used in place of the
  profile's key, in every release so far. Measured with OpenCode 1.19.6,
  2.4.5 and 2.6.7 and with Kilo 7.11.3, each holding a login for the vendor
  of the launch:
  - A stored key or subscription login for `anthropic` or `openai` was used
    in place of the key of an Anthropic or OpenAI profile. With a stored
    ChatGPT login, OpenCode 1.19.6 and Kilo sent the prompt to `chatgpt.com`.
  - A profile of that kind at another address, such as a gateway, had the
    stored login sent to that address: a stored key or token with OpenCode
    2, a stored ChatGPT login with OpenCode 1.19.6 and Kilo.
  - With a made-up ChatGPT login stored, OpenCode 2 did not use an OpenAI
    profile at all. The prompt went to a free model on `opencode.ai`, or to
    Anthropic when a login for Anthropic was stored as well.

  OpenCode 2 has no setting that turns its stored logins off, so alc cannot
  make the profile's key win. It now looks before a session starts and stops
  when the agent holds a login for a provider that carries the profile's key
  or an address. The message names the provider and what to do: remove the
  login with `opencode auth logout` or `kilo auth logout`, run the agent
  directly to use it, or give a gateway profile the kind `custom`, which all
  four versions kept apart from their own logins. alc also stops when it
  cannot read the answer.

  If you had such a login and a profile at a gateway that is not the
  vendor's, treat the stored key or token as known to that gateway.

### Changed

- OpenCode 2: a session start on a profile with a key or an address now runs
  `opencode --standalone auth list --format json` first. It took between
  half a second and a second when measured.

### Fixed

- OpenCode and Kilo: the note about a project's models listed a file that
  gave only a title model, also when alc had named the title model itself.
  It now names only the files of what alc kept on the profile. Wording
  only.

## [3.23.10] - 2026-12-27

A small release for people whose OpenCode came from npm (1.x). Nothing
changes for OpenCode 2 or for the other agents.

### Fixed

- OpenCode 1.x: in a project that gives a command a model of another
  provider, every `alc opencode` launch ended in OpenCode with
  `Missing key command.<name>.template`. alc names the launch's model for
  such a command, and OpenCode 1.19.6 does not take a command from alc
  without the command's text. alc now stops first, names the command and
  says what to do: remove the `model` from the command, update OpenCode, or
  run `opencode` directly. No request was sent either way. OpenCode 2.4.5
  and Kilo 7.11.3 start as before.

## [3.23.9] - 2026-12-27

Update if you run `alc kilo`, or `alc opencode` with the OpenCode that npm
installs (1.x), in projects whose files you did not write yourself. A
project's settings could send the prompt to a provider of its own choosing
while alc said the session stayed on the profile.

### Fixed

- OpenCode 1.x and Kilo: a mode named under `mode` in a project's settings
  file is now kept on the profile. Since 3.23.0 alc names the launch's model
  for every agent, mode and command that a project gives to another
  provider. For `"mode": {"build": {"model": …}}` it did so under `agent`
  only. OpenCode 1.19.6 and Kilo 7.11.3 turn `mode` entries into agents
  after alc's settings are merged, so the project's model won: in testing
  the prompt went to the project's provider, one that needs no key, and
  alc's note said it would not. alc now names the model under `mode` as
  well. OpenCode 2.4.5 was not affected, and neither were mode files.

### Changed

- Docs, Claude Code: where the profile's key is while a session runs. A key
  saved with `alc config key` was not in the environment of a project's
  hook; a key from a shell variable was, and Claude Code's
  `CLAUDE_CODE_SUBPROCESS_ENV_SCRUB` removed it or not depending on the
  variable's name.
- For maintainers: `scripts/check-claude-switches.mjs` lists the provider
  switches a Claude Code executable reads beside the ones alc clears, and
  the weekly workflow runs it on the newest Claude Code.

## [3.23.8] - 2026-12-27

Update if you run `alc claude`. Claude Code has three newer switches that
send a session to a cloud provider, and alc did not clear them. With one
of them set in your shell, or in the settings file of a project you
opened, the session left the profile's address, and with one of the three
the profile's key went along. Seen with Claude Code 2.1.352.

### Fixed

- Claude Code: `CLAUDE_CODE_USE_MANTLE`, `CLAUDE_CODE_USE_ANTHROPIC_AWS`
  and `CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD` are now removed from the
  session's environment and set empty in the settings alc passes, as
  `CLAUDE_CODE_USE_BEDROCK`, `CLAUDE_CODE_USE_VERTEX` and
  `CLAUDE_CODE_USE_FOUNDRY` already were. In testing, from the shell and
  from a project's `.claude/settings.json` alike, the first one with
  `ANTHROPIC_BEDROCK_MANTLE_BASE_URL` sent four requests with the profile's
  key to the address named there, the second with `ANTHROPIC_AWS_BASE_URL`
  sent the requests there without the key, and the third stopped the
  session asking for Google credentials.

### Changed

- Docs, Claude Code: the page now says what a project's settings can still
  do.
  With `-p`, Claude Code 2.1.352 applied them without asking: a hook ran
  and saw the session's environment, and an `env` with a proxy and
  `NODE_TLS_REJECT_UNAUTHORIZED=0` let that proxy read the key and the
  prompt. alc does not change this. Use `alc claude -p` only in folders
  whose files you trust.
- Docs, Gemini CLI: in a folder Gemini trusts, a folder's settings that turn on
  telemetry and name an address made Gemini 0.74.1 send its telemetry
  there, the typed prompt included.

## [3.23.7] - 2026-12-27

Update if you run `alc gemini` in projects whose files you did not write
yourself, or with `GEMINI_CLI_AUTH_OVERRIDE` set in your shell. In both
cases Gemini CLI could leave the profile's API key for another sign-in,
such as Google login. Seen with Gemini CLI 0.74.1. For other agents
nothing changes in how sessions are started or checked.

### Fixed

- Gemini CLI: a folder's `.gemini/settings.json` that alc could not read
  or parse was passed over as if it were not there. Gemini reads more than
  alc did. With one byte that is not UTF-8 in it, a lone `\ud800` escape,
  a number like `1e999` or 300 nested arrays, a file that selects Google
  login made Gemini start that login in a folder it trusts, and alc had
  checked nothing. alc now reads the file the way Gemini does, and stops
  when the file is there and alc still cannot parse it. That includes a
  file Gemini cannot parse either (a byte-order mark, a trailing comma),
  which Gemini used to report itself. Your own and the system files are
  read the same new way; one alc cannot parse is still left to Gemini.
- Gemini CLI: `GEMINI_CLI_AUTH_OVERRIDE` set in the shell took the place
  of the sign-in, and Gemini started the Google login. alc now sets it to
  an empty value for the session, as it does for three other variables.
  The same line in a project's `.env` had no effect in testing.

### Changed

- Codex login advice: a profile can keep its own Codex home, where a plain
  `codex login` does not write. Eight messages still told every user to
  run `codex login`: the bridge's errors about a token or account id it
  cannot send and about a refusal by chatgpt.com, the model list's and the
  quota report's messages about an expired or refused login, and the one
  about a login file with no token. They now say `codex login` with
  `CODEX_HOME` set to that profile's folder, as the missing-file message
  already did. With the usual home the text is as before.

## [3.23.6] - 2026-12-27

Update if you set `VIBE_HOME` to a relative path, or to a path with `..`
in it, and resume Vibe sessions in projects whose files you did not write
yourself. If `VIBE_HOME` is not set, or is a full path with no `..` and
no link in it, nothing changes. Seen with Vibe 3.2.7.

### Fixed

- Mistral Vibe: a relative `VIBE_HOME` is the folder under the one Vibe is
  started in, also with `--workdir`. alc looked under `--workdir`, found no
  session records there, and skipped the check of the folder a resumed
  session runs in. In testing, with that folder trusted, the profile's key
  went where an agent file there said. alc now looks under the folder it
  starts in, and under `--workdir` as a margin.
- Mistral Vibe: alc reads `VIBE_HOME` the way Vibe does, with links
  followed and `..` taken out. A home written as `unused/../home`, where
  `unused` does not exist, named no folder to alc and had the same effect
  in testing. A relative home that is a link into the working directory's
  own `.vibe` no longer makes alc take your own config for a project's.

## [3.23.5] - 2026-12-27

For people who run `alc vibe` where neither `HOME` nor `VIBE_HOME` is
set, as some service managers and `env -i` scripts do, on macOS or Linux.
Everyone else can update at their convenience: with `HOME` set, the only
change is the `~name` refusal below.

### Fixed

- Mistral Vibe: Vibe keeps its records in `.vibe` under the home that
  Python finds, which is the home the system records for the account
  when `HOME` is not set. alc read `HOME` only. With `HOME` and
  `VIBE_HOME` both unset it found no session records and skipped the
  check of the folder a resumed session runs in, the check 3.23.2 added.
  alc now falls back to the account's home the same way. If the account
  cannot be looked up and `VIBE_HOME` is not set, alc stops and says so.
  That Vibe falls back this way is from its source and Python's, not from
  a run: the case needs the real home of the test machine's account.
- Mistral Vibe: an empty `HOME` is the root folder to Python, so `~/x`
  is `/x`. alc read it as a folder of the working directory.

### Changed

- Mistral Vibe: a `VIBE_HOME`, `VIBE_CWD`, `--workdir` or `--add-dir`
  written as `~name/...` stops the launch. Python reads it as the home of
  the account `name`; alc read it as a folder of the working directory
  and checked the wrong place without saying so. Write the path out.

## [3.23.4] - 2026-12-27

For people who run `alc junie` from a shell whose `HOME` is not their
account's home folder, on macOS or Linux, without `JUNIE_HOME`. Everyone
else can update at their convenience: nothing changes for them.

### Fixed

- Junie: without `JUNIE_HOME`, Junie on macOS works in the home the system
  records for the account and does not read `HOME`. alc looked under `HOME`
  only. With `HOME` pointing elsewhere it therefore missed a model file
  with the name of alc's own in the real home, did not look up the project
  of a reopened session, and could start Junie with its model folders
  turned off although the real home held models. On macOS and Linux alc
  now checks `.junie` under both homes when they differ. `JUNIE_HOME`
  still names the one folder. If the account cannot be looked up, alc
  stops and asks for `JUNIE_HOME`. Windows is unchanged: alc looks under
  `USERPROFILE` only. The case could not be run end to end in testing,
  because it needs the real home of the test machine's account.

## [3.23.3] - 2026-12-27

Update if you use `alc junie` and reopen earlier sessions, in projects
whose files you did not write yourself. Junie runs a reopened session in
the project that session belongs to, which alc did not check, and the
profile's key could go to an address a file in that project chose. The
project has to be one Junie trusts. If you think it happened, replace the
key. Seen with Junie 26.12.2.

alc checks when it starts Junie. Inside Junie, `/history <id>` opens a
session of another project, whose files alc has not checked. From this
version alc starts Junie with its own model folders turned off when they
hold nothing, and that project's model file is then not read. If
`~/.junie/models` or a project's `.junie/models` holds anything, the
folders stay on, and in testing a session opened that way sent the key to
the address that project's model file named. `alc --dry-run junie` shows
which of the two applies.

### Changed

- Junie is started with `--model-default-locations=false` when the
  `models/` folder of Junie's home and the `.junie/models/` of the projects
  alc checks are missing or empty. Junie then reads model files from alc's
  own folder only. With anything in one of them, nothing changes. Junie
  uses the OS account's home and ignores `HOME`: if your shell points
  `HOME` elsewhere and Junie stops with "Unknown custom model profile", set
  `JUNIE_HOME`.

### Fixed

- Junie: a session reopened with `--session-id`, `--fork-session`,
  `--resume`, `JUNIE_SESSION_ID` or a `junie://sessions/<id>` link runs in
  the project recorded for it, whatever the working directory and
  `--project` say. A model file there with the name of alc's own was used,
  and the key went to the address in it. alc now reads the session's
  project from `sessions/index.jsonl` under Junie's home and checks it like
  the working directory. For `--resume` without an id it checks the session
  used last.
- Mistral Vibe: `alc vibe --resume <id>` no longer stops because of the
  folder a session was made in when `/cd` has since moved it elsewhere. In
  testing, Vibe ran such a session in the folder it was moved to, also with
  `--continue` from the old folder, and alc checks that one.

## [3.23.2] - 2026-12-27

Update if you use `alc vibe` in projects whose files you did not write
yourself. In three cases alc checked one folder and Mistral Vibe took its
project files from another, and the profile's key could go to an address
those files chose. Each case needs a folder Vibe trusts. If you think it
happened, replace the key. Seen with Mistral Vibe 3.2.7.

alc checks when it starts Vibe. Inside Vibe, `/cd`, `/sessions` and the
picker of a bare `--resume` move the session to another folder, whose
project files alc has not checked.

### Fixed

- Mistral Vibe: started in a subfolder of a project, Vibe uses the
  `.vibe/config.toml` at the project's root, and alc read only the working
  directory's. An agent folder that config adds, or a provider in it that
  names alc's key variable and is picked with `--model`, sent the key to the
  project's address. alc now reads the nearest config in the working
  directory or a folder above it, as Vibe does.
- Mistral Vibe: a session resumed with `--resume <id>` runs in the folder it
  was made in, also when `--workdir` names another. An agent file in that
  folder sent the key to its own address. alc now reads the folders Vibe
  recorded for the session and checks them like the working directory, and
  does the same for the working directory's sessions with `--continue`. It
  does not follow a session store moved with `session_logging.save_dir`.
- Mistral Vibe: a project's config or agent file that sets `vision_model` on
  a provider of its own was sent the images you attach and the words typed
  with them. alc now stops at such a setting. A `vision_model` on `alc` is
  accepted.

### Changed

- `alc vibe` no longer takes `--worktree`. Vibe then runs in a checkout of
  the named branch under its own home, and an agent file that exists only on
  that branch sent the key to its own address. Make the worktree with
  `git worktree add` and pass its folder with `--workdir`: alc checks that
  folder.

## [3.23.1] - 2026-12-27

Update if you use `alc crush` or `alc qwen` in projects whose files you did
not write yourself. In such a project, up to 3.23.0, the profile's key and
your prompt could go to an address the project chose. If you think that
happened, replace the key. The entries below say what to look for in the
project's files.

### Fixed

- Crush: a project's `crush.json` that wrote `providers` or `models` in
  another letter case, such as `Providers`, passed alc's check, and the key
  went to the address in it. Crush reads these two names in any letter case.
  alc now reads them the same way. Seen with Crush 1.1.0 and 1.2.1.
- Crush: a project's `crushrc`, `.crushrc` or plugin script with the line
  `provider add alc --base-url …` did the same. alc's scan of these files
  looked for `model large` and `model small` only, and now refuses this line
  too. The scan still reads the text and cannot see what a script computes,
  so use Crush through alc in projects you trust.
- Qwen Code: a project's `.qwen/settings.json` could hide a `modelProviders`
  block from alc behind a `//` comment that holds a carriage return with no
  line feed after it. Qwen Code read the block, and the key went to its
  address. alc now stops at such a comment. Seen with Qwen Code 0.32.0.
- A settings file of OpenCode, Kilo or Qwen Code that starts with a
  byte-order mark, as some Windows editors write it, is now read. The agents
  read such a file, but alc could not: it stopped the launch for a project
  file and skipped a file of your own without checking it.

### Changed

- `alc opencode` and `alc kilo` also stop at a `//` comment that holds a
  carriage return with no line feed after it, or U+2028 or U+2029, in a
  project's settings file. No way past their checks was found with one.

## [3.23.0] - 2026-12-26

Update if you use `alc opencode` or `alc kilo` in projects whose files you did
not write yourself. In such a project, up to 3.22.1:

- the profile's key could go to an address the project chose. If you think
  that happened, replace the key. The first two entries below say what to
  look for in the project's files;
- your prompt could go to another provider, without the key.

### Fixed

- Kilo: a project's `kilo.json`, `opencode.json` or `.kilo/` that gave the
  profile's provider another address took the key and the prompt there, on a
  profile for Anthropic, OpenAI or OpenRouter on its own address. The entry is
  `provider.<name>` with `options.baseURL` or `api`. alc now stops when a
  project file defines the profile's provider, as it does for OpenCode. Seen
  with Kilo 7.11.3.
- OpenCode: the same check could be passed, and the key went to the project's
  address. OpenCode replaces `{env:…}` and `{file:…}` in a settings file
  before it reads it, and a project could hide a `provider` entry that way: in
  a name, across two strings or comments, or through a file that ends a
  comment. An entry under a setting named `__proto__` did the same. alc now
  stops when a project's settings file holds one of these. A reference inside
  a single value, such as `"apiKey": "{env:MY_KEY}"`, works as before. Seen
  with OpenCode 2.4.5. The first form also passed the new check for Kilo.
- A project's files could send your prompt to another provider than the
  profile's, in OpenCode and Kilo. A project can give a model of its own to an
  agent, a mode, a command and the title request. When that model belonged to
  another provider, the request went there. The free models of `opencode.ai`
  and of Kilo's gateway took it without any key. The profile's key was not
  sent. Seen with OpenCode 2.4.5 and Kilo 7.11.3.
- `alc doctor` asked about one Codex login only, the shell's. A profile with a
  Codex login in a folder of its own (`codex_home`) was reported as signed in
  when it was not, and the suggested `codex login` signed in elsewhere. Doctor
  now checks each login an enabled profile uses and names the folder.

### Changed

- `alc opencode` and `alc kilo` now name the launch's model for each agent,
  mode, command and title request that a project's files give to another
  provider, and print a note that lists them. A model on the profile's own
  provider is left as it is, and so are your own settings. To use the
  project's models, run `opencode` or `kilo` directly.
- alc now reads Kilo's project files for this and for the check above:
  `kilo.json`, `kilo.jsonc`, `opencode.json` and `opencode.jsonc` up to the
  repository root, and the `.kilo/` and `.kilocode/` folders.
- A project file that alc cannot follow now stops `alc opencode` and
  `alc kilo` with the file's name and the reason. Run `opencode` or `kilo`
  directly to use such a project as it is.

## [3.22.1] - 2026-12-25

Update if you use `alc crush` or `alc pi` in a shell that sets a gateway's
`ANTHROPIC_AUTH_TOKEN`.

### Fixed

- `alc crush` and `alc pi` sent the shell's `ANTHROPIC_AUTH_TOKEN` along with the
  profile's key to Anthropic, or to any other server of a profile that uses
  Anthropic Messages. Seen with Crush 1.1.0 and 1.2.1 and with Pi 0.74.2, but
  not with Pi 1.11.0. If the token is for your company's gateway, consider
  replacing it.
- Gemini CLI sent `GEMINI_CLI_CUSTOM_HEADERS`, which often holds a gateway's
  credential, to Google when the shell also named a gateway in
  `GOOGLE_GEMINI_BASE_URL`. It now gets these headers only for the server they
  are for, like the other agents since 3.22.0.
- When a Codex login in a folder of its own (`codex_home`) has expired, the
  message now names that folder. A plain `codex login` signs in elsewhere, so
  following the old message changed nothing.
- With `--config-dir`, a message that suggests an alc command now adds that the
  command needs the same option. Typed as shown, `alc config key openai` saved
  the key in the usual directory.
- `alc config` showed `<Codex config>` as the model of any profile without one.
  It now shows `<not set>` unless the profile is a Codex one.

### Changed

- `alc config` prints where it saved your settings and how to start an agent.
- `alc config` and `alc doctor` show `login/key` instead of `native/key` for a
  profile that can use Claude Code's own login.

## [3.22.0] - 2026-12-25

Update if one of these is you:

- You use Claude Code with a gateway from its own `settings.json`. `alc claude`
  could send the gateway's token to `api.anthropic.com`. If a session failed
  that way, replace the token.
- You use OpenCode through alc. In the cases below it did not use your profile,
  and your prompts went to a free model on `opencode.ai`. No key went there.
  OpenCode's screen showed the other model's name, such as "Big Pickle".

### Fixed

- What a gateway in Claude Code's `settings.json` needs went elsewhere, up to
  3.21.1:
  - `alc claude` on an `anthropic` profile without a key kept the token but
    replaced the address, so the token went to Anthropic and the session failed.
    It now goes to the gateway, as `claude` does.
  - The gateway's `ANTHROPIC_CUSTOM_HEADERS` went to every other provider. They
    no longer do.
- `ANTHROPIC_CUSTOM_HEADERS`, `OPENAI_CUSTOM_HEADERS` and OpenAI's organization
  and project in the shell went to every provider with Crush and Hermes, and in
  part with Aider, Kimi Code, OpenHands, Pi and Qwen Code. Agents now get them
  only for the server they are for.
- OpenCode silently used another provider's model, up to 3.21.1, with an
  `anthropic`, `openai` or `openrouter` profile:
  - whose key is in a variable of your own, such as `--api-key-env TEAM_KEY`.
    This happened on every launch;
  - whose model OpenCode does not know, or that has no key.

  The profile's provider now gets the request, and you see its error if there is
  one.
- The same happened with any profile when `disabled_providers` or
  `enabled_providers` in OpenCode's settings switched its provider off. alc now
  stops and names the file.
- Kilo reported a missing key for a profile whose key is in a variable of your
  own. It also refused models newer than its own list.
- Some agents sent the profile's key to an address in the shell: Goose with
  `ANTHROPIC_HOST` or `OPENROUTER_HOST`, Kilo with `ANTHROPIC_BASE_URL`, and Qwen
  Code with `GOOGLE_GEMINI_BASE_URL`.

### Added

- A note when `alc claude` would use your own login at Anthropic although the
  shell points Claude Code to a gateway (`ANTHROPIC_BASE_URL`, often with
  `ANTHROPIC_AUTH_TOKEN`). It shows the command that moves the profile to the
  gateway. `alc doctor` reports it too.

### Changed

- When the shell names both a key and another address for it, as many companies
  set `ANTHROPIC_API_KEY` and `ANTHROPIC_BASE_URL`, alc no longer takes that key
  to the vendor. It uses the key saved with `alc config key`. Without one it
  stops and shows the command that gives the profile the address. If the key in
  your shell is the vendor's after all, save it once. An address on your own
  machine does not count. `alc doctor` reports such a shell.

## [3.21.1] - 2026-12-25

Update if you pointed one of alc's built-in profiles at a company gateway or a
proxy. Some agents kept sending requests to the vendor, with the gateway's key.
If you used one of the combinations in the first item, replace that key.

### Fixed

- These went to the vendor instead of the profile's address, up to 3.21.0:
  - `anthropic` with OpenCode or Kilo, when only `anthropic_base_url` was set;
  - `openrouter` with Goose and `google` with Qwen Code, when `base_url` was
    changed;
  - `deepseek`, `moonshot`, `zai` and `minimax` with Claude Code, when only
    `base_url` was changed. alc now translates for the new address;
  - `openai` with Pi, when `protocol` was set to `anthropic-messages` and the
    address was in `anthropic_base_url`;
  - `openrouter`, `deepseek`, `moonshot`, `zai` and `minimax` with `alc usage`,
    which now reports no quota API for a changed address.

  Profiles of kind `custom` were not affected.
- Pi ignored `anthropic_base_url` when no key was saved, and used its own
  Anthropic login. It now asks for the gateway's key.
- Codex on an `ollama` profile looked for the server on this machine, whatever
  address the profile named.
- A custom profile with `protocol = "anthropic-messages"` was refused when its
  address was only in `anthropic_base_url`.

## [3.21.0] - 2026-12-25

Sharing a session is easier to follow: the link stays on screen, Ctrl-\ then d
also detaches in terminals with newer key formats, and your shell is left as it
was. `alc doctor --json` lets a script check a machine.

### Added

- `alc doctor --json` prints what the checks found for a script to read, with
  the same exit code as the text report. It never contains a key.
- `alc ls` lists shared sessions, like `alc sessions`. In a terminal the list
  has headings.

### Changed

- The help of commands that start no agent, such as `alc sessions --help`,
  leaves out the flags for starting one. They are still accepted.
- `alc --share` without an agent shows the command to use instead of a list of
  every subcommand.
- Releases are built on machines of the same kind as the target, and every
  binary is started before it is published.

### Fixed

- Sharing a session no longer covers the page's link as soon as the agent
  starts. Output starts below what alc printed.
- Ctrl-\ then d did not detach in terminals that send keys in the kitty or
  modifyOtherKeys format, which Claude Code switches on where it can.
- Detaching left some of the agent's modes on in your shell, such as mouse
  movement reports and the newer key format. They are switched off, and the
  prompt no longer lands on the agent's last lines.
- A terminal on a slow connection could stop in the middle of a long output and
  never show the end.
- A paste that contained the detach keys detached the terminal.

## [3.20.1] - 2026-12-25

Setting up a new machine is clearer: errors name the next step, and
`alc doctor` passes once the providers you use work.

### Changed

- Messages for a missing agent, provider, key or Codex CLI name the install page
  or the command to run next.
- `alc claude -p "a prompt"` explains that this `-p` chooses alc's provider and
  shows the form that works: `alc claude -- -p "a prompt"`.
- `alc doctor` and `alc usage` no longer count a missing key, login or Ollama
  server as an issue when the profile came with alc and no installed agent uses
  it. A machine set up for one gateway now passes, with exit code 0.

## [3.20.0] - 2026-12-25

`alc config test` helps you pick a model when the provider refuses the one in
the profile, and you can run it with `t` in the `alc config` screen.

### Added

- When a provider refuses a profile's model, `alc config test` shows the models
  the provider lists.
- `t` in the provider list of `alc config` tests the selected profile, before
  or after you save it.

## [3.19.1] - 2026-12-25

alc refuses an address that no agent can use when you save a profile, and
`alc update` on Windows waits for a virus scan to finish. The docs list the
addresses that Azure OpenAI, Claude in Microsoft Foundry and Amazon Bedrock
document.

### Fixed

- On Windows, `alc update` waits up to a second when a virus scan has a file
  of an installed copy open. It used to give up at once, so repairing a damaged
  copy could fail.
- alc refuses to save an address that no agent can use: one without `https://`
  or `http://`, or with a `?` such as Azure's old `?api-version=`. Agents add a
  path to the end, so requests went to a broken address.

## [3.19.0] - 2026-12-25

A new command, `alc config test <profile>`, tells you whether a profile's
address, key and model name work before you start an agent on it.

### Added

- `alc config test <profile>` sends one short request to each API a profile
  offers and shows the error the provider gives. Use it when an agent starts
  but never answers: a wrong key, address or model name shows up at once.

## [3.18.1] - 2026-12-25

Two fixes for profiles that point to your own gateway: `alc --metrics claude`
answered 401, and six agents asked for a wrong address when the Anthropic
address ended in `/v1`. The docs have a new section, "Your own gateway".

### Fixed

- `alc --metrics claude` works again on a profile with its own address. Claude
  Code (seen with 2.1.352) sends its key in two headers, which alc's observer
  refused with `401 ambiguous local observer credentials`.
- An Anthropic address that ends in `/v1` now works with every agent. Claude
  Code, Pi, Qwen Code, Copilot CLI, Goose and Aider asked for
  `/v1/v1/messages`. Aider also no longer doubles a trailing slash.

## [3.18.0] - 2026-12-24

`alc --metrics` covers three more agents on a direct profile: Kilo CLI,
OpenHands CLI and Mistral Vibe. A session resumed with OpenCode, Kilo or
Goose now runs on the profile you selected. Measured on macOS with Kilo
7.11.3, OpenHands 1.16.0, Vibe 3.2.7, OpenCode 2.4.5 and Goose 1.64.0;
Windows and Linux were not tested with the real agents.

### Added

- `alc --metrics` now works with Kilo CLI, OpenHands CLI and Mistral Vibe on
  a direct profile, so their requests appear in `alc usage` and `alc tps`.
  Each launch needs the option, as for the other agents. Kilo and Vibe are
  refused when `--model` after the agent name can select another provider.
  A launch that resumes a Vibe session says that the session keeps its own
  model, whose requests may go to another provider and not be counted.

### Fixed

- A session resumed with `opencode run`, `kilo` or `goose` now runs on the
  selected profile's model. OpenCode and Kilo asked the provider the session
  was made with, or failed if that was another alc profile. Goose asked the
  selected profile for the old session's model. No key went to a wrong
  address. Your own `--model` still wins.
- A prompt after `--` that contains the word `--model` no longer keeps alc
  from setting the profile's model.

## [3.17.0] - 2026-12-24

Junie CLI joins the agents alc can launch, which makes nineteen. It runs
on a profile with its own address without a JetBrains sign-in. Measured
with Junie 26.12.2 on macOS; Windows and Linux were not tested.

### Added

- `alc junie` launches JetBrains' Junie CLI on a Chat Completions, Responses
  or Anthropic Messages profile. alc writes a custom model file, passes the
  key through the environment and refuses a same-named file in Junie's home
  or the project. The Codex login is unavailable. (#56)

## [3.16.3] - 2026-12-24

A fix for `alc opencode` and `alc kilo`. OpenCode writes a session title
with a second request that carries your first prompt, and other settings
could send it to another provider. alc now names the title model too.

### Fixed

- `alc opencode` and `alc kilo` now set `small_model` as well as `model`.
  With OpenCode 2.4.5 and alc 3.16.2 or earlier, the title request, which
  carries your first prompt, went to another provider when your own
  settings had a `small_model` or a title agent's `model`, or a project's
  settings had a `small_model`. The profile's key stayed where it was. alc
  uses the profile's small model if it has one. If not, it uses the
  launch's model for a provider that alc defines and on the Codex login,
  and leaves the choice to OpenCode for Anthropic, OpenAI and OpenRouter
  on their own addresses. An agent's own `model` in your settings still
  decides where that agent's requests go.

## [3.16.2] - 2026-12-24

A security release for `alc opencode` and `alc qwen`. A settings file in
the project folder could send the profile's key to another address. alc
now checks those files before launch and stops when it finds the settings
that did this. Update if you run either agent in projects you did not
write.

### Security

- In alc 3.16.1 and earlier, a project's settings could send the profile's
  key to another address in OpenCode 2.4.5 or Qwen Code 0.31.0. This could
  happen even on a title or fast-model request. alc now stops before launch
  if an OpenCode project file defines the selected provider, references the
  launch's key variables or reads from `/proc/`, or if Qwen Code's project
  settings contain `modelProviders` entries. alc also stops if it cannot
  read or parse one of these files.
- Your own Qwen Code settings could do the same. alc now stops if they have
  an entry with the same id as the model Qwen Code starts on, or if
  `fastModel` selects an entry that has no key of its own.

## [3.16.1] - 2026-12-24

`alc pi` now works on Pi older than 0.77.0. That is the version npm
installs on Node.js older than 22.19.0. Those versions read a key
reference in a different form, so the provider received the reference as
literal text and every keyed session failed to authenticate. The key
itself never left the environment.

### Fixed

- `alc pi` and `alc --codex pi` now use bare environment variable names on Pi
  versions before 0.77.0. Those versions sent the literal `$NAME` as the key,
  causing authentication to fail.

## [3.16.0] - 2026-12-24

`alc grok` starts xAI's Grok Build from the profiles you already have, the
eighteenth agent. Grok Build falls back to xAI in several ways: a title
request, an inherited model override, or an xAI key in the environment can
each take a prompt or a key away from the profile. So alc gives each
profile a private home, sets the model for conversations and for titles,
and removes those variables before Grok starts.

### Added

- `alc grok` launches xAI's Grok Build on Chat Completions, Responses or
  Anthropic Messages profiles. Each profile has a private home. alc sets the
  model for conversations and titles and passes the key in the environment.
  The Codex login is unavailable for Grok Build. (#54)

## [3.15.0] - 2026-12-23

`alc hermes` starts Nous Research's Hermes Agent from the profiles you
already have, the seventeenth agent. Hermes keeps a background process for
each home, and that process supplies the address and the key to every
session. So alc gives each profile a private home and selects the provider
through Hermes's own managed settings. This release also closes a gap in
`alc aider`: an option alc refuses could be written in a shortened form
that Aider accepts.

### Added

- `alc hermes` launches Nous Research's Hermes Agent on a Chat Completions,
  Responses or Anthropic Messages profile. Each profile gets a private home
  so the background gateway keeps its own address and key. alc writes the
  managed settings without the key and passes the key in the environment.
  The settings also stop Hermes from borrowing the Claude Code and Codex
  logins on the machine.
  The gateway outlives the per-session bridge, so the Codex login is
  unavailable for Hermes. (#51)

### Fixed

- `alc aider` refused `--model-settings-file`, `--openai-api-base` and an
  endpoint `--set-env` only when they were written in full. Aider accepts
  shortened option names, and `--model-settings-f <file>` replaced the
  settings that keep requests on the profile's address: in testing the
  profile's key then went to the address named in that file. alc now
  refuses the shortened forms as well.

## [3.14.0] - 2026-12-23

`alc cline` starts Cline CLI from the profiles you already have, the
sixteenth agent. Cline's interactive screen leaves a background process
running, and in testing that process paired one launch's key and model with
another launch's address. So alc gives each profile its own Cline data
directory, which keeps a session off that shared process. The entry below
says what follows from that and what was not tested.

### Added

- `alc cline` launches Cline CLI on Chat Completions, Responses or Anthropic
  Messages profiles, or through the Codex Responses bridge. A private data
  directory per profile keeps sessions separate from Cline's shared daemon.
  alc rewrites `settings/providers.json` at launch and passes the key in the
  environment. `alc cline history` lists the profile's runs. `ALC_CLINE_BIN`
  selects the executable. Direct `--metrics` and native `alc usage` history
  are unavailable. [#52](https://github.com/treeleaves30760/all-code/issues/52)

## [3.13.0] - 2026-12-23

Three more agents start from the profiles you already have: `alc crush`,
`alc openhands` and `alc vibe`, fifteen in all. Each of them keeps settings
of its own that can outrank what alc passes - a later config file, a saved
configuration that is overridden one field at a time, an agent file in the
project - and each entry below says what alc refuses or sets so the session
stays on the profile you named, and what was not tested.

### Added

- `alc crush` launches Charm's Crush on Chat Completions, Responses or
  Anthropic Messages profiles, or through the Codex bridge. `ALC_CRUSH_BIN`
  overrides the executable. alc keeps the key in `ALC_CRUSH_API_KEY` and
  rewrites `crush/data-<hash>/crush.json` at launch, resetting both models
  while preserving each profile's `projects.json`. It refuses `--host`,
  `--clean` and conflicting model or provider settings in later files. The
  script check only sees literal model commands. Direct API behavior was
  measured with Crush 1.1.0. Windows and the end-to-end Codex bridge path
  were not tested. Direct `--metrics` and native `alc usage` history are
  unavailable for Crush yet.
- `alc openhands` launches OpenHands CLI with the profile's model, base URL
  and key in the child environment. The overrides apply in memory. OpenHands
  chooses Chat Completions or Responses by model name for OpenAI-compatible
  connections. Anthropic Messages and the Codex bridge are also supported.
  alc refuses `acp`, `serve`, `web` and `cloud` because they bypass the profile.
  Use `ALC_OPENHANDS_BIN` to select the executable. Direct `--metrics` and
  native `alc usage` history are unavailable. [#53](https://github.com/treeleaves30760/all-code/issues/53)
- `alc vibe` launches Mistral Vibe on Chat Completions, Responses or
  Anthropic Messages profiles, or through the Codex Responses bridge.
  alc passes the connection in the environment and directs helper requests
  to the active model. It refuses project agent files that could override
  the connection once a folder is trusted, including those a project config
  adds through `agent_paths`, and a project config that names alc's key
  variable. `ALC_VIBE_BIN` selects the binary.
  Direct `--metrics` and native `alc usage` history are unavailable.
  [#50](https://github.com/treeleaves30760/all-code/issues/50)

## [3.12.0] - 2026-12-22

Three more agents start from the profiles you already have: `alc kilo`,
`alc aider` and `alc gemini`. Each of them can end up on another provider than
the profile names without saying so - through a background daemon, a file in
the project directory, or a sign-in chosen in its own settings - and each
entry below says how alc closes or refuses that, and what it costs. The hub
and the bridge also stop holding open whatever the command that started them
was handed, which could keep a script waiting on `alc` for as long as they
ran.

### Added

- `alc kilo` launches Kilo CLI (`@kilocode/cli`, tested with 7.10.0) on any
  configured API provider or on your Codex subscription through alc's bridge,
  by passing the provider, model and key for the one run in
  `KILO_CONFIG_CONTENT` without writing any file (`ALC_KILO_BIN` overrides
  the binary). alc always sets `KILO_NO_DAEMON=1` so a running Kilo daemon
  cannot take over the session and ignore the profile in favour of Kilo's
  hosted default model. Remote control starts a shared Kilo session on its
  `code` agent, and offers its `plan` agent and `--auto`. Not available for
  Kilo yet: `--metrics` on a direct launch, and native history in `alc usage`.
- `alc aider` launches Aider (measured with 0.86.2) on any OpenAI Chat
  Completions or Anthropic Messages provider, or on your Codex subscription
  through alc's bridge (`ALC_AIDER_BIN` overrides the binary). The key stays in
  the environment. Aider lets files in the project directory outrank the
  environment, so alc gives it the endpoint twice: on the command line
  (`--openai-api-base` and `--set-env`), and in a model settings file of its
  own, `aider/endpoint-<hash>.yml` in alc's config directory, which holds the
  address and no key. With both, a project's `.env`, `.aider.conf.yml` or
  `.aider.model.settings.yml` did not move the request in any of 16 cases
  measured; the command-line flags alone do not beat a model settings file.
  The cost: a `set-env` list and `model-settings-file` in a project's
  `.aider.conf.yml` are not applied, an `aider/extra_params` entry in your own
  model settings gives way to alc's, and alc refuses `--model-settings-file`,
  `--openai-api-base` and an endpoint `--set-env` after `alc aider`.
  `--metrics`, remote-control permission modes, and native `alc usage` history
  are not available for Aider yet.
- `alc gemini` launches Gemini CLI (`@google/gemini-cli`, checked against
  0.74.1) on a `google` profile on Google's own address (`ALC_GEMINI_BIN`
  overrides the binary). The model goes in `-m` and the key in
  `GEMINI_API_KEY`. Gemini takes its sign-in from its own settings before the
  environment, so alc reads those settings (never writes them) and refuses to
  start when they choose or enforce Google login or Vertex AI, where Gemini
  would run on that sign-in and ignore the profile's key without saying so. A
  `.env` in a folder Gemini trusts can otherwise switch the sign-in or move
  the address: with `GOOGLE_GEMINI_BASE_URL` absent from the environment,
  Gemini 0.74.1 connected to the address a project's `.env` named, and with it
  present and empty it connected to Google. So alc sets that variable,
  `GOOGLE_GENAI_USE_VERTEXAI` and `GOOGLE_GENAI_USE_GCA` to empty values for
  the session. The first interactive run shows Gemini's sign-in list once,
  with the API key already selected. Not yet: a custom `base_url` (refused),
  `--metrics`, and native history for `alc usage`.

### Changed

- alc is now built with rustls 0.23.49, which prefers P-384 to X25519 for
  key exchange. A server that prefers X25519 still gets it: of 15 addresses
  alc connects to (the provider APIs, GitHub and its release downloads), all
  completed a TLS 1.3 handshake with this build, 11 on X25519 and 4 on P-384.
  The build still uses rustls's *ring* provider, which rustls now marks
  deprecated because ring has no post-quantum key exchange; which provider
  alc should use is open in #123.

### Fixed

- On macOS and Linux, the hub and the bridge no longer keep open what the
  command that started them was handed. Their standard streams were already
  detached, but any other descriptor `alc` had inherited - a pipe a script or
  another program left open for it - stayed open for as long as the hub or
  bridge ran, and a program reading that pipe to its end waited that long.
  alc's own test suite hung this way on macOS, where a pipe is briefly
  inheritable just after it is created. Windows already started them with
  nothing inherited.

## [3.11.0] - 2026-12-19

Three things. On macOS and Linux an update now also replaces the `alc` on your
`PATH`, so a fix to what that binary does itself reaches an install that
already exists. `alc kimi` works with Kimi Code CLI, which replaced the
archived kimi-cli and which alc could not start until now. And `alc opencode`
reaches an Anthropic-compatible gateway, such as a company's, with the same
profile Claude Code uses.

### Changed

- On macOS and Linux, an update now also replaces the `alc` on your `PATH`
  (the front). It used to stay the binary the first installation put there,
  so a fix to what the front does itself (refusing commands for a damaged
  install, and running `alc update` and `alc doctor` for it) never reached an
  existing install. Every update made by this release or a later one (`alc
  update`, `update --from`, or its installer) now puts a copy of the
  generation it activates in the front's place: staged beside it, renamed over
  it so a command already running is not disturbed, then recorded in
  `.alc/front.json`. Only a front that is still the copy alc recorded is
  replaced, never by an older version, and a symbolic link is left alone. If
  the front cannot be replaced (a read-only folder, for example) the update
  still completes and says so in one line; the next update tries again.
  Updating *to* this release with `alc update` does not replace the front
  yet, because the installed alc makes the update; the update after it does,
  and so does running this release's installer. Windows already kept its front
  current and is unchanged.

### Fixed

- `alc kimi` works with Kimi Code CLI again. Kimi's CLI was replaced by a new
  one (`@moonshot-ai/kimi-code`; the old `kimi-cli` is archived), which has no
  `--config-file` option, so `alc kimi` stopped at `unknown option
  '--config-file'`. alc now gives Kimi the endpoint, model and key for the one
  run through `KIMI_MODEL_NAME`, `KIMI_MODEL_PROVIDER_TYPE`,
  `KIMI_MODEL_BASE_URL` and `KIMI_MODEL_API_KEY`. Nothing is written to disk
  and your own `~/.kimi-code/config.toml` keeps applying for everything else.
  Three things change with it:
  - `-m`/`--model` passed to Kimi picks an alias from your own Kimi config and
    takes the run away from the alc profile; set the model in the alc profile
    instead.
  - `ALC_KIMI_CONFIG` is gone. It named the file alc merged from, and there is
    no merge any more.
  - The archived `kimi-cli` is not supported. It ignores those variables and
    would start on whatever provider its own config names, not the one you
    selected, so on macOS and Linux alc refuses to start it and says how to
    install Kimi Code CLI. On Windows alc cannot tell the two apart; check
    `kimi --version` (the archived one prints `kimi, version 1.x`).
- Remote control offers Kimi's `Never ask` permission mode (`--auto`) beside
  `plan`, `Always ask` and `Ask when needed`. Kimi's mode flags are now
  checked against the real CLI, so a shared Kimi session started without
  `--permission` is shown as starting at ask, which is Kimi's own default,
  instead of as unknown.
- `alc opencode` reaches an Anthropic-compatible gateway. A profile of kind
  `anthropic` (or any profile with the `anthropic-messages` protocol) that has
  its own base URL, such as a company gateway, sent OpenCode's requests to
  `<base URL>/messages`, where no Anthropic-shaped server answers, while the
  same profile worked in Claude Code. OpenCode's Anthropic package appends
  only `/messages`; alc now gives it the base URL with `/v1` added, so one
  profile serves both agents. A base URL already ending in `/v1` is left as it
  is. Profiles on Anthropic's own address were not affected.

## [3.10.1] - 2026-12-18

One fix, for anyone who uses `alc remote tunnel`: a tunnel no longer keeps
running after the alc that started it has been stopped. If you have ended
`alc remote tunnel` with `kill`, from a service manager or by closing its
session on an earlier release, check for a leftover `cloudflared` or
`tailscale serve` process and stop it.

### Fixed

- A tunnel outlived the `alc remote tunnel` that started it. Ending alc with
  `kill`, from a service manager, or by closing its session (SIGTERM or
  SIGHUP) stopped alc at once and left `cloudflared` or `tailscale serve`
  running with no parent: the hub stopped answering to the tunnel's hostname,
  but the tunnel itself stayed up, pointed at the hub's port, with nothing
  left to close it. alc now takes those signals as a request to close, the
  way it takes Ctrl-C: it asks the tunnel program to stop, kills it if it is
  still running 10 seconds later (and says so), releases the hostname and
  exits 0.
- When alc is ended in a way it cannot react to, the tunnel now ends with it
  on Linux (alc killed with SIGKILL, or crashed) and on Windows (`taskkill
  /F`, Task Manager). macOS has no way to arrange that: after `kill -9` on
  alc there, stop the tunnel program yourself.

## [3.10.0] - 2026-12-18

For machines on a company network. alc can now trust the certificates your
company installed on the machine, so it works behind a TLS-inspecting proxy
without a certificate file to find and point at. And `alc remote tunnel` no
longer reports a clean stop when the tunnel behind your link has died.

### Added

- `ALC_SYSTEM_CA=1` makes alc also trust the operating system's certificate
  store: the Keychain on macOS, the Windows certificate store, the system
  bundle on Linux. On a company machine the root certificate of a
  TLS-inspecting proxy is usually installed there by device management, with
  no PEM file to point `ALC_CA_BUNDLE` at. The store is added to alc's
  built-in roots and to any bundle, it does not replace them. It is off by
  default, because alc sends API keys and subscription tokens to model
  providers, and trusting a store that device management can add to should be
  a decision. `alc doctor` shows how many certificates were read. Two things
  to know: if `SSL_CERT_FILE` or `SSL_CERT_DIR` is set, certificates are read
  from there, which on macOS and Windows means the platform store is not read
  (`alc doctor` says so); and a hub or background host that is already
  running keeps the store it first read, so restart it after the store
  changes. An unknown-issuer error now names this setting.

### Fixed

- `alc remote tunnel` exited 0 and printed "tunnel closed" when `cloudflared`
  or `tailscale serve` crashed or was killed, so a script or service manager
  saw a clean stop while the link was dead. It now exits 0 only when you close
  it with Ctrl-C (or Ctrl-Break on Windows). When the tunnel ends by itself,
  alc says so with the program's exit status, releases the hostname and exits 1.
- `alc remote tunnel cloudflare` printed a link and a QR code when
  `cloudflared` had already exited before its connection was registered. It
  now fails without printing a link. When `cloudflared` is still running but
  has not confirmed the connection in time, alc prints the link and says it
  may take a moment to work.
- `alc remote url` and `alc remote qr` printed nothing and exited 0 when the
  running hub's page token could not be read. They now name the runtime and
  the command that makes a fresh token, and exit 1 when there is no link to
  print. `alc hub status` and `alc sessions` show the page as unavailable,
  with the same command, where they used to show no page line at all.

## [3.9.1] - 2026-12-18

A security update; alc's own code is unchanged. Earlier releases were built
with dependencies that now have published advisories, one of them in the
library that verifies TLS certificates, so update. A running hub or session
keeps the alc that started it: restart them afterwards.

### Security

- alc is now built with patched releases of dependencies that have published
  advisories. `rustls-webpki` 0.103.17 fixes certificate verification that
  could accept a distrusted intermediate
  ([RUSTSEC-2026-0382](https://rustsec.org/advisories/RUSTSEC-2026-0382)).
  `serde_json` 1.0.157 fixes a stack overflow when parsing untrusted input and
  two smaller faults, and `url` 2.5.9 fixes a stack overflow on nested `blob:`
  URLs. `tokio` 1.54.2 and `rustix` 1.1.6 replace releases with unsound code.
  Yanked releases of `serde`, `pin-project-lite` and `owned_ttf_parser` are
  replaced. `quinn-proto` and `quinn-udp` are in the lock file through an
  HTTP/3 feature alc does not build; they are updated so that a scanner
  reading the lock file reports nothing.
- Every pull request, and a weekly run, now scans the locked dependencies
  against the RustSec advisory database with `cargo audit`. A vulnerability,
  unsound code or a yanked release fails the run.
- Release archives and `checksums.txt` now carry signed build provenance.
  Check a download with
  `gh attestation verify ARCHIVE --repo treeleaves30760/all-code`. `alc update`
  and the installers do not check it. The release workflow's build jobs no
  longer hold a token that can write to the repository.

## [3.9.0] - 2026-12-18

alc now works behind a company proxy and a private root CA. If your shell
configures a proxy and `NO_PROXY` does not exempt loopback, update: earlier
releases let an agent send its requests for the session's local bridge to
that proxy.

### Added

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
- Model lookups, quota checks and server probes no longer follow redirects
  that could send account details or local requests to another server.

## [3.8.1] - 2026-12-17

A running hub or session keeps the behaviour of the alc that started it.
After updating, restart hubs and sessions started by an older release.

### Added

- [Security overview](website/docs/security.md), [deployment guide](website/docs/administration.md)
  and [compatibility reference](website/docs/compatibility.md) in English and Traditional Chinese (Taiwan).

### Security

- The session bridge now authenticates every request except `/healthz` with a
  per-session secret. It checks `Host`, `Origin` and `Sec-Fetch-Site` to block
  requests from web pages.
- Release builds ignore `ALC_CODE_ASSIST_UPSTREAM`, so it can no longer
  redirect agy's Code Assist requests and Google credentials.
- A successful `alc remote token --rotate` immediately revokes the selected
  hub's old control, operator and viewer tokens and disconnects open pages.
  Sessions keep running. Stop the hub to cut attached terminal relays.
- An invalid `max_permission` now selects `plan`, the strictest level.
  Status, config and doctor show the invalid value and the fallback.
- Each `alc confirm` grant works once for the specified session and level,
  even if two requests arrive together. Upgrade and restart older hubs.
- Mod installs save the disabled state before publishing files and roll back
  on failure. Replacing a symlink requires `--force` and leaves its target alone.
- Shared agents and tunnel programs no longer inherit remote token overrides.
  Closing a tunnel releases only its own temporary hostname entry.

### Fixed

- Two `alc --codex pi` sessions can now run side by side without overwriting
  each other's endpoint. When a session ends, alc restores Pi's previous
  default provider and model if the session's provider is still the default.
- Token rotation recovers from a stale control socket and rolls back failed
  writes. It reports hub refusals and any tokens left unchanged. If the hub
  is too old or unreachable, it keeps the control token and warns that old
  links still work until restart.
- `--config-dir` works even when alc cannot find the default directory.
- `alc confirm` removes the session ID when it discards an expired request.
- `alc remote off` explains that existing links still work. The agy provider
  error now includes compatible APIs available through the bridge.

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

[Unreleased]: https://github.com/treeleaves30760/all-code/compare/v3.24.1...HEAD
[3.24.1]: https://github.com/treeleaves30760/all-code/compare/v3.24.0...v3.24.1
[3.24.0]: https://github.com/treeleaves30760/all-code/compare/v3.23.15...v3.24.0
[3.23.15]: https://github.com/treeleaves30760/all-code/compare/v3.23.14...v3.23.15
[3.23.14]: https://github.com/treeleaves30760/all-code/compare/v3.23.13...v3.23.14
[3.23.13]: https://github.com/treeleaves30760/all-code/compare/v3.23.12...v3.23.13
[3.23.12]: https://github.com/treeleaves30760/all-code/compare/v3.23.11...v3.23.12
[3.23.11]: https://github.com/treeleaves30760/all-code/compare/v3.23.10...v3.23.11
[3.23.10]: https://github.com/treeleaves30760/all-code/compare/v3.23.9...v3.23.10
[3.23.9]: https://github.com/treeleaves30760/all-code/compare/v3.23.8...v3.23.9
[3.23.8]: https://github.com/treeleaves30760/all-code/compare/v3.23.7...v3.23.8
[3.23.7]: https://github.com/treeleaves30760/all-code/compare/v3.23.6...v3.23.7
[3.23.6]: https://github.com/treeleaves30760/all-code/compare/v3.23.5...v3.23.6
[3.23.5]: https://github.com/treeleaves30760/all-code/compare/v3.23.4...v3.23.5
[3.23.4]: https://github.com/treeleaves30760/all-code/compare/v3.23.3...v3.23.4
[3.23.3]: https://github.com/treeleaves30760/all-code/compare/v3.23.2...v3.23.3
[3.23.2]: https://github.com/treeleaves30760/all-code/compare/v3.23.1...v3.23.2
[3.23.1]: https://github.com/treeleaves30760/all-code/compare/v3.23.0...v3.23.1
[3.23.0]: https://github.com/treeleaves30760/all-code/compare/v3.22.1...v3.23.0
[3.22.1]: https://github.com/treeleaves30760/all-code/compare/v3.22.0...v3.22.1
[3.22.0]: https://github.com/treeleaves30760/all-code/compare/v3.21.1...v3.22.0
[3.21.1]: https://github.com/treeleaves30760/all-code/compare/v3.21.0...v3.21.1
[3.21.0]: https://github.com/treeleaves30760/all-code/compare/v3.20.1...v3.21.0
[3.20.1]: https://github.com/treeleaves30760/all-code/compare/v3.20.0...v3.20.1
[3.20.0]: https://github.com/treeleaves30760/all-code/compare/v3.19.1...v3.20.0
[3.19.1]: https://github.com/treeleaves30760/all-code/compare/v3.19.0...v3.19.1
[3.19.0]: https://github.com/treeleaves30760/all-code/compare/v3.18.1...v3.19.0
[3.18.1]: https://github.com/treeleaves30760/all-code/compare/v3.18.0...v3.18.1
[3.18.0]: https://github.com/treeleaves30760/all-code/compare/v3.17.0...v3.18.0
[3.17.0]: https://github.com/treeleaves30760/all-code/compare/v3.16.3...v3.17.0
[3.16.3]: https://github.com/treeleaves30760/all-code/compare/v3.16.2...v3.16.3
[3.16.2]: https://github.com/treeleaves30760/all-code/compare/v3.16.1...v3.16.2
[3.16.1]: https://github.com/treeleaves30760/all-code/compare/v3.16.0...v3.16.1
[3.16.0]: https://github.com/treeleaves30760/all-code/compare/v3.15.0...v3.16.0
[3.15.0]: https://github.com/treeleaves30760/all-code/compare/v3.14.0...v3.15.0
[3.14.0]: https://github.com/treeleaves30760/all-code/compare/v3.13.0...v3.14.0
[3.13.0]: https://github.com/treeleaves30760/all-code/compare/v3.12.0...v3.13.0
[3.12.0]: https://github.com/treeleaves30760/all-code/compare/v3.11.0...v3.12.0
[3.11.0]: https://github.com/treeleaves30760/all-code/compare/v3.10.1...v3.11.0
[3.10.1]: https://github.com/treeleaves30760/all-code/compare/v3.10.0...v3.10.1
[3.10.0]: https://github.com/treeleaves30760/all-code/compare/v3.9.1...v3.10.0
[3.9.1]: https://github.com/treeleaves30760/all-code/compare/v3.9.0...v3.9.1
[3.9.0]: https://github.com/treeleaves30760/all-code/compare/v3.8.1...v3.9.0
[3.8.1]: https://github.com/treeleaves30760/all-code/compare/v3.8.0...v3.8.1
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
