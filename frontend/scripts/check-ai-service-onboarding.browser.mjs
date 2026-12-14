import assert from 'node:assert/strict';
import { mkdirSync, writeFileSync } from 'node:fs';
import { resolve, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
const { chromium } = await import(process.env.ONBOARDING_PLAYWRIGHT || 'playwright');

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const evidence = resolve(process.env.ONBOARDING_EVIDENCE_DIR || resolve(root, '../.himind/long-tasks/20261117-simplified-ai-service-onboarding/evidence/browser'));
mkdirSync(evidence, { recursive: true });
const fixture = `
import React from 'react';import{createRoot}from'react-dom/client';
import{AiConnectionsPage}from'/src/pages/AiConnectionsPage';import{ConfirmProvider}from'/src/components/ConfirmDialog';import{agentApi}from'/src/services/agentApi';import'/styles.css';
window.saves=[];window.fetches=[];window.savedFetches=[];window.routeWrites=[];window.invokes=[];window.catalog=['gpt-4.1','gpt-image-1','gpt-6.3-astra'];window.fetchMode='ready';
const scenario=new URLSearchParams(location.search).get('case') || '';
const linkedClient={target:'codex',state:'imported',client_detected:true,service:'custom:existing',models:['gpt-6.2-sol','gpt-6.3-astra'],sync_state:'needs_update',sync_reason_codes:['source_changed']};
const clients={targets:scenario ? [linkedClient] : []};
const service={id:'existing',display_name:scenario?'Lucen':'已存服务',base_url:'https://saved.test/v1',protocol:'openai-responses',model:'gpt-6.2-sol',models:linkedClient.models,image_model:'',image_adapter:'',enabled_capabilities:['chat'],media:{},model_metadata:{'gpt-6.2-sol':{reasoning_efforts:['minimal','low','medium','high','xhigh','max','ultra']}}};
agentApi.getMediaProviderCatalog=async()=>({providers:[]});
agentApi.previewCodexReasoning=async(models,configured,discovered)=>({models:Object.fromEntries(models.map(id=>{
  const declared=configured[id] || discovered[id];
  const efforts=(declared?.reasoning_efforts || []).filter(level=>level!=='minimal');
  return [id,{source:configured[id]?'manual':discovered[id]?'provider':'undeclared',efforts:efforts.length?efforts:['none'],default:efforts[0]||'none'}];
}))});
agentApi.planAIClientSync=async(target)=>{window.invokes.push({command:'plan',target});return {
  service:linkedClient.service, desired_revision:'draft-revision', sync_state:scenario==='conflict'?'conflict':'needs_update',
  drift_detail:'模型目录已被外部修改', blocked:scenario==='blocked', detail:'Codex 配置文件无法解析',
}};
agentApi.syncAIClient=async(...args)=>{window.invokes.push({command:'sync',args});return {ok:true,restart_required:true}};
window.checkSaveBridge=input=>{window.__TAURI_INTERNALS__={invoke:async(command,args)=>{window.invokes.push({command,args});return service}};return agentApi.saveAIService(input)};
const noop=async()=>{};
async function fetchModels(input){window.fetches.push(input);if(window.fetchMode==='pending')return new Promise(resolve=>{window.resolveCatalog=models=>resolve({models})});if(window.fetchMode==='error')throw Error('目录接口未提供');return {models:window.catalog,model_metadata:{'gpt-4.1':{reasoning_efforts:['low','medium']}}}}
async function save(input){window.saves.push(input);await new Promise(resolve=>setTimeout(resolve,150));if(window.saveError)throw Error(window.saveError);if(scenario==='refresh-error')return {refreshError:'读取失败'}}
async function fetchSavedModels(id,base_url){window.savedFetches.push({id,base_url});if(window.fetchMode==='error')throw Error('目录接口未提供');return {models:service.models}}
createRoot(document.getElementById('root')).render(<ConfirmProvider><main style={{padding:16}}><AiConnectionsPage initialTab="services" aiServices={{managed:{available:false,reason:'not_authorized'},custom:{services:[service],capability_routes:{chat:[{service_id:'existing',model:''}]},balances:{}},clients}} aiServiceTemplates={null} targets={[]} acpProfiles={{profiles:[],local_providers:[]}} gatewayStatus={null} gatewayProfiles={[]} dashboardEnabled={false} identity={null} busyAction={null} testResult={null} onRefresh={noop} onRefreshServices={async()=>{window.refreshed=true}} onSaveAIService={save} onFetchModels={fetchModels} onFetchSavedModels={fetchSavedModels} onFetchBalance={noop} onRemoveAIService={noop} onCloneAIService={async()=>service} onSetCapabilityRoutes={async(...args)=>window.routeWrites.push(args)} onOpenAccount={noop} onApplyTarget={noop} onApplyAll={noop} onRemoveAll={noop} onRemoveTarget={noop} onOpenDirectory={noop} onTest={noop} onImportAIClient={noop} onRemoveAIClient={noop} onSetBindingMode={noop} onRestartGateway={noop} onStopGateway={noop} onSetGatewayPort={noop} onSaveAcpProfile={noop} onSetAcpProfileEnabled={noop} onRemoveAcpProfile={noop}/></main></ConfirmProvider>);
`;
const virtual = resolve(root, '__onboarding-fixture.tsx').replaceAll('\\', '/');
const server = await createServer({ root, configFile: false, cacheDir: resolve(evidence, 'vite-cache'), plugins: [react(), {
  name: 'onboarding-fixture', resolveId(id) { if (id === '/__onboarding-fixture.tsx' || id === virtual) return virtual; }, load(id) { if (id === virtual) return fixture; },
  configureServer(s) { s.middlewares.use('/__onboarding', async (_req, res) => { res.setHeader('Content-Type', 'text/html'); res.end(await s.transformIndexHtml('/__onboarding', '<!doctype html><html lang="zh"><body><script type="module">import RefreshRuntime from "/@react-refresh";RefreshRuntime.injectIntoGlobalHook(window);window.$RefreshReg$=()=>{};window.$RefreshSig$=()=>type=>type;window.__vite_plugin_react_preamble_installed__=true;</script><div id="root"></div><script type="module" src="/__onboarding-fixture.tsx"></script></body></html>')); }); },
}], server: { host: '127.0.0.1', port: 0 } });
let browser, page;
const passed = [], errors = [];
try {
  await server.listen();
  browser = await chromium.launch({ headless: true, ...(process.env.ONBOARDING_CHROMIUM ? { executablePath: process.env.ONBOARDING_CHROMIUM } : {}) });
  page = await browser.newPage({ viewport: { width: 1000, height: 1000 } });
  page.setDefaultTimeout(7000);
  page.on('pageerror', error => errors.push(error.message));
  const url = `http://127.0.0.1:${server.httpServer.address().port}/__onboarding`;
  const dialog = () => page.getByRole('dialog');
  const next = () => dialog().getByRole('button', { name: '选择模型', exact: true }).click();
  const back = () => dialog().getByRole('button', { name: '上一步', exact: true }).click();
  const row = id => page.locator('.ai-model-row').filter({ has: page.getByRole('checkbox', { name: `使用模型 ${id}`, exact: true }) });
  const selected = id => page.getByRole('checkbox', { name: `使用模型 ${id}`, exact: true }).check();
  async function fresh() { await page.goto(url); await page.getByRole('button', { name: '新增 AI 服务', exact: true }).click(); }
  async function custom() { await fresh(); await dialog().getByLabel('Base URL', { exact: true }).fill('https://custom.test/v1'); await dialog().getByLabel('API Key', { exact: true }).fill('fake-test-key'); }
  async function manual(id, operation) { const details = dialog().locator('details').filter({ has: page.locator('summary', { hasText: /^手动添加模型$/ }) }); await details.locator('summary').click(); await details.getByLabel('模型 ID', { exact: true }).fill(id); await details.getByLabel('模型用途', { exact: true }).selectOption(operation); await details.getByRole('button', { name: '添加模型', exact: true }).click(); }
  async function save() { await dialog().getByRole('button', { name: /^(保存服务|保存修改)$/ }).click(); }

  await fresh();
  assert.equal(await page.locator('.ai-service-step').count(), 2);
  await dialog().getByLabel('服务供应商').selectOption('openai');
  assert.equal(await dialog().getByLabel('Base URL', { exact: true }).isVisible(), false);
  await dialog().getByLabel('API Key', { exact: true }).fill('fake-test-key');
  await page.screenshot({ path: resolve(evidence, 'connection.png'), fullPage: true });
  await next(); await row('gpt-image-1').waitFor(); await selected('gpt-image-1');
  assert.equal(await row('gpt-image-1').locator('.ai-reasoning').count(), 0);
  await selected('gpt-6.3-astra');
  await row('gpt-6.3-astra').getByRole('combobox').selectOption('chat');
  const reasoning = id => row(id).locator('.ai-reasoning');
  const astra = reasoning('gpt-6.3-astra');
  const original = reasoning('gpt-4.1');
  await astra.getByText('无可选档位', { exact: true }).waitFor();
  assert.match(await astra.locator('summary').innerText(), /供应商未声明/);
  await astra.locator('summary').click();
  await astra.getByRole('checkbox', { name: 'high', exact: true }).check();
  await astra.getByLabel('默认思考强度').selectOption('high');
  await astra.locator('summary').click();
  await astra.getByText('high', { exact: true }).first().waitFor();
  assert.match(await original.locator('summary').innerText(), /供应商声明/);
  await original.locator('summary').click();
  const effort = level => original.getByRole('checkbox', { name: level, exact: true });
  const preferred = original.getByLabel('默认思考强度', { exact: true });
  assert.ok(await preferred.isDisabled());
  await effort('low').check(); await effort('high').check();
  await preferred.selectOption('high'); await effort('high').uncheck();
  assert.equal(await preferred.inputValue(), '');
  await original.getByRole('button', { name: '恢复自动识别' }).click();
  assert.ok(await preferred.isDisabled());
  await original.locator('summary').getByText('low · medium', { exact: true }).waitFor();
  for (const level of ['low','medium','high','xhigh','max','ultra']) await effort(level).check();
  await preferred.selectOption('xhigh');
  await page.setViewportSize({ width: 390, height: 520 });
  const modelAnchor = await dialog().locator('.modal-body').evaluate(body => {
    const title = body.querySelector('[data-model-id="gpt-4.1"] .ai-model-title');
    const before = title.getBoundingClientRect();
    body.scrollTop += before.top - body.getBoundingClientRect().top + 24;
    const after = title.getBoundingClientRect();
    const bodyBox = body.getBoundingClientRect();
    const list = body.querySelector('.ai-model-list');
    return {
      title: { top: after.top, bottom: after.bottom, text: title.textContent },
      body: { top: bodyBox.top, bottom: bodyBox.bottom, scrollHeight: body.scrollHeight, clientHeight: body.clientHeight, scrollTop: body.scrollTop, overflowY: getComputedStyle(body).overflowY },
      list: { overflowY: getComputedStyle(list).overflowY, scrollHeight: list.scrollHeight, clientHeight: list.clientHeight },
    };
  });
  assert.ok(modelAnchor.title.top >= modelAnchor.body.top - 1 && modelAnchor.title.bottom <= modelAnchor.body.bottom, JSON.stringify(modelAnchor));
  assert.match(modelAnchor.title.text, /gpt-4\.1/);
  assert.equal(modelAnchor.body.overflowY, 'auto');
  assert.equal(modelAnchor.list.overflowY, 'visible');
  assert.ok(await dialog().getByRole('button', { name: '保存服务', exact: true }).isVisible());
  await page.screenshot({ path: resolve(evidence, 'model-row-anchor-390x520.png') });
  passed.push('narrow model catalog keeps the current model label visible in its single scroll region');
  await preferred.scrollIntoViewIfNeeded();
  for (const width of [390, 1000]) {
    await page.setViewportSize({ width, height: 1000 });
    const metrics = await original.evaluate(node => ({width:node.clientWidth, content:node.scrollWidth, options:[...node.querySelectorAll('.ai-effort-options label')].map(el => el.getBoundingClientRect().toJSON())}));
    assert.ok(metrics.content <= metrics.width + 1, JSON.stringify(metrics));
    assert.ok(metrics.options.every(rect => rect.height >= 32));
    writeFileSync(resolve(evidence, `reasoning-${width}.json`), JSON.stringify(metrics));
    await original.screenshot({ path: resolve(evidence, `reasoning-${width}.png`) });
  }
  passed.push('per-model reasoning, reset, default reconciliation and narrow layout');
  await page.screenshot({ path: resolve(evidence, 'models.png'), fullPage: true });
  await save(); await dialog().waitFor({ state: 'hidden' });
  let data = await page.evaluate(() => window.saves.at(-1));
  assert.equal(data.display_name, 'OpenAI API', 'preset name supplies optional service name');
  assert.equal(data.model, 'gpt-4.1'); assert.equal(data.image_model, 'gpt-image-1'); assert.equal(data.image_edit_model, 'gpt-image-1');
  assert.deepEqual(data.enabled_capabilities, ['chat', 'image.generate', 'image.edit', 'vision.describe']);
  assert.deepEqual(await page.evaluate(() => window.routeWrites), []);
  await page.evaluate(() => window.checkSaveBridge(window.saves[0]));
  const bridge = await page.evaluate(() => window.invokes[0]);
  assert.equal(bridge.command, 'save_ai_service');
  assert.deepEqual(bridge.args.enabledCapabilities, data.enabled_capabilities);
  assert.deepEqual(bridge.args.modelMetadata, {
    'gpt-4.1': {reasoning_efforts:['low','medium','high','xhigh','max','ultra'], default_reasoning_effort:'xhigh'},
    'gpt-6.3-astra': {reasoning_efforts:['high'], default_reasoning_effort:'high'},
  });
  assert.equal(bridge.args.imageModel, 'gpt-image-1');
  assert.equal(bridge.args.visionModel, 'gpt-4.1');
  assert.equal(await page.getByRole('button', { name: '查看客户端配置' }).count(), 0);
  await page.getByRole('button', { name: '设置默认与备用', exact: true }).click();
  assert.equal(await page.locator('#ai-tab-routes').getAttribute('aria-selected'), 'true');
  passed.push('preset minimal path, mixed model configuration, routing unchanged and optional next step');

  await custom(); await page.evaluate(() => window.catalog = ['mystery', 'image-b']); await next();
  await selected('mystery'); await save(); await page.getByRole('alert').filter({ hasText: '选择用途' }).waitFor();
  assert.equal(await page.evaluate(() => window.saves.length), 0);
  await row('mystery').getByRole('combobox').selectOption('vision.describe');
  await save(); await dialog().waitFor({ state: 'hidden' });
  data = await page.evaluate(() => window.saves[0]);
  assert.equal(data.display_name, 'custom.test', 'custom connection defaults to its hostname');
  assert.equal(data.model, ''); assert.deepEqual(data.models, []); assert.equal(data.vision_model, 'mystery');
  assert.deepEqual(data.enabled_capabilities, ['vision.describe']);
  passed.push('unknown catalog needs explicit use; vision-only payload remains valid with chat disabled');

  await custom(); await page.evaluate(() => window.catalog = ['image-a', 'image-b']); await next();
  for (const id of ['image-a', 'image-b']) { await selected(id); await row(id).getByRole('combobox').selectOption('image.generate'); }
  await dialog().locator('summary', { hasText: /^各用途的服务默认模型$/ }).click();
  await dialog().getByRole('combobox', { name: '生图默认模型', exact: true }).selectOption('image-b');
  await page.evaluate(() => window.saveError = 'fixture save unavailable'); await save();
  await page.getByRole('alert').filter({ hasText: 'fixture save unavailable' }).waitFor();
  assert.equal(await row('image-a').getByRole('checkbox').isChecked(), true);
  await page.evaluate(() => window.saveError = '');
  await dialog().getByRole('button', { name: '保存服务', exact: true }).dblclick();
  await dialog().waitFor({ state: 'hidden' });
  assert.equal(await page.evaluate(() => window.saves.length), 2, 'one failed save + one retry; double click must not duplicate');
  data = await page.evaluate(() => window.saves.at(-1));
  assert.equal(data.image_model, 'image-b'); assert.deepEqual(data.media_models['image.generate'], ['image-a']); assert.deepEqual(data.models, []);
  passed.push('multiple media models and default, save failure retains form, duplicate submission guarded');

  await custom(); await page.evaluate(() => window.fetchMode = 'pending'); await next();
  await page.waitForFunction(() => !!window.resolveCatalog); await back();
  await dialog().getByLabel('Base URL', { exact: true }).fill('https://changed.test/v1');
  await page.evaluate(() => { window.resolveCatalog(['stale-model']); window.fetchMode = 'ready'; window.catalog = ['fresh-model']; });
  await next(); await row('fresh-model').waitFor(); assert.equal(await row('stale-model').count(), 0);
  await selected('fresh-model'); await row('fresh-model').getByRole('combobox').selectOption('audio.speech');
  await back(); await dialog().getByLabel('API Key', { exact: true }).fill('fake-new-key');
  await page.evaluate(() => { window.fetchMode = 'error'; }); await next();
  await page.getByText('目录接口未提供', { exact: false }).waitFor();
  assert.match(await row('fresh-model').innerText(), /先前选择/);
  await page.screenshot({ path: resolve(evidence, 'manual-fallback.png'), fullPage: true });
  await back(); await dialog().getByLabel('接口类型', { exact: true }).selectOption('anthropic');
  await next(); assert.equal(await row('fresh-model').count(), 0);
  await manual('manual-speech', 'audio.speech'); await save(); await dialog().waitFor({ state: 'hidden' });
  data = await page.evaluate(() => window.saves.at(-1)); assert.equal(data.protocol, 'anthropic'); assert.equal(data.speech_model, 'manual-speech');
  passed.push('stale directory cannot overwrite connection; credential change invalidates directory source; protocol clears selection; manual fallback');

  await page.goto(url); await page.getByRole('button', { name: '编辑连接 已存服务', exact: true }).click();
  await dialog().getByLabel('Base URL', { exact: true }).fill('https://new-saved.test/v1');
  await save(); await dialog().waitFor({ state: 'hidden' });
  data = await page.evaluate(() => window.saves.at(-1));
  assert.equal(data.id, 'existing'); assert.equal(data.api_key, ''); assert.equal(data.vision_model, '');
  assert.deepEqual(data.models, ['gpt-6.2-sol','gpt-6.3-astra']);
  assert.equal(await page.evaluate(() => window.savedFetches.length), 0);
  passed.push('connection editor saves separately without discovering or losing saved models');

  for (const scenario of ['linked', 'blocked', 'conflict', 'refresh-error']) {
    await page.goto(url + '?case=' + scenario);
    await page.getByRole('button', { name: '管理模型 Lucen', exact: true }).click();
    await row('gpt-6.3-astra').waitFor();
    assert.equal(await dialog().getByLabel('API Key', { exact: true }).count(), 0);
    assert.equal(await page.evaluate(() => window.savedFetches.length), 0);
    const solSummary = reasoning('gpt-6.2-sol').locator('summary');
    await solSummary.getByText('low · medium · high · xhigh · max · ultra', { exact: true }).waitFor();
    assert.match(await solSummary.innerText(), /手动配置/);
    if (scenario === 'linked') {
      await page.evaluate(() => window.fetchMode = 'error');
      await dialog().getByRole('button', { name: '刷新供应商目录' }).click();
      await dialog().getByText(/目录接口未提供/).waitFor();
      assert.ok(await row('gpt-6.3-astra').isVisible());
    }
    await astra.locator('summary').click();
    await astra.getByRole('checkbox', { name: 'high', exact: true }).check();
    await astra.locator('summary').getByText('high', { exact: true }).waitFor();
    await save(); await dialog().waitFor({ state: 'hidden' });
    const update = page.getByRole('button', { name: '更新 Codex 配置', exact: true });
    assert.deepEqual(await page.evaluate(() => window.saves[0].model_metadata['gpt-6.3-astra'].reasoning_efforts), ['high']);
    if (scenario === 'refresh-error') {
      await page.getByText('服务列表刷新失败。读取失败', { exact: true }).waitFor();
      assert.ok(await update.isDisabled());
      await page.getByRole('button', { name: '刷新服务列表' }).click();
      await page.waitForFunction(() => window.refreshed);
    }
    await update.click();
    if (scenario === 'blocked') {
      await page.getByText(/Codex 配置文件无法解析/).waitFor();
      await page.getByRole('button', { name: '查看客户端配置' }).click();
      assert.equal(await page.locator('#ai-tab-mcp').getAttribute('aria-selected'), 'true');
      assert.deepEqual(await page.evaluate(() => window.invokes), [{command:'plan', target:'codex'}]);
      continue;
    }
    if (scenario === 'conflict') {
      await dialog().getByText('模型目录已被外部修改').waitFor();
      assert.equal(await page.evaluate(() => window.invokes.length), 1);
      await dialog().getByRole('button', { name: '确认差异并覆盖更新' }).click();
    }
    await page.getByText(/退出并重新打开 Codex 后生效/).waitFor();
    assert.deepEqual(await page.evaluate(() => window.invokes.at(-1)), {
      command:'sync', args:['codex','draft-revision',scenario==='conflict'],
    });
  }
  passed.push('saved Lucen models open directly, preserve drafts on directory error and use planned single-client sync');
  passed.push('blocked sync has a recovery link, drift needs consent, persisted save survives refresh failure');

  await fresh(); await dialog().getByLabel('服务供应商').selectOption('wan-video'); await dialog().getByLabel('API Key', { exact: true }).fill('fake-test-key'); await next();
  await page.getByText('此接口无模型目录。请用预设或手动添加，使用前需验证。', { exact: true }).waitFor(); assert.equal(await page.evaluate(() => window.fetches.length), 0);
  await save(); await dialog().waitFor({ state: 'hidden' }); data = await page.evaluate(() => window.saves[0]); assert.equal(data.video_adapter, 'wan-video'); assert.deepEqual(data.models, []);
  passed.push('provider without generic catalog uses explicit template/manual configuration without inference probe');

  await custom();
  await dialog().locator('summary', { hasText: /^高级连接：第二接入端点$/ }).click();
  await dialog().getByLabel('第二 Base URL', { exact: true }).fill('not-an-api-address');
  await next(); await page.getByRole('alert').filter({ hasText: '第二接入端点不是有效' }).waitFor();
  assert.equal(await page.evaluate(() => window.fetches.length), 0);
  await dialog().getByLabel('第二 Base URL', { exact: true }).fill('https://custom.test/anthropic');
  await dialog().getByLabel('第二接口类型').selectOption('anthropic');
  await page.evaluate(() => window.fetchMode = 'error'); await next(); await manual('custom-image', 'image.generate');
  await dialog().locator('summary', { hasText: /^高级：调用方式与账户用量$/ }).click();
  await dialog().getByLabel('服务 ID', { exact: true }).fill('custom-image-service');
  await dialog().getByLabel('生图调用方式').selectOption('ark-images');
  await dialog().getByLabel('余额/额度查询模板').selectOption('new-api');
  await save(); await page.getByRole('alert').filter({ hasText: 'User ID' }).waitFor();
  await dialog().getByLabel('New API User ID', { exact: true }).fill('23');
  await save(); await dialog().waitFor({ state: 'hidden' });
  data = await page.evaluate(() => window.saves[0]);
  assert.equal(data.id, 'custom-image-service'); assert.equal(data.image_adapter, 'ark-images'); assert.equal(data.balance_user_id, '23');
  assert.deepEqual(data.endpoints, [{ protocol: 'openai-responses', base_url: 'https://custom.test/v1' }, { protocol: 'anthropic', base_url: 'https://custom.test/anthropic' }]);
  passed.push('advanced endpoint validation, custom adapter and account settings remain available');

  await custom(); await page.evaluate(() => window.fetchMode = 'pending'); await next();
  await page.waitForFunction(() => !!window.resolveCatalog); await dialog().getByRole('button', { name: '关闭', exact: true }).click();
  await page.getByRole('button', { name: '新增 AI 服务', exact: true }).click();
  await page.evaluate(() => { window.resolveCatalog(['late-closed-model']); window.fetchMode = 'error'; });
  await dialog().getByLabel('Base URL', { exact: true }).fill('https://reopened.test/v1'); await dialog().getByLabel('API Key', { exact: true }).fill('fake-test-key');
  await next(); await page.getByText('目录接口未提供', { exact: false }).waitFor();
  assert.equal(await row('late-closed-model').count(), 0);
  passed.push('closed dialog rejects a late directory response after reopening');

  for (const width of [390, 880]) {
    await page.setViewportSize({ width, height: 1000 }); await fresh();
    const metrics = await page.evaluate(() => ({ width: innerWidth, body: document.documentElement.scrollWidth, modal: document.querySelector('dialog')?.getBoundingClientRect().width }));
    assert.ok(metrics.body <= width, JSON.stringify(metrics));
    await page.screenshot({ path: resolve(evidence, `connection-${width}.png`), fullPage: true });
  }
  passed.push('normal and narrow viewport rendering');
  assert.deepEqual(errors, []);
  writeFileSync(resolve(evidence, 'result.json'), JSON.stringify({ passed: true, classification: 'Chromium / production React components / mocked host callbacks (not installed-host or provider inference acceptance)', checks: passed, errors, browser: browser.version() }, null, 2));
  console.log(`AI service onboarding browser: ${passed.length} scenario groups passed. Evidence: ${evidence}`);
} catch (error) {
  if (page) { await page.screenshot({ path: resolve(evidence, 'failure.png'), fullPage: true }).catch(() => {}); writeFileSync(resolve(evidence, 'failure.txt'), String(error.stack) + '\n' + await page.locator('body').innerText().catch(() => '')); }
  throw error;
} finally { await browser?.close(); await server.close(); }
