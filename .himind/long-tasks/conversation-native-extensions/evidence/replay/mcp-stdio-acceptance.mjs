import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { createInterface } from 'node:readline';
import { writeFileSync } from 'node:fs';
import { resolve } from 'node:path';

const [repo, date, entryId] = process.argv.slice(2);
const root = 'G:/HiMindAgentBuilds/conversation-native-extensions/desktop';
const env = { ...process.env, HIMIND_AGENT_HOME: root + '/agent-home',
  HIMIND_AGENT_PROFILE: 'conversation-native-extensions', HIMIND_MCP_TRANSPORT: 'direct',
  HIMIND_MCP_DEFAULT_ACTIVATE: 'work-log.entry.read', TEMP: root + '/temp', TMP: root + '/temp' };
const executable = root + '/app/himind-agent.exe';
const child = spawn(executable, ['--mcp'], { env, cwd: root + '/workspace', windowsHide: true, stdio: ['pipe', 'pipe', 'pipe'] });
const messages = createInterface({ input: child.stdout });
const evidence = { command: [executable, '--mcp'], requests: [], responses: [], stderr: [] };
child.stderr.setEncoding('utf8').on('data', text => evidence.stderr.push(text));
const requests = new Map();
messages.on('line', line => {
  try {
    const json = JSON.parse(line);
    evidence.responses.push(json);
    requests.get(json.id)?.(json);
  } catch (failure) { evidence.stderr.push(String(failure)); }
});
let id = 0;
async function rpc(method, params) {
  const request = { jsonrpc: '2.0', id: ++id, method, params };
  evidence.requests.push(request);
  return new Promise((accept, reject) => {
    const timeout = setTimeout(() => reject(new Error(method + ' timed out')), 18000);
    requests.set(request.id, reply => {
      clearTimeout(timeout);
      requests.delete(request.id);
      reply.error ? reject(new Error(JSON.stringify(reply.error))) : accept(reply.result);
    });
    child.stdin.write(JSON.stringify(request) + '\n');
  });
}
try {
  await rpc('initialize', { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'himind-conversation-extension-acceptance', version: '1.0.0' } });
  child.stdin.write(JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized', params: {} }) + '\n');
  const list = await rpc('tools/list', {});
  assert.ok(list.tools.some(tool => tool.name === 'work-log.entry.read'));
  const denied = await rpc('tools/call', { name: 'work-log.entry.upsert', arguments: {} });
  assert.equal(denied.isError, true);
  const readback = await rpc('tools/call', { name: 'work-log.entry.read', arguments: { log_root: root + '/logs', date } });
  assert.notEqual(readback.isError, true, JSON.stringify(readback));
  assert.ok((readback.structuredContent?.entries ?? JSON.parse(readback.content[0].text).entries).some(entry => entry.entry_id === entryId));
  console.log(JSON.stringify({ mcp: 'stdio', active: 'work-log.entry.read', denied: 'work-log.entry.upsert', entryId }));
} finally {
  child.stdin.end();
  child.kill();
  writeFileSync(resolve(repo, '.himind/long-tasks/conversation-native-extensions/evidence/mcp-stdio-work-log.json'), JSON.stringify(evidence, null, 2));
}
