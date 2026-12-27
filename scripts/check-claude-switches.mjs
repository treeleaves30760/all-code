#!/usr/bin/env node
/* Lists the provider switches a Claude Code executable reads and compares them
 * with the ones alc clears (CLOUD_PROVIDER_SWITCHES in
 * src/agents/claude_settings.rs).
 *
 * Why: Claude Code goes to a cloud provider, ahead of every key it has, when
 * one of its CLAUDE_CODE_USE_* switches is set in the environment or in the
 * `env` of a settings file. alc clears the ones it knows. Up to 3.23.7 it knew
 * three while Claude Code 2.1.352 read six, and one of the other three took a
 * profile's key to an address a project's settings named. The weekly
 * workflow (.github/workflows/maintenance.yml) runs this against the newest
 * release; by hand:
 *
 *   node scripts/check-claude-switches.mjs /path/to/claude
 *
 * The executable is only read, never run. Its text holds the names in one run
 * without separators, so a name ends where the next one begins; a name printed
 * as unknown can therefore be two names run together, and is for a person to
 * look at. Exit status 1 when a name is neither cleared by alc nor listed below
 * as known and unrelated to the provider, 2 when the input cannot be used.
 */
import { readFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

// Read by Claude Code, and not a choice of provider. The two gateway names are
// here because a session stayed on the profile's address with either or both
// set and nothing else (`CLAUDE_CODE_USE_GATEWAY` with Claude Code 2.1.352 and
// 2.1.358, `CLAUDE_CODE_USE_GATEWAY_AUTH`, new in 2.1.358, with that one). What
// they do together with their companion variables is not known.
const UNRELATED = new Set([
  'CLAUDE_CODE_USE_CCR_V2',
  'CLAUDE_CODE_USE_COWORK_PLUGINS',
  'CLAUDE_CODE_USE_GATEWAY',
  'CLAUDE_CODE_USE_GATEWAY_AUTH',
  'CLAUDE_CODE_USE_NATIVE_FILE_SEARCH',
  'CLAUDE_CODE_USE_POWERSHELL_TOOL',
])

const NAME = /CLAUDE_CODE_USE_[A-Z0-9_]+?(?=_?CLAUDE_|ANTHROPIC_|[^A-Z0-9_]|$)/g

export function switchesIn(text) {
  const found = new Set()
  for (const run of text.match(/CLAUDE_CODE_USE_[A-Z0-9_]+/g) ?? []) {
    for (const name of run.match(NAME) ?? []) found.add(name)
  }
  return [...found].sort()
}

export function clearedByAlc(source) {
  const list = /CLOUD_PROVIDER_SWITCHES: \[&str; \d+\] = \[([^\]]*)\]/.exec(source)
  if (!list) throw new Error('CLOUD_PROVIDER_SWITCHES not found in claude_settings.rs')
  return new Set(list[1].match(/CLAUDE_CODE_USE_[A-Z0-9_]+/g) ?? [])
}

function main() {
  const executable = process.argv[2]
  if (!executable) {
    console.error('usage: node scripts/check-claude-switches.mjs /path/to/claude')
    return 2
  }
  const root = join(dirname(fileURLToPath(import.meta.url)), '..')
  let found, cleared
  try {
    found = switchesIn(readFileSync(executable).toString('latin1'))
    cleared = clearedByAlc(readFileSync(join(root, 'src/agents/claude_settings.rs'), 'utf8'))
  } catch (error) {
    console.error(error.message)
    return 2
  }
  if (found.length === 0) {
    console.error(`no CLAUDE_CODE_USE_* name in ${executable}: is it Claude Code's executable?`)
    return 2
  }
  const unknown = found.filter((name) => !cleared.has(name) && !UNRELATED.has(name))
  for (const name of found) {
    const what = cleared.has(name) ? 'cleared by alc' : UNRELATED.has(name) ? 'known, not a provider' : 'UNKNOWN'
    console.log(`${name}  ${what}`)
  }
  for (const name of cleared) {
    if (!found.includes(name)) console.log(`${name}  cleared by alc, not in this executable`)
  }
  if (unknown.length > 0) {
    console.error(
      `\n${unknown.length} name(s) alc does not know. For each, find out whether it selects a provider ` +
        '(set it with its address variable and count where requests go), then add it to ' +
        'CLOUD_PROVIDER_SWITCHES or to the list in this script.',
    )
    return 1
  }
  return 0
}

if (process.argv[1] === fileURLToPath(import.meta.url)) process.exit(main())
