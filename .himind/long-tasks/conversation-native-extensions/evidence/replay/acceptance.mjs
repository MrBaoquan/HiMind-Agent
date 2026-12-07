import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { mkdirSync, writeFileSync, readFileSync } from 'node:fs';
import { spawnSync } from 'node:child_process';
import { resolve } from 'node:path';

const [repo, action = 'inspect'] = process.argv.slice(2);
const require = createRequire(resolve(repo, 'frontend/package.json'));
const { chromium } = require('playwright');
const evidence = resolve(repo, '.himind/long-tasks/conversation-native-extensions/evidence/desktop');
const desktop = 'G:/HiMindAgentBuilds/conversation-native-extensions/desktop';
const workspace = desktop + '/workspace';
mkdirSync(evidence, { recursive: true });
const health = await fetch('http://127.0.0.1:18482/health').then(response => response.json());
assert.equal(health.profile, 'conversation-native-extensions');
assert.equal(health.local_port, 18482);
assert.ok(health.executable_path?.includes('conversation-native-extensions'));
const browser = await chromium.connectOverCDP('http://127.0.0.1:9493');
const page = browser.contexts().flatMap(context => context.pages())
  .find(item => /^(https?:\/\/tauri\.localhost|tauri:\/\/localhost)\/?/.test(item.url()));
assert.ok(page, 'isolated Tauri WebView2 window');
page.setDefaultTimeout(10000);
const failures = [];
page.on('pageerror', error => failures.push(error.message));
const invoke = (key, value = {}) => page.evaluate(([key, value]) => window.__TAURI_INTERNALS__.invoke(key, value), [key, value]);
const managed = (operation, input) => invoke('invoke_managed_session', { operation, input });
const button = (label, scope = page) => scope.getByRole('button', { name: label, exact: typeof label === 'string' });
const dialog = () => page.getByRole('dialog', { name: '使用能力', exact: true });
const message = () => page.getByRole('textbox', { name: '消息', exact: true });
const picture = (name) => page.screenshot({ path: resolve(evidence, name + '.png') });
const save = (name, value) => writeFileSync(resolve(evidence, name + '.json'), JSON.stringify(value, null, 2));
async function inspect() {
  const state = await page.evaluate(() => ({
    title: document.title, text: document.body.innerText,
    labels: [...document.querySelectorAll('button,input,textarea,select')].filter(el => el.getClientRects().length)
      .map(el => [el.tagName, el.getAttribute('aria-label') || el.getAttribute('title') || el.textContent?.trim() || el.placeholder, el.getAttribute('role'), el.disabled]),
  }));
  console.log(JSON.stringify(state, null, 2));
  save('inspect-' + action, state);
}
async function setupProject() {
  const project = await invoke('upsert_workspace_project', { input: { name: '扩展验收沙盒', initial_path: workspace }});
  save('test-project', { id: project.id, name: project.name, path: workspace });
  await page.reload();
  return project;
}
async function openProject() {
  await message().waitFor();
}
async function chooseClaude() {
  const executor = page.locator('summary[aria-label="对话执行器"]');
  if (await executor.getAttribute('data-executor') !== 'personal.claude') {
    await executor.click();
    await page.locator('button[data-executor="personal.claude"]').click();
  }
  await page.locator('summary[aria-label="权限"]').click();
  await page.locator('button[data-permission="approval_required"]').click();
}
async function nativeCatalog() {
  const input = { workspace_root: workspace, runtime_provider: 'personal.codex', execution_access: 'text_suggestions' };
  const rows = await managed('skills.refresh', input);
  const workLog = rows.filter(row => row.name === 'work-log');
  const managedRow = workLog.find(row => row.package?.id === 'com.himind.skill.work-log');
  assert.ok(managedRow, JSON.stringify(workLog));
  assert.equal(managedRow.version, '0.9.2');
  assert.equal(workLog.filter(row => row.package?.id === 'com.himind.skill.work-log').length, 1);
  assert.ok(!managedRow.blocked_reason);
  assert.ok(workLog.some(row => !row.package && row.id !== managedRow.id), JSON.stringify(workLog));
  const reference = await managed('skills.select', { ...input, skill_id: managedRow.id });
  assert.equal(reference.native_package?.version, '0.9.2');
  assert.equal(reference.package, undefined);
  save('codex-native-catalog', { workLog, reference });
}
async function scopeAndAccess() {
  const result = await managed('list', { workspace_root: workspace, limit: 20 });
  const session = (result.sessions ?? result.items ?? []).find(entry => entry.runtime_provider === 'personal.claude');
  assert.ok(session?.session_id);
  const write = await managed('capabilities.list', { workspace_root: workspace, session_id: session.session_id });
  const capability = write.find(item => item.id === 'work-log.entry.upsert');
  assert.equal(capability.allowed, true);
  const draft = await managed('capabilities.list', { workspace_root: workspace });
  assert.equal(draft.find(item => item.id === 'work-log.entry.upsert').allowed, false);
  await assert.rejects(managed('capabilities.invoke', {
    workspace_root: workspace, capability_id: capability.id, revision: capability.revision, request_id: 'desktop-preapproval-denial', arguments: {}
  }), /SESSION_CAPABILITY_NOT_ALLOWED/);
  const scope = { workspace_root: workspace, runtime_provider: 'personal.claude', session_id: session.session_id, execution_access: 'approval_required', runtime_instance_id: 'personal.claude' };
  const catalogue = await managed('skills.list', scope);
  const workLog = catalogue.find(row => row.package?.id === 'com.himind.skill.work-log');
  assert.ok(workLog && !workLog.blocked_reason);
  await assert.rejects(managed('skills.list', { ...scope, runtime_instance_id: 'unrelated' }), /SESSION_SKILL_REFERENCE_STALE/);
  await assert.rejects(managed('skills.list', { ...scope, execution_access: 'full_access' }), /SESSION_SKILL_REFERENCE_STALE/);
  const read = write.find(item => item.id === 'work-log.entry.read');
  const repeated = { workspace_root: workspace, session_id: session.session_id,
    capability_id: read.id, revision: read.revision, request_id: 'desktop-repeat-log-read',
    arguments: { date: '2026-12-08', log_root: desktop + '/logs' } };
  const first = await managed('capabilities.invoke', repeated);
  const again = await managed('capabilities.invoke', repeated);
  assert.deepEqual(again, first);
  await assert.rejects(managed('capabilities.invoke', { ...repeated, arguments: { ...repeated.arguments, date: '2026-12-07' } }), /[Cc]onflict|CONFLICT/);
  save('scope-and-permission', { session: session.session_id, selected: capability.allowed, unbound: false, incorrect_instance: 'SESSION_SKILL_REFERENCE_STALE', incorrect_access: 'SESSION_SKILL_REFERENCE_STALE', workLog, repeated: { request_id: repeated.request_id, equal: true, changed_parameters_rejected: true } });
}
async function nativeCodexAuth() {
  const open = page.getByRole('button', { name: '新对话', exact: false }).first();
  await open.click();
  const executor = page.locator('summary[aria-label="对话执行器"]');
  await executor.click();
  await page.locator('button[data-executor="personal.codex"]').click();
  await message().fill('只为隔离验收整理一条测试草稿。事实：灯塔便签完成复核。 $work-log');
  const picker = page.getByRole('listbox', { name: '技能', exact: true });
  const options = picker.getByRole('option');
  await options.first().waitFor();
  save('codex-native-picker-options', await options.allTextContents());
  await options.filter({ hasText: 'HiMind Skill Store · Codex' }).first().click();
  const selected = await page.getByRole('group', { name: '引用的技能' }).innerText();
  assert.match(selected, /v0\.9\.2/);
  await picture('codex-native-picked');
  await button('发送').click();
  await page.getByText(/未通过认证|请先登录|未登录|authentication|需要登录/).first().waitFor({ timeout: 35000 }).catch(() => {});
  const body = await page.locator('body').innerText();
  const list = await managed('list', { workspace_root: workspace, limit: 20 });
  const session = (list.sessions ?? list.items ?? []).find(entry => entry.runtime_provider === 'personal.codex');
  const status = session ? await managed('get', { session_id: session.session_id }) : null;
  const observations = session ? await managed('events', { session_id: session.session_id, direction: 'latest', limit: 30 }) : null;
  save('codex-unauthenticated-desktop', { selected, session, executor: status?.executor, state: status?.turn_state, observations, inbox: status?.inbox, body });
  await picture('codex-native-auth-required');
}
async function queueOnClaude() {
  const listed = await managed('list', { workspace_root: workspace, limit: 20 });
  const session = (listed.sessions ?? listed.items ?? []).find(entry => entry.runtime_provider === 'personal.claude');
  assert.ok(session);
  await page.getByRole('button', { name: /把本次测试对话整理成一条工作日志草稿/ }).last().click();
  await page.getByText('指导已随消息接收 · work-log · v0.9.2').first().waitFor();
  const marker = 'HIMIND_QUEUE_SKILL_READY';
  const next = '隔离队列检查。确认任务结论：' + marker + '。只回复该标记，请勿调用工具或写文件。';
  await message().fill('隔离队列检查。请立即开始输出 220 行带编号的中文短句，每行 12 个字。不要用工具。');
  await button('发送').click();
  await button('加入队列').waitFor();
  await selectSkill('工作日志助手', next);
  await button('加入队列').dblclick();
  const deadline = Date.now() + 110000;
  let items = [];
  let history;
  while (Date.now() < deadline) {
    const status = await managed('get', { session_id: session.session_id });
    const scoped = status.inbox.items.filter(item => item.content?.includes(marker));
    if (scoped.length) items = scoped;
    if (scoped.length && ['queued', 'accepted', 'running', 'dispatching'].includes(scoped[0].state)) {
      await picture('claude-queue');
    }
    history = await managed('events', { session_id: session.session_id, direction: 'latest', limit: 50 });
    if (history.events.some(row => row.event.event_type === 'message.assistant' && row.event.payload.content?.trim() === marker)) break;
    await new Promise(wait => setTimeout(wait, 400));
  }
  const user = history.events.filter(row => row.event.event_type === 'message.user' && row.event.payload.content?.includes(marker));
  assert.equal(user.length, 1);
  assert.equal(user[0].event.payload.skills[0].package.version, '0.9.2');
  const reply = history.events.find(row => row.event.event_type === 'message.assistant' && row.event.payload.content?.trim() === marker);
  assert.ok(reply);
  assert.equal(items.length, 1);
  save('claude-queued-guidance', { session, items, user, reply });
  await picture('claude-queue-completed');
}
async function dependencyScope() {
  const plugin = 'com.himind.work-log';
  const package_id = 'com.himind.skill.work-log';
  const scope = { workspace_root: workspace, runtime_provider: 'personal.claude', execution_access: 'approval_required' };
  const pluginCommand = action => {
    const result = spawnSync(desktop + '/app/himind-agent.exe', ['plugin', action, plugin], {
      cwd: workspace, windowsHide: true, encoding: 'utf8',
      env: { ...process.env, HIMIND_AGENT_HOME: desktop + '/agent-home', HIMIND_AGENT_PROFILE: 'conversation-native-extensions',
        HIMIND_AGENT_ALLOW_PARALLEL_INSTANCE: '1', TEMP: desktop + '/temp', TMP: desktop + '/temp' }
    });
    assert.equal(result.status, 0, result.stderr);
  };
  const ready = (await managed('skills.refresh', scope)).find(row => row.package?.id === package_id);
  assert.ok(ready && !ready.blocked_reason);
  let blocked;
  try {
    pluginCommand('disable');
    blocked = (await managed('skills.refresh', scope)).find(row => row.package?.id === package_id);
    assert.ok(blocked?.blocked_reason, JSON.stringify(blocked));
    await assert.rejects(managed('skills.select', { ...scope, skill_id: ready.id }), /SESSION_SKILL_DEPENDENCY_BLOCKED/);
  } finally {
    pluginCommand('enable');
  }
  const restored = (await managed('skills.refresh', scope)).find(row => row.package?.id === package_id);
  assert.ok(restored && !restored.blocked_reason);
  save('skill-dependency-disabled', { ready, blocked, restored });
}
async function changedWorkspaceLock() {
  const lock = workspace + '/.himind/skills.lock.json';
  const original = readFileSync(lock);
  const skillKey = 'com.himind.skill.work-log';
  const listed = await managed('list', { workspace_root: workspace, limit: 20 });
  const session = (listed.sessions ?? listed.items ?? []).find(entry => entry.runtime_provider === 'personal.claude');
  assert.ok(session);
  await page.getByRole('button', { name: /把本次测试对话整理成一条工作日志草稿/ }).last().click();
  const text = '隔离版本锁检查。预期草稿保持原文和原技能引用。';
  await selectSkill('工作日志助手', text);
  await page.reload();
  const chips = page.getByRole('group', { name: '引用的技能' });
  await chips.getByText(/v0\.9\.2/).waitFor();
  assert.equal((await message().inputValue()).trim(), text);
  const changed = JSON.parse(original);
  changed.skills[skillKey].version = '9.9.99';
  try {
    writeFileSync(lock, JSON.stringify(changed, null, 2));
    await button('发送').click();
    await page.getByText('编辑消息', { exact: true }).first().waitFor({ timeout: 18000 });
    await picture('claude-version-failed');
    await page.getByText('编辑消息', { exact: true }).first().click();
    await chips.getByText(/v0\.9\.2/).waitFor();
    assert.equal((await message().inputValue()).trim(), text);
    const history = await managed('events', { session_id: session.session_id, direction: 'latest', limit: 50 });
    assert.ok(!history.events.some(row => row.event.payload?.content?.includes(text)));
    save('skill-version-draft-restored', { session: session.session_id, configured_version: '9.9.99', draft_version: '0.9.2', text, no_native_events: true });
    await picture('claude-version-draft-restored');
  } finally {
    writeFileSync(lock, original);
  }
}
async function draftExecutorSwitch() {
  await page.getByRole('button', { name: '新对话', exact: false }).first().click();
  const trigger = page.locator('summary[aria-label="对话执行器"]');
  const select = async target => {
    if (await trigger.getAttribute('data-executor') === target) return;
    await trigger.click();
    await page.locator('button[data-executor="' + target + '"]').click();
  };
  const chips = page.getByRole('group', { name: '引用的技能' });
  const marker = '隔离切换检查：版本与投递方式应按选择保留。';
  await select('personal.claude');
  await selectSkill('工作日志助手', marker);
  await select('personal.codex');
  await chips.getByText(/v0\.9\.2.*本轮指导/).waitFor();
  assert.equal((await message().inputValue()).trim(), marker);
  const compatible = await chips.innerText();
  await picture('switch-guidance-preserved');
  await chips.getByRole('button', { name: /移除.*技能/ }).first().click();
  await message().fill(marker + ' $work-log');
  const picker = page.getByRole('listbox', { name: '技能', exact: true });
  await picker.getByRole('option').filter({ hasText: 'HiMind Skill Store · Codex' }).first().click();
  await chips.getByText(/v0\.9\.2.*Codex 原生/).waitFor();
  await select('personal.claude');
  await chips.getByText(/Codex 原生.*请重选/).waitFor();
  assert.equal((await message().inputValue()).trim(), marker);
  const native = await chips.innerText();
  await picture('switch-native-reselect');
  save('skill-draft-executor-switch', { compatible, native, text: marker });
}
async function selectSkill(name, prefix) {
  const input = message();
  await input.fill(prefix + ' $');
  const picker = page.getByRole('listbox', { name: '技能', exact: true });
  await picker.getByRole('option').filter({ hasText: name }).click();
  await page.getByRole('group', { name: '引用的技能' }).getByText(/本轮指导|Codex 原生/).waitFor();
}
async function submitLog({ date, title, summary, session, source }) {
  await button('使用能力').click();
  await button('插件能力', dialog()).click();
  await button(/work-log\.entry\.upsert|写入或合并某天的日志条目|记录今日工作日志/, dialog()).click();
  const argumentsInput = { log_root: desktop + '/logs', date, entries: [{ title, summary, category: '开发', date, session_id: session, source, provider: source }] };
  await dialog().getByRole('textbox', { name: /调用参数/ }).fill(JSON.stringify(argumentsInput, null, 2));
  await picture('log-parameters');
  const send = button('提交给宿主执行', dialog());
  await send.dblclick();
  const confirmed = dialog().getByText('宿主已执行 · work-log.entry.upsert');
  const approvals = [];
  const deadline = Date.now() + 40000;
  while (Date.now() < deadline && !await confirmed.isVisible()) {
    const pending = (await invoke('get_pending_approvals')).filter(item => item.request_type === 'work-log.entry.upsert');
    for (const item of pending) {
      if (approvals.includes(item.id)) continue;
      approvals.push(item.id);
      await invoke('respond_approval', { id: item.id, approved: true });
    }
    await new Promise(resolveWait => setTimeout(resolveWait, 250));
  }
  await confirmed.waitFor();
  const tool = JSON.parse(await dialog().getByLabel('工具运行结果').innerText());
  await button(/打开日志/, dialog()).click();
  const actual = JSON.parse(await dialog().getByLabel('实际日志条目').innerText());
  assert.equal(actual.title, title);
  assert.equal(actual.session_id, session);
  assert.equal(actual.summary, summary);
  assert.ok(tool.entries.some(entry => entry.entry_id === actual.entry_id));
  await picture('log-opened-' + source);
  save('log-readback-' + source, { tool, actual, approvals, arguments: argumentsInput });
}
async function claudeResult() {
  const result = await managed('list', { workspace_root: workspace, limit: 20 });
  const session = (result.sessions ?? result.items ?? []).find(entry => entry.runtime_provider === 'personal.claude');
  assert.ok(session?.session_id, JSON.stringify(result).slice(0, 1800));
  const status = await managed('get', { session_id: session.session_id });
  const history = await managed('events', { session_id: session.session_id, direction: 'latest', limit: 50 });
  const user = history.events.find(row => row.event.payload?.skills?.some(item => item.package?.id === 'com.himind.skill.work-log'));
  const replies = history.events.filter(row => row.event.event_type === 'message.assistant');
  const draftText = replies.at(-1)?.event.payload.content ?? '';
  const jsonText = draftText.match(/\{[\s\S]*\}/)?.[0];
  assert.ok(jsonText, draftText);
  const draft = JSON.parse(jsonText);
  assert.match(draft.title + draft.summary, /灯塔便签/);
  assert.ok(user, 'missing native input receipt');
  save('claude-durable-readback', { session, executor: status.executor ?? status.executor_binding, user, replies, outcome: history.turn_state });
  return { session, draft };
}
async function workflow() {
  const workflow_id = 'com.himind.workflow.daily-work-log-report-acceptance';
  const cancel = button('取消');
  if (await cancel.isVisible()) await cancel.click();
  if (await button('返回对话').first().isVisible()) await button('返回对话').first().click();
  await page.reload();
  await message().waitFor();
  await page.waitForTimeout(2500);
  const preset = await invoke('set_workflow_preset', { input: {
    workflow_id, label: '隔离验收 · 只生成日报', entrypoint: 'report', exitpoint: 'reported',
    input: { workspace_root: workspace, log_root: desktop + '/logs', date: '2026-12-08', period: 'daily' }
  }});
  save('workflow-preset', preset);
  if (await dialog().isVisible()) await button('关闭', dialog()).click();
  if (await button('使用能力').isVisible()) {
    await button('使用能力').click();
    await button('工作流', dialog()).click({ force: true });
    await button(/每日工作日志（日报验收）/, dialog()).click();
  }
  if (!await page.getByText('选择启动方案', { exact: true }).isVisible()) {
    await button('运行').waitFor();
    await picture('workflow-conversation-navigation');
    await button('运行').click();
  }
  await page.getByText('选择启动方案', { exact: true }).waitFor({ timeout: 30000 });
  await page.getByRole('list', { name: '启动方案' }).getByText('隔离验收 · 只生成日报', { exact: true }).click();
  await button('启动前检查').waitFor();
  await picture('workflow-review');
  await button('启动前检查').click();
  await button('启动运行').waitFor();
  await picture('workflow-preflight');
  await button('启动运行').click();
  const deadline = Date.now() + 60000;
  let run;
  while (Date.now() < deadline) {
    const center = await invoke('get_workflow_center', { light: true });
    run = center.runs.find(item => item.workflow_id === workflow_id);
    if (run && !['queued', 'running', 'waiting'].includes(run.run.status)) break;
    if (await button('批准并继续').isVisible()) await button('批准并继续').click();
    const approvals = (await invoke('get_pending_approvals')).filter(item => item.request_type === 'work-log.report.render');
    for (const item of approvals) await invoke('respond_approval', { id: item.id, approved: true });
    await new Promise(resolveWait => setTimeout(resolveWait, 400));
  }
  save('workflow-run-summary', run);
  await picture('workflow-run-result');
  assert.equal(run?.run.status, 'succeeded', JSON.stringify(run).slice(0, 1600));
  if (await button('返回对话').first().isVisible()) await button('返回对话').first().click();
  else await button('对话').click();
  await linkReport(run);
}
async function linkReport(run) {
  const { session } = await claudeResult();
  const artifacts = await managed('artifact.list', { session_id: session.session_id });
  save('workflow-linked-candidates', artifacts);
  const reply = page.getByRole('log', { name: '对话消息' }).locator('article.assistant').last();
  await reply.hover();
  await button('更多回复操作', reply).click();
  await page.getByRole('menuitem', { name: '关联工作流产物', exact: true }).click();
  const picker = page.getByRole('dialog', { name: '关联工作流产物' });
  const select = picker.locator('select');
  const option = select.locator('option').filter({ hasText: /日报 · 2026-12-08/ }).first();
  await select.selectOption(await option.getAttribute('value'));
  await button('关联产物', picker).click();
  await picker.waitFor({ state: 'hidden' });
  const events = await managed('events', { session_id: session.session_id, direction: 'latest', limit: 50 });
  const linked = events.events.find(row => row.event.event_type === 'host.workflow_artifact' && row.event.payload.artifact.run_id === run.run.run_id);
  assert.ok(linked, JSON.stringify(events.events).slice(-1800));
  save('workflow-artifact-backlink', linked);
  const source = await managed('artifact.source', { session_id: session.session_id, sequence: linked.sequence });
  assert.equal(source.run_id, run.run.run_id);
  save('workflow-artifact-source', source);
  await picture('workflow-artifact-linked');
}
try {
  if (action === 'seed') await setupProject();
  if (action === 'log') {
    await openProject();
    await submitLog({ date: process.argv[4], title: process.argv[5], summary: process.argv[6], session: process.argv[7], source: 'claude-code' });
  }
  if (action === 'save-claude') {
    const { session, draft } = await claudeResult();
    await picture('claude-draft-completed');
    const reply = await submitLog({ date: '2026-12-08', ...draft, session: session.session_id, source: 'claude-code' });
  }
  if (action === 'workflow') await workflow();
  if (action === 'codex-catalog') await nativeCatalog();
  if (action === 'codex-auth') await nativeCodexAuth();
  if (action === 'codex-readback') {
    const list = await managed('list', { workspace_root: workspace, limit: 20 });
    const session = (list.sessions ?? list.items ?? []).find(entry => entry.runtime_provider === 'personal.codex');
    assert.ok(session);
    const status = await managed('get', { session_id: session.session_id });
    save('codex-failed-request', { session, executor: status.executor, state: status.turn_state, inbox: status.inbox, first: status.first_submission });
  }
  if (action === 'queue-and-duplicate') await queueOnClaude();
  if (action === 'scope') await scopeAndAccess();
  if (action === 'dependency') await dependencyScope();
  if (action === 'version') await changedWorkspaceLock();
  if (action === 'switch-draft') await draftExecutorSwitch();
  if (action === 'link-report') {
    const center = await invoke('get_workflow_center', { light: true });
    const report = center.runs.find(item => item.workflow_id === 'com.himind.workflow.daily-work-log-report-acceptance' && item.run.status === 'succeeded');
    assert.ok(report);
    if (await page.getByRole('dialog', { name: '关联工作流产物' }).isVisible()) await page.keyboard.press('Escape');
    await linkReport(report);
  }
  if (action === 'pick' || action === 'send') {
    await openProject();
    await chooseClaude();
    await selectSkill('工作日志助手', '把本次测试对话整理成一条工作日志草稿，仅返回 JSON 对象，请勿调用工具或保存。只需要 title 和 summary 两个中文字符串字段。事实只有一项：为 HiMind 隔离验收修复了灯塔便签，并完成人工复核。');
    await picture('work-log-selected');
    if (action === 'send') {
      await button('发送').dblclick();
      await page.getByText(/指导已随消息接收.*work-log/).waitFor({ timeout: 65000 });
      await page.getByRole('log', { name: '对话消息' }).locator('article.assistant').first().waitFor({ timeout: 65000 });
      await picture('claude-guidance-received');
    }
  }
  await inspect();
  if (failures.length) save('page-errors-' + action, failures);
} catch (error) {
  await picture('error-' + action).catch(() => {});
  throw error;
} finally {
  await browser.close();
}
