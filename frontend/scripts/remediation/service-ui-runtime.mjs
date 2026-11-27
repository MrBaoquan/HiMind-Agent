import { execFileSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, realpathSync, statSync } from 'node:fs';
import { dirname, isAbsolute, relative, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';

export const workspace = resolve(dirname(fileURLToPath(import.meta.url)), '../../..');

export function validateRuntimeLocation(location, candidateRoot = workspace) {
  if (!location || !isAbsolute(location)) {
    throw new Error('SERVICE_UI_RUNTIME_ROOT must name an existing host-provided, explicitly authorized absolute output directory; no reports/service-ui fallback is permitted.');
  }
  const output = resolve(location);
  const candidate = resolve(candidateRoot);
  for (const [parent, child] of [[candidate, output], [output, candidate]]) {
    const suffix = relative(parent, child);
    if (!suffix || (!isAbsolute(suffix) && suffix !== '..' && !suffix.startsWith(`..${sep}`))) {
      throw new Error('SERVICE_UI_RUNTIME_ROOT must be independent of the workspace, not its ancestor or descendant.');
    }
  }
  return output;
}

export function requireRuntimeRoot() {
  const requested = validateRuntimeLocation(process.env.SERVICE_UI_RUNTIME_ROOT);
  const canonical = realpathSync(requested);
  validateRuntimeLocation(canonical, realpathSync(workspace));
  if (!statSync(canonical).isDirectory()) throw new Error('SERVICE_UI_RUNTIME_ROOT is not a directory.');
  return canonical;
}

function windowsShortDirectory(directory) {
  // Chromium profile names can exceed MAX_PATH. Ask Windows for the short
  // alias of the same directory without looking for Python (or a shell) on PATH.
  const shell = resolve(process.env.SystemRoot, 'System32/WindowsPowerShell/v1.0/powershell.exe');
  const short = execFileSync(shell, [
    '-NoProfile', '-NonInteractive', '-Command',
    "$ErrorActionPreference = 'Stop'; [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false); (New-Object -ComObject Scripting.FileSystemObject).GetFolder($env:HIMIND_TEST_TEMP_PATH).ShortPath",
  ], {
    encoding: 'utf8', windowsHide: true, timeout: 10000,
    env: { ...process.env, HIMIND_TEST_TEMP_PATH: directory },
  }).trimEnd();
  if (!isAbsolute(short) || relative(realpathSync.native(directory), realpathSync.native(short))) {
    throw new Error('The Windows short path must resolve to the same browser temporary directory.');
  }
  return short;
}

export function createRuntime(kind, { shortTemporary = false } = {}) {
  const hostRoot = requireRuntimeRoot();
  // Host roots already include two content hashes. Leave room for the browser's
  // own profile/artifact names on Windows, without moving outside that root.
  const directory = mkdtempSync(resolve(hostRoot, `${kind.slice(0, 1)}-`));
  const temporary = resolve(directory, 't');
  const cache = resolve(directory, 'v');
  mkdirSync(temporary);
  mkdirSync(cache);
  const processTemporary = shortTemporary && process.platform === 'win32'
    ? windowsShortDirectory(temporary)
    : temporary;
  Object.assign(process.env, {
    TEMP: processTemporary,
    TMP: processTemporary,
    TMPDIR: processTemporary,
    npm_config_cache: resolve(directory, 'npm-cache'),
    npm_config_update_notifier: 'false',
  });
  console.log(`SERVICE_UI_RUNTIME_DIRECTORY=${directory}`);
  return { directory, temporary, cache };
}
