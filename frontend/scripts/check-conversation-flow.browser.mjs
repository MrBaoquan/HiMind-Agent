import assert from 'node:assert/strict';
import { readFileSync, writeFileSync } from 'node:fs';
import { createHash } from 'node:crypto';
import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { createRuntime } from './remediation/service-ui-runtime.mjs';

const root = fileURLToPath(new URL('../', import.meta.url));
const runtime = createRuntime('conversation-flow', { shortTemporary: true });
const inputs = ['src/pages/WorkspaceConversationPanel.tsx', 'src/pages/WorkspaceConversationPanel.css',
  'src/pages/useConversationIntentPrefetch.ts',
  'src/pages/managedConversationUiState.ts', 'src/pages/managedConversationModel.ts',
  'src/pages/ManagedConversationTimeline.tsx', 'src/pages/ManagedConversationTimeline.css', 'src/pages/streamingMarkdownBlocks.ts',
  'src/pages/ConversationModelMenu.tsx', 'src/pages/ConversationProjectList.tsx', 'src/services/managedSessions.ts',
  'scripts/fixtures/workspace-conversation.tsx', 'scripts/check-conversation-flow.browser.mjs'];
const hashes = () => Object.fromEntries(inputs.map(path => [path, createHash('sha256').update(readFileSync(resolve(root, path))).digest('hex')]));
const source = hashes();
const server = await createServer({ root, configFile: false, cacheDir: runtime.cache, plugins: [react()],
  server: { host: '127.0.0.1', port: 0, hmr: false } });
await server.listen();
const browser = await chromium.launch({ channel: 'msedge' });
const context = await browser.newContext({ viewport: { width: 1280, height: 820 }, reducedMotion: 'reduce', permissions: ['clipboard-read', 'clipboard-write'] });
const page = await context.newPage();
page.setDefaultTimeout(15000);
const errors = [];
const checks = [];
const geometry = {};
const timings = {};
page.on('pageerror', error => errors.push(error.message));
const button = name => page.getByRole('button', { name, exact: true });
const sidebar = page.locator('#shell-sidebar');
const message = page.getByRole('textbox', { name: '消息', exact: true });
const log = page.getByRole('log', { name: '对话消息', exact: true });
const latest = button('返回最新消息');
const modelTrigger = page.locator('summary[data-executor]');
const executorTrigger = modelTrigger;
const executorOptions = page.getByRole('group', { name: '执行器', exact: true });
const send = button('发送');
const emit = name => page.evaluate(name => window.dispatchEvent(new Event('fixture-flow-' + name)), name);
const readCount = name => page.evaluate(name => Number(sessionStorage.getItem('fixture-flow-' + name) || 0), name);
const waitForCount = (name, count) => page.waitForFunction(([name, count]) =>
  Number(sessionStorage.getItem('fixture-flow-' + name) || 0) >= count, [name, count]);
const shot = name => page.screenshot({ path: resolve(runtime.directory, name + '.png'), animations: 'disabled' });
const scrollFacts = () => log.evaluate(node => ({ top: node.scrollTop, height: node.clientHeight, end: node.scrollHeight }));
const assertAtEnd = async () => {
  await page.waitForFunction(() => {
    const node = document.querySelector('.workspace-conversation-messages');
    return node && node.clientHeight && node.scrollHeight - node.scrollTop - node.clientHeight < 4;
  });
  await latest.waitFor({ state: 'hidden' });
};
const noTransportCopy = async () => {
  assert.equal(await page.getByText(/发送消息…|消息已加入待处理队列|新对话创建结果待核对|有一项投递待核对/).count(), 0);
};

try {
  const fixture = 'http://127.0.0.1:' + server.httpServer.address().port
    + '/scripts/fixtures/conversation-entry.html?shell-entry&workspace-preview&reading-polish&live-preview&conversation-flow&v03';
  await page.goto(fixture, { timeout: 120000, waitUntil: 'domcontentloaded' });
  await log.locator('[data-sequence]').first().waitFor();
  await assertAtEnd();

  await modelTrigger.click();
  await page.getByText('读取模型…', { exact: true }).waitFor();
  await emit('release-models');
  await button('GPT-5.6 Terra').click();
  assert.match(await modelTrigger.innerText(), /GPT-5.6 Terra/);
  await modelTrigger.click();
  await button('GPT-5.6 Terra').waitFor();
  const modelSearch = page.getByRole('searchbox', { name: '搜索模型', exact: true });
  await modelSearch.fill('terra');
  await button('收藏 GPT-5.6 Terra').click();
  await button('取消收藏 GPT-5.6 Terra').waitFor();
  await modelSearch.press('Enter');
  assert.equal(await readCount('send'),0,'model search Enter cannot submit a conversation');
  await modelSearch.press('ArrowDown');
  assert.equal(await button('GPT-5.6 Terra').evaluate(node => node === document.activeElement),true);
  await modelSearch.fill('没有此模型');
  await page.getByText('没有匹配的模型',{exact:true}).waitFor();
  await modelSearch.fill('');
  assert.equal(await page.getByText('读取模型…', { exact: true }).count(), 0);
  assert.equal(await readCount('models'), 1);
  await emit('directory');
  await waitForCount('models', 2);
  await button('GPT-5.6 Terra').waitFor();
  await emit('release-models');
  await modelTrigger.press('Escape');
  await modelTrigger.click();
  await waitForCount('models', 3);
  await button('取消收藏 GPT-5.6 Terra').waitFor();
  assert.equal(await page.getByText('读取模型…', { exact: true }).count(), 0);
  await shot('cached-catalog');
  await emit('release-models');
  await modelTrigger.press('Escape');
  checks.push('model selection updates immediately; search, favorites and keyboard stay in the selector; reopen reuses one RPC and keeps options after a failed refresh');

  await log.hover();
  await page.mouse.wheel(0, -440);
  await latest.waitFor();
  const reading = await scrollFacts();
  const other = sidebar.locator('[data-session-row="managed:workspace-preview-followup"]').first();
  await page.evaluate(() => sessionStorage.removeItem('fixture-history-reads'));
  await other.hover();
  await page.waitForFunction(() => JSON.parse(sessionStorage.getItem('fixture-history-reads') || '[]')
    .some(read => read.id === 'managed:workspace-preview-followup' && read.direction === 'latest' && read.limit === 100));
  assert.equal(await other.getAttribute('aria-pressed'), 'false', 'intent reads before selection');
  await other.click();
  await log.locator('[data-sequence]').first().waitFor();
  const preselectedReads = await page.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-history-reads') || '[]')
    .filter(read => read.id === 'managed:workspace-preview-followup'));
  assert.deepEqual(preselectedReads.filter(read => read.direction === 'latest').map(read => read.limit), [100]);
  assert.ok(preselectedReads.some(read => read.direction === 'after'), 'selection validates the speculative revision against the host');
  checks.push('hover prefetches a bounded visible session window and selection reuses it after validating revision');
  await latest.waitFor({ state: 'hidden' });
  await sidebar.locator('[data-session-row="managed:workspace-preview"]').first().click();
  await latest.waitFor();
  assert.ok(Math.abs((await scrollFacts()).top - reading.top) < 6, 'reading position restored for original conversation');
  await message.press('Control+f');
  const search = page.getByRole('searchbox', { name: '查找消息', exact: true });
  await search.fill('阅读回归 001');
  await button('下一个匹配消息').click();
  await log.locator('[data-find-match=true]').getByText('阅读回归 001', { exact: true }).waitFor();
  await search.press('Escape');
  const anchor = await log.evaluate(node => {
    const top = node.getBoundingClientRect().top;
    const row = [...node.querySelectorAll('[data-sequence]')].find(item => item.getBoundingClientRect().bottom > top);
    return { sequence: Number(row.dataset.sequence), offset: row.getBoundingClientRect().top - top };
  });
  await other.click();
  await log.getByText('检查项目列表里的筛选条件。', { exact: true }).waitFor();
  await page.evaluate(() => {
    sessionStorage.removeItem('fixture-history-reads');
    sessionStorage.setItem('fixture-flow-hold-latest', 'managed:workspace-preview');
  });
  const restoreStarted = await page.evaluate(() => performance.now());
  await sidebar.locator('[data-session-row="managed:workspace-preview"]').first().click();
  await page.waitForFunction(anchor => {
    const log = document.querySelector('[role="log"]');
    const row = log?.querySelector('[data-sequence="' + anchor.sequence + '"]');
    return row && Math.abs(row.getBoundingClientRect().top - log.getBoundingClientRect().top - anchor.offset) < 6;
  }, anchor);
  timings.anchorBeforeLatestMs = (await page.evaluate(() => performance.now())) - restoreStarted;
  await waitForCount('held-latest', 1);
  const firstRestoreRead = await page.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-history-reads') || '[]')
    .find(row => row.id === 'managed:workspace-preview'));
  assert.equal(firstRestoreRead.direction, 'after');
  assert.match(firstRestoreRead.cursor, /^managed:workspace-preview:\d+$/);
  await page.evaluate(() => sessionStorage.removeItem('fixture-flow-hold-latest'));
  await emit('release-latest');
  await latest.click();
  await assertAtEnd();
  checks.push('a distant history anchor is visibly restored while latest is held, using a bounded host seek first');
  await message.fill('回执先到的流畅性检查');
  await send.click();
  await log.getByText('回执先到的流畅性检查', { exact: true }).waitFor();
  await log.getByText('等待执行', { exact: true }).waitFor();
  await noTransportCopy();
  await assertAtEnd();
  await emit('start-1');
  await emit('complete-1');
  await log.getByText('短回复 1。', { exact: true }).waitFor();
  await assertAtEnd();
  assert.equal(await log.getByText('回执先到的流畅性检查', { exact: true }).count(), 1);
  geometry.receiptFirst = await scrollFacts();
  checks.push('switches restore each reading position; send resumes following; receipt-first short reply renders at the bottom');

  await sidebar.getByRole('button', { name: '新对话', exact: true }).click();
  await message.fill('先创建再发送的首条消息');
  await send.click();
  await log.getByText('先创建再发送的首条消息', { exact: true }).waitFor();
  await noTransportCopy();
  await message.fill('创建尚未回执时写的下一条');
  await message.evaluate(node => node.form.requestSubmit());
  assert.equal(await readCount('create'), 1);
  assert.equal(await page.evaluate(() => Number(sessionStorage.getItem('fixture-first-submissions'))), 1);
  await emit('release-create');
  await waitForCount('send', 2);
  await message.fill('发送尚未回执时写的下一条');
  await assertAtEnd();
  await emit('release-send');
  await waitForCount('status', 1);
  assert.equal(await message.inputValue(), '发送尚未回执时写的下一条');
  await executorTrigger.click();
  await executorOptions.getByText(/正在读取执行器状态|当前轮次结束后可切换执行器/).waitFor();
  await shot('executor-status-pending');
  await log.locator('article[data-sequence]').getByText('先创建再发送的首条消息', { exact: true }).waitFor();
  assert.equal(await log.getByText('先创建再发送的首条消息', { exact: true }).count(), 1);
  await noTransportCopy();
  if (!await executorOptions.isVisible()) await executorTrigger.click();
  await executorOptions.getByText('当前轮次结束后可切换执行器。', { exact: true }).waitFor();
  await emit('release-status');
  await emit('complete-2');
  await log.getByText('短回复 2。', { exact: true }).waitFor();
  assert.equal(await message.inputValue(), '发送尚未回执时写的下一条');
  await assertAtEnd();
  if (!await executorOptions.isVisible()) await executorTrigger.click();
  await executorOptions.getByRole('button', { name: 'OpenCode', exact: true }).click();
  await executorOptions.getByRole('alert').getByText(/OpenCode 配置不可用/).waitFor();
  await shot('executor-target-unavailable');
  assert.equal(await readCount('send'), 2);
  geometry.eventsFirst = await scrollFacts();
  checks.push('first-send bubble appears immediately; creation and send receipts preserve newer drafts; duplicate submit is rejected; executor remains operable');

  await sidebar.getByRole('button', { name: '新对话', exact: true }).click();
  await page.evaluate(() => sessionStorage.setItem('fixture-flow-create-uncertain', '1'));
  await message.fill('必须保留的首条草稿');
  await send.click();
  await waitForCount('create', 2);
  await emit('release-create');
  await button('刷新状态').waitFor();
  assert.equal(await message.inputValue(), '');
  assert.equal(await send.isDisabled(), true);
  await button('刷新状态').click();
  await button('结束等待').waitFor();
  await message.fill('核对后更新的草稿');
  await shot('uncertain-create');
  await button('结束等待').click();
  await button('刷新状态').waitFor({ state: 'detached' });
  assert.equal(await message.inputValue(), '核对后更新的草稿');
  await button('编辑消息').click();
  assert.equal(await message.inputValue(), '核对后更新的草稿\n\n必须保留的首条草稿');
  assert.equal(await send.isEnabled(), true);
  assert.equal(await readCount('create'), 2);
  assert.equal(await readCount('send'), 2);
  checks.push('uncertain creation can stop waiting after checking the original receipt and preserves edits without resubmitting');

  await sidebar.locator('[data-session-row="managed:workspace-preview"]').first().click();
  await log.getByText('短回复 1。', { exact: true }).waitFor();
  await page.evaluate(() => sessionStorage.setItem('fixture-flow-send-disconnect', '1'));
  await message.evaluate(node => {
    node.addEventListener('input', () => {
      performance.mark('flow-input');
      requestAnimationFrame(() => {
        if (node.value === '短断线时已受理的消息') performance.mark('flow-local-input');
      });
    }, { once: true });
    node.form.addEventListener('submit', () => performance.mark('flow-submit'), { once: true });
    const log = document.querySelector('[role="log"]');
    const observer = new MutationObserver(() => {
      if (log.textContent.includes('短断线时已受理的消息') && !performance.getEntriesByName('flow-local-bubble').length) {
        performance.mark('flow-local-bubble');
      }
      if (log.textContent.includes('短回复 3。')) {
        performance.mark('flow-rendered');
        observer.disconnect();
      }
    });
    observer.observe(log, { childList: true, subtree: true, characterData: true });
  });
  await message.fill('短断线时已受理的消息');
  await send.click();
  await button('更多发送操作').waitFor();
  assert.equal(await log.getByText('短回复 1。', { exact: true }).isVisible(), true);
  await message.fill('短断线期间写的下一条');
  assert.equal(await send.isDisabled(), true);
  await emit('reconnect');
  await waitForCount('readback', 1);
  await button('更多发送操作').waitFor({ state: 'hidden' });
  await emit('complete-3');
  await log.getByText('短回复 3。', { exact: true }).waitFor();
  assert.equal(await readCount('send'), 3);
  assert.equal(await readCount('reconcile'), 0);
  assert.equal(await log.getByText('短断线时已受理的消息', { exact: true }).count(), 1);
  assert.equal(await message.inputValue(), '短断线期间写的下一条');
  timings.disconnectedSend = await page.evaluate(() => {
    const at = name => performance.getEntriesByName(name)[0]?.startTime;
    return {
      inputToObservedMs: at('flow-local-input') - at('flow-input'),
      submitToBubbleMs: at('flow-local-bubble') - at('flow-submit'),
      submitToFixtureHostMs: at('fixture-flow:received-3') - at('flow-submit'),
      hostToFixtureTurnEventMs: at('fixture-flow:started-3') - at('fixture-flow:received-3'),
      fixtureReplyToRenderedMs: at('flow-rendered') - at('fixture-flow:reply-3'),
    };
  });
  assert.ok(Object.values(timings.disconnectedSend).every(value => Number.isFinite(value) && value >= 0));
  await shot('recovered-with-next-draft');
  await page.reload({ waitUntil: 'domcontentloaded' });
  await sidebar.locator('[data-session-row="managed:workspace-preview"]').first().click();
  await log.getByText('短回复 3。', { exact: true }).waitFor();
  assert.equal(await message.inputValue(), '短断线期间写的下一条');
  assert.equal(await readCount('send'), 3);
  checks.push('short outage keeps the last transcript, reads the original request without invoking reconciliation or sending again, and preserves the later draft after reload');

  await page.evaluate(() => {
    sessionStorage.removeItem('fixture-flow-send-disconnect');
    sessionStorage.setItem('fixture-flow-reversed', '1');
  });
  const sameText = '连续发送完全相同的正文';
  await message.fill(sameText);
  const png = readFileSync(resolve(root, '../docs/ui-reviews/conversation-v03/sample-build.png')).toString('base64');
  await message.evaluate((input, png) => {
    const bytes = Uint8Array.from(atob(png), character => character.charCodeAt(0));
    const data = new DataTransfer();
    for (const name of ['一.png', '二.png']) data.items.add(new File([bytes], name, { type: 'image/png' }));
    input.dispatchEvent(new ClipboardEvent('paste', { bubbles: true, cancelable: true, clipboardData: data }));
  }, png);
  await page.locator('.workspace-conversation-thumbnail').nth(1).waitFor();
  await send.click();
  const pendingBubble = log.locator('.conversation-submitted-message').filter({ hasText: sameText });
  await pendingBubble.getByText('包含 2 张图片', { exact: true }).waitFor();
  await waitForCount('send', 4);
  await emit('unrelated-4');
  await log.locator('article[data-sequence]').getByText(sameText, { exact: true }).waitFor();
  assert.equal(await pendingBubble.count(), 1, 'a different request with identical text cannot remove the pending message');
  await message.fill('附件回执到来前写的新草稿');
  await other.click();
  await log.getByText('检查项目列表里的筛选条件。', { exact: true }).waitFor();
  assert.equal(await pendingBubble.count(), 0);
  await emit('start-4');
  await emit('complete-4');
  await emit('receipt-4');
  await sidebar.locator('[data-session-row="managed:workspace-preview"]').first().click();
  await log.getByText('短回复 4。', { exact: true }).waitFor();
  await pendingBubble.waitFor({ state: 'detached' });
  assert.equal(await message.inputValue(), '附件回执到来前写的新草稿');

  await message.fill(sameText);
  await send.click();
  await waitForCount('send', 5);
  await pendingBubble.waitFor();
  await emit('receipt-5');
  await emit('unrelated-5');
  await page.waitForFunction(text => [...document.querySelectorAll('[role="log"] article[data-sequence] p')]
    .filter(node => node.textContent === text).length >= 3, sameText);
  assert.equal(await pendingBubble.count(), 1, 'the receipt never matches an older event by its text');
  await emit('start-5');
  await emit('complete-5');
  await log.getByText('短回复 5。', { exact: true }).waitFor();
  await pendingBubble.waitFor({ state: 'detached' });
  await message.fill('短断线期间写的下一条');
  checks.push('two pictures remain two before receipt; repeated text with opposite receipt order reconciles by session and provider identity');
  await page.evaluate(() => {
    sessionStorage.removeItem('fixture-flow-reversed');
    sessionStorage.setItem('fixture-flow-stream-tools', '1');
  });
  await message.fill('来回切换后看流式回复和对应工具');
  await send.click();
  await waitForCount('send', 6);
  await emit('start-6');
  await emit('preview-6');
  const preview = log.locator('.managed-conversation-preview');
  await preview.getByText('片段 A', { exact: true }).waitFor();
  await emit('long-preview-6');
  await preview.getByText(/锚点之后的流式正文/).waitFor();
  await latest.waitFor();
  const currentQuestion = log.locator('article.user[data-sequence]').filter({ hasText: '来回切换后看流式回复和对应工具' });
  await page.waitForFunction(() => {
    const log = document.querySelector('[role="log"]');
    const row = [...log.querySelectorAll('article.user')].find(article => article.textContent.includes('来回切换后看流式回复和对应工具'));
    return row && Math.abs(row.getBoundingClientRect().top - log.getBoundingClientRect().top - 20) < 4;
  });
  const anchorY = (await currentQuestion.boundingBox()).y;
  await shot('new-turn-held-above-stream-tail');
  await emit('long-extend-6');
  await preview.getByText('继续输出', { exact: true }).waitFor();
  assert.ok(Math.abs((await currentQuestion.boundingBox()).y - anchorY) < 4, 'a growing stream keeps the new user row anchored');
  await latest.click();
  await assertAtEnd();
  await message.fill('流式回复期间写的下一条');
  await other.click();
  await log.getByText('检查项目列表里的筛选条件。', { exact: true }).waitFor();
  await sidebar.locator('[data-session-row="managed:workspace-preview"]').first().click();
  await preview.getByText('继续输出', { exact: true }).waitFor();
  const stable = preview.locator('.managed-markdown p').first();
  await stable.evaluate(node => node.dataset.probeStable = 'yes');
  await emit('extend-6');
  await preview.getByText('片段 A 和后续字词', { exact: true }).waitFor();
  assert.equal(await stable.getAttribute('data-probe-stable'), 'yes');
  assert.equal(await message.inputValue(), '流式回复期间写的下一条');
  await emit('complete-6');
  await log.getByText('短回复 6。', { exact: true }).waitFor();
  const code = log.locator('.managed-markdown-code').filter({ hasText: 'line-1' });
  await code.getByRole('button', { name: '展开代码 · 24 行' }).waitFor();
  assert.equal(await code.locator('pre').innerText(), Array.from({ length: 8 }, (_, i) => 'line-' + (i + 1)).join('\n'));
  await code.getByRole('button', { name: '复制代码' }).click();
  assert.equal((await page.evaluate(() => navigator.clipboard.readText())).replace(/\r\n/g, '\n'),
    Array.from({ length: 24 }, (_, i) => 'line-' + (i + 1)).join('\n'));
  await code.getByRole('button', { name: '展开代码 · 24 行' }).click();
  await code.getByRole('button', { name: '收起代码' }).waitFor();
  const process = log.locator('.managed-turn-process').filter({ hasText: '核对隔离样本' });
  assert.equal(await process.count(), 1);
  await process.locator(':scope > summary').click();
  await process.getByText('核对隔离样本', { exact: true }).waitFor();
  await process.getByText('读取样本输出', { exact: true }).waitFor();
  const table = log.locator('.managed-markdown-table').filter({ hasText: 'long-cell' });
  await table.getByRole('button', { name: '证据' }).waitFor();
  const tableGeometry = await table.evaluate(node => ({ local: node.scrollWidth > node.clientWidth,
    logFits: node.closest('[role=log]').scrollWidth === node.closest('[role=log]').clientWidth }));
  assert.deepEqual(tableGeometry, { local: true, logFits: true });
  assert.equal(await code.getByRole('button', { name: '复制代码' }).textContent(), '');
  await message.fill('短断线期间写的下一条');
  await shot('settled-code-and-tool');
  checks.push('switches during streaming preserve draft, stable Markdown blocks and tool turn; folded code copies full source');
  const secondWindow = await context.newPage();
  await secondWindow.goto(fixture, { waitUntil: 'domcontentloaded' });
  await secondWindow.locator('#shell-sidebar [data-session-row="managed:workspace-preview-followup"]').first().click();
  const secondDraft = secondWindow.getByRole('textbox', { name: '消息', exact: true });
  await secondDraft.fill('另一窗口中的其他会话草稿');
  await secondDraft.blur();
  assert.equal(await message.inputValue(), '短断线期间写的下一条');
  await sidebar.locator('[data-session-row="managed:workspace-preview-followup"]').first().click();
  await page.waitForFunction(() => document.querySelector('textarea[aria-label="消息"]')?.value === '另一窗口中的其他会话草稿');
  await message.evaluate(node => {
    const nativeValue = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value').set;
    nativeValue.call(node, '当前窗口的并发编辑');
    node.dispatchEvent(new Event('input', { bubbles: true }));
    // Simulates the other window's write landing before its storage event.
    localStorage.setItem('workspace-conversation-draft.v2:fixture-project:drafts:managed%3Aworkspace-preview-followup', '另一窗口的并发编辑');
  });
  await page.getByText('另一窗口的草稿已保留', { exact: true }).waitFor();
  assert.equal(await message.inputValue(), '另一窗口的并发编辑');
  await page.getByRole('button', { name: '追加到当前草稿', exact: true }).click();
  assert.equal(await message.inputValue(), '另一窗口的并发编辑\n\n当前窗口的并发编辑');
  await secondWindow.close();
  checks.push('draft updates in another window remain scoped to the original conversation');

  const activeDraftKey = 'workspace-conversation-draft.v2:fixture-project:drafts:managed%3Aworkspace-preview-followup';
  await page.clock.install();
  await page.clock.pauseAt(new Date(Date.now() + 5000));
  await message.fill('正在输入第一段');
  await page.clock.runFor(70);
  await message.fill('正在输入第一段，又写了第二段');
  await page.clock.runFor(70);
  assert.equal(await page.evaluate(key => localStorage.getItem(key), activeDraftKey), '正在输入第一段，又写了第二段');
  const longDraft = '第三段为未发送的长草稿。'.repeat(800);
  await message.fill(longDraft);
  await message.blur();
  assert.equal(await page.evaluate(key => localStorage.getItem(key), activeDraftKey), longDraft);
  await page.reload({ waitUntil: 'domcontentloaded' });
  await sidebar.locator('[data-session-row="managed:workspace-preview-followup"]').first().click();
  await page.waitForFunction(text => document.querySelector('textarea[aria-label="消息"]')?.value === text, longDraft);
  assert.equal(await readCount('send'), 6);
  checks.push('continuous typing checkpoints draft text and a long paste survives reload without being sent');

  const cold = await browser.newPage({ viewport: { width: 1280, height: 820 } });
  try {
    await cold.goto(fixture + '&hold-catalog', { waitUntil: 'domcontentloaded' });
    const input = cold.getByRole('textbox', { name: '消息', exact: true });
    const coldLog = cold.getByRole('log', { name: '对话消息', exact: true });
    await input.fill('目录还在后台读取时的首条消息');
    await cold.getByRole('button', { name: '发送', exact: true }).click({ timeout: 5000 });
    await coldLog.getByText('目录还在后台读取时的首条消息', { exact: true }).waitFor();
    await coldLog.getByText('等待执行', { exact: true }).waitFor();
    await input.fill('目录仍未返回时继续写下一条');
    assert.equal(await cold.evaluate(() => Number(sessionStorage.getItem('fixture-flow-create'))), 1);
    assert.equal(await cold.evaluate(() => sessionStorage.getItem('fixture-catalog-released')), null);
    await cold.evaluate(() => window.dispatchEvent(new Event('fixture-flow-release-create')));
    await cold.waitForFunction(() => Number(sessionStorage.getItem('fixture-flow-send')) === 1);
    await cold.evaluate(() => window.dispatchEvent(new Event('fixture-release-catalog')));
    await cold.evaluate(() => window.dispatchEvent(new Event('fixture-flow-release-send')));
    await coldLog.locator('article[data-sequence]').getByText('目录还在后台读取时的首条消息', { exact: true }).waitFor();
    await cold.evaluate(() => window.dispatchEvent(new Event('fixture-flow-release-status')));
    await cold.evaluate(() => window.dispatchEvent(new Event('fixture-flow-complete-1')));
    await coldLog.getByText('短回复 1。', { exact: true }).waitFor();
    assert.equal(await input.inputValue(), '目录仍未返回时继续写下一条');
  } finally {
    await cold.close();
  }
  checks.push('registered project first submit and subsequent editing do not wait for a slow catalog');
  const restarted = await browser.newPage({ viewport: { width: 1280, height: 820 } });
  try {
    await restarted.goto(fixture + '&hold-catalog', { waitUntil: 'domcontentloaded' });
    const input = restarted.getByRole('textbox', { name: '消息', exact: true });
    const transcript = restarted.getByRole('log', { name: '对话消息', exact: true });
    const prompt = '回执丢失时只查询原首条消息';
    await restarted.evaluate(() => sessionStorage.setItem('fixture-first-drop-receipt', '1'));
    await input.fill(prompt);
    await restarted.getByRole('button', { name: '发送', exact: true }).click();
    await transcript.getByText(prompt, { exact: true }).waitFor();
    await input.fill('重开时恢复这条后续草稿');
    await restarted.evaluate(() => window.dispatchEvent(new Event('fixture-flow-release-create')));
    await restarted.waitForFunction(() => Number(sessionStorage.getItem('fixture-flow-send')) === 1);
    await restarted.evaluate(() => window.dispatchEvent(new Event('fixture-flow-release-send')));
    await restarted.waitForFunction(() => Object.keys(sessionStorage)
      .some(key => key.startsWith('fixture-first-submission:') && JSON.parse(sessionStorage.getItem(key)).state === 'accepted'));
    await input.blur();
    await restarted.reload({ waitUntil: 'domcontentloaded' });
    await restarted.evaluate(() => window.dispatchEvent(new Event('fixture-release-catalog')));
    await transcript.locator('article[data-sequence]').getByText(prompt, { exact: true }).waitFor();
    assert.equal(await transcript.getByText(prompt, { exact: true }).count(), 1);
    assert.equal(await input.inputValue(), '重开时恢复这条后续草稿');
    assert.deepEqual(await restarted.evaluate(() => [
      'fixture-first-submissions', 'fixture-flow-create', 'fixture-flow-send',
    ].map(key => Number(sessionStorage.getItem(key)))), [1, 1, 1]);
  } finally {
    await restarted.close();
  }
  checks.push('reload after losing the first-response receipt reads the original admission and retains the later draft');

  const rewound = await browser.newPage({ viewport: { width: 1280, height: 820 } });
  try {
    await rewound.goto(fixture, { waitUntil: 'domcontentloaded' });
    const transcript = rewound.getByRole('log', { name: '对话消息', exact: true });
    await transcript.locator('[data-sequence]').first().waitFor();
    const next = rewound.locator('#shell-sidebar [data-session-row="managed:workspace-preview-followup"]').first();
    await next.hover();
    await rewound.waitForFunction(() => JSON.parse(sessionStorage.getItem('fixture-history-reads') || '[]')
      .some(read => read.id === 'managed:workspace-preview-followup' && read.direction === 'latest' && read.limit === 100));
    await rewound.evaluate(() => {
      const forbidden = '先确认当前筛选规则，再核对切换项目后是否保留用户选择。';
      window.fixtureRenderedRecalledMessage = false;
      new MutationObserver(() => {
        if (document.querySelector('[role="log"]')?.textContent.includes(forbidden)) window.fixtureRenderedRecalledMessage = true;
      }).observe(document.getElementById('root'), { subtree: true, childList: true, characterData: true });
      window.dispatchEvent(new Event('fixture-flow-invalidate-prefetch'));
    });
    await next.click();
    await transcript.getByText('检查项目列表里的筛选条件。', { exact: true }).waitFor();
    assert.equal(await rewound.evaluate(() => window.fixtureRenderedRecalledMessage), false);
    const reads = await rewound.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-history-reads') || '[]')
      .filter(read => read.id === 'managed:workspace-preview-followup' && read.direction === 'latest'));
    assert.deepEqual(reads.map(read => read.limit), [100, 100], 'a history revision change fetches a fresh window');
  } finally {
    await rewound.close();
  }
  checks.push('a rewind between prefetch and selection never displays the recalled message');
  assert.deepEqual(errors, []);
  assert.deepEqual(hashes(), source);
  writeFileSync(resolve(runtime.directory, 'result.json'), JSON.stringify({ checks, geometry, timings, source }, null, 2));
  console.log(JSON.stringify({ groups: checks.length, evidence: runtime.directory }));
} catch (error) {
  await shot('failure').catch(() => {});
  writeFileSync(resolve(runtime.directory, 'failure.json'), JSON.stringify({ error: String(error), checks, geometry, timings, errors }, null, 2));
  throw error;
} finally {
  await browser.close();
  await server.close();
}
