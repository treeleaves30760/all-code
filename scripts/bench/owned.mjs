/* The benchmarks' safety rules, for Node scripts: the sandbox and the
 * process-stopping rule of BenchSafety.ps1, through owned-processes.ps1, so
 * both kinds of script obey exactly the same code.
 *
 *   sandboxEnv(root, base)   New-BenchSandbox under `root` applied to a copy of
 *                            `base` (every ALC_*_BIN and ALC_PAIRMUX a stub, a
 *                            throwaway home, APPDATA and LOCALAPPDATA), with any
 *                            ANTHROPIC_/OPENAI_/ALC_REMOTE_/PAIRMUX_ variable
 *                            dropped. Returns the environment.
 *   safetyProblems(env)      Get-BenchSafetyProblems run in `env`: every reason it
 *                            could start a real tool or touch a real home ([] if safe).
 *   ticksNow(marginMs)       now, as UTC .NET ticks (string), minus a margin.
 *   adopt(since, processes)  [{ id, root?, label? }] -> records with startTicks, or refused.
 *   stopOwned(records)       stops each record only if its PID still names the
 *                            process with that start time; returns outcomes.
 *   sweep({ since, root, inside, stop }) every process started since `since`
 *                            that runs from under `root` or names an `inside`
 *                            directory, except this process and its ancestors;
 *                            with `stop`, each stopped by the same rule.
 *
 * A process is never stopped by a bare PID (`process.kill`): see
 * Stop-BenchProcess in BenchSafety.ps1.
 */
import { execFileSync } from 'node:child_process';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const quote = (text) => `'${String(text).replace(/'/g, "''")}'`;

function powershell(command, env = process.env) {
  return execFileSync('powershell.exe', ['-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-Command', command], {
    env,
    encoding: 'utf8',
    maxBuffer: 16 * 1024 * 1024,
  });
}

function owned(action, spec) {
  const out = execFileSync(
    'powershell.exe',
    ['-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-File', path.join(here, 'owned-processes.ps1'), '-Action', action],
    { env: { ...process.env, OWNED_SPEC: JSON.stringify(spec) }, encoding: 'utf8', maxBuffer: 16 * 1024 * 1024 },
  ).trim();
  return out ? JSON.parse(out) : [];
}

export function sandboxEnv(root, base = process.env) {
  const sandbox = JSON.parse(
    powershell(`. ${quote(path.join(here, 'BenchSafety.ps1'))}; New-BenchSandbox -Dir ${quote(root)} | ConvertTo-Json`),
  );
  const env = { ...base };
  for (const name of Object.keys(env)) {
    if (/^(ANTHROPIC_|OPENAI_|ALC_REMOTE_|PAIRMUX_|ALC_.*_BIN$|ALC_PAIRMUX$)/i.test(name)) delete env[name];
  }
  for (const [name, value] of Object.entries(sandbox)) {
    // Windows environment names are case-insensitive; drop any other spelling.
    for (const other of Object.keys(env)) if (other !== name && other.toLowerCase() === name.toLowerCase()) delete env[other];
    if (value === '') delete env[name];
    else env[name] = value;
  }
  return env;
}

export function safetyProblems(env, skip = []) {
  const skipList = skip.length ? `-Skip @(${skip.map(quote).join(', ')})` : '';
  const out = powershell(
    `. ${quote(path.join(here, 'BenchSafety.ps1'))}; ConvertTo-Json -InputObject @(Get-BenchSafetyProblems ${skipList}) -Compress`,
    env,
  ).trim();
  return out ? JSON.parse(out) : [];
}

export function ticksNow(marginMs = 0) {
  return (BigInt(Date.now() - marginMs) * 10000n + 621355968000000000n).toString();
}

export const adopt = (since, processes) => owned('adopt', { since, processes });
export const stopOwned = (records) => owned('stop', { processes: records });
export const sweep = ({ since, root, inside = [], stop = false }) =>
  owned('sweep', { since, root, inside, self: process.pid, stop });
