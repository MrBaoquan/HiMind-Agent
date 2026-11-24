import assert from 'node:assert/strict';
import { mkdirSync, writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { chromium } from 'playwright';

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
    await page.locator('.workspace-conversation-attachments summary').click();
    await page.getByRole('button', { name: '选择图片', exact: true }).click();
  }
  await input.fill(original);
  await page.getByRole('button', { name: '发送', exact: true }).click();
  await page.getByRole('button', { name: '编辑为新消息', exact: true }).waitFor();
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
  const { page, input } = await failedFixture('result-actions=1');
  assert.equal(await input.inputValue(), '');
  const originalBackend = await backend(page);
  await page.reload();
  await page.getByRole('button', { name: '编辑为新消息', exact: true }).click();
  await page.getByText('已放入草稿，可修改后作为新消息发送。', { exact: true }).waitFor();
  assert.equal(await input.inputValue(), original);
  assert.deepEqual(await messages(page), [original]);
  assert.equal(Object.keys((await backend(page)).receipts).length, Object.keys(originalBackend.receipts).length);
  assert.equal(await page.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-request-reads')).at(-1).reconcile), false);
  await page.screenshot({ path: resolve(evidence, 'failed-message-edit-draft.png') });
  cases.push('reload-recovers-latest-submission-identity-and-only-stages-a-draft', 'read-only-request-check-never-replays-accepted-request');

  const long = await failedFixture('long-failure=1');
  const longBefore = await backend(long.page);
  assert.ok(longBefore.events.length > 200);
  await long.page.reload();
  await long.page.getByRole('button', { name: '编辑为新消息', exact: true }).waitFor();
  assert.deepEqual(await messages(long.page), [], 'original user message has left the latest event window');
  const beforeRecovery = await long.page.evaluate(() => JSON.parse(localStorage.getItem('workspace-conversation-ui.v1:fixture-project')));
  assert.equal(JSON.stringify(beforeRecovery.lastSubmission).includes(original), false, 'accepted-message content is not cached with submission IDs');
  assert.equal(beforeRecovery.drafts[longBefore.sessions[0].session_id] || '', '');
  await long.page.getByRole('button', { name: '编辑为新消息', exact: true }).click();
  await long.page.getByText('已放入草稿，可修改后作为新消息发送。', { exact: true }).waitFor();
  assert.equal(await long.input.inputValue(), original);
  assert.deepEqual(await backend(long.page), longBefore, 'recovery cannot mutate event history or receipts');
  assert.equal(await long.page.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-request-reads')).every(row => !row.reconcile)), true);
  await long.page.screenshot({ path: resolve(evidence, 'long-failure-recovered-from-host-event.png') });
  cases.push('over-200-events-reload-recovers-exact-host-message-into-draft', 'long-recovery-never-resends-or-persists-content-with-submission-identity');

  await long.input.fill('保留长轮次后的新草稿');
  await long.page.getByRole('button', { name: '编辑为新消息', exact: true }).click();
  await long.page.getByRole('button', { name: '取消', exact: true }).click();
  assert.equal(await long.input.inputValue(), '保留长轮次后的新草稿');
  await long.page.getByRole('button', { name: '编辑为新消息', exact: true }).click();
  await long.page.getByRole('button', { name: '追加到草稿', exact: true }).click();
  await long.page.waitForFunction(expected => document.querySelector('textarea[aria-label="消息"]').value === expected, `保留长轮次后的新草稿\n\n${original}`);
  assert.deepEqual(await backend(long.page), longBefore);
  cases.push('long-recovery-preserves-current-draft-until-explicit-append');

  for (const query of ['long-failure=1&recovery-mismatch=1', 'long-failure=1&recovery-unavailable=1', 'long-failure=1&request-operation=1']) {
    const blocked = await failedFixture(query);
    await blocked.page.reload();
    await blocked.page.getByRole('button', { name: '编辑为新消息', exact: true }).click();
    await blocked.page.getByText('原请求状态未确认。请先核对会话，再编辑消息。', { exact: true }).waitFor();
    assert.equal(await blocked.input.inputValue(), '');
    assert.equal(Object.values((await backend(blocked.page)).receipts).filter(receipt => receipt.turn_id).length, 1);
    cases.push(`long-recovery-rejects-${query.split('&')[1].split('=')[0]}`);
  }
  const legacy = await failedFixture('legacy-request=1');
  await legacy.page.getByRole('button', { name: '编辑为新消息', exact: true }).click();
  await legacy.page.getByText('已放入草稿，可修改后作为新消息发送。', { exact: true }).waitFor();
  assert.equal(await legacy.input.inputValue(), original);
  cases.push('visible-event-recovery-keeps-legacy-read-only-request-path');

  await input.fill('保留用户已写的新草稿');
  await page.getByRole('button', { name: '编辑为新消息', exact: true }).click();
  await page.getByRole('button', { name: '追加到草稿', exact: true }).waitFor();
  assert.equal(await input.inputValue(), '保留用户已写的新草稿');
  await page.screenshot({ path: resolve(evidence, 'failed-message-preserves-new-draft.png') });
  await page.getByRole('button', { name: '取消', exact: true }).click();
  assert.equal(await input.inputValue(), '保留用户已写的新草稿');
  await page.getByRole('button', { name: '编辑为新消息', exact: true }).click();
  await page.getByRole('button', { name: '追加到草稿', exact: true }).click();
  await page.waitForFunction(expected => document.querySelector('textarea[aria-label="消息"]').value === expected, `保留用户已写的新草稿\n\n${original}`);
  assert.deepEqual(await messages(page), [original]);
  cases.push('existing-draft-cancel-preserves-content', 'explicit-append-preserves-both-draft-and-original-message');

  await input.fill('修改后的新需求');
  await page.getByRole('button', { name: '发送', exact: true }).click();
  await page.getByRole('button', { name: '编辑为新消息', exact: true }).waitFor();
  assert.deepEqual(await messages(page), [original, '修改后的新需求']);
  const afterSend = await backend(page);
  const sendReceipts = Object.values(afterSend.receipts).filter(receipt => receipt.turn_id);
  assert.equal(sendReceipts.length, 2);
  assert.notEqual(sendReceipts[0].request_id, sendReceipts[1].request_id);
  cases.push('explicit-send-creates-new-request-and-keeps-original-message-and-result');

  const reveal = page.getByRole('button', { name: '在文件夹中查看：src/result file.md', exact: true }).last();
  await reveal.click();
  await reveal.locator('..').getByText('已打开文件夹。', { exact: true }).waitFor();
  const calls = await page.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-result-reveals')));
  assert.deepEqual(calls.at(-1), { path: 'src/result file.md', sessionId: afterSend.sessions[0].session_id });
  assert.equal(await page.getByRole('button', { name: /在文件夹中查看：.*private/ }).count(), 0);
  const deleted = page.getByRole('button', { name: '在文件夹中查看：src/deleted.md', exact: true }).last();
  await deleted.click();
  await deleted.locator('..').getByText('文件或目录已不存在。', { exact: true }).waitFor();
  await page.locator('.managed-tool-result summary').last().click();
  const reviewReveal = page.getByRole('button', { name: '在文件夹中查看：src/edited.md', exact: true }).last();
  await reviewReveal.focus(); await page.keyboard.press('Enter');
  await reviewReveal.locator('..').getByText('已打开文件夹。', { exact: true }).waitFor();
  assert.equal(await page.evaluate(() => sessionStorage.getItem('fixture-opened-external-url')), null);
  cases.push('local-markdown-result-decodes-path-and-strips-source-location', 'unsafe-links-have-no-local-open-action', 'missing-result-reports-native-error', 'native-edit-result-opens-by-keyboard-without-opening-web-url');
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
  for (const path of ['reports/a%20b.md', 'reports/100%done.md', 'reports/file#L12']) {
    const button = encoded.page.getByRole('button', { name: `在文件夹中查看：${path}`, exact: true });
    await button.click();
    await button.locator('..').getByText('已打开文件夹。', { exact: true }).waitFor();
    assert.equal(await encoded.page.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-result-reveals')).at(-1).path), path);
  }
  cases.push('markdown-percent-encoded-destinations-decode-exactly-once', 'encoded-hash-remains-a-literal-file-name');
  for (const path of ['native/100%done.md', 'native/a%20b.md', 'native/file#L12']) {
    const review = encoded.page.locator('.managed-tool-result').filter({ hasText: `修改文件 · ${path}` });
    await review.locator('summary').click();
    const button = review.getByRole('button', { name: `在文件夹中查看：${path}`, exact: true });
    await button.click();
    await button.locator('..').getByText('已打开文件夹。', { exact: true }).waitFor();
    assert.equal(await encoded.page.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-result-reveals')).at(-1).path), path);
  }
  assert.equal(await encoded.page.evaluate(() => sessionStorage.getItem('fixture-opened-external-url')), null);
  cases.push('native-tool-paths-preserve-literal-percent-and-location-like-suffixes');
  await encoded.page.screenshot({ path: resolve(evidence, 'local-results-percent-paths.png') });

  const attachment = await failedFixture('retry-attachment=1');
  await attachment.page.getByRole('button', { name: '编辑为新消息', exact: true }).click();
  await attachment.page.getByText('已放入草稿。原消息的图片和文件权限需重新选择，确认后再发送。', { exact: true }).waitFor();
  await attachment.page.getByRole('button', { name: '发送', exact: true }).click();
  await attachment.page.getByRole('button', { name: '编辑为新消息', exact: true }).waitFor();
  assert.equal(await attachment.page.evaluate(() => sessionStorage.getItem('fixture-last-image-grant')), '');
  assert.equal((await backend(attachment.page)).events.filter(row => row.event.event_type === 'message.user').at(-1).event.payload.image_count, undefined);
  cases.push('recovery-does-not-reuse-original-attachment-grant');

  for (const query of ['request-unconfirmed=1', 'request-mismatch=1']) {
    const blocked = await failedFixture(query);
    await blocked.page.getByRole('button', { name: '编辑为新消息', exact: true }).click();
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
  });
  await unknown.page.reload();
  await unknown.page.getByText('连接中断，结果未知。核对文件和工具结果后再续聊。', { exact: true }).waitFor();
  assert.equal(await unknown.page.getByRole('button', { name: '编辑为新消息', exact: true }).count(), 0);
  cases.push('unknown-native-outcome-has-no-retry-shortcut');

  const delayed = await failedFixture('retry-delayed=1');
  await delayed.page.getByRole('button', { name: '编辑为新消息', exact: true }).click();
  await delayed.page.waitForFunction(() => JSON.parse(sessionStorage.getItem('fixture-request-reads') || '[]').length === 1);
  await delayed.page.evaluate(() => window.dispatchEvent(new Event('fixture-start-next-turn')));
  await delayed.page.getByRole('button', { name: '停止本轮', exact: true }).waitFor();
  await delayed.page.evaluate(() => window.dispatchEvent(new Event('fixture-settle-retry')));
  await delayed.page.waitForFunction(() => !document.querySelector('textarea[aria-label="消息"]').disabled);
  assert.equal(await delayed.input.inputValue(), '');
  assert.equal(await delayed.page.getByRole('button', { name: '编辑为新消息', exact: true }).count(), 0);
  cases.push('late-request-check-cannot-restore-old-message-into-new-active-turn');

  const lateReveal = await failedFixture('result-actions=1&reveal-delayed=1');
  await lateReveal.page.getByRole('button', { name: '在文件夹中查看：src/result file.md', exact: true }).click();
  await lateReveal.page.getByRole('button', { name: '新建对话', exact: true }).click();
  await lateReveal.page.getByText('你想在这个工作区做什么？', { exact: true }).waitFor();
  await lateReveal.page.evaluate(() => window.dispatchEvent(new Event('fixture-settle-reveal')));
  assert.equal(await lateReveal.page.getByText('已打开文件夹。', { exact: true }).count(), 0);
  cases.push('late-reveal-status-does-not-cross-conversations');

  assert.deepEqual(errors, []);
  writeFileSync(resolve(evidence, 'result.json'), JSON.stringify({ kind: 'browser-fixture-only', cases, geometry, errors }, null, 2));
  console.log(`conversation results/retry browser fixture: ${cases.length} scenarios passed`);
} catch (error) {
  for (const context of contexts) for (const page of context.pages()) {
    await page.screenshot({ path: resolve(evidence, `failure-${contexts.indexOf(context)}.png`) }).catch(() => {});
  }
  throw error;
} finally { await browser.close(); await server.close(); }
