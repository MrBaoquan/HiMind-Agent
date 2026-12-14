import assert from 'node:assert/strict';
import { execFileSync, spawn } from 'node:child_process';
import { createHash, randomUUID } from 'node:crypto';
import { closeSync, existsSync, openSync, readFileSync } from 'node:fs';
import { mkdir, readFile, writeFile } from 'node:fs/promises';
import { createServer } from 'node:http';
import { basename, resolve } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { chromium } from 'playwright';

const [binaryPath, evidencePath] = process.argv.slice(2);
assert.equal(process.platform, 'win32');
assert.ok(binaryPath && evidencePath, 'Supply a development binary and evidence directory');
const binary = resolve(binaryPath);
assert.equal(basename(binary).toLowerCase(), 'himind-agent.exe');
const evidence = resolve(evidencePath);
const root = resolve(evidence, randomUUID());
const profile = 'conversation-workbench-e2e';
await mkdir(root, { recursive: true });
const report = { profile, binary, sha256: createHash('sha256').update(await readFile(binary)).digest('hex'), results: [] };
const stamp = randomUUID();
const reports = [];
const systemRequests = [];
const resultFile = resolve(root, 'workspace', 'fixture-result.txt');
const site = createServer((request, response) => {
  const path = new URL(request.url, 'http://localhost').pathname;
  if (path === '/redirect') { response.writeHead(302, { Location: '/first' }).end(); return; }
  if (path === '/observe' && request.method === 'POST') {
    let data = '';
    request.on('data', chunk => { data += chunk; });
    request.on('end', () => { reports.push(JSON.parse(data)); response.writeHead(204).end(); });
    return;
  }
  if (path === '/system-browser') systemRequests.push(request.headers['user-agent']);
  const resolved = existsSync(resultFile) && readFileSync(resultFile, 'utf8').trim() === 'ORCHID-6853 SILVER-2749';
  response.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-store' });
  response.end(`<!doctype html><meta name="viewport" content="width=device-width,initial-scale=1"><title>WebView2 fixture</title>
    <style>body{margin:0} main{height:1900px;padding:16px} #needle{margin-top:730px}</style>
    <main><h1>${path === '/second' ? 'Second document' : 'First document'}</h1>
    <p>Screenshot reference code: ORCHID-6853</p>
    <output>${resolved ? 'Accepted workspace update' : 'Awaiting workspace update'}</output>
    <a href="/second">Next</a><input aria-label="Browser automation input"><button type="button">Confirm browser automation</button>
    <h2 id="needle">Workbench test needle</h2></main>
    <script>
      const key = ${JSON.stringify(stamp)};
      const observe = () => fetch('/observe', {method:'POST',body:JSON.stringify({path:location.pathname,
        width:innerWidth,scroll:scrollY,tauri:typeof window.__TAURI_INTERNALS__,result:document.querySelector('output').textContent,
        nativeMessage:typeof window.chrome?.webview?.postMessage,
        hostMarker:localStorage.getItem(key)})});
      window.addEventListener('load',observe);
      window.addEventListener('resize',observe);
      window.addEventListener('scroll',observe);
      document.querySelector('button').addEventListener('click', () => fetch('/observe', {method:'POST',
        body:JSON.stringify({path:location.pathname, browserAction:document.querySelector('input').value})}));
      localStorage.setItem(key, 'child');
    </script>`);
});
const listen = server => new Promise(resolve => server.listen(0, '127.0.0.1', () => resolve(server.address().port)));
async function freePort() {
  const socket = createServer();
  const port = await listen(socket);
  await new Promise((resolve, reject) => socket.close(error => error ? reject(error) : resolve()));
  return port;
}
const origin = `http://127.0.0.1:${await listen(site)}`;
const [debugPort, localPort] = await Promise.all([freePort(), freePort()]);
const debug = `http://127.0.0.1:${debugPort}`;
let agent, exited;
function launchAgent() {
  const output = openSync(resolve(root, 'agent.log'), 'a');
  try {
    agent = spawn(binary, ['--profile', profile, '--mode', 'independent', '--local-app', '--local-port', String(localPort), '--show'], {
      env: { ...process.env, HIMIND_AGENT_HOME: resolve(root, 'home'),
        WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${debugPort} --remote-debugging-address=127.0.0.1` },
      windowsHide: true,
      stdio: ['ignore', output, output],
    });
    agent.once('error', error => { report.launchError = error.message; });
    exited = new Promise(resolve => agent.once('close', resolve));
  } finally {
    closeSync(output);
  }
}
launchAgent();

async function until(probe, description, timeout = 15000) {
  const end = Date.now() + timeout;
  do {
    if (agent.exitCode !== null || report.launchError) throw new Error('Development Agent exited before ' + description);
    const value = await probe();
    if (value) return value;
    await delay(100);
  } while (Date.now() < end);
  assert.fail('Timed out waiting for ' + description);
}

let browser, page;
async function checkWorkbenchUi(page, invoke, session, model) {
  const reopen = process.env.HIMIND_WORKBENCH_E2E_RESTART === '1';
  const inbox = () => invoke('inbox.list', { session_id: session });
  const message = () => page.getByRole('textbox', { name: '消息', exact: true });
  const button = name => page.getByRole('button', { name, exact: true });
  const selectConversation = () => page.locator('[data-session-row=' + JSON.stringify(session) + ']').first().click();
  if (reopen) {
    await invoke('send', { session_id: session, request_id: randomUUID(), model_id: model,
      content: 'Write a 150-word account of how the first public railway worked. Use no tools.' });
    const active = await until(async () => (await inbox()).active_turn_id, 'turn that can be interrupted', 90000);
    await invoke('interrupt', { session_id: session, expected_turn_id: active }).catch(error => {
      if (!String(error).includes('CODEX_RPC_REJECTED')) throw error;
      console.log('The runner rejected the interrupt RPC. Checking the persisted pause and terminal state.');
    });
    await until(async () => {
      const state = await inbox();
      return state.paused_reason === 'interrupted' && !state.active_turn_id;
    }, 'paused FIFO after native interrupt', 90000);
  }
  await page.reload();
  await selectConversation();
  await message().waitFor();
  const toggle = button('打开右侧栏');
  if (await toggle.getAttribute('aria-expanded') !== 'true') await toggle.click();
  const splitter = page.getByRole('separator', { name: '调整结果审阅宽度' });
  const { original, min, max } = await splitter.evaluate(node => ({
    original: Number(node.getAttribute('aria-valuenow')),
    min: Number(node.getAttribute('aria-valuemin')),
    max: Number(node.getAttribute('aria-valuemax')),
  }));
  const widen = max - original >= original - min;
  const distance = Math.min(48, widen ? max - original : original - min);
  assert.ok(distance > 0, 'the current window leaves room to resize the workbench');
  const splitterBox = await splitter.boundingBox();
  const startX = splitterBox.x + splitterBox.width / 2;
  const startY = splitterBox.y + splitterBox.height / 2;
  await page.mouse.move(startX, startY);
  await page.mouse.down();
  await page.mouse.move(startX + (widen ? -distance : distance), startY, { steps: 8 });
  await page.mouse.up();
  await until(async () => {
    const resized = Number(await splitter.getAttribute('aria-valuenow'));
    return widen ? resized > original : resized < original;
  }, 'dragging the real divider resizes the workbench');
  console.log('Resized real Windows workbench via pointer');
  await button('浏览器').click();
  const navigate = async url => {
    const field = page.getByRole('textbox', { name: '网页地址' });
    await field.fill(url);
    await field.press('Enter');
  };
  const external = origin + '/system-browser';
  await navigate(external);
  await until(() => systemRequests.length === 1, 'browser tab visits external-launch fixture');
  await button('在系统浏览器中打开').click();
  await until(() => systemRequests.length > 1, 'Windows default browser visits the same URL', 30000);
  console.log('Windows default browser reached the fixture');
  await navigate(origin + '/first');
  await button('切换到手机视口').click();
  await page.locator('.conversation-native-browser-viewport[data-mobile="true"]').waitFor();
  const zoom = page.getByRole('combobox', { name: '网页缩放' });
  await zoom.selectOption('125');
  await zoom.selectOption('100');
  await button('在网页中查找').click();
  assert.equal(await page.getByRole('textbox', { name: '查找网页文字' }).evaluate(node => node === document.activeElement), true);
  await page.getByRole('textbox', { name: '查找网页文字' }).press('Escape');
  await button('批注网页').click();
  const capture = page.getByRole('dialog', { name: '网页批注' });
  await capture.getByRole('button', { name: '框选区域' }).click();
  const image = capture.getByRole('img', { name: '当前网页可视区' });
  await image.evaluate(node => node.decode());
  const screenshot = await image.boundingBox();
  await page.mouse.move(screenshot.x + screenshot.width * .06, screenshot.y + screenshot.height * .03);
  await page.mouse.down();
  await page.mouse.move(screenshot.x + screenshot.width * .86, screenshot.y + screenshot.height * .43, {steps: 8});
  await page.mouse.up();
  await capture.getByRole('textbox', { name: '网页批注内容' }).fill('请读出截图里的参考码。');
  assert.equal(await capture.getByRole('checkbox', { name: '随消息附上截图' }).isChecked(), true);
  await capture.getByRole('button', { name: '加入对话草稿' }).click();
  const cards = page.getByRole('group', { name: '对话草稿批注' });
  await cards.getByText('请读出截图里的参考码。', { exact: true }).waitFor();
  await button('新建标签页').click();
  await page.getByRole('menuitem', { name: '变更', exact: true }).click();
  const changes = page.getByRole('region', { name: '文件变更' });
  await changes.getByRole('button', { name: '工作区变更', exact: true }).click();
  const line = changes.getByRole('button', { name: '批注修改后第 1 行', exact: true });
  await line.click();
  await changes.getByRole('textbox', { name: '批注内容' }).fill('请写出这行新增的值。');
  await changes.getByRole('button', { name: '加入对话草稿' }).click();
  await message().fill('Write fixture-result.txt in the workspace with one line: the reference code visible in the image, a space, then the new value in the Git diff comment. Reply with the same line.');
  await cards.getByText('预览将发送的文字', { exact: true }).click();
  const preview = await cards.locator('pre').textContent();
  assert.match(preview, /SILVER-2749/);
  assert.match(preview, /请读出截图里的参考码/);
  assert.ok(!preview.includes('ORCHID-6853'), 'the image code must be absent from the submitted text');
  await page.screenshot({ path: resolve(root, 'joint-comment-preview.png') });

  const snapshot = async id => invoke('events', { session_id: id, direction: 'latest', limit: 100 });
  await button('发送').click();
  let request;
  if (reopen) {
    const queued = await until(async () => (await inbox()).items.find(item => item.content === preview), 'joint submission in the paused FIFO');
    assert.equal(queued.had_attachments, true);
    assert.equal(queued.state, 'queued');
    request = queued.request_id;
    assert.ok(request);
    agent.kill();
    await exited;
    await browser.close().catch(() => {});
    launchAgent();
    page = await connect();
    const recovered = (await inbox()).items.filter(item => item.request_id === request);
    assert.equal(recovered.length, 1);
    assert.equal(recovered[0].state, 'queued');
    assert.equal(recovered[0].had_attachments, true);
    assert.equal(recovered[0].content, preview);
    const receipt = await invoke('request.get', { request_id: request });
    assert.equal(receipt.result.state, 'queued');
    await selectConversation();
    await invoke('inbox.resume', { session_id: session });
    console.log('Restart recovered the original queued receipt and a single encrypted screenshot submission');
  }
  const submitted = await until(async () => {
    const events = (await snapshot(session)).events;
    return events.find(row => row.event.event_type === 'message.user' && row.event.payload.content === preview);
  }, 'real Codex receives the exact combined message', 90000);
  const expectedResult = /ORCHID-6853.*SILVER-2749/s;
  await until(async () => {
    const { events } = await snapshot(session);
    return events.some(({ event }) => event.turn_id === submitted.event.turn_id
      && event.event_type === 'message.assistant' && expectedResult.test(event.payload.content));
  }, 'real Codex records the answer in the original turn', 120000);
  const latest = button('返回最新消息');
  if (await latest.isVisible()) await latest.click();
  await page.getByRole('log', { name: '对话消息' }).getByText(expectedResult).waitFor();
  assert.equal((await readFile(resultFile, 'utf8')).trim(), 'ORCHID-6853 SILVER-2749');
  if (request) {
    await until(async () => (await invoke('request.get', { request_id: request })).result?.state === 'completed', 'original restarted receipt completes');
    assert.equal((await snapshot(session)).events.filter(row => row.event.event_type === 'message.user' && row.event.payload.content === preview).length, 1);
    report.results.push('The pending image and original request survive an Agent restart and are dispatched once');
  }
  if (reopen) {
    const toggle = button('打开右侧栏');
    if (await toggle.getAttribute('aria-expanded') !== 'true') await toggle.click();
    await button('浏览器').click();
    await navigate(origin + '/first');
    await button('刷新网页').waitFor();
    await until(async () => await button('刷新网页').isEnabled(), 'reopened browser page');
  } else {
    await page.getByRole('tablist', { name: '已打开的标签页' }).getByRole('tab', { name: new URL(origin).host }).click();
  }
  const refreshBefore = reports.length;
  await button('刷新网页').click();
  await until(() => reports.slice(refreshBefore).some(entry => entry.path === '/first' && entry.result === 'Accepted workspace update'), 'reload the annotated page after Codex updates the workspace');
  await button('会话操作').click();
  await page.getByRole('menuitem', { name: '新建侧会话', exact: true }).click();
  const side = page.getByRole('region', { name: '侧会话对话' });
  await side.getByRole('textbox', { name: '侧会话消息' }).fill('Reply exactly WORKBENCH-SIDE-4381.');
  await side.getByRole('button', { name: '发送', exact: true }).click();
  const reply = side.getByText('WORKBENCH-SIDE-4381', { exact: true });
  await reply.waitFor({ timeout: 90000 });
  assert.ok(!(await message().inputValue()).includes('WORKBENCH-SIDE-4381'));
  await reply.hover();
  await reply.locator('xpath=ancestor::article').getByRole('button', { name: /带回/ }).click();
  await until(async () => (await message().inputValue()).includes('WORKBENCH-SIDE-4381'), 'explicit side-chat result returned to the source draft');
  await page.screenshot({ path: resolve(root, 'side-chat-bring-back.png') });
  report.results.push('Native workbench divider, Windows browser, mobile zoom and focus, image/Diff joint reply, reload and side-chat bring-back pass');
}

async function connect() {
  const health = await until(() => fetch(`http://127.0.0.1:${localPort}/health`).then(r => r.ok && r.json()).catch(() => null), 'local health', 45000);
  assert.equal(health.profile, profile);
  assert.equal(resolve(health.executable_path).toLowerCase(), binary.toLowerCase());
  const isHostUrl = url => /^(https?:\/\/tauri\.localhost|tauri:\/\/localhost)(?:\/|$)/.test(url);
  await until(async () => {
    const targets = await fetch(`${debug}/json/list`).then(r => r.ok ? r.json() : []).catch(() => []);
    report.targets = targets.map(({ url, type }) => ({ url, type }));
    return targets.some(target => target.type === 'page' && isHostUrl(target.url));
  }, 'WebView2 CDP main target', 45000);
  browser = await chromium.connectOverCDP(debug);
  page = await until(async () => {
    const candidates = browser.contexts().flatMap(context => context.pages()).filter(candidate => isHostUrl(candidate.url()));
    for (const candidate of candidates) {
      const label = await candidate.evaluate(() => window.__TAURI_INTERNALS__?.metadata?.currentWindow?.label).catch(() => undefined);
      if (label === 'main') return candidate;
    }
  }, 'main WebView2');
  await page.waitForFunction(() => typeof window.__TAURI_INTERNALS__?.invoke === 'function');
  return page;
}

try {
  await connect();
  const tab = randomUUID();
  const invoke = (operation, input) => page.evaluate(({ operation, input }) => window.__TAURI_INTERNALS__.invoke('invoke_managed_session', {
    operation, input,
  }), { operation, input });
  const command = input => invoke('browser.native', { tab, ...input });
  const desktop = { x: 600, y: 120, width: 540, height: 540 };
  const mobile = { ...desktop, width: 390 };
  await assert.rejects(command({ action: 'navigate', bounds: desktop, url: 'http://tauri.localhost/' }), /WORKBENCH_BROWSER_ADDRESS/);
  await assert.rejects(command({ action: 'navigate', bounds: desktop, url: 'file:///C:/' }), /WORKBENCH_BROWSER_ADDRESS/);
  await command({ action: 'navigate', bounds: desktop, url: `${origin}/redirect` });
  const first = `${origin}/first`;
  await until(async () => (await command({ action: 'state' }))?.url === first, 'final redirect URL');
  const observed = await until(() => reports.find(item => item.path === '/first'), 'child document observation');
  report.firstNavigation = observed;
  assert.equal(observed.tauri, 'undefined');
  assert.equal(await page.evaluate(key => localStorage.getItem(key), stamp), null);
  report.results.push('Redirect is visible to the host, child has no Tauri bridge, child storage is absent from the main WebView');

  await command({ action: 'navigate', bounds: desktop, url: `${origin}/second` });
  await until(async () => (await command({ action: 'state' }))?.can_back, 'native back history');
  await command({ action: 'back' });
  await until(async () => (await command({ action: 'state' }))?.url === first, 'back to first page');
  assert.equal((await command({ action: 'state' })).can_forward, true);
  await command({ action: 'forward' });
  await until(async () => (await command({ action: 'state' }))?.url === `${origin}/second`, 'forward to second page');
  const beforeReload = reports.length;
  await command({ action: 'reload' });
  await until(() => reports.slice(beforeReload).some(item => item.path === '/second'), 'native reload');
  await command({ action: 'back' });
  await until(async () => (await command({ action: 'state' }))?.url === first, 'return to first page');
  report.results.push('Native back, forward and reload track the actual document');

  await command({ action: 'show', bounds: mobile });
  await until(() => reports.some(item => item.path === '/first' && item.width < observed.width), 'narrow viewport');
  await command({ action: 'find', text: 'Workbench test needle', backwards: false });
  await until(() => reports.some(item => item.path === '/first' && item.scroll > 0), 'page find scrolling to a match');
  const position = await command({ action: 'position', url: first });
  assert.ok(position.y > 0);
  const capture = await command({ action: 'capture' });
  assert.equal(capture.url, first);
  const png = Buffer.from(capture.png, 'base64');
  assert.equal(png.subarray(1, 4).toString(), 'PNG');
  assert.ok(png.readUInt32BE(16) <= desktop.width);
  await writeFile(resolve(root, 'mobile-page.png'), png);
  await command({ action: 'hide' });
  await command({ action: 'show', bounds: mobile });
  assert.deepEqual(await command({ action: 'position', url: first }), position);
  assert.equal(await command({ action: 'scroll', url: first, x: 0, y: 0 }), true);
  const element = await command({ action: 'element', url: first, x: 0.12, y: 0.09 });
  assert.ok(element && element.box?.length === 4);
  const model = process.env.HIMIND_WORKBENCH_E2E_CODEX_MODEL;
  if (model) {
    const project = resolve(root, 'workspace');
    await mkdir(project, {recursive:true});
    const ui = process.env.HIMIND_WORKBENCH_E2E_UI === '1';
    let projectId;
    if (ui) {
      const git = (...args) => execFileSync('git', args, { cwd: project, stdio: 'ignore', windowsHide: true });
      git('init');
      await writeFile(resolve(project, 'workbench.txt'), 'BRONZE-1037\n');
      git('add', 'workbench.txt');
      git('-c', 'user.email=workbench@example.invalid', '-c', 'user.name=Workbench Test', '-c', 'commit.gpgsign=false', 'commit', '-m', 'Prepare diff fixture');
      await writeFile(resolve(project, 'workbench.txt'), 'SILVER-2749\n');
      const saved = await page.evaluate(path => window.__TAURI_INTERNALS__.invoke('upsert_workspace_project', {
        input: { name: 'Workbench E2E', initial_path: path, create_only: true },
      }), project);
      projectId = saved.id;
      assert.ok(projectId);
    }
    const receipt = await invoke('create', {workspace_root:project, project_id:projectId, runtime_provider:'personal.codex', execution_access:ui ? 'workspace_write' : 'read_only', request_id:randomUUID()});
    const session = receipt.session.session_id;
    if (process.env.HIMIND_WORKBENCH_E2E_SKIP_CONTROL !== '1') {
    assert.equal((await command({action:'share',session_id:session})).shared, true);
    const request = randomUUID();
    const text = 'Fixture automation test. Use only himind_browser. First call view, then navigate to ' + `${origin}/second` +
      '. On the second page call view to resolve its page, target and label. Type HIMIND-BROWSER-NATIVE-OK into the Browser automation input. Then use click on Confirm browser automation. Reply BROWSER-CONTROL-DONE when finished.';
    const queued = await invoke('send', {session_id:session, content:text, request_id:request, model_id:model});
    assert.equal(queued.delivery_state, 'queued');
    await until(() => reports.some(entry => entry.path === '/second' && entry.browserAction === 'HIMIND-BROWSER-NATIVE-OK'), 'Codex browser navigate, type and click', 120000);
    await until(async () => (await invoke('request.get',{request_id:request})).result?.state === 'completed', 'Codex turn completion', 90000);
    assert.equal((await command({action:'take_over',session_id:session})).shared, false);
    const deniedRequest = randomUUID();
    await invoke('send', {session_id:session, content:'Call himind_browser view once and report the exact permission error. Do not use other tools.', request_id:deniedRequest, model_id:model});
    const denied = await until(async () => {
      const receipt = await invoke('request.get',{request_id:deniedRequest});
      return receipt.result?.state === 'completed' && await invoke('events',{session_id:session,direction:'latest',limit:100});
    }, 'Codex turn after manual takeover', 90000);
    assert.ok(denied.events.some(row => row.event.event_type === 'message.assistant' && /WORKBENCH_BROWSER_NOT_SHARED/.test(row.event.payload.content)));
    report.results.push('Real Codex navigates, types and clicks in the shared WebView2. Taking over revokes subsequent model actions.');
    }
    if (ui) {
      await command({action:'close'});
      await invoke('update', {session_id:session, title:'Workbench E2E conversation'});
      await checkWorkbenchUi(page, invoke, session, model);
    }
  }
  await command({ action: 'close' });
  assert.equal(await command({ action: 'state' }), null);
  report.results.push('Native viewport resize, find, screenshot, element lookup and scroll retention pass');
  report.status = 'PASS';
} catch (error) {
  report.status = 'FAIL';
  report.error = String(error.stack || error);
  await page?.screenshot({path:resolve(root, 'failed.png'), timeout:3000}).catch(() => {});
  throw error;
} finally {
  console.log(JSON.stringify(report, null, 2));
  await writeFile(resolve(root, 'report.json'), JSON.stringify(report, null, 2));
  await browser?.close().catch(() => {});
  if (agent.exitCode === null) agent.kill();
  await Promise.race([exited, delay(2000)]);
  site.close();
}
