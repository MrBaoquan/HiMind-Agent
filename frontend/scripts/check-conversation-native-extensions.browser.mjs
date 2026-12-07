import assert from 'node:assert/strict';
import { writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import react from '@vitejs/plugin-react';
import { chromium } from 'playwright';
import { createServer } from 'vite';
import { createRuntime, workspace } from './remediation/service-ui-runtime.mjs';

const runtime = createRuntime('conversation-native-extensions', { shortTemporary: true });
const server = await createServer({
  root: resolve(workspace, 'frontend'), configFile: false, cacheDir: runtime.cache,
  plugins: [react()], server: { host: '127.0.0.1', port: 0, hmr: false },
});
await server.listen();
const browser = await chromium.launch(process.env.CHROMIUM_EXECUTABLE
  ? { executablePath: process.env.CHROMIUM_EXECUTABLE } : { channel: 'msedge' });
const results = [];
try {
  for (const width of [1440, 360]) {
    const page = await browser.newPage({ viewport: { width, height: 820 } });
    const errors = [];
    page.on('pageerror', error => errors.push(error.message));
    await page.goto('http://127.0.0.1:' + server.httpServer.address().port
      + '/scripts/fixtures/conversation-entry.html?shell-entry&workspace-preview&native-extensions');
    const input = page.getByRole('textbox', { name: '消息', exact: true });
    await input.fill('整理这段对话 $');
    const picker = page.getByRole('listbox', { name: '技能', exact: true });
    await picker.getByRole('option').filter({ hasText: '工作日志助手' }).waitFor();
    assert.equal(await picker.getByRole('option').count(), 2);
    await picker.getByRole('option').filter({ hasText: '工作日志助手' }).click();
    const chips = page.getByRole('group', { name: '引用的技能' });
    await chips.getByText('本轮指导', { exact: false }).waitFor();
    assert.equal(await input.inputValue(), '整理这段对话 ');
    await page.reload();
    await chips.getByText('v0.9.2', { exact: false }).waitFor();

    const trigger = page.getByRole('button', { name: '使用能力', exact: true });
    await trigger.click();
    const dialog = page.getByRole('dialog', { name: '使用能力' });
    await dialog.getByRole('button', { name: '插件能力', exact: true }).click();
    const blocked = dialog.getByRole('button', { name: /删除工作日志/ });
    assert.equal(await blocked.isDisabled(), true);
    await dialog.getByRole('button', { name: /保存工作日志/ }).click();
    await dialog.getByRole('textbox', { name: /调用参数/ }).fill(JSON.stringify({ date: '2026-12-08' }));
    await dialog.getByRole('button', { name: '提交给宿主执行' }).click();
    await dialog.getByText('宿主已执行 · work-log.entry.upsert').waitFor();
    await dialog.getByRole('button', { name: /打开日志/ }).click();
    await dialog.getByLabel('实际日志条目').getByText('isolated-fixture-log', { exact: false }).waitFor();
    const geometry = await dialog.boundingBox();
    assert.ok(geometry && geometry.x >= 0 && geometry.x + geometry.width <= width + 1);
    await page.screenshot({ path: resolve(runtime.directory, `conversation-extensions-${width}.png`) });
    await page.keyboard.press('Escape');
    await dialog.waitFor({ state: 'hidden' });
    assert.ok(await trigger.evaluate(element => element === document.activeElement));
    assert.deepEqual(errors, []);
    results.push({ width, geometry, cases: ['same name', 'portable version persisted', 'denied plugin action', 'execute and read back', 'keyboard return'] });
    await page.close();
  }
  writeFileSync(resolve(runtime.directory, 'result.json'), JSON.stringify({ kind: 'browser-fixture', results }, null, 2));
  console.log(JSON.stringify({ evidence: runtime.directory, cases: results.flatMap(row => row.cases).length }));
} finally {
  await browser.close();
  await server.close();
}
