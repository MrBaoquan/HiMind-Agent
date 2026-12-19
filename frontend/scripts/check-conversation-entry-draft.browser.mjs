import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { dirname, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { writeFileSync, readFileSync } from 'node:fs';
import { createHash } from 'node:crypto';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { createRuntime } from './remediation/service-ui-runtime.mjs';
const root = resolve(dirname(fileURLToPath(import.meta.url)), '..'), runtime = createRuntime('conversation-entry', { shortTemporary: true });
const require = createRequire(import.meta.url), { chromium } = process.env.PLAYWRIGHT_MODULE ? await import(pathToFileURL(process.env.PLAYWRIGHT_MODULE).href) : require('playwright');
const paths = ['src/pages/WorkPage.tsx', 'src/pages/WorkPage.css', 'src/pages/BuiltinAiProjectConversations.tsx', 'src/pages/BuiltinAiProjectConversations.css', 'src/pages/ConversationEntryDraft.tsx', 'src/pages/ConversationEntryDraft.css', 'src/pages/conversationEntryDraftModel.ts', 'src/pages/WorkspaceConversationPanel.tsx', 'src/pages/managedConversationUiState.ts', 'src/appearance/store.ts', 'src/themes/craft.css', 'scripts/fixtures/workspace-conversation.tsx', 'scripts/check-conversation-entry-draft.browser.mjs'];
const hashes = () => Object.fromEntries(paths.map(path => [path, createHash('sha256').update(readFileSync(resolve(root, path))).digest('hex')]));
const before = hashes(), checks = [], matrix = [], errors = [];
const server = await createServer({ root, cacheDir: runtime.cache, configFile: false, plugins: [react()], server: { host: '127.0.0.1', port: 0 } }); await server.listen();
const browser = await chromium.launch({ headless: true, channel: 'msedge' });
const base = `http://127.0.0.1:${server.httpServer.address().port}/scripts/fixtures/conversation-entry.html`;
const context = await browser.newContext({ viewport: { width: 1013, height: 680 } }), page = await context.newPage(); page.on('pageerror', error => errors.push(error.message));
const entry = target => target.getByRole('textbox', { name: '对话草稿', exact: true });
const message = target => target.getByRole('textbox', { name: '消息', exact: true });
const count = target => target.evaluate(() => Number(sessionStorage.getItem('fixture-create-count') || '0'));
try {
  await page.goto(`${base}?work-entry&target=home&empty-registry`, { timeout: 120000, waitUntil: 'domcontentloaded' }); await entry(page).waitFor();
  const welcome = page.locator('.work-entry-draft .himind-first-workspace');
  await welcome.getByText('独立思考，共同成事。', { exact: true }).waitFor();
  assert.equal(await welcome.locator('img').evaluate(async img => { await img.decode(); return img.width; }), 40);
  await page.screenshot({ path: resolve(runtime.directory, 'brand-welcome.png') });
  await entry(page).fill('先写草稿，再确定目录。\n包含换行、中文与英文 input。'); await page.keyboard.press('Enter'); assert.ok((await entry(page).inputValue()).endsWith('\n')); assert.equal(await count(page), 0);
  const draft = await entry(page).inputValue();
  for (const styleId of ['himind', 'graphite', 'paper']) for (const colorMode of ['light', 'dark']) for (const density of ['compact', 'comfortable']) {
    await page.evaluate(async value => (await import('/src/appearance/store.ts')).updateAppearance(value), { styleId, colorMode, density });
    assert.equal(await entry(page).inputValue(), draft);
    const geometry = await page.locator('.work-entry-draft').evaluate(node => {
      const r = node.getBoundingClientRect(), field = node.querySelector('textarea'), button = node.querySelector('button').getBoundingClientRect();
      const rgb = value => { const n = value.match(/[\d.]+/g)?.map(Number) || [0, 0, 0]; return [...n.slice(0, 3), n[3] ?? 1]; };
      const bg = element => { const c = rgb(getComputedStyle(element).backgroundColor), p = element.parentElement ? bg(element.parentElement) : [255, 255, 255]; return c.slice(0, 3).map((v, i) => v * c[3] + p[i] * (1 - c[3])); };
      const lum = c => c.slice(0, 3).map(v => { const x = v / 255; return x <= .04045 ? x / 12.92 : ((x + .055) / 1.055) ** 2.4; }).reduce((sum, v, i) => sum + v * [.2126, .7152, .0722][i], 0);
      const contrasts = [field, node.querySelector('.conversation-entry-draft-footer p'), node.querySelector('button')].map(element => { const a = lum(rgb(getComputedStyle(element).color)), b = lum(bg(element)); return (Math.max(a, b) + .05) / (Math.min(a, b) + .05); });
      return { x: r.x, right: r.right, textareaHeight: field.getBoundingClientRect().height, font: getComputedStyle(field).fontSize, buttonHeight: button.height, buttonRight: button.right, buttonBackground: getComputedStyle(node.querySelector('button')).backgroundColor, buttonColor: getComputedStyle(node.querySelector('button')).color, background: getComputedStyle(node.querySelector('form')).backgroundColor, color: getComputedStyle(field).color, contrasts };
    });
    assert.ok(geometry.x >= 0 && geometry.right <= 1013 && geometry.buttonHeight >= 32); assert.ok(geometry.contrasts.every(value => value >= 4.5), JSON.stringify({ styleId, colorMode, geometry })); await page.screenshot({ path: resolve(runtime.directory, `work-${styleId}-${colorMode}-${density}.png`) }); matrix.push({ styleId, colorMode, density, geometry });
  }
  await page.setViewportSize({ width: 360, height: 680 }); assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false); await page.screenshot({ path: resolve(runtime.directory, 'work-entry-360.png') });
  await page.getByRole('button', { name: '继续对话', exact: true }).click(); await page.locator('.builtin-ai-page-host.active .conversation-entry-draft').waitFor(); assert.equal(await entry(page).inputValue(), draft); assert.equal(await count(page), 0);
  await page.reload(); await entry(page).waitFor(); assert.equal(await entry(page).inputValue(), draft);
  // Return to the draft host after a fresh app bootstrap.
  await page.getByRole('button', { name: '继续对话', exact: true }).click();
  await page.screenshot({ path: resolve(runtime.directory, 'conversation-entry-360.png') });
  await page.getByRole('button', { name: '选择工作目录', exact: true }).click(); const dialog = page.getByRole('dialog', { name: '关联项目目录', exact: true }); await dialog.waitFor();
  await dialog.getByRole('button', { name: '关联并打开对话', exact: true }).click(); await message(page).waitFor(); assert.equal(await message(page).inputValue(), draft); assert.equal(await count(page), 0);
  assert.equal(await page.evaluate(() => localStorage.getItem('conversation-entry-draft.v1:')), '');
  await page.getByRole('button', { name: '发送', exact: true }).click(); await page.waitForFunction(() => Number(sessionStorage.getItem('fixture-create-count') || '0') === 1);
  const create = await page.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-last-create-input'))); assert.equal(create.project_id, 'new-project'); assert.equal(create.workspace_root, 'C:/新目录/我的项目');
  await page.waitForFunction(() => JSON.parse(localStorage.getItem('managed-conversation-browser-backend') || '{}').events?.some(row => row.event.event_type === 'message.user'));
  assert.equal(await page.evaluate(() => JSON.parse(localStorage.getItem('managed-conversation-browser-backend')).events.find(row => row.event.event_type === 'message.user').event.payload.content), draft);
  checks.push('work-default-editable-draft-enter-no-send-twelve-themes-360-reload-directory-handoff-and-original-single-create');

  const unregistered = await context.newPage(); unregistered.on('pageerror', error => errors.push(error.message));
  await unregistered.goto(`${base}?unified-entry&target=missing`, { waitUntil: 'domcontentloaded' }); await entry(unregistered).fill('明确指定的未登记目录草稿');
  await unregistered.getByRole('button', { name: '关联此目录继续', exact: true }).click(); await unregistered.getByRole('dialog', { name: '关联项目目录', exact: true }).getByRole('button', { name: '关联并打开对话', exact: true }).click();
  await message(unregistered).waitFor(); assert.equal(await message(unregistered).inputValue(), '明确指定的未登记目录草稿'); assert.equal(await count(unregistered), 0);
  await unregistered.getByRole('button',{name:'项目与目录',exact:true}).click();
  assert.equal(await unregistered.getByRole('combobox', { name: '对话目录', exact: true }).inputValue(), 'C:/unregistered'); await unregistered.close();
  checks.push('unregistered-explicit-path-keeps-draft-and-registers-exact-directory-without-create');

  const conflicts = await browser.newContext({ viewport: { width: 1013, height: 680 } });
  await conflicts.addInitScript(() => { localStorage.setItem('workspace-conversation-ui.v1:fixture-project', JSON.stringify({ version: 1, selectedSessionId: null, drafts: {}, reading: {}, firstDrafts: { 'c:/fixture/项目目录/已有子目录': '已有目录草稿' } })); });
  const conflict = await conflicts.newPage(); conflict.on('pageerror', error => errors.push(error.message));
  await conflict.goto(`${base}?unified-entry&target=home&registered-folder&multiple-projects`, { waitUntil: 'domcontentloaded' }); await entry(conflict).fill('新写的内容'); await conflict.getByRole('button', { name: '选择工作目录', exact: true }).click();
  const prompt = conflict.getByRole('dialog', { name: '此目录已有草稿', exact: true }); await prompt.waitFor(); assert.equal(await count(conflict), 0);
  await prompt.getByRole('button', { name: '继续原草稿', exact: true }).click(); await message(conflict).waitFor(); assert.equal(await message(conflict).inputValue(), '已有目录草稿');
  await conflict.getByRole('button', { name: '未关联草稿', exact: true }).click(); await entry(conflict).waitFor(); assert.equal(await entry(conflict).inputValue(), '新写的内容'); assert.equal(await message(conflict).count(), 0, 'unbound draft must not mount a second workspace composer');
  await conflict.getByRole('button', { name: '选择工作目录', exact: true }).click(); await prompt.waitFor();
  await prompt.getByRole('button', { name: '追加新内容', exact: true }).click(); await message(conflict).waitFor(); assert.equal(await message(conflict).inputValue(), '已有目录草稿\n\n新写的内容'); assert.equal(await count(conflict), 0);
  await conflict.close(); await conflicts.close();
  checks.push('existing-target-draft-requires-explicit-merge-and-keeps-original-composer-owner');
  const failed = await browser.newContext({ viewport: { width: 360, height: 680 } }), failPage = await failed.newPage(); failPage.on('pageerror', error => errors.push(error.message));
  await failPage.goto(`${base}?unified-entry&target=home&empty-registry&registration-conflict`, { waitUntil: 'domcontentloaded' }); await entry(failPage).fill('注册失败仍保留'); await failPage.getByRole('button', { name: '选择工作目录', exact: true }).click(); await failPage.getByRole('dialog').getByRole('button', { name: '关联并打开对话', exact: true }).click(); await failPage.getByRole('dialog').getByRole('alert').waitFor(); await failPage.getByRole('dialog').getByRole('button', { name: '关闭', exact: true }).click(); assert.equal(await entry(failPage).inputValue(), '注册失败仍保留'); assert.equal(await count(failPage), 0); await failPage.screenshot({ path: resolve(runtime.directory, 'registration-failure-360.png') }); await failed.close();
  checks.push('registration-error-preserves-editable-draft-and-never-submits');
  assert.deepEqual(errors, []); const after = hashes(); assert.deepEqual(after, before);
  writeFileSync(resolve(runtime.directory, 'result.json'), JSON.stringify({ passed: true, coverage: 'real-work-entry-builtin-directory-registration-original-managed-composer-components-with-fixture-api-no-os-picker-or-paid-execution', checks, matrix, before, after, errors }, null, 2)); console.log(JSON.stringify({ passed: true, checks, evidence: runtime.directory }));
} catch (error) { await page.screenshot({ path: resolve(runtime.directory, 'failure.png') }).catch(() => {}); writeFileSync(resolve(runtime.directory, 'failure.txt'), String(error) + '\n' + JSON.stringify({ checks, matrix, errors })); throw error; }
finally { await browser.close(); await server.close(); }
