import assert from 'node:assert/strict';
import { mkdirSync, writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { chromium } from 'playwright';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const evidence = resolve(process.env.HIMIND_GATEWAY_SECURITY_EVIDENCE || resolve(root, '../.himind/reviews/gateway-security-browser'));
mkdirSync(evidence, { recursive: true });
const fixture = String.raw`
import React from 'react';import{createRoot}from'react-dom/client';
import{AiToolsPanel}from'/src/pages/AiToolsPanel';import{ConfirmProvider}from'/src/components/ConfirmDialog';import'/styles.css';
const mode=new URLSearchParams(location.search).get('case')||'default';
window.calls=[];window.refreshes=0;window.stale=false;window.routeStale=false;window.hold=false;window.breakReads=false;
const row=(target,name)=>({target,display_name:name,enabled:false,granted:false,can_enable:true,route_scope:'scope-'+target+'-1',models:['fixture/model-'+target]});
let security={available:true,policy_revision:'policy-1',bindings_revision:'bindings-1',clients:[row('codex','Codex'),row('opencode','OpenCode')],error:''};
if(mode==='unknown')security={available:false,policy_revision:null,bindings_revision:null,clients:null,error:'隔离夹具：安全设置不可读'};
if(mode==='empty')security.clients=[];
if(mode==='invalidated')Object.assign(security.clients[0],{enabled:false,granted:true,can_enable:false,route_scope:null,models:[]});
const snapshot=()=>({running:true,url:'http://127.0.0.1:18150',port:18150,preferred_port:18150,last_error:'',notice:'',bindings_available:true,gateway_clients:[],direct_clients:[],legacy_compatibility:structuredClone(security)});
window.__TAURI_INTERNALS__={invoke:async(command,args)=>{
 window.calls.push({command,args});
 if(command==='get_inference_gateway_status'){if(window.breakReads)throw Error('fixture read unavailable');return snapshot()}
 if(command==='set_gateway_legacy_compatibility'){
  if(window.hold)await new Promise(resolve=>window.release=resolve);
  const input=args.input;
  if(window.stale){security.bindings_revision='bindings-2';security.clients[0].models=['fixture/changed-model'];security.clients[0].route_scope='scope-codex-2';throw Error('客户端绑定已变化，请刷新后再更改安全设置（gateway_binding_revision_conflict）。')}
  if(window.routeStale){security.clients[0].models=['fixture/new-profile-route'];security.clients[0].route_scope='scope-codex-2';throw Error('网关路由已变化，请刷新后再更改安全设置（gateway_route_revision_conflict）。')}
  if(input.expected_policy_revision!==security.policy_revision||input.expected_bindings_revision!==security.bindings_revision)throw Error('fixture stale revision');
  const client=security.clients.find(row=>row.target===input.target);if(input.enabled&&input.expected_route_scope!==client.route_scope)throw Error('fixture route revision conflict');client.granted=input.enabled;client.enabled=input.enabled;
  security.policy_revision='policy-'+(Number(security.policy_revision.split('-')[1])+1);return snapshot();
 }
 throw Error('Unexpected host command '+command);
}};
const noop=async()=>{};
createRoot(document.getElementById('root')).render(<ConfirmProvider><main style={{padding:20}}><AiToolsPanel targets={[]} aiServices={{managed:{available:false},custom:{services:[],capability_routes:{},balances:{}},clients:{targets:[],binding_store_state:'ready'}}} acpProfiles={{profiles:[],local_providers:[]}} gatewayStatus={snapshot()} gatewayProfiles={[]} dashboardEnabled={false} identity={null} busyAction={null} testResult={null} gatewayBusy={false} onRefresh={()=>window.refreshes++} onApplyTarget={noop} onApplyAll={noop} onRemoveAll={noop} onRemoveTarget={noop} onOpenDirectory={noop} onTest={noop} onOpenAccount={noop} onImportAIClient={noop} onRemoveAIClient={noop} onOpenModelSources={noop} onSetBindingMode={noop} onRestartGateway={noop} onStopGateway={noop} onSetGatewayPort={noop} onSaveAcpProfile={noop} onSetAcpProfileEnabled={noop} onRemoveAcpProfile={noop}/></main></ConfirmProvider>);
`;
const virtual = resolve(root, '__gateway-security-fixture.tsx').replaceAll('\\', '/');
const server = await createServer({ root, configFile: false, cacheDir: resolve(evidence, 'vite-cache'), plugins: [react(), {
  name: 'gateway-security-fixture',
  resolveId(id) { if (id === '/__gateway-security-fixture.tsx' || id === virtual) return virtual; },
  load(id) { if (id === virtual) return fixture; },
  configureServer(s) { s.middlewares.use('/__gateway-security', async (_req, res) => {
    res.setHeader('Content-Type', 'text/html'); res.end(await s.transformIndexHtml('/__gateway-security', '<!doctype html><html lang="zh"><body><script type="module">import RefreshRuntime from "/@react-refresh";RefreshRuntime.injectIntoGlobalHook(window);window.$RefreshReg$=()=>{};window.$RefreshSig$=()=>type=>type;window.__vite_plugin_react_preamble_installed__=true;</script><div id="root"></div><script type="module" src="/__gateway-security-fixture.tsx"></script></body></html>'));
  }); },
}], server: { host: '127.0.0.1', port: 0 } });

class SecurityPage {
  constructor(page, url) { this.page = page; this.url = url; }
  async open(mode = 'default') {
    await this.page.goto(`${this.url}?case=${mode}`);
    await this.page.locator('.ai-gateway-advanced > summary').click();
    await this.panel().waitFor();
  }
  panel() { return this.page.getByRole('region', { name: '旧客户端免令牌兼容', exact: true }); }
  action(name, enable = true) { return this.panel().getByRole('button', { name: `${name}：${enable ? '启用' : '关闭'}免令牌兼容`, exact: true }); }
  dialog() { return this.page.getByRole('dialog'); }
  async calls() { return this.page.evaluate(() => window.calls); }
}

let browser;
const passed = [], errors = [], geometry = [];
try {
  await server.listen();
  browser = await chromium.launch({ headless: true, ...(process.env.HIMIND_SOURCE_CHROMIUM ? { executablePath: process.env.HIMIND_SOURCE_CHROMIUM } : {}) });
  const page = await browser.newPage({ viewport: { width: 1100, height: 950 } });
  page.setDefaultTimeout(10000); page.on('pageerror', error => errors.push(error.message));
  const ui = new SecurityPage(page, `http://127.0.0.1:${server.httpServer.address().port}/__gateway-security`);

  await ui.open();
  await ui.panel().getByText('默认关闭。', { exact: false }).waitFor();
  assert.equal(await ui.panel().getByText('关闭', { exact: true }).count(), 2);
  assert.equal((await ui.calls()).length, 0);
  await ui.action('Codex').click();
  await ui.dialog().getByText('网关无法确认进程身份', { exact: false }).waitFor();
  await ui.dialog().getByRole('button', { name: '取消', exact: true }).click();
  assert.equal((await ui.calls()).length, 0);
  passed.push('real gateway details entry exposes default-off policy; cancellation writes nothing');

  await ui.action('Codex').dblclick();
  await ui.dialog().getByRole('button', { name: '启用免令牌兼容', exact: true }).click();
  await ui.panel().getByText('已启用免令牌兼容', { exact: true }).waitFor();
  let calls = await ui.calls(); assert.equal(calls.length, 1);
  assert.deepEqual(calls[0].args.input, { target: 'codex', enabled: true, expected_policy_revision: 'policy-1', expected_bindings_revision: 'bindings-1', expected_route_scope: 'scope-codex-1' });
  assert.equal(await ui.panel().getByText('关闭', { exact: true }).count(), 1);
  await page.screenshot({ path: resolve(evidence, 'gateway-compatibility-enabled.png'), fullPage: true });
  passed.push('explicit enable sends one request with both captured revisions and affects one client');

  await ui.action('Codex', false).click();
  await ui.action('Codex').waitFor();
  calls = await ui.calls(); assert.equal(calls.length, 2);
  assert.equal(calls[1].args.input.enabled, false); assert.equal(calls[1].args.input.expected_policy_revision, 'policy-2');
  assert.equal(calls[1].args.input.expected_route_scope, null);
  passed.push('disable uses the latest policy revision and immediately displays current status');

  await ui.open(); await ui.action('Codex').click();
  await page.evaluate(() => window.stale = true);
  await ui.dialog().getByRole('button', { name: '启用免令牌兼容', exact: true }).click();
  await ui.panel().getByRole('alert').filter({ hasText: '客户端绑定已变化' }).waitFor();
  await ui.panel().getByText('fixture/changed-model', { exact: true }).waitFor();
  calls = await ui.calls(); assert.equal(calls.filter(call => call.command === 'set_gateway_legacy_compatibility').length, 1);
  assert.equal(calls[0].args.input.expected_bindings_revision, 'bindings-1');
  assert.equal(await ui.panel().getByText('已启用免令牌兼容', { exact: true }).count(), 0);
  passed.push('stale confirmation cannot silently grant a changed binding; error and fresh status are visible');

  await ui.open(); await ui.action('Codex').click(); await page.evaluate(() => window.routeStale = true);
  await ui.dialog().getByRole('button', { name: '启用免令牌兼容', exact: true }).click();
  await ui.panel().getByRole('alert').filter({ hasText: '网关路由已变化' }).waitFor();
  await ui.panel().getByText('fixture/new-profile-route', { exact: true }).waitFor();
  calls = await ui.calls(); assert.equal(calls[0].args.input.expected_route_scope, 'scope-codex-1');
  assert.equal(calls[0].args.input.expected_bindings_revision, 'bindings-1');
  assert.equal(await ui.panel().getByText('已启用免令牌兼容', { exact: true }).count(), 0);
  passed.push('profile-route changes are rejected by the captured route fingerprint even when binding revision is unchanged');

  await ui.open('unknown');
  await ui.panel().getByText('兼容状态未知', { exact: false }).waitFor();
  assert.equal(await ui.panel().getByRole('button', { name: /：.*免令牌兼容/ }).count(), 0);
  assert.equal(await ui.panel().getByText('关闭', { exact: true }).count(), 0);
  await ui.panel().getByRole('button', { name: '刷新状态', exact: true }).click();
  await page.screenshot({ path: resolve(evidence, 'gateway-compatibility-unknown.png'), fullPage: true });
  passed.push('unknown state never masquerades as confirmed disabled or an empty client list');

  await ui.open('empty'); await ui.panel().getByText('没有可设置兼容的网关绑定。', { exact: true }).waitFor();
  assert.equal(await ui.panel().getByText('兼容状态未知', { exact: false }).count(), 0);
  passed.push('valid empty state is distinct from unreadable policy');

  await ui.open('invalidated'); await ui.panel().getByText('授权已失效', { exact: true }).waitFor();
  assert.equal(await ui.action('Codex', false).isEnabled(), true);
  await ui.action('Codex', false).click(); await ui.action('Codex').waitFor();
  assert.equal(await ui.action('Codex').isEnabled(), false);
  passed.push('invalidated grant remains visible and can be revoked without usable routes');

  await ui.open(); await page.evaluate(() => window.hold = true); await ui.action('Codex').click();
  await ui.dialog().getByRole('button', { name: '启用免令牌兼容', exact: true }).click();
  await page.waitForFunction(() => typeof window.release === 'function');
  assert.equal(await ui.action('OpenCode').isEnabled(), false);
  assert.equal(await ui.panel().getByRole('button', { name: '刷新状态', exact: true }).isEnabled(), false);
  await page.evaluate(() => window.release()); await ui.action('Codex', false).waitFor();
  passed.push('in-flight security update prevents duplicate client changes and refresh races');

  await ui.open(); await page.evaluate(() => { window.stale = true; window.breakReads = true; });
  await ui.action('Codex').click(); await ui.dialog().getByRole('button', { name: '启用免令牌兼容', exact: true }).click();
  await ui.panel().getByText('兼容状态未知', { exact: false }).waitFor();
  assert.equal(await ui.panel().getByRole('button', { name: /：.*免令牌兼容/ }).count(), 0);
  passed.push('update plus refresh failure disables further writes while preserving the error');

  for (const width of [1100, 760]) {
    await page.setViewportSize({ width, height: 950 }); await ui.open();
    const measured = await ui.panel().evaluate(element => ({ width: element.clientWidth, scroll: element.scrollWidth,
      rows: [...element.querySelectorAll('li')].map(row => ({ width: row.clientWidth, scroll: row.scrollWidth })) }));
    assert.ok(measured.scroll <= measured.width + 1);
    assert.ok(measured.rows.every(row => row.scroll <= row.width + 1)); geometry.push({ viewport: width, ...measured });
  }
  passed.push('actual DOM geometry fits ordinary desktop and narrow settings widths');
  assert.deepEqual(errors, []);
  writeFileSync(resolve(evidence, 'result.json'), JSON.stringify({ passed, errors, geometry,
    provenance: 'Actual React AiToolsPanel, gateway entry and styles; mocked Tauri responses; no production Agent, configuration or credential changes' }, null, 2));
  console.log(`${passed.length} gateway security browser scenarios passed`);
} catch (error) {
  if (browser) { const pages = browser.contexts().flatMap(context => context.pages()); if (pages[0]) await pages[0].screenshot({ path: resolve(evidence, 'failure.png'), fullPage: true }); }
  throw error;
} finally { await browser?.close(); await server.close(); }
