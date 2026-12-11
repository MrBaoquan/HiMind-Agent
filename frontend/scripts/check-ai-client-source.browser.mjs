import assert from 'node:assert/strict';
import { mkdirSync, writeFileSync } from 'node:fs';
import { resolve, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { chromium } from 'playwright';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const evidence = process.env.HIMIND_SOURCE_EVIDENCE ? resolve(process.env.HIMIND_SOURCE_EVIDENCE) : resolve(root, '../.himind/long-tasks/20261117-ai-client-source-lifecycle/evidence/browser');
mkdirSync(evidence, { recursive: true });
const fixture = `
import React from 'react';import{createRoot}from'react-dom/client';
import{AiToolsPanel}from'/src/pages/AiToolsPanel';import{ConfirmProvider}from'/src/components/ConfirmDialog';import'/styles.css';
const mode=new URLSearchParams(location.search).get('case')||'codex';
window.calls=[];window.modeChanges=[];window.refreshes=0;window.failApply=false;window.conflict=false;
window.__TAURI_INTERNALS__={invoke:async(command,args)=>{
 window.calls.push({command,args});
 if(command==='plan_ai_client_source')return{...args.input,revision:'fixture-current-revision',config_path:'isolated/client-config',scope:'config_directory',changes:['保留 MCP 配置','停止来源自动同步'],warnings:window.conflict?['检测到外部修改']:[],conflict:window.conflict,detail:'这是配置预览，尚未切换',load_hint:'重启客户端后核对来源'};
 if(command==='apply_ai_client_source'){if(window.failApply)throw Error('来源切换计划已过期，请重新预览');return{ok:true,effective_status:'not_verified',auth_status:'unknown',detail:'配置已写入',load_hint:'重启客户端后核对来源',warnings:[]}}
 throw Error('Unexpected host command '+command);
}};
const isOpen=mode==='opencode',isDesktop=mode==='desktop';
const target=isOpen?'opencode':isDesktop?'claude-desktop':'codex';
const status={target,state:isOpen?'imported':'not_imported',client_detected:true,detail:'fixture',models:isOpen?['service/model','second']:[],service:isOpen?'custom:fixture':'',source:{capabilities:{registration_effect:isOpen?'additive':isDesktop?'configuration_profile':'changes_default',native_account:!isOpen&&!isDesktop,select_default:isOpen,selection_hint:isOpen?'添加来源不改变默认模型；用 /models 选择':'原生账号由客户端登录',load_hint:'重启客户端后核对来源'},registered:isOpen,managed:isOpen,configured_source:isOpen?'other_provider':'native_provider',default_model:isOpen?'openai/previous':'',auth_status:'unknown',effective_status:'not_verified',scope:'config_directory',config_path:'isolated/client-config',can_restore:isOpen,warnings:[]}};
const unavailable=mode==='unreadable';
const connected=['direct','gateway','failure','drift'].includes(mode);
const isAntigravity=mode==='antigravity';
if(connected)Object.assign(status,{target:'claude-desktop',state:'imported',models:['service/model'],service:'custom:fixture',direct_warning:'Claude Desktop 将直接连接所选 AI 服务，兼容处理由客户端与该服务负责。HiMind 本机网关提供的格式适配和用量记录仅在网关模式下生效。',source:{...status.source,registered:true,managed:true,configured_source:'himind',capabilities:{...status.source.capabilities,native_account:false}}});
if(mode==='failure')status.warning='当前模型目录读取失败，请检查服务地址';
if(isAntigravity)Object.assign(status,{target:'antigravity',state:'imported',models:['service/model'],service:'custom:fixture',source:{...status.source,registered:true,managed:true,configured_source:'himind',capabilities:{...status.source.capabilities,native_account:false}}});
if(mode==='drift')Object.assign(status,{sync_state:'conflict',drift_detail:'客户端配置已被外部修改'});
if(unavailable)Object.assign(status,{state:'error',sync_state:'blocked',sync_reason_codes:['binding_store_no_valid_backup'],last_error:'绑定记录不可用，请恢复有效备份',source:{...status.source,configured_source:'unknown',effective_status:'unknown'}});
const bookkeeping={targets:[status],binding_store_state:unavailable?'unreadable':mode==='recovered'?'recovered':mode==='empty'?'ready':'missing',binding_store_error:unavailable?'绑定记录不可用，请恢复有效备份':''};
const noop=async()=>{};
const service={id:'fixture',display_name:'Fixture API',base_url:'https://fixture.invalid/v1',protocol:'openai-responses',model:'service/model',models:['service/model'],enabled_capabilities:['chat']};
createRoot(document.getElementById('root')).render(<ConfirmProvider><main style={{padding:20}}><AiToolsPanel targets={[]} aiServices={{managed:{available:false},custom:{services:isOpen||unavailable||connected||isAntigravity?[service]:[],capability_routes:{},balances:{}},clients:bookkeeping}} acpProfiles={{profiles:[],local_providers:[]}} gatewayStatus={isAntigravity?{running:true,gateway_clients:[{client:'antigravity'}]}:mode==='gateway'?{running:true,gateway_clients:[{client:'claude-desktop'}]}:null} gatewayProfiles={[]} dashboardEnabled={false} identity={null} busyAction={null} testResult={null} onRefresh={()=>window.refreshes++} onApplyTarget={noop} onApplyAll={noop} onRemoveAll={noop} onRemoveTarget={noop} onOpenDirectory={noop} onTest={noop} onOpenAccount={noop} onImportAIClient={noop} onRemoveAIClient={noop} onOpenModelSources={noop} onSetBindingMode={async(...args)=>window.modeChanges.push(args)} onRestartGateway={noop} onStopGateway={noop} onSetGatewayPort={noop} onSaveAcpProfile={noop} onSetAcpProfileEnabled={noop} onRemoveAcpProfile={noop}/></main></ConfirmProvider>);
`;
const virtual = resolve(root, '__source-fixture.tsx').replaceAll('\\', '/');
const server = await createServer({ root, configFile: false, cacheDir: resolve(evidence, 'vite-cache'), plugins: [react(), {
  name: 'client-source-fixture',
  resolveId(id) { if (id === '/__source-fixture.tsx' || id === virtual) return virtual; },
  load(id) { if (id === virtual) return fixture; },
  configureServer(s) { s.middlewares.use('/__source', async (_req, res) => { res.setHeader('Content-Type', 'text/html'); res.end(await s.transformIndexHtml('/__source', '<!doctype html><html lang="zh"><body><script type="module">import RefreshRuntime from "/@react-refresh";RefreshRuntime.injectIntoGlobalHook(window);window.$RefreshReg$=()=>{};window.$RefreshSig$=()=>type=>type;window.__vite_plugin_react_preamble_installed__=true;</script><div id="root"></div><script type="module" src="/__source-fixture.tsx"></script></body></html>')); }); },
}], server: { host: '127.0.0.1', port: 0 } });
let browser;
const passed = [], errors = [];
try {
  await server.listen(); browser = await chromium.launch({ headless: true, ...(process.env.HIMIND_SOURCE_CHROMIUM ? { executablePath: process.env.HIMIND_SOURCE_CHROMIUM } : {}) });
  const page = await browser.newPage({ viewport: { width: 1100, height: 950 } });
  page.setDefaultTimeout(8000); page.on('pageerror', error => errors.push(error.message));
  const url = `http://127.0.0.1:${server.httpServer.address().port}/__source`;
  const dialog = () => page.getByRole('dialog');
  async function fresh(mode = 'codex') { await page.goto(`${url}?case=${mode}`); await page.getByRole('button', { name: '管理', exact: true }).click(); }
  async function hostCalls() { return page.evaluate(() => window.calls); }

  await fresh('direct');
  const directRow = page.locator('.ai-client-row').filter({ hasText: 'Claude Desktop' });
  assert.equal(await directRow.locator('.warning-text').count(), 0);
  assert.equal(await directRow.getByText('· 直连', { exact: true }).isVisible(), true);
  assert.equal(await directRow.getByText('泛化 400', { exact: false }).count(), 0);
  await directRow.locator('summary').filter({ hasText: /^直连说明$/ }).click();
  assert.equal(await directRow.getByText(/将直接连接所选 AI 服务/).isVisible(), true);
  await page.screenshot({ path: resolve(evidence, 'direct-explanation.png'), fullPage: true });
  passed.push('normal direct connection uses a neutral state and an optional explanation');

  await fresh('gateway');
  await page.getByRole('button', { name: '切回直连', exact: true }).click();
  await dialog().waitFor();
  assert.match(await dialog().innerText(), /兼容处理由客户端与该服务负责/);
  assert.doesNotMatch(await dialog().innerText(), /400|风险较高|未证明/);
  await dialog().getByRole('button', { name: '取消', exact: true }).click();
  assert.deepEqual(await page.evaluate(() => window.modeChanges), []);
  await page.getByRole('button', { name: '切回直连', exact: true }).click();
  await dialog().getByRole('button', { name: '使用直连', exact: true }).click();
  assert.deepEqual(await page.evaluate(() => window.modeChanges), [['claude-desktop', 'direct', undefined, undefined, true]]);
  passed.push('direct switch explains actual consequences and requires the existing explicit choice');

  await fresh('failure');
  assert.equal(await page.getByRole('alert').filter({ hasText: '当前模型目录读取失败' }).isVisible(), true);
  await fresh('drift');
  assert.equal(await page.getByText('客户端配置已被外部修改', { exact: true }).isVisible(), true);
  assert.equal(await page.getByRole('button', { name: '查看差异', exact: true }).isVisible(), true);
  passed.push('real registration failures and configuration drift remain actionable');

  await fresh('antigravity');
  const agyRow=page.locator('.ai-client-row').filter({hasText:'Antigravity App'});
  assert.equal(await agyRow.getByText('· 经本机网关',{exact:true}).isVisible(),true);
  assert.equal(await agyRow.getByRole('button',{name:'切回直连',exact:true}).count(),0);
  assert.equal(await agyRow.getByRole('button',{name:'使用原生账号',exact:true}).count(),0);
  assert.equal(await agyRow.getByText(/App 2.30\+：分发后与同机 agy 共用网关；Google 账号功能停用。重启选模型，撤销恢复配置。/).isVisible(),true);
  const agyNotice=await agyRow.getByText(/App 2.30\+：分发后与同机 agy/).boundingBox();
  assert.ok(agyNotice.width>600 && agyNotice.height<75,'gateway consequences must use the full row, not the narrow kind column');
  assert.equal(await agyRow.locator('.ai-tool-source-select').count(),1);
  await page.screenshot({path:resolve(evidence,'antigravity-gateway-only.png'),fullPage:true});
  passed.push('Antigravity uses the existing source selector, shows shared gateway consequences, and offers no unsafe direct switch');

  await fresh();
  assert.equal(await page.getByRole('button', { name: '使用 ChatGPT 账号', exact: true }).isVisible(), true);
  await page.getByRole('button', { name: '使用 ChatGPT 账号', exact: true }).click();
  await dialog().waitFor(); assert.equal((await hostCalls()).length, 1);
  assert.match(await dialog().innerText(), /尚未切换/);
  await dialog().getByRole('button', { name: '取消', exact: true }).click();
  assert.equal((await hostCalls()).length, 1);
  passed.push('native account remains available with no Agent service; cancelling plan performs no apply');

  await page.getByRole('button', { name: '使用 ChatGPT 账号', exact: true }).click();
  await dialog().getByRole('button', { name: '应用配置', exact: true }).click();
  await page.getByText('配置已写入，客户端生效待核对。重启客户端后核对来源', { exact: true }).waitFor();
  let calls = await hostCalls();
  assert.equal(calls.at(-1).command, 'apply_ai_client_source');
  assert.equal(calls.at(-1).args.input.expected_revision, 'fixture-current-revision');
  assert.equal(calls.at(-1).args.input.accept_drift, false);
  assert.equal(await page.evaluate(() => window.refreshes), 1);
  await page.screenshot({ path: resolve(evidence, 'codex-native.png'), fullPage: true });
  passed.push('UI plan/apply bridges use revision and display unverified client activation');

  await fresh(); await page.evaluate(() => window.conflict = true);
  await page.getByRole('button', { name: '使用 ChatGPT 账号', exact: true }).click();
  await dialog().getByText('检测到外部修改', { exact: false }).waitFor();
  await dialog().getByRole('button', { name: '确认变更并覆盖', exact: true }).click();
  await page.getByText('配置已写入，客户端生效待核对。重启客户端后核对来源', { exact: true }).waitFor();
  assert.equal((await hostCalls()).at(-1).args.input.accept_drift, true);
  passed.push('external drift is previewed and only explicit confirmation sets overwrite consent');

  await fresh(); await page.evaluate(() => window.failApply = true);
  await page.getByRole('button', { name: '使用 ChatGPT 账号', exact: true }).click();
  await dialog().getByRole('button', { name: '应用配置', exact: true }).click();
  await page.getByRole('alert').filter({ hasText: '计划已过期' }).waitFor();
  assert.equal(await page.evaluate(() => window.refreshes), 0);
  assert.equal(await page.getByRole('button', { name: '使用 ChatGPT 账号', exact: true }).isEnabled(), true);
  passed.push('stale plan error remains visible and enables a fresh retry without false success');

  await fresh('opencode');
  assert.equal(await page.getByRole('button', { name: '使用 ChatGPT 账号', exact: true }).count(), 0);
  await page.getByRole('combobox', { name: 'opencode 默认模型', exact: true }).selectOption('service/model');
  await page.getByRole('button', { name: '设为默认模型', exact: true }).click();
  assert.equal((await hostCalls())[0].args.input.model, 'service/model');
  await dialog().getByRole('button', { name: '应用配置', exact: true }).click();
  await page.getByText('配置已写入，客户端生效待核对。重启客户端后核对来源', { exact: true }).waitFor();
  assert.equal((await hostCalls()).at(-1).args.input.action, 'set_default');
  await page.getByRole('button', { name: '恢复分发前配置', exact: true }).click();
  assert.equal((await hostCalls()).at(-1).args.input.action, 'restore_previous');
  await dialog().getByRole('button', { name: '取消', exact: true }).click();
  await page.screenshot({ path: resolve(evidence, 'opencode-default.png'), fullPage: true });
  passed.push('additive provider offers explicit exact default-model selection and distinct history restoration');

  await fresh();
  await page.getByRole('button', { name: '使用 ChatGPT 账号', exact: true }).dblclick();
  await dialog().waitFor();
  assert.equal((await hostCalls()).length, 1);
  await dialog().getByRole('button', { name: '取消', exact: true }).click();
  passed.push('double click creates one pending plan and no duplicate submission');

  await page.setViewportSize({ width: 720, height: 1000 });
  await fresh('opencode');
  const sourceLayout = await page.locator('.ai-client-source').evaluate(element => ({ width: element.clientWidth, scroll: element.scrollWidth }));
  assert.ok(sourceLayout.scroll <= sourceLayout.width + 1, 'source controls wrap inside the available panel');
  passed.push('source controls fit ordinary narrow window width');

  await fresh('desktop');
  assert.equal(await page.getByRole('button', { name: '使用原生账号', exact: true }).count(), 0);
  assert.equal(await page.getByRole('button', { name: '使用 ChatGPT 账号', exact: true }).count(), 0);
  passed.push('unsupported surface exposes no native-account switch');
  await page.setViewportSize({ width: 1100, height: 950 });
  await fresh('unreadable');
  await page.getByRole('alert').filter({ hasText: '已暂停来源变更' }).waitFor();
  assert.equal(await page.getByRole('button', { name: '使用 ChatGPT 账号', exact: true }).isEnabled(), false);
  assert.equal(await page.getByRole('button', { name: '使用此服务', exact: true }).count(), 0);
  assert.equal(await page.getByRole('button', { name: '切到网关', exact: true }).count(), 0);
  assert.equal(await page.getByText('未由 Agent 托管', { exact: true }).count(), 0);
  await page.locator('.ai-gateway-advanced > summary').click();
  assert.equal(await page.getByRole('button', { name: '应用端口', exact: true }).isEnabled(), false);
  assert.equal(await page.getByRole('button', { name: '停用', exact: true }).isEnabled(), false);
  assert.equal((await hostCalls()).length, 0);
  const blockedGeometry = await page.locator('.ai-tool-wire').filter({ has: page.getByText('模型', { exact: true }) }).locator('.ai-tool-wire-state').evaluate(element => ({ width: element.clientWidth, scroll: element.scrollWidth }));
  assert.ok(blockedGeometry.scroll <= blockedGeometry.width + 1);
  await page.screenshot({ path: resolve(evidence, 'bindings-unreadable.png'), fullPage: true });
  await page.getByRole('button', { name: '重新检查', exact: true }).click();
  assert.equal(await page.evaluate(() => window.refreshes), 1);
  assert.equal((await hostCalls()).length, 0);
  passed.push('unreadable bookkeeping is explicit, blocks source/port/stop actions, and refresh submits no mutation');

  await fresh('recovered');
  await page.getByRole('status').filter({ hasText: '绑定记录已从有效备份恢复' }).waitFor();
  assert.equal(await page.getByRole('button', { name: '使用 ChatGPT 账号', exact: true }).isEnabled(), true);
  await page.screenshot({ path: resolve(evidence, 'bindings-recovered.png'), fullPage: true });
  passed.push('recovered bookkeeping has a visible notice and permits valid source actions');

  await fresh('empty');
  assert.equal(await page.getByRole('alert').count(), 0);
  assert.equal(await page.getByRole('button', { name: '使用 ChatGPT 账号', exact: true }).isEnabled(), true);
  passed.push('valid empty bookkeeping remains distinct from unreadable bookkeeping');
  assert.deepEqual(errors, []);
  writeFileSync(resolve(evidence, 'result.json'), JSON.stringify({ passed, errors, provenance: 'Actual React tools panel; mocked Tauri capability responses, no production account changes' }, null, 2));
  console.log(`${passed.length} client-source browser scenarios passed`);
} finally { await browser?.close(); await server.close(); }
