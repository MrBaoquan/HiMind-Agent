import assert from 'node:assert/strict';
import { mkdirSync, writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { chromium } from 'playwright';
import { sessionAction, sessionRows, showHistory, waitForSessionFocus } from './fixtures/conversation-controls.mjs';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const evidence = process.env.MANAGED_RESULTS_EVIDENCE || resolve(root, '../target/conversation-ui/results-retry/browser');
mkdirSync(evidence, { recursive: true });
const server = await createServer({ root, cacheDir: resolve(evidence, 'vite-cache'), configFile: false,
  plugins: [react(), { name: 'conversation-result-fixture', configureServer(vite) {
    vite.middlewares.use('/__results', async (_request, response) => {
      response.setHeader('Content-Type', 'text/html');
      response.end(await vite.transformIndexHtml('/__results', '<!doctype html><html lang="zh"><head><link rel="icon" href="data:," /></head><body><div id="root"></div><script type="module" src="/scripts/fixtures/workspace-conversation.tsx"></script></body></html>'));
    });
  } }], server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ headless: true, ...(process.env.CHROMIUM_EXECUTABLE ? { executablePath: process.env.CHROMIUM_EXECUTABLE } : {}) });
const errors = [];
const cases = [];
const geometry = [];
const contexts = [];
const original = '修复筛选条件变化后错误的列表页码。';
const url = `http://127.0.0.1:${server.httpServer.address().port}/__results`;
async function failedFixture(query = '', viewport = { width: 1200, height: 850 }) {
  const context = await browser.newContext({ viewport }); contexts.push(context);
  const page = await context.newPage(); page.on('pageerror', error => errors.push(error.message));
  await page.goto(`${url}?turn-failure=1&${query}`);
  await page.getByRole('button', { name: '新建对话', exact: true }).click();
  const input = page.getByRole('textbox', { name: '消息', exact: true });
  await input.waitFor();
  if (query.includes('retry-attachment')) {
    await page.getByRole('button', { name: '添加附件', exact: true }).click();
    await page.getByRole('button', { name: '选择图片', exact: true }).click();
  }
  await input.fill(original);
  await page.getByRole('button', { name: '发送', exact: true }).click();
  await page.getByRole('region', { name: '本轮失败', exact: true }).waitFor();
  return { page, input };
}
async function messages(page) { return page.locator('article.user .managed-message-text').allTextContents(); }
async function backend(page) { return page.evaluate(() => JSON.parse(localStorage.getItem('managed-conversation-browser-backend'))); }
async function measure(page, name) {
  const result = await page.locator('.workspace-conversation-compose').evaluate(form => {
    const rect = form.getBoundingClientRect();
    const transcript = document.querySelector('.workspace-conversation-transcript').getBoundingClientRect();
    return { width: innerWidth, height: innerHeight, left: rect.left, right: rect.right, top: rect.top, bottom: rect.bottom,
      transcriptLeft: transcript.left, transcriptRight: transcript.right, overflow: document.documentElement.scrollWidth > innerWidth };
  });
  assert.ok(!result.overflow && result.bottom <= result.height + 1 && result.left >= -1 && result.right <= result.width + 1);
  assert.ok(Math.abs(result.left - result.transcriptLeft) <= 1 && Math.abs(result.right - result.transcriptRight) <= 1);
  geometry.push({ name, ...result });
}
try {
  const replay = await failedFixture('text-failure&native-model-not-found');
  const recovery = replay.page.getByRole('region', {name:'本轮失败', exact:true});
  await recovery.getByText('当前服务找不到所选模型。', { exact: true }).waitFor();
  await recovery.getByRole('button', {name:'重试回复', exact:true}).waitFor();
  assert.equal(await recovery.getByRole('button', {name:'编辑消息', exact:true}).count(), 0);
  await recovery.getByLabel('恢复选项', {exact:true}).click();
  await recovery.getByRole('button', {name:'编辑消息', exact:true}).waitFor();
  await recovery.getByLabel('恢复选项', {exact:true}).press('Escape');
  await recovery.getByRole('button', {name:'编辑消息', exact:true}).waitFor({state:'hidden'});
  await replay.page.screenshot({path:resolve(evidence,'single-primary-recovery.png')});
  const beforeRetry = Object.keys((await backend(replay.page)).receipts);
  await replay.input.fill('重试时保留的下一条草稿');
  await replay.page.getByRole('button', { name: '重试回复', exact: true }).click();
  await replay.page.waitForFunction(() => document.querySelectorAll('article.user').length === 2);
  assert.deepEqual(await messages(replay.page), [original, original]);
  const afterRetry = Object.keys((await backend(replay.page)).receipts);
  assert.equal(afterRetry.filter(id => !beforeRetry.includes(id)).length, 1);
  assert.equal(await replay.input.inputValue(), '重试时保留的下一条草稿');
  cases.push('confirmed-text-retry-uses-one-fresh-request-and-preserves-the-next-draft');
  const { page, input } = await failedFixture('result-actions=1');
  assert.equal(await page.getByRole('button', { name: '重试回复', exact: true }).count(), 0, 'a failed turn with a tool result requires manual review before resending');
  assert.equal(await input.inputValue(), '');
  const originalBackend = await backend(page);
  await page.reload();
  await page.getByRole('button', { name: '编辑消息', exact: true }).click();
  await page.getByText('已放入草稿，可修改后作为新消息发送。', { exact: true }).waitFor();
  assert.equal(await input.inputValue(), original);
  assert.deepEqual(await messages(page), [original]);
  assert.equal(Object.keys((await backend(page)).receipts).length, Object.keys(originalBackend.receipts).length);
  assert.equal(await page.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-request-reads')).at(-1).reconcile), false);
  await page.screenshot({ path: resolve(evidence, 'failed-message-edit-draft.png') });
  cases.push('reload-recovers-latest-submission-identity-and-only-stages-a-draft', 'read-only-request-check-never-replays-accepted-request');

  await input.fill('保留用户已写的新草稿');
  await page.getByRole('button', { name: '编辑消息', exact: true }).click();
  await page.getByRole('button', { name: '追加到草稿', exact: true }).waitFor();
  assert.equal(await input.inputValue(), '保留用户已写的新草稿');
  await page.screenshot({ path: resolve(evidence, 'failed-message-preserves-new-draft.png') });
  await page.getByRole('button', { name: '取消', exact: true }).click();
  assert.equal(await input.inputValue(), '保留用户已写的新草稿');
  await page.getByRole('button', { name: '编辑消息', exact: true }).click();
  await page.getByRole('button', { name: '追加到草稿', exact: true }).click();
  await page.waitForFunction(expected => document.querySelector('textarea[aria-label="消息"]').value === expected, `保留用户已写的新草稿\n\n${original}`);
  assert.deepEqual(await messages(page), [original]);
  cases.push('existing-draft-cancel-preserves-content', 'explicit-append-preserves-both-draft-and-original-message');

  await input.fill('修改后的新需求');
  await page.getByRole('button', { name: '发送', exact: true }).click();
  await page.locator('article.user').filter({ hasText: '修改后的新需求' })
    .getByRole('region', { name: '本轮失败', exact: true }).getByRole('button', { name: '编辑消息', exact: true }).waitFor();
  assert.deepEqual(await messages(page), [original, '修改后的新需求']);
  const afterSend = await backend(page);
  const sendReceipts = Object.values(afterSend.receipts).filter(receipt => receipt.turn_id);
  assert.equal(sendReceipts.length, 2);
  assert.notEqual(sendReceipts[0].request_id, sendReceipts[1].request_id);
  cases.push('explicit-send-creates-new-request-and-keeps-original-message-and-result');

  const resource = name => page.getByRole('button', { name, exact: true }).last();
  const reveal = resource('结果文件');
  await reveal.click();
  await page.locator('[data-source-line="12"]').getByText('示例第 12 行', { exact: true }).waitFor();
  await reveal.click({ button: 'right' });
  await page.getByRole('menuitem', { name: '在系统文件夹中查看', exact: true }).click();
  const calls = await page.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-result-reveals')));
  assert.deepEqual(calls.at(-1), { path: 'src/result file.md', sessionId: afterSend.sessions[0].session_id });
  assert.equal(await page.getByRole('button', { name: '越界', exact: true }).count(), 0);
  await resource('协议').click();
  await page.getByText('路径超出会话工作区', { exact: true }).waitFor();
  await resource('已删除').click();
  await page.getByText('文件或目录已不存在', { exact: true }).waitFor();
  await page.locator('.managed-tool-result summary').last().click();
  const reviewLink = resource('src/edited.md');
  await reviewLink.focus();
  await reviewLink.press('Shift+F10');
  await page.getByRole('menuitem', { name: '在右侧打开', exact: true }).click();
  await page.getByRole('tabpanel').getByText('原生编辑结果', { exact: true }).waitFor();
  assert.equal(await page.evaluate(() => sessionStorage.getItem('fixture-opened-external-url')), null);
  cases.push('local-markdown-opens-source-line', 'unsafe-links-are-scoped', 'missing-result-reports-native-error', 'native-edit-result-opens-by-keyboard-without-opening-web-url');
  await measure(page, 'desktop-expanded-result');
  await page.screenshot({ path: resolve(evidence, 'local-results-desktop.png') });
  await page.setViewportSize({ width: 1013, height: 675 });
  await measure(page, 'compact-expanded-result');
  await page.screenshot({ path: resolve(evidence, 'local-results-compact.png') });

  const encoded = await failedFixture('result-actions=1');
  await encoded.page.evaluate(() => {
    const key = 'managed-conversation-browser-backend'; const data = JSON.parse(localStorage.getItem(key));
    data.events.find(row => row.event.event_type === 'message.assistant').event.payload.content =
      '[编码片段](reports/a%2520b.md) · [百分号](reports/100%25done.md) · [字面位置](reports/file%23L12)';
    const edited = data.events.find(row => row.event.payload.review?.kind === 'file_edit');
    edited.event.payload.review.path = 'native/100%done.md';
    for (const [index, path] of ['native/a%20b.md', 'native/file#L12'].entries()) {
      const row = structuredClone(edited); row.sequence = data.events.length + 1;
      row.event.provider_event_id = 'native-percent-' + index; row.event.payload.activity_id = 'native-percent-' + index;
      row.event.payload.review.path = path; data.events.push(row);
    }
    localStorage.setItem(key, JSON.stringify(data));
  });
  await encoded.page.reload();
  for (const [label, path] of [['编码片段', 'reports/a%20b.md'], ['百分号', 'reports/100%done.md'], ['字面位置', 'reports/file#L12']]) {
    const link = encoded.page.getByRole('button', { name: label, exact: true });
    await link.click({ button: 'right' });
    await encoded.page.getByRole('menuitem', { name: '在系统文件夹中查看', exact: true }).click();
    assert.equal(await encoded.page.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-result-reveals')).at(-1).path), path);
  }
  cases.push('markdown-percent-encoded-destinations-decode-exactly-once', 'encoded-hash-remains-a-literal-file-name');
  for (const path of ['native/100%done.md', 'native/a%20b.md', 'native/file#L12']) {
    const review = encoded.page.locator('.managed-tool-result').filter({ hasText: `修改文件 · ${path}` });
    await review.locator('summary').click();
    const button = review.getByRole('button', { name: path, exact: true });
    await button.click({ button: 'right' });
    await encoded.page.getByRole('menuitem', { name: '在系统文件夹中查看', exact: true }).click();
    assert.equal(await encoded.page.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-result-reveals')).at(-1).path), path);
  }
  assert.equal(await encoded.page.evaluate(() => sessionStorage.getItem('fixture-opened-external-url')), null);
  cases.push('native-tool-paths-preserve-literal-percent-and-location-like-suffixes');
  await encoded.page.screenshot({ path: resolve(evidence, 'local-results-percent-paths.png') });

  const dense = await failedFixture('result-actions=1', { width: 560, height: 820 });
  await dense.page.evaluate(() => {
    const key = 'managed-conversation-browser-backend';
    const data = JSON.parse(localStorage.getItem(key));
    data.events.find(row => row.event.event_type === 'message.assistant').event.payload.content =
      Array.from({ length: 20 }, (_, index) => `[查看第 ${index + 1} 行](src/result%20file.md#L${index + 1})`).join(' · ')
      + '\n\n[同名文件](reports/edited.md) · [目录](reports) · [图片](src/preview.png)';
    localStorage.setItem(key, JSON.stringify(data));
  });
  await dense.page.reload();
  await dense.page.getByRole('button', { name: '查看第 20 行', exact: true }).waitFor();
  assert.equal(await dense.page.locator('article.assistant .conversation-resource-link').count(), 23);
  assert.equal(await dense.page.getByText('在系统文件夹中查看', { exact: true }).count(), 0);
  assert.notEqual(await dense.page.getByRole('button', { name: '同名文件', exact: true }).getAttribute('title'),
    await dense.page.getByRole('button', { name: '查看第 20 行', exact: true }).getAttribute('title'));
  await dense.page.getByRole('button', { name: '目录', exact: true }).click();
  await dense.page.locator('[aria-current="location"][title="reports"]').waitFor();
  await dense.page.getByRole('button', { name: '收起右侧栏', exact: true }).click();
  await dense.page.getByRole('button', { name: '图片', exact: true }).click();
  await dense.page.getByRole('img', { name: 'preview.png', exact: true }).waitFor();
  await dense.page.getByRole('button', { name: '收起右侧栏', exact: true }).click();
  for (const scheme of ['light', 'dark']) {
    await dense.page.emulateMedia({ colorScheme: scheme });
    await dense.page.screenshot({ path: resolve(evidence, `dense-resources-${scheme}.png`) });
  }
  cases.push('twenty-links-keep-inline-density-in-both-themes', 'directory-locates-the-tree-and-image-opens-in-the-panel');

  const attachment = await failedFixture('retry-attachment=1');
  await attachment.page.getByRole('button', { name: '编辑消息', exact: true }).click();
  await attachment.page.getByText('已放入草稿。原消息的图片和文件权限需重新选择，确认后再发送。', { exact: true }).waitFor();
  await attachment.page.getByRole('button', { name: '发送', exact: true }).click();
  await attachment.page.locator('article.user').nth(1).getByRole('region', { name: '本轮失败', exact: true })
    .getByRole('button', { name: '编辑消息', exact: true }).waitFor();
  assert.equal(await attachment.page.evaluate(() => sessionStorage.getItem('fixture-last-image-grant')), '');
  assert.equal((await backend(attachment.page)).events.filter(row => row.event.event_type === 'message.user').at(-1).event.payload.image_count, undefined);
  cases.push('recovery-does-not-reuse-original-attachment-grant');

  for (const query of ['request-unconfirmed=1', 'request-mismatch=1']) {
    const blocked = await failedFixture(query);
    await blocked.page.getByRole('button', { name: '编辑消息', exact: true }).click();
    await blocked.page.getByText('原请求状态未确认。请先核对会话，再编辑消息。', { exact: true }).waitFor();
    assert.equal(await blocked.input.inputValue(), '');
    assert.deepEqual(await messages(blocked.page), [original]);
    assert.equal(Object.values((await backend(blocked.page)).receipts).filter(receipt => receipt.turn_id).length, 1);
    cases.push(query.startsWith('request-unconfirmed') ? 'indeterminate-request-cannot-stage-a-retry' : 'mismatched-receipt-cannot-stage-a-retry');
  }

  const unknown = await failedFixture();
  await unknown.page.evaluate(() => {
    const key = 'managed-conversation-browser-backend'; const data = JSON.parse(localStorage.getItem(key));
    data.events.findLast(row => row.event.event_type === 'turn.failed').event.payload.outcome = 'unknown';
    localStorage.setItem(key, JSON.stringify(data));
    sessionStorage.setItem('fixture-stream-state', 'stale');
    sessionStorage.setItem('fixture-native-interrupt', 'false');
  });
  await unknown.page.reload();
  await unknown.page.getByText('连接中断，回复暂不可用', { exact: true }).waitFor();
  assert.equal(await unknown.page.getByRole('button', { name: '更多发送操作', exact: true }).count(), 1);
  assert.equal(await unknown.page.getByText('连接待恢复，已保存的消息仍可查看。', {exact:true}).count(), 0);
  assert.equal(await unknown.page.getByRole('region', {name:'本轮失败', exact:true}).count(), 0);
  assert.equal(await unknown.page.getByRole('button', { name: '编辑消息', exact: true }).count(), 0);
  await unknown.page.getByRole('button', { name: '更多发送操作', exact: true }).click();
  await unknown.page.getByRole('region', { name: '会话恢复', exact: true }).getByRole('button', { name: '刷新状态', exact: true }).waitFor();
  cases.push('unknown-native-outcome-has-no-retry-shortcut');

  const delayed = await failedFixture('retry-delayed=1');
  await delayed.page.getByRole('button', { name: '编辑消息', exact: true }).click();
  await delayed.page.waitForFunction(() => JSON.parse(sessionStorage.getItem('fixture-request-reads') || '[]').length === 1);
  await delayed.page.evaluate(() => window.dispatchEvent(new Event('fixture-start-next-turn')));
  await delayed.page.getByRole('button', { name: '停止本轮', exact: true }).waitFor();
  await delayed.page.evaluate(() => window.dispatchEvent(new Event('fixture-settle-retry')));
  await delayed.page.waitForFunction(() => !document.querySelector('textarea[aria-label="消息"]').disabled);
  assert.equal(await delayed.input.inputValue(), '');
  // The ordinary draft action remains available. The old request must lose its recovery controls.
  assert.equal(await delayed.page.getByRole('region', { name: '本轮失败', exact: true }).count(), 0);
  assert.equal(await delayed.page.locator('.conversation-inline-feedback').getByRole('button', { name: '编辑消息', exact: true }).count(), 0);
  assert.equal(await delayed.page.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-request-reads')).length), 1);
  cases.push('late-request-check-cannot-restore-old-message-into-new-active-turn');

  const lateReveal = await failedFixture('result-actions=1&reveal-delayed=1');
  await lateReveal.page.getByRole('button', { name: '结果文件', exact: true }).last().click({ button: 'right' });
  await lateReveal.page.getByRole('menuitem', { name: '在系统文件夹中查看', exact: true }).click();
  await lateReveal.page.getByRole('button', { name: '新建对话', exact: true }).click();
  await lateReveal.page.getByText('想在这个工作区做什么？', { exact: true }).waitFor();
  await lateReveal.page.evaluate(() => window.dispatchEvent(new Event('fixture-settle-reveal')));
  assert.equal(await lateReveal.page.getByText('已打开文件夹。', { exact: true }).count(), 0);
  cases.push('late-reveal-status-does-not-cross-conversations');

  const actionsContext = await browser.newContext({ viewport: { width: 1024, height: 768 } });
  contexts.push(actionsContext);
  const actions = await actionsContext.newPage();
  actions.on('pageerror', error => errors.push(error.message));
  await actions.goto(`${url}?plain-answer`);
  await actions.getByRole('button', { name: '新建对话', exact: true }).click();
  const draft = actions.getByRole('textbox', { name: '消息', exact: true });
  const post = actions.getByRole('button', { name: '发送', exact: true });
  await draft.fill('请解释这个构建步骤。');
  await post.click();
  const reply = actions.locator('article.assistant').first();
  const openMessageAction = async (article, user, label) => {
    const menu = user ? '更多消息操作' : '更多回复操作';
    await article.getByRole('button', { name: menu, exact: true }).press('Enter');
    await actions.getByRole('menu', { name: menu, exact: true }).getByRole('menuitem', { name: label, exact: true }).press('Enter');
  };
  await openMessageAction(reply, false, '重新生成');
  await actions.waitForFunction(() => document.querySelectorAll('article.assistant').length === 2);
  assert.deepEqual(await messages(actions), ['请解释这个构建步骤。', '请解释这个构建步骤。']);
  cases.push('regenerate-adds-a-new-text-turn-and-keeps-original');

  await openMessageAction(actions.locator('article.assistant').last(), false, '引用为文本');
  assert.equal(await draft.inputValue(), '> 这是可以重新生成的文字回复。\n\n');
  await actions.waitForFunction(() => document.activeElement === document.querySelector('textarea[aria-label="消息"]'));
  const editMessage = actions.locator('article.user').first().getByRole('button', { name: '编辑消息', exact: true });
  await editMessage.press('Enter');
  await actions.getByRole('group', { name: '保留当前草稿' }).getByRole('button', { name: '取消' }).click();
  assert.ok((await draft.inputValue()).startsWith('> '));
  await draft.fill('');
  await editMessage.press('Enter');
  assert.equal(await draft.inputValue(), '请解释这个构建步骤。');
  await draft.fill('请用两句话解释这个构建步骤。');
  await post.click();
  await actions.waitForFunction(() => document.querySelectorAll('article.assistant').length === 3);
  assert.deepEqual(await messages(actions), ['请解释这个构建步骤。', '请解释这个构建步骤。', '请用两句话解释这个构建步骤。']);
  cases.push('quote-focuses-composer-and-preserves-draft', 'sent-message-edit-adds-new-turn-without-rewriting-history');

  await (await sessionAction(actions, '删除对话')).click();
  const deleteDialog = actions.getByRole('dialog', { name: '删除对话？' });
  await deleteDialog.waitFor();
  const dialogInsets = await deleteDialog.evaluate(node => {
    const box = node.getBoundingClientRect();
    const title = node.querySelector('.modal-head strong').getBoundingClientRect();
    const body = node.querySelector('.conversation-folder-body p').getBoundingClientRect();
    return { title: title.left - box.left, body: body.left - box.left, top: title.top - box.top };
  });
  assert.ok(dialogInsets.title >= 16 && dialogInsets.top >= 16 && Math.abs(dialogInsets.title - dialogInsets.body) <= 1);
  await actions.screenshot({path:resolve(evidence,'delete-dialog-desktop.png')});
  await actions.setViewportSize({width:360,height:680});
  const compactDialog = await deleteDialog.boundingBox();
  assert.ok(compactDialog && compactDialog.x>=12 && compactDialog.x+compactDialog.width<=348);
  await actions.screenshot({path:resolve(evidence,'delete-dialog-360.png')});
  await actions.keyboard.press('Escape');
  await deleteDialog.waitFor({state:'hidden'});
  await actions.setViewportSize({width:1024,height:768});
  await waitForSessionFocus(actions);
  await (await sessionAction(actions, '删除对话')).click();
  await deleteDialog.getByRole('button', { name: '删除', exact: true }).click();
  await actions.getByRole('heading', { name: '想在这个工作区做什么？' }).waitFor();
  await showHistory(actions);
  await actions.getByRole('combobox', { name: '对话状态' }).selectOption('deleted');
  await sessionRows(actions).first().click();
  await actions.getByText('此对话已删除。恢复后可继续。').waitFor();
  assert.equal(await draft.count(), 0);
  await actions.locator('article.user').last().waitFor();
  assert.equal((await messages(actions)).length, 3);
  await (await sessionAction(actions, '恢复已删除的对话')).click();
  await draft.waitFor();
  await actions.locator('article.user').last().waitFor();
  if (!(await actions.getByRole('combobox', { name: '对话状态' }).isVisible())) await actions.getByRole('button', { name: '对话列表', exact: true }).click();
  assert.equal(await actions.getByRole('combobox', { name: '对话状态' }).inputValue(), 'active');
  assert.equal((await messages(actions)).length, 3);
  cases.push('confirm-delete-and-restore-keep-transcript-and-block-composing-in-trash');

  assert.deepEqual(errors, []);
  writeFileSync(resolve(evidence, 'result.json'), JSON.stringify({ kind: 'browser-fixture-only', cases, geometry, errors }, null, 2));
  console.log(`conversation results/retry browser fixture: ${cases.length} scenarios passed`);
} catch (error) {
  for (const context of contexts) for (const page of context.pages()) {
    await page.screenshot({ path: resolve(evidence, `failure-${contexts.indexOf(context)}.png`) }).catch(() => {});
  }
  throw error;
} finally { await browser.close(); await server.close(); }
