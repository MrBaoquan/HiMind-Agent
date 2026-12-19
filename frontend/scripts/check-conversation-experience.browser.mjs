import assert from 'node:assert/strict';
import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { createRuntime } from './remediation/service-ui-runtime.mjs';

const runtime = createRuntime('conversation-experience', { shortTemporary: true });
const root = fileURLToPath(new URL('../', import.meta.url));
const server = await createServer({ root, configFile: false, plugins: [react()], cacheDir: runtime.cache,
  server: { host: '127.0.0.1', port: 0, hmr: false } });
await server.listen();
const browser = await chromium.launch(process.env.CHROMIUM_EXECUTABLE
  ? { executablePath: process.env.CHROMIUM_EXECUTABLE } : { channel: 'msedge' });
const errors = [];
let page;
const button = name => page.getByRole('button', { name, exact: true });
const draft = () => page.getByRole('textbox', { name: '消息', exact: true });
const ledger = () => page.evaluate(() => JSON.parse(localStorage.getItem('managed-conversation-browser-backend')));
const shot = async name => {
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
  await page.screenshot({ path: resolve(runtime.directory, name + '.png'), animations: 'disabled' });
};
async function open(query, width = 1280, height = 800) {
  await page?.close();
  page = await browser.newPage({ viewport: { width, height }, reducedMotion: 'reduce' });
  page.on('pageerror', e => errors.push(e.message));
  page.on('console', message => { if (message.text().includes('two children with the same key')) errors.push(message.text()); });
  page.setDefaultTimeout(9000);
  await page.goto('http://127.0.0.1:' + server.httpServer.address().port + '/scripts/fixtures/conversation-entry.html?shell-entry&' + query,
    { waitUntil: 'domcontentloaded', timeout: 60000 });
}
try {
  await open('target=home&empty-registry', 390, 730);
  await page.getByRole('textbox', { name: '对话草稿' }).fill('只写草稿');
  await shot('welcome');
  await button('临时对话').click();
  await draft().waitFor();
  assert.equal(await draft().inputValue(), '只写草稿');
  assert.equal(await page.evaluate(() => sessionStorage.getItem('fixture-first-submissions')), null);
  await shot('scratch');
  console.log('scratch preserves draft without submission');

  for (const approval of [false, true]) {
    await open('workspace-preview&queue&steer&live-preview' + (approval ? '&approval-preview' : ''), 760, 520);
    await button('展开草稿').waitFor();
    const log = page.getByRole('log', { name: '对话消息' });
    assert.ok((await log.boundingBox()).height >= 140);
    await shot(approval ? 'approval' : 'question');
    await button('展开草稿').click();
    await draft().fill('不发送的草稿');
    await draft().press('Enter');
    await draft().press('Control+Enter');
    assert.equal(await draft().inputValue(), '不发送的草稿');
    assert.ok(await button('加入队列').isDisabled());
    assert.equal((await ledger()).inbox?.length ?? 0, 0);
    await button(approval ? '拒绝' : '提交回答').waitFor();
  }
  console.log('approval and question own interaction while draft stays editable');

  await open('queue&steer&live-preview', 360, 720);
  const same = '核对清单';
  await draft().fill(same);
  await draft().press('Enter');
  await button('加入队列').waitFor();
  await page.getByRole('log').getByText(same, { exact: true }).first().waitFor();
  assert.equal(await page.locator('article.user').filter({ hasText: same }).count(), 1);
  await draft().fill('只看目录');
  await draft().press('Control+Enter');
  await page.getByRole('log').getByText('只看目录', { exact: true }).first().waitFor();
  await draft().fill(same);
  await draft().press('Enter');
  await page.getByLabel('待处理消息', { exact: true }).getByText(same, { exact: true }).waitFor();
  await shot('queue');
  await button('停止本轮').click();
  await button('加入队尾').waitFor();
  await shot('paused');
  await page.reload();
  await button('继续队列').click();
  await page.waitForFunction(() => JSON.parse(localStorage.getItem('managed-conversation-browser-backend')).events.filter(e =>
    e.event.event_type === 'message.user' && e.event.payload.content === '核对清单').length === 2);
  await page.locator('article.user').filter({ hasText: same }).nth(1).waitFor();
  assert.equal(await page.locator('article.user').filter({ hasText: same }).count(), 2);
  console.log('Ctrl+Enter, pause, reload and two distinct identical messages');

  await open('workspace-preview', 1024, 720);
  await button('查看变更').click();
  const source = page.getByRole('combobox', { name: '选择变更来源' });
  await source.waitFor();
  assert.equal(await source.inputValue(), 'turn');
  await shot('change-source');
  await source.selectOption('session');
  assert.equal(await source.inputValue(), 'session');
  await source.selectOption('turn');
  assert.equal(await source.inputValue(), 'turn');
  console.log('narrow review selects the turn and distinguishes snapshots');

  await open('workspace-preview&plain-answer&sidebar-state');
  await button('独立复核').waitFor();
  const width = async w => {
    await page.setViewportSize({ width: w, height: 820 });
    await page.waitForTimeout(200);
    return (await draft().boundingBox()).width;
  };
  assert.equal(await width(1211), await width(1212));
  await button('显示会话速览').click();
  await page.getByRole('complementary', { name: '会话速览' }).waitFor();
  await page.keyboard.press('Escape');
  await page.evaluate(() => window.dispatchEvent(new Event('fixture-advance-sidebar-state')));
  await button('执行中 1').click();
  assert.equal(await page.locator('[data-session-row]').count(), 1);
  await page.evaluate(() => window.dispatchEvent(new Event('fixture-advance-sidebar-state')));
  await button('需我处理 1').click();
  assert.equal(await page.locator('[data-session-row]').count(), 1);
  await button('显示全部').click();
  await button('搜索对话').click();
  const directory = page.getByRole('dialog', { name: '全部会话', exact: true });
  await directory.getByRole('searchbox', { name: '搜索完整会话历史' }).fill('优化项目筛选体验');
  await directory.getByRole('button', { name: /优化项目筛选体验/ }).waitFor();
  await page.keyboard.press('Escape');
  await directory.waitFor({ state: 'hidden' });
  await shot('summary');
  console.log('stable reading width, searchable states and unique sessions');

  await draft().fill('原草稿');
  await draft().press('Control+s');
  await button('暂存并清空输入框').click();
  assert.equal(await draft().inputValue(), '');
  await page.reload();
  await button('草稿与引用').click();
  await page.locator('.conversation-saved-item summary').click();
  await button('取回草稿').click();
  assert.equal(await draft().inputValue(), '原草稿');
  await button('草稿与引用').click();
  await button('引用其他会话消息').click();
  await page.getByRole('searchbox', { name: '搜索消息正文' }).fill('筛选');
  await page.locator('.conversation-project-search-results button').first().click();
  assert.match(await draft().inputValue(), /himind-message:managed:workspace-preview-followup/);
  await page.getByRole('button', { name: /^移除消息引用/ }).click();
  assert.equal((await draft().inputValue()).trim(), '原草稿');
  console.log('stash survives reload, same-project quote carries source and is removable');

  await button('独立复核').click();
  await shot('review');
  await button('只读委派并发送').click();
  await page.locator('.conversation-linked-reviews summary').waitFor();
  await page.waitForFunction(() => JSON.parse(sessionStorage.getItem('fixture-last-create-input') || 'null')?.execution_access === 'read_only');
  const input = await page.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-last-create-input')));
  assert.notEqual(input.runtime_provider, 'personal.codex');
  assert.equal(input.project_id, 'fixture-project');
  assert.equal(input.workspace_root, 'C:/fixture/dashboard-web');
  await page.reload();
  await page.locator('.conversation-linked-reviews summary').click();
  await page.getByRole('button', { name: /查看复核/ }).click();
  await button('带回来源草稿').click();
  await page.waitForFunction(() => document.querySelector('textarea[aria-label="消息"]')?.value.includes('独立复核'));
  const brought = await draft().inputValue();
  assert.ok(brought.startsWith('原草稿') && brought.includes('这是可以重新生成的文字回复。'));
  assert.equal(await page.evaluate(() => sessionStorage.getItem('fixture-first-submissions')), '1');
  await shot('return');
  console.log('cross-executor read-only child, durable linkage and explicit draft return');
  assert.deepEqual(errors, []);
  console.log('passed', runtime.directory);
} finally {
  await browser.close();
  await server.close();
}
