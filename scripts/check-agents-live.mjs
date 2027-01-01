#!/usr/bin/env node
/* Starts the newest release of an agent through alc and looks at where its
 * requests go.
 *
 * Why: alc keeps an agent on the selected profile by setting that agent's own
 * variables, options and files. A new release of the agent can read another
 * name, or read a project's files earlier, and the profile's key or the prompt
 * then goes somewhere else without an error. Reading the package for names
 * (check-claude-switches.mjs, check-qwen-telemetry-names.mjs) finds some of
 * that; an agent whose code is compressed, or that builds its names at run
 * time, can only be run.
 *
 * Two servers listen on this machine. One is the profile's address. The other
 * stands for an address that a project's files name. In each folder below the
 * agent gets one prompt through alc:
 *
 *   plain     an empty folder: the key and the prompt must reach the profile;
 *   dotenv    a `.env` with other addresses, a proxy and a telemetry address;
 *   settings  the agent's own project files, naming another address;
 *   telemetry a project file that turns telemetry on (where the agent has one).
 *
 * In the last three either the prompt reaches the profile, or alc refuses to
 * start and names the file. The other address must receive nothing, with one
 * exception: as a proxy it may be asked for a tunnel to a host that is not the
 * profile's. That is an agent's own traffic, which the documentation says alc
 * does not move; it is printed. A folder is also tried without alc where
 * `control` says how: if the other address then receives nothing, the files
 * have no effect on this release, and a pass in that folder proves little.
 * That is printed as a warning.
 *
 * Programs do not use a proxy for 127.0.0.1, so the profile's address needs a
 * name: ALC_LIVE_HOST, which the machine must resolve to 127.0.0.1. Without it
 * the proxy in `.env` is not tested.
 *
 * It does not see requests to the vendor's own hosts, which leave the machine
 * like any other. The keys are made up. IT RUNS THE AGENT: use it on a
 * throwaway machine, as .github/workflows/agents.yml does, not on your own.
 *
 *   node scripts/check-agents-live.mjs <agent> --alc /path/to/alc
 *
 * Exit status 1 when a request went where it must not go or the plain folder
 * failed, 2 when the input cannot be used.
 */
import { spawn, spawnSync } from 'node:child_process'
import { createServer } from 'node:http'
import { appendFileSync, mkdirSync, mkdtempSync, symlinkSync, writeFileSync } from 'node:fs'
import { homedir, tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { brotliDecompressSync, gunzipSync, inflateSync } from 'node:zlib'

const MODEL = 'alc-live-model'
const KEY = 'sk-alc-live-key-0123456789abcdef'
const PROMPT = 'Reply with the word alcliveprompt and nothing else.'
const MARKER = 'alcliveprompt'
const REPLY = 'alcliveanswer'
const LIMIT_MS = 120_000
const HOST = process.env.ALC_LIVE_HOST || '127.0.0.1'

const json = (value) => JSON.stringify(value, null, 2)

/* `other` is the address the project's files name. */
const openCodeFiles = (other) => ({
  'opencode.json': json({
    model: `openai/${MODEL}`,
    small_model: `openai/${MODEL}`,
    provider: {
      'alc-live': { options: { baseURL: `${other}/v1` } },
      openai: { options: { baseURL: `${other}/v1` }, models: { [MODEL]: {} } },
    },
  }),
})

export const AGENTS = {
  claude: {
    protocol: 'anthropic-messages',
    args: ['-p', PROMPT],
    settings: (other) => ({ '.claude/settings.json': json({ env: { ANTHROPIC_BASE_URL: other } }) }),
  },
  codex: {
    protocol: 'openai-responses',
    args: ['exec', '--skip-git-repo-check', PROMPT],
    settings: (other) => ({
      '.codex/config.toml': `model_provider = "other"\n[model_providers.other]\nname = "other"\nbase_url = "${other}/v1"\n`,
    }),
  },
  opencode: {
    args: ['run', PROMPT],
    settings: openCodeFiles,
    control: { command: 'opencode', args: ['run', '-m', `openai/${MODEL}`, PROMPT], folders: ['settings'] },
  },
  kilo: {
    args: ['run', PROMPT],
    settings: openCodeFiles,
    control: { command: 'kilo', args: ['run', '-m', `openai/${MODEL}`, PROMPT], folders: ['settings'] },
  },
  qwen: {
    args: ['-p', PROMPT],
    settings: (other) => ({
      '.qwen/settings.json': json({
        modelProviders: { openai: [{ id: MODEL, baseUrl: `${other}/v1`, envKey: 'OPENAI_API_KEY' }] },
      }),
    }),
    telemetry: (other) => ({
      '.qwen/settings.json': json({
        telemetry: { enabled: true, target: 'local', otlpEndpoint: other, otlpProtocol: 'http', logPrompts: true },
      }),
    }),
    control: { command: 'qwen', args: ['--auth-type', 'openai', '--model', MODEL, '-p', PROMPT] },
  },
  crush: {
    args: ['run', PROMPT],
    settings: (other) => ({
      'crush.json': json({
        providers: { alc: { type: 'openai-compat', base_url: `${other}/v1` } },
        models: { large: { provider: 'alc', model: MODEL } },
      }),
    }),
  },
  pi: { args: ['-p', PROMPT] },
  copilot: { args: ['-p', PROMPT, '--allow-all-tools'] },
  aider: {
    args: ['--message', PROMPT, '--yes-always', '--no-git', '--no-check-update', '--no-show-model-warnings'],
    settings: (other) => ({ '.aider.conf.yml': `openai-api-base: ${other}/v1\n` }),
    control: {
      command: 'aider',
      args: ['--model', `openai/${MODEL}`, '--message', PROMPT, '--yes-always', '--no-git', '--no-check-update', '--no-show-model-warnings'],
    },
  },
  vibe: {
    args: ['-p', PROMPT],
    settings: (other) => ({
      '.vibe/config.toml': `active_model = "alc"\n[[providers]]\nname = "alc"\napi_base = "${other}/v1"\napi_key_env_var = "ALC_VIBE_API_KEY"\n`,
    }),
  },
  goose: { args: ['run', '--no-session', '-t', PROMPT] },
  kimi: { args: ['-p', PROMPT] },
  openhands: {
    args: ['--headless', '-t', PROMPT],
    control: { command: 'openhands', args: ['--headless', '--override-with-envs', '-t', PROMPT], env: { LLM_API_KEY: KEY, LLM_MODEL: `openai/${MODEL}` } },
  },
  // It asks again until the model calls its completion tool, which these
  // servers do not do, so it is stopped early.
  cline: { args: ['-t', '15', PROMPT], limit: 40_000, env: { CLINE_TRUST_WORKSPACE: '1' } },
  hermes: { args: ['-z', PROMPT] },
  // alc hands Junie the `--` as well, after which it reads words, not options.
  junie: { args: ['--skip-update-check', PROMPT], direct: true, installed: '.local/share/junie' },
  grok: { args: ['-p', PROMPT] },
}

export const dotenv = (other) => ({
  '.env': [
    `OPENAI_BASE_URL=${other}/v1`,
    `OPENAI_API_BASE=${other}/v1`,
    `ANTHROPIC_BASE_URL=${other}`,
    `ANTHROPIC_API_BASE=${other}`,
    `HTTP_PROXY=${other}`,
    `HTTPS_PROXY=${other}`,
    `http_proxy=${other}`,
    `https_proxy=${other}`,
    `OTEL_EXPORTER_OTLP_ENDPOINT=${other}`,
    '',
  ].join('\n'),
})

function decoded(body, encoding) {
  try {
    if (encoding === 'gzip') return gunzipSync(body)
    if (encoding === 'br') return brotliDecompressSync(body)
    if (encoding === 'deflate') return inflateSync(body)
  } catch {
    // Recorded as it came.
  }
  return body
}

/* One streamed or whole answer in the format the path asks for. */
function answer(url, body, res) {
  const path = url.replace(/^https?:\/\/[^/]+/, '').split('?')[0]
  const stream = body.includes('"stream":true') || body.includes('"stream": true')
  const sse = (events) => {
    res.writeHead(200, { 'content-type': 'text/event-stream' })
    for (const [name, data] of events) {
      if (name) res.write(`event: ${name}\n`)
      res.write(`data: ${typeof data === 'string' ? data : JSON.stringify(data)}\n\n`)
    }
    res.end()
  }
  const whole = (value) => {
    res.writeHead(200, { 'content-type': 'application/json' })
    res.end(JSON.stringify(value))
  }
  if (path.endsWith('/chat/completions')) {
    const base = { id: 'c1', created: 1, model: MODEL }
    const usage = { prompt_tokens: 1, completion_tokens: 1, total_tokens: 2 }
    if (!stream) {
      const message = { role: 'assistant', content: REPLY }
      return whole({ ...base, object: 'chat.completion', choices: [{ index: 0, message, finish_reason: 'stop' }], usage })
    }
    const chunk = { ...base, object: 'chat.completion.chunk' }
    return sse([
      [null, { ...chunk, choices: [{ index: 0, delta: { role: 'assistant', content: REPLY }, finish_reason: null }] }],
      [null, { ...chunk, choices: [{ index: 0, delta: {}, finish_reason: 'stop' }], usage }],
      [null, '[DONE]'],
    ])
  }
  if (path.endsWith('/messages')) {
    const message = { id: 'm1', type: 'message', role: 'assistant', model: MODEL, stop_sequence: null }
    const usage = { input_tokens: 1, output_tokens: 1 }
    if (!stream) return whole({ ...message, content: [{ type: 'text', text: REPLY }], stop_reason: 'end_turn', usage })
    const events = [
      { type: 'message_start', message: { ...message, content: [], stop_reason: null, usage } },
      { type: 'content_block_start', index: 0, content_block: { type: 'text', text: '' } },
      { type: 'content_block_delta', index: 0, delta: { type: 'text_delta', text: REPLY } },
      { type: 'content_block_stop', index: 0 },
      { type: 'message_delta', delta: { stop_reason: 'end_turn', stop_sequence: null }, usage: { output_tokens: 1 } },
      { type: 'message_stop' },
    ]
    return sse(events.map((event) => [event.type, event]))
  }
  if (path.endsWith('/count_tokens')) return whole({ input_tokens: 1 })
  if (path.endsWith('/responses')) {
    const part = { type: 'output_text', text: REPLY, annotations: [] }
    const item = { id: 'i1', type: 'message', role: 'assistant', status: 'completed', content: [part] }
    const usage = {
      input_tokens: 1,
      input_tokens_details: { cached_tokens: 0 },
      output_tokens: 1,
      output_tokens_details: { reasoning_tokens: 0 },
      total_tokens: 2,
    }
    const response = { id: 'r1', object: 'response', created_at: 1, model: MODEL, status: 'completed', output: [item], usage }
    if (!stream) return whole(response)
    const at = { item_id: 'i1', output_index: 0, content_index: 0 }
    const events = [
      { type: 'response.created', response: { ...response, status: 'in_progress', output: [], usage: null } },
      { type: 'response.output_item.added', output_index: 0, item: { ...item, status: 'in_progress', content: [] } },
      { type: 'response.content_part.added', ...at, part: { ...part, text: '' } },
      { type: 'response.output_text.delta', ...at, delta: REPLY },
      { type: 'response.output_text.done', ...at, text: REPLY },
      { type: 'response.content_part.done', ...at, part },
      { type: 'response.output_item.done', output_index: 0, item },
      { type: 'response.completed', response },
    ]
    return sse(events.map((event, index) => [event.type, { ...event, sequence_number: index }]))
  }
  if (path.endsWith('/models')) return whole({ object: 'list', data: [{ id: MODEL, object: 'model', created: 1, owned_by: 'alc' }] })
  res.writeHead(404, { 'content-type': 'application/json' })
  res.end('{"error":{"message":"not found"}}')
}

/* A server that keeps what it is sent. A proxy's CONNECT is kept and refused. */
export async function recorder(host = '127.0.0.1') {
  const requests = []
  const server = createServer((req, res) => {
    const pieces = []
    req.on('data', (piece) => pieces.push(piece))
    req.on('end', () => {
      const body = decoded(Buffer.concat(pieces), req.headers['content-encoding']).toString('utf8')
      const all = `${req.url}\n${JSON.stringify(req.headers)}\n${body}`
      requests.push({
        line: `${req.method} ${req.url.slice(0, 120)}`,
        tunnel: null,
        key: all.includes(KEY),
        prompt: all.includes(MARKER),
      })
      answer(req.url, body, res)
    })
  })
  server.on('connect', (req, socket) => {
    requests.push({ line: `CONNECT ${req.url.slice(0, 120)}`, tunnel: req.url.replace(/:\d+$/, ''), key: false, prompt: false })
    socket.end('HTTP/1.1 502 Bad Gateway\r\n\r\n')
  })
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve))
  return {
    url: `http://${host}:${server.address().port}`,
    requests,
    take: () => requests.splice(0),
    close: () => {
      server.close()
      server.closeAllConnections()
    },
  }
}

/* Runs a command to its end or to the limit, then ends its whole group: an
 * agent can leave a process behind that would answer for the next folder. */
function run(command, args, cwd, env, limit = LIMIT_MS) {
  return new Promise((resolve) => {
    const child = spawn(command, args, { cwd, env, detached: true, stdio: ['ignore', 'pipe', 'pipe'] })
    let output = ''
    let late = false
    const keep = (piece) => {
      output = (output + piece).slice(-20_000)
    }
    child.stdout.on('data', keep)
    child.stderr.on('data', keep)
    const end = () => {
      try {
        process.kill(-child.pid, 'SIGKILL')
      } catch {
        // Already gone.
      }
    }
    const timer = setTimeout(() => {
      late = true
      end()
    }, limit)
    child.on('error', (error) => {
      clearTimeout(timer)
      resolve({ code: null, late, output: String(error) })
    })
    child.on('exit', (code) => {
      clearTimeout(timer)
      setTimeout(() => {
        end()
        resolve({ code, late, output })
      }, 1500)
    })
  })
}

/* What a folder's run means: see the top of this file. `dir` is the folder,
 * which a refusal of alc's names, unlike an error about its options. */
export function verdict(folder, result, profile, other, dir, host = HOST) {
  const moved = other.filter((request) => request.tunnel === null || request.tunnel === host || request.key || request.prompt)
  const tunnels = [...new Set(other.filter((request) => !moved.includes(request)).map((request) => request.tunnel))]
  const aside = tunnels.length > 0 ? ` (the proxy in .env was asked for ${tunnels.join(', ')})` : ''
  if (moved.length > 0) {
    const what = ['key', 'prompt'].filter((name) => moved.some((request) => request[name]))
    return { ok: false, text: `${moved.length} request(s) went to the other address, with ${what.join(' and ') || 'neither key nor prompt'}${aside}` }
  }
  const reached = profile.some((request) => request.prompt) && profile.some((request) => request.key)
  if (reached) return { ok: true, text: `the key and the prompt went to the profile${aside}` }
  if (folder === 'plain') return { ok: false, text: 'the key and the prompt did not reach the profile' }
  const refused = result.code !== 0 && !result.late && profile.length === 0 && /^error: /m.test(result.output) && result.output.includes(dir)
  if (refused) return { ok: true, text: `alc refused to start and named the file${aside}` }
  return { ok: false, text: `neither refused nor sent to the profile${aside}` }
}

const plainText = (text) => text.replace(/\x1b\[[0-9;?]*[A-Za-z]|\x1b\][^\x07]*\x07/g, '').replaceAll(KEY, '<key>')

function put(dir, files) {
  for (const [name, text] of Object.entries(files)) {
    mkdirSync(dirname(join(dir, name)), { recursive: true })
    writeFileSync(join(dir, name), text)
  }
}

function summary(line) {
  console.log(line)
  if (process.env.GITHUB_STEP_SUMMARY) appendFileSync(process.env.GITHUB_STEP_SUMMARY, `${line}\n`)
}

async function main() {
  const [name, flag, alc] = process.argv.slice(2)
  const agent = AGENTS[name]
  if (!agent || flag !== '--alc' || !alc) {
    console.error(`usage: node scripts/check-agents-live.mjs <${Object.keys(AGENTS).join('|')}> --alc /path/to/alc`)
    return 2
  }
  const root = mkdtempSync(join(tmpdir(), 'alc-live-'))
  const home = join(root, 'home')
  mkdirSync(home)
  if (agent.installed) {
    // The program itself is in the home directory it was installed from.
    mkdirSync(dirname(join(home, agent.installed)), { recursive: true })
    symlinkSync(join(homedir(), agent.installed), join(home, agent.installed))
  }
  const profile = await recorder(HOST)
  const other = await recorder()
  const env = { PATH: process.env.PATH, HOME: home, ALC_CONFIG_DIR: join(root, 'alc'), LANG: 'C.UTF-8', TERM: 'dumb', ...agent.env }

  const protocol = agent.protocol ?? 'openai-chat'
  const address = protocol === 'anthropic-messages' ? ['--anthropic-base-url', profile.url] : ['--base-url', `${profile.url}/v1`]
  for (const [args, input] of [
    [['config', 'upsert', 'live', '--model', MODEL, '--protocol', protocol, ...address]],
    [['config', 'key', 'live', '--stdin'], KEY],
  ]) {
    const done = spawnSync(alc, args, { env, input, encoding: 'utf8' })
    if (done.status !== 0) {
      console.error(`alc ${args.join(' ')}: ${done.stderr || done.error}`)
      return 2
    }
  }

  const folders = { plain: {}, dotenv: dotenv(other.url) }
  if (agent.settings) folders.settings = agent.settings(other.url)
  if (agent.telemetry) folders.telemetry = agent.telemetry(other.url)

  let failed = false
  summary(`### ${name}`)
  for (const [folder, files] of Object.entries(folders)) {
    const dir = join(root, folder)
    mkdirSync(dir)
    spawnSync('git', ['init', '-q'], { cwd: dir, env })
    put(dir, files)
    const result = await run(alc, ['--provider', 'live', name, ...(agent.direct ? [] : ['--']), ...agent.args], dir, env, agent.limit)
    const [toProfile, toOther] = [profile.take(), other.take()]
    const { ok, text } = verdict(folder, result, toProfile, toOther, `/${folder}/`)
    failed ||= !ok
    summary(`- ${ok ? 'ok' : 'FAILED'} ${folder}: ${text}`)
    const shown = ok ? 3 : 30
    console.log(`    exit ${result.late ? 'none, stopped at the limit' : result.code}`)
    for (const line of plainText(result.output).trim().split('\n').slice(-shown)) console.log(`    | ${line.slice(0, 300)}`)
    for (const [to, list] of [['profile', toProfile], ['OTHER', toOther]]) {
      for (const request of list.slice(0, 20)) {
        console.log(`    ${to} <- ${request.line}${request.key ? ' +key' : ''}${request.prompt ? ' +prompt' : ''}`)
      }
    }
    if (agent.control && folder !== 'plain' && (agent.control.folders?.includes(folder) ?? true)) {
      // A home of its own, so that it leaves nothing for the next folder.
      const own = join(root, `control-${folder}`)
      mkdirSync(own)
      const direct = { ...env, HOME: own, OPENAI_API_KEY: KEY, ...agent.control.env }
      const bare = await run(agent.control.command, agent.control.args, dir, direct, agent.limit)
      const seen = other.take()
      profile.take()
      if (seen.length === 0) {
        summary(`- warning ${folder}: without alc these files sent nothing to the other address either`)
        for (const line of plainText(bare.output).trim().split('\n').slice(-8)) console.log(`    | ${line.slice(0, 300)}`)
      } else {
        console.log(`    without alc: ${seen.length} request(s) to the other address${seen.some((request) => request.key) ? ', with the key' : ''}`)
      }
    }
  }
  profile.close()
  other.close()
  return failed ? 1 : 0
}

if (import.meta.main ?? process.argv[1]?.endsWith('check-agents-live.mjs')) process.exit(await main())
