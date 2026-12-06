import assert from 'node:assert/strict';
import { writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { chromium } from 'playwright';
import { createRuntime } from './remediation/service-ui-runtime.mjs';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const runtime = createRuntime('executor-switch', { shortTemporary: true });
const server = await createServer({
  root, configFile: false, cacheDir: runtime.cache, plugins: [react()],
  server: { host: '127.0.0.1', port: 0, hmr: false },
});
await server.listen();
const browser = await chromium.launch({ channel: 'msedge' });
const page = await browser.newPage({ viewport: { width: 1280, height: 820 }, reducedMotion: 'reduce' });
const failures = [];
page.on('pageerror', error => failures.push(error.message));

try {
  const url = 'http://127.0.0.1:' + server.httpServer.address().port + '/scripts/fixtures/conversation-entry.html';
  await page.goto(url + '?shell-entry&workspace-preview&executor-switch&background-activity', { timeout: 120000, waitUntil: 'domcontentloaded' });
  const log = page.getByRole('log', { name: '对话消息' });
  const textbox = page.getByRole('textbox', { name: '消息', exact: true });
  const button = name => page.getByRole('button', { name, exact: true });
  const trigger = page.locator('summary[data-executor]');
  const options = page.getByRole('group', { name: '执行器', exact: true });
  const waitProvider = provider => page.waitForFunction(provider =>
    document.querySelector('summary[data-executor]')?.dataset.executor === provider, provider);
  async function pick(target) {
    await trigger.click();
    await options.getByRole('button', { name: target, exact: true }).click();
  }

  await waitProvider('personal.codex');
  const codexLogo = trigger.locator('img[src="/brand/executors/codex.svg"]');
  await codexLogo.evaluate(img => img.decode());
  await page.evaluate(() => sessionStorage.setItem('fixture-executor-unavailable', '1'));
  await pick('OpenCode');
  await options.getByRole('alert').getByText(/OpenCode/).waitFor();
  await waitProvider('personal.codex');
  await trigger.press('Escape');
  await page.evaluate(() => sessionStorage.removeItem('fixture-executor-unavailable'));

  await pick('OpenCode');
  const access = page.getByRole('group', { name: '选择访问权限' });
  await access.getByRole('button', { name: '只读', exact: true }).waitFor();
  assert.equal(await page.getByRole('textbox', { name: '交接记录' }).count(), 0);
  const bounds = await access.boundingBox();
  assert.ok(bounds && bounds.x >= 0 && bounds.x + bounds.width <= page.viewportSize().width);
  await page.screenshot({ path: resolve(runtime.directory, 'switch-explicit-access.png') });
  await access.getByRole('button', { name: '只读', exact: true }).click();
  await waitProvider('acp.opencode');
  assert.equal(await page.getByText(/下一轮使用|确认下一轮切换|取消切换/).count(), 0);

  // A stale status snapshot captured before cancellation cannot restore OpenCode.
  await page.evaluate(() => sessionStorage.setItem('fixture-stale-executor-status', 'armed'));
  await page.waitForFunction(() => sessionStorage.getItem('fixture-stale-executor-status') === 'waiting');
  await pick('Codex');
  await waitProvider('personal.codex');
  await page.evaluate(() => window.dispatchEvent(new Event('fixture-settle-executor-status')));
  await page.waitForTimeout(350);
  assert.equal(await trigger.getAttribute('data-executor'), 'personal.codex');
  await pick('OpenCode');
  await access.getByRole('button', { name: '只读', exact: true }).click();
  await waitProvider('acp.opencode');
  await trigger.click();
  await button('Model B · route-b').click();
  assert.match(await trigger.innerText(), /Model B/);
  assert.equal(await page.getByRole('button', { name: '添加服务', exact: true }).count(), 0);
  const context = page.locator('summary[aria-label="上下文"]');
  await context.click();
  await button('查看交接').click();
  const handoff = page.getByRole('textbox', { name: '交接内容', exact: true });
  await handoff.waitFor();
  assert.equal(await handoff.inputValue(), '沿用项目筛选与构建约束。');
  await handoff.fill('已核对交接：保持原只读约束。');
  await button('保存交接').click();
  await page.waitForFunction(() => JSON.parse(sessionStorage.getItem('fixture-executor-switch')).pending?.handoff === '已核对交接：保持原只读约束。');
  await handoff.press('Escape');
  await textbox.fill('继续原对话');
  await page.reload({ waitUntil: 'domcontentloaded' });
  await waitProvider('acp.opencode');
  assert.equal(await textbox.inputValue(), '继续原对话');
  await button('发送').click();
  await log.getByText('Codex → OpenCode', { exact: true }).waitFor();
  await log.getByText('已由 acp.opencode 续答。', { exact: true }).waitFor();
  const activity = page.locator('.conversation-composer-activity');
  await activity.getByText('后台终端 · 1', {exact:true}).click();
  const stopPrevious = activity.getByRole('button', {name:'停止后台终端 12345', exact:true});
  await stopPrevious.waitFor();
  await page.screenshot({ path: resolve(runtime.directory, 'previous-executor-terminal.png') });
  await stopPrevious.click();
  await activity.waitFor({state:'hidden'});
  assert.deepEqual(await page.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-background-stop'))),
    {id:'managed:workspace-preview', processId:'12345'});
  await waitProvider('acp.opencode');

  await pick('Codex');
  await waitProvider('personal.codex');
  assert.equal(await access.count(), 0);
  await context.click();
  await button('查看交接').click();
  await button('不携带交接').click();
  await page.waitForFunction(() => JSON.parse(sessionStorage.getItem('fixture-executor-switch')).pending?.handoff === '');
  await handoff.press('Escape');
  await textbox.fill('切回 Codex');
  await button('发送').click();
  await log.getByText('OpenCode → Codex', { exact: true }).waitFor();
  await log.getByText('已由 personal.codex 续答。', { exact: true }).waitFor();
  const sent = await page.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-executor-send-choices')));
  assert.deepEqual(sent, [
    { provider: 'acp.opencode', model: 'himind/route-b/model-b', expectedProvider: 'acp.opencode' },
    { provider: 'personal.codex', expectedProvider: 'personal.codex' },
  ]);
  const evidence = await page.evaluate(() => ({
    state: JSON.parse(sessionStorage.getItem('fixture-executor-switch')),
    backend: JSON.parse(localStorage.getItem('managed-conversation-browser-backend')),
  }));
  assert.equal(evidence.state.segments.length, 2);
  assert.deepEqual(await page.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-switch-handoffs'))), ['已核对交接：保持原只读约束。', '']);
  assert.equal(new Set(evidence.state.segments.map(row => row.native_session_id)).size, 2);
  const receipts = Object.values(evidence.backend.receipts);
  assert.equal(receipts.length, 2);
  assert.deepEqual([...new Set(receipts.map(row => row.session.session_id))], ['managed:workspace-preview']);
  assert.deepEqual([...new Set(receipts.map(row => row.session.workspace_ref))], ['C:/fixture/dashboard-web']);
  await page.screenshot({ path: resolve(runtime.directory, 'executor-boundaries.png') });

  for (const scenario of ['create_unknown', 'delivery_unknown', 'not_delivered']) {
    const isolated = await browser.newContext({ viewport: { width: 1280, height: 820 }, reducedMotion: 'reduce' });
    const conversation = await isolated.newPage();
    try {
      await conversation.goto(url + '?shell-entry&workspace-preview&executor-switch', { waitUntil: 'domcontentloaded' });
      const option = conversation.locator('summary[data-executor]');
      const message = conversation.getByRole('textbox', { name: '消息', exact: true });
      const send = conversation.getByRole('button', { name: '发送', exact: true });
      await option.click();
      await conversation.getByRole('group', { name: '执行器', exact: true }).getByRole('button', { name: 'OpenCode', exact: true }).click();
      await conversation.getByRole('button', { name: '只读', exact: true }).click();
      await conversation.waitForFunction(() => document.querySelector('summary[data-executor]')?.dataset.executor === 'acp.opencode');
      await conversation.evaluate(scenario => sessionStorage.setItem('fixture-switch-failure', scenario), scenario);
      await message.fill('原始首条消息');
      await send.dblclick();
      await conversation.waitForFunction(() => JSON.parse(sessionStorage.getItem('fixture-switch-attempts') || '[]').length === 1);
      await message.fill('发送之后写的新草稿');
      await conversation.evaluate(() => window.dispatchEvent(new Event('fixture-switch-finish-send')));
      if (scenario === 'not_delivered') {
        await conversation.getByText('首条消息未送达', { exact: true }).waitFor();
        await conversation.getByRole('button', { name: '取回原消息', exact: true }).click();
        assert.equal(await message.inputValue(), '发送之后写的新草稿\n\n原始首条消息');
      } else {
        const banner = conversation.getByText(scenario === 'create_unknown' ? '目标会话创建待核对' : '首条消息投递待核对', { exact: true });
        await banner.waitFor();
        assert.ok(await send.isDisabled());
        await conversation.getByRole('button', { name: '查看并处理', exact: true }).click();
        await conversation.getByRole('button', { name: '结束等待并取回原稿', exact: true }).click();
        assert.equal(await message.inputValue(), '发送之后写的新草稿\n\n原始首条消息');
        await conversation.reload({ waitUntil: 'domcontentloaded' });
        await conversation.getByText('原请求仍待核对，暂不发送', { exact: true }).waitFor();
        assert.equal(await message.inputValue(), '发送之后写的新草稿\n\n原始首条消息');
        assert.ok(await send.isDisabled());
        await conversation.getByRole('button', { name: '查看并处理', exact: true }).click();
        await conversation.getByRole('button', { name: '核对原请求', exact: true }).click();
        await conversation.waitForFunction(() => JSON.parse(sessionStorage.getItem('fixture-switch-checks') || '[]').some(row => row.reconcile));
        assert.equal(await conversation.getByRole('button', { name: '结束等待并取回原稿', exact: true }).count(), 0);
        await conversation.screenshot({ path: resolve(runtime.directory, scenario + '.png') });
        if (scenario === 'create_unknown') {
          await conversation.evaluate(() => sessionStorage.setItem('fixture-switch-late-creation', '1'));
          await conversation.getByRole('button', { name: '核对原请求', exact: true }).click();
          await conversation.getByText('原请求仍待核对，暂不发送', { exact: true }).waitFor({ state: 'hidden' });
          await conversation.waitForFunction(() => !document.querySelector('button[aria-label="发送"]')?.disabled);
          assert.equal(await message.inputValue(), '发送之后写的新草稿\n\n原始首条消息');
        }
      }
      const proof = await conversation.evaluate(() => ({
        attempts: JSON.parse(sessionStorage.getItem('fixture-switch-attempts') || '[]'),
        checks: JSON.parse(sessionStorage.getItem('fixture-switch-checks') || '[]'),
      }));
      assert.equal(proof.attempts.length, 1);
      assert.deepEqual([...new Set(proof.checks.map(row => row.request))], proof.attempts);
    } finally {
      await isolated.close();
    }
  }

  const matrix = await browser.newContext({ viewport: { width: 1280, height: 820 }, reducedMotion: 'reduce' });
  const directedRoutes = [];
  try {
    const conversation = await matrix.newPage();
    await conversation.goto(url + '?shell-entry&workspace-preview&executor-switch&executor-matrix', { waitUntil: 'domcontentloaded' });
    const trigger = conversation.locator('summary[data-executor]');
    const send = conversation.getByRole('button', { name: '发送', exact: true });
    const message = conversation.getByRole('textbox', { name: '消息', exact: true });
    const log = conversation.getByRole('log', { name: '对话消息' });
    const codex = ['personal.codex', 'Codex'];
    const openCode = ['acp.opencode', 'OpenCode'];
    const harness = ['acp.deepseek-harness', 'DeepSeek Harness'];
    const claude = ['personal.claude', 'Claude Code'];
    const workbuddy = ['acp.workbuddy', 'WorkBuddy Code CLI'];
    const base = [codex, openCode, codex, harness, codex, claude, openCode, harness, openCode, claude, harness, claude, codex];
    const route = base.flatMap((instance, index) => base.indexOf(instance) === index
      ? [instance, workbuddy, instance] : [instance]);
    for (const [index, [provider, label]] of route.slice(1).entries()) {
      await trigger.click();
      await conversation.getByRole('button', { name: label, exact: true }).click();
      await conversation.waitForFunction(provider => document.querySelector('summary[data-executor]')?.dataset.executor === provider, provider);
      for (const step of ['首条', '续聊']) {
        const text = '切换矩阵 ' + index + ' ' + step;
        const replies = await log.getByText('已由 ' + provider + ' 续答。', { exact: true }).count();
        await message.fill(text);
        await send.click();
        await log.getByText(text, { exact: true }).waitFor().catch(async error => {
          const state = await conversation.evaluate(() => ({
            trace: JSON.parse(sessionStorage.getItem('fixture-executor-send-choices') || '[]'),
            pending: JSON.parse(sessionStorage.getItem('fixture-executor-switch') || 'null'),
            status: [...document.querySelectorAll('form [role="status"], form [role="alert"]')].map(node => node.textContent),
            input: document.querySelector('textarea[aria-label="消息"]')?.value,
          }));
          writeFileSync(resolve(runtime.directory, 'matrix-failure.json'), JSON.stringify({ index, provider, step, state }, null, 2));
          await conversation.screenshot({ path: resolve(runtime.directory, 'matrix-failure.png') });
          throw error;
        });
        await log.getByText('已由 ' + provider + ' 续答。', { exact: true }).nth(replies).waitFor();
      }
      directedRoutes.push(route[index][0] + ' → ' + provider);
    }
    assert.equal(new Set(directedRoutes).size, 20);
    const receipts = await conversation.evaluate(() => Object.values(JSON.parse(localStorage.getItem('managed-conversation-browser-backend')).receipts));
    assert.equal(receipts.length, 40);
    assert.deepEqual([...new Set(receipts.map(row => row.session.session_id))], ['managed:workspace-preview']);
    assert.deepEqual([...new Set(receipts.map(row => row.session.workspace_ref))], ['C:/fixture/dashboard-web']);
  } finally { await matrix.close(); }

  await page.goto(url + '?unified-entry&workspace-preview&target=work-item', { waitUntil: 'domcontentloaded' });
  await textbox.waitFor();
  await button('打开反馈草稿').click();
  await page.waitForFunction(() => document.querySelector('textarea[aria-label="消息"]')?.value === '先核对这条反馈，再由我发送。');
  assert.equal(await page.getByText('为草稿关联工作目录').count(), 0);
  assert.equal(await page.getByRole('log', { name: '对话消息' }).getByText('先核对这条反馈，再由我发送。').count(), 0);
  await page.screenshot({ path: resolve(runtime.directory, 'work-item-newly-registered.png') });

  await page.goto(url + '?shell-entry&executor-onboarding', { waitUntil: 'domcontentloaded' });
  await textbox.fill('保留尚未发送的草稿');
  await page.getByLabel('对话执行器', { exact: true }).first().click();
  await page.locator('button[data-executor="acp.opencode"]').click();
  await page.getByLabel('对话执行器', { exact: true }).first().click();
  await button('OpenCode 运行配置').click();
  const profileSelector = page.getByRole('combobox', { name: 'OpenCode 配置实例' });
  assert.equal(await profileSelector.inputValue(), 'acp.opencode');
  assert.equal(await profileSelector.locator('option[value="acp.fixed"]').isDisabled(), true);
  await page.getByText('C:/OpenCode/2.4.4-x64/opencode-cli.exe', { exact: true }).waitFor();
  assert.equal(await page.evaluate(() => sessionStorage.getItem('fixture-acp-profile-reads')), null);
  assert.equal(await button('发送').isDisabled(), false);
  await textbox.focus();
  await textbox.press('Escape');
  await page.getByLabel('对话执行器', { exact: true }).first().click();
  const workBuddyOption = page.locator('button[data-executor="acp.workbuddy"]');
  const workBuddyLogo = workBuddyOption.locator('img[src="/brand/executors/workbuddy.svg"]');
  await workBuddyLogo.evaluate(img => img.decode());
  await page.screenshot({ path: resolve(runtime.directory, 'executor-switch-brand-icons.png') });
  await workBuddyOption.click();
  await page.locator('summary[aria-label="对话执行器"] img[src="/brand/executors/workbuddy.svg"]').waitFor();
  const setup = page.locator('.conversation-executor-setup');
  await setup.getByRole('button', { name: '安装', exact: true }).waitFor();
  assert.equal(await button('发送').isDisabled(), true);
  assert.equal(await page.evaluate(() => sessionStorage.getItem('fixture-executor-setup')), null);
  await setup.getByRole('button', { name: '安装', exact: true }).click();
  await setup.getByRole('button', { name: '登录 CLI', exact: true }).click();
  await setup.getByRole('button', { name: '检查账号', exact: true }).click();
  await setup.waitFor({ state: 'hidden' });
  assert.equal(await button('发送').isDisabled(), false);
  assert.equal(await textbox.inputValue(), '保留尚未发送的草稿');
  assert.deepEqual(await page.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-executor-setup'))), ['install', 'login', 'check']);
  await page.screenshot({ path: resolve(runtime.directory, 'workbuddy-composer-ready.png') });

  assert.deepEqual(failures, []);
  writeFileSync(resolve(runtime.directory, 'result.json'), JSON.stringify({
    checks: ['failed preview preserves selection', 'stale status cannot undo cancellation', 'target model and provider are sent together', 'compatible selection completes with one pick', 'incompatible source requires explicit access', 'pending intent and draft survive reload', 'both directions keep app identity and workspace', 'segment boundaries and distinct receipts', 'handoff refreshes a newly registered workspace and opens the unsent draft', 'previous Codex terminal stays accessible after the OpenCode segment starts',
      'saved and excluded handoff is exactly what dispatch uses', 'uncertain creation and delivery survive reload with send protection',
      'confirmed rejection restores without overwriting the next draft', 'double click and readback keep the original request identity', 'late proof safely unlocks the recovered draft without resubmitting',
      'five executor menus reach each directed pair; first send and follow-up retain the same application conversation',
      'OpenCode uses the resolved directory without reading the legacy profile endpoint and WorkBuddy setup preserves the unsent composer draft'],
    directedRoutes,
  }, null, 2));
  console.log(JSON.stringify({ passed: true, groups: 17, directedRoutes: directedRoutes.length, evidence: runtime.directory }));
} catch (error) {
  await page.screenshot({ path: resolve(runtime.directory, 'failure.png') }).catch(() => {});
  throw error;
} finally {
  await browser.close();
  await server.close();
}
