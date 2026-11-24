import assert from 'node:assert/strict';
import { mkdirSync, writeFileSync } from 'node:fs';
import { resolve, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { chromium } from 'playwright';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const evidence = resolve(process.env.HARNESS_REGISTRATION_EVIDENCE || resolve(root, '../target/harness-registration-browser'));
mkdirSync(evidence, { recursive: true });
const fixture = `
import React, { useState } from 'react';
import { createRoot } from 'react-dom/client';
import { AiConnectionsPage } from '/src/pages/AiConnectionsPage';
import { ConfirmProvider } from '/src/components/ConfirmDialog';
import '/styles.css';
const noop = async () => {};
const paths = ['C:/Fixture/Agent/deepseek-harness/source.json','C:/Fixture/Agent/ai-provider-import-bindings.json'];
const managed = {available:false};
const revision='a'.repeat(64);
let service=''; let refresh;
window.actions=[];
window.__TAURI_INTERNALS__ = { invoke: async (command, args) => {
  window.actions.push({command, args});
  if(command === 'plan_ai_client_registration') return { target:args.target, action:args.action,
    service: args.service, current_service:service, revision, client_detected:true, already_imported:!!service,
    will_write:paths, will_backup:service?paths:[], detail:'仅在 HiMind 对话中生效。' };
  if (window.drift) throw '配置已在预览后变化，请重新预览并确认。';
  if(command === 'import_ai_client') service=args.service;
  else if(command === 'remove_ai_client') service='';
  else throw new Error(command);
  refresh?.(value=>value+1);
  return {ok:true};
}};
const sample = (id, display_name) => ({id,display_name,protocol:'openai-chat',model:id,models:[id],enabled_capabilities:['chat']});
function Page(){
  const [,setRender]=useState(0); refresh=setRender;
  const targets=[{target:'deepseek-harness',state:service?'imported':'not_imported',client_detected:true,models:[],service}];
  const services=[sample('one','服务甲'),sample('two','服务乙')];
  return <AiConnectionsPage initialTab="tools" aiServices={{managed,custom:{services,capability_routes:{chat:[{service_id:'one'}]}},clients:{targets}}}
    targets={[]} acpProfiles={null} gatewayStatus={null} gatewayProfiles={[]} busyAction={null} testResult={null}
    dashboardEnabled={false} identity={null} aiServiceTemplates={null} onRefresh={noop} onSaveAIService={noop}
    onFetchModels={noop} onFetchSavedModels={noop} onFetchBalance={noop} onRemoveAIService={noop} onCloneAIService={noop}
    onSetCapabilityRoutes={noop} onOpenAccount={noop} onApplyTarget={noop} onApplyAll={noop} onRemoveAll={noop}
    onRemoveTarget={noop} onOpenDirectory={noop} onTest={noop} onImportAIClient={noop} onRemoveAIClient={noop}
    onSetBindingMode={noop} onRestartGateway={noop} onStopGateway={noop} onSetGatewayPort={noop}
    onSaveAcpProfile={noop} onSetAcpProfileEnabled={noop} onRemoveAcpProfile={noop}/>;
}
createRoot(document.getElementById('root')).render(<ConfirmProvider><Page /></ConfirmProvider>);
`;
const moduleId = resolve(root, '__harness-registration-fixture.tsx').replaceAll('\\', '/');
const server = await createServer({ root, configFile: false, cacheDir: resolve(evidence, 'vite-cache'), plugins: [react(), {
  name: 'harness-registration-fixture',
  resolveId(id) { if (id === '/__harness-registration-fixture.tsx' || id === moduleId) return moduleId; },
  load(id) { if (id === moduleId) return fixture; },
  configureServer(dev) { dev.middlewares.use('/__harness-registration', async (_req, res) => {
    res.setHeader('Content-Type', 'text/html');
    res.end(await dev.transformIndexHtml('/__harness-registration', '<!doctype html><html lang="zh"><body><script type="module">import RefreshRuntime from "/@react-refresh";RefreshRuntime.injectIntoGlobalHook(window);window.$RefreshReg$=()=>{};window.$RefreshSig$=()=>type=>type;window.__vite_plugin_react_preamble_installed__=true;</script><div id="root"></div><script type="module" src="/__harness-registration-fixture.tsx"></script></body></html>'));
  }); },
}], server: { host: '127.0.0.1', port: 0 } });

let browser;
const passed = [];
try {
  await server.listen();
  browser = await chromium.launch({ headless: true, ...(process.env.HARNESS_CHROMIUM ? { executablePath: process.env.HARNESS_CHROMIUM } : {}) });
  const page = await browser.newPage({ viewport: { width: 1000, height: 800 } });
  page.setDefaultTimeout(7000);
  await page.goto(`http://127.0.0.1:${server.httpServer.address().port}/__harness-registration`);
  const row = page.locator('article').filter({ has: page.getByText('DeepSeek Harness', { exact: true }) });
  await row.getByRole('button', { name: '管理' }).click();
  const dialog = page.getByRole('dialog');
  const controls = () => page.evaluate(() => window.actions.map(item => ({ ...item })));
  const openFirst = () => row.getByRole('button', { name: '预览模型来源', exact: true }).click();
  await openFirst();
  await dialog.getByRole('heading', { name: '登记 Harness 模型来源？' }).waitFor();
  assert.equal(await dialog.getByText(/deepseek-harness\/source\.json/).count(), 1);
  assert.equal(await dialog.getByText(/ai-provider-import-bindings\.json/).count(), 1);
  assert.equal(await dialog.getByText('将备份的现存文件').count(), 0);
  assert.deepEqual((await controls()).map(item => item.command), ['plan_ai_client_registration']);
  await page.screenshot({ path: resolve(evidence, 'first-registration.png') });
  await dialog.getByRole('button', { name: '取消', exact: true }).click();
  assert.equal((await controls()).length, 1);
  passed.push('首次预览显示两个写入文件，取消不执行');

  await openFirst();
  await dialog.getByRole('button', { name: '确认登记' }).click();
  const select = row.getByRole('combobox', { name: 'DeepSeek Harness 的模型来源' });
  await row.getByRole('button', { name: '移除 Agent 来源' }).waitFor();
  assert.deepEqual((await controls()).at(-1).args, { target:'deepseek-harness', service:'custom:one', replace:false, expectedRevision:'a'.repeat(64) });
  passed.push('首次确认提交选定来源与同一修订号');

  await select.selectOption('custom:two');
  await dialog.getByRole('heading', { name: '更换 Harness 模型来源？' }).waitFor();
  assert.equal(await dialog.getByText('当前来源：服务甲').isVisible(), true);
  assert.equal(await dialog.getByText('选定来源：服务乙').isVisible(), true);
  assert.equal(await dialog.getByText('将备份的现存文件').isVisible(), true);
  await page.evaluate(() => window.drift=true);
  await dialog.getByRole('button', { name: '确认更换' }).click();
  await row.getByRole('alert').getByText(/重新预览/).waitFor();
  assert.equal(await select.inputValue(), 'custom:one');
  await page.evaluate(() => window.drift=false);
  await select.selectOption('custom:two');
  await dialog.getByRole('button', { name: '确认更换' }).click();
  await row.getByRole('status').getByText('模型来源已登记。').waitFor();
  assert.equal(await select.inputValue(), 'custom:two');
  passed.push('切换显示两种来源，过期确认不更新界面，新预览可恢复');

  await row.getByRole('button', { name: '移除 Agent 来源' }).click();
  await dialog.getByRole('heading', { name: '移除 Harness 模型来源？' }).waitFor();
  assert.equal(await dialog.getByText('将移除或更新').isVisible(), true);
  assert.equal(await dialog.getByText('将备份的现存文件').isVisible(), true);
  await dialog.getByRole('button', { name: '确认移除' }).click();
  await row.getByRole('status').getByText('模型来源已移除。').waitFor();
  assert.equal((await controls()).at(-1).command, 'remove_ai_client');
  assert.deepEqual((await controls()).at(-1).args, { target:'deepseek-harness', expectedRevision:'a'.repeat(64) });
  passed.push('移除显示配置影响，确认绑定同一修订号');

  writeFileSync(resolve(evidence, 'result.json'), JSON.stringify({ passed }, null, 2));
  console.log(`Harness registration browser fixture: ${passed.length} scenarios passed`);
} finally {
  await browser?.close();
  await server.close();
}
