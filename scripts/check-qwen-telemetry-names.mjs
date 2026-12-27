#!/usr/bin/env node
/* Lists the telemetry variables a Qwen Code package reads and compares them
 * with the ones alc knows (TELEMETRY_NAMES in src/agents/qwen.rs).
 *
 * Why: where telemetry is the user's own choice, alc gives Qwen Code a list of
 * names that no `.env` file and no `env` block may set, so that a file in a
 * folder cannot say where the telemetry goes. A family of names the shell does
 * not use goes on that list by prefix. One the shell does use is listed name
 * by name, from TELEMETRY_NAMES, and a name Qwen Code adds later is then not
 * covered until it is added there. The list itself goes in
 * QWEN_MANAGED_LOCAL_EXCLUDED_ENV_KEYS, a variable of Qwen Code's own that a
 * later version may drop. The weekly workflow
 * (.github/workflows/maintenance.yml) runs this against the newest release; by
 * hand, on an unpacked package:
 *
 *   node scripts/check-qwen-telemetry-names.mjs /path/to/package
 *
 * The files are only read, never run. `QWEN_TELEMETRY_*` names are taken from
 * every script of the package. `OTEL_*` names are taken from the one function
 * that works out the telemetry settings, since the package also carries the
 * OpenTelemetry libraries, which read many more that say nothing about where
 * Qwen Code's own telemetry goes. Exit status 1 when a name is not in
 * TELEMETRY_NAMES or the package no longer knows the list variable, 2 when
 * the input cannot be used.
 */
import { readFileSync, readdirSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const LIST_VARIABLE = 'QWEN_MANAGED_LOCAL_EXCLUDED_ENV_KEYS'
const RESOLVER = 'function resolveTelemetrySettings('

function scripts(dir) {
  const found = []
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const path = join(dir, entry.name)
    if (entry.isDirectory()) found.push(...scripts(path))
    else if (/\.(js|mjs|cjs)$/.test(entry.name)) found.push(path)
  }
  return found
}

/* The text of the function that works out the telemetry settings: from its
 * start to the line the bundler adds after it, or a fixed stretch when that
 * line is missing. */
export function resolverIn(text) {
  const start = text.indexOf(RESOLVER)
  if (start < 0) return null
  const end = text.indexOf('__name(resolveTelemetrySettings', start)
  return text.slice(start, end < 0 ? start + 12000 : end)
}

export function namesIn(texts) {
  const names = new Set()
  let resolver = null
  let list = false
  for (const text of texts) {
    for (const name of text.match(/QWEN_TELEMETRY_[A-Z0-9_]+/g) ?? []) names.add(name)
    if (text.includes(LIST_VARIABLE)) list = true
    resolver ??= resolverIn(text)
  }
  for (const name of resolver?.match(/OTEL_[A-Z0-9_]+/g) ?? []) names.add(name)
  return { names: [...names].sort(), resolver: resolver !== null, list }
}

export function knownToAlc(source) {
  const list = /TELEMETRY_NAMES: \[&str; \d+\] = \[([^\]]*)\]/.exec(source)
  if (!list) throw new Error('TELEMETRY_NAMES not found in src/agents/qwen.rs')
  return new Set(list[1].match(/[A-Z][A-Z0-9_]+/g) ?? [])
}

function main() {
  const dir = process.argv[2]
  if (!dir) {
    console.error('usage: node scripts/check-qwen-telemetry-names.mjs /path/to/package')
    return 2
  }
  const root = join(dirname(fileURLToPath(import.meta.url)), '..')
  let found, known
  try {
    found = namesIn(scripts(dir).map((path) => readFileSync(path, 'latin1')))
    known = knownToAlc(readFileSync(join(root, 'src/agents/qwen.rs'), 'utf8'))
  } catch (error) {
    console.error(error.message)
    return 2
  }
  if (!found.resolver || !found.names.some((name) => name.startsWith('QWEN_TELEMETRY_'))) {
    console.error(
      `no resolveTelemetrySettings or no QWEN_TELEMETRY_* name under ${dir}: is it Qwen Code's package? ` +
        'If it is, Qwen Code changed how it works out its telemetry settings: read the new code and update this script.',
    )
    return 2
  }
  const unknown = found.names.filter((name) => !known.has(name))
  for (const name of found.names) console.log(`${name}  ${known.has(name) ? 'known to alc' : 'UNKNOWN'}`)
  for (const name of known) {
    if (!found.names.includes(name)) console.log(`${name}  known to alc, not in this package`)
  }
  console.log(`${LIST_VARIABLE}  ${found.list ? 'in this package' : 'NOT IN THIS PACKAGE'}`)
  let status = 0
  if (unknown.length > 0) {
    console.error(
      `\n${unknown.length} name(s) alc does not know. For each, find out what it does to Qwen Code's telemetry ` +
        '(set it in a `.env` beside telemetry the user turned on and see where the telemetry goes), then add it to ' +
        'TELEMETRY_NAMES in src/agents/qwen.rs.',
    )
    status = 1
  }
  if (!found.list) {
    console.error(
      `\nThis package does not mention ${LIST_VARIABLE}. alc relies on it to keep a folder's files from saying ` +
        "where the user's telemetry goes: measure whether it still works, and find another way if it does not.",
    )
    status = 1
  }
  return status
}

if (process.argv[1] === fileURLToPath(import.meta.url)) process.exit(main())
