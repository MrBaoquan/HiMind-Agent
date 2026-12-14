import assert from 'node:assert/strict';
import {mkdir, readFile, writeFile} from 'node:fs/promises';
import {dirname, resolve} from 'node:path';
import {fileURLToPath} from 'node:url';
import {createServer} from 'vite';
import react from '@vitejs/plugin-react';
import {chromium} from 'playwright';
import {sessionDetails, showSessionDetails} from './fixtures/conversation-controls.mjs';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const evidence = process.env.MANAGED_INBOX_EVIDENCE || resolve(root, '../target/managed-inbox-browser');
await mkdir(evidence, {recursive: true});
const sdk = await readFile(resolve(root, '../integrations/plugin-view/conversation.js'), 'utf8');
const panel = await readFile(resolve(root, '../integrations/plugin-conversation/panel.mjs'), 'utf8');
const server = await createServer({
  root, configFile: false, cacheDir: resolve(evidence, 'vite-cache'),
  plugins: [react(), {name: 'managed-inbox-fixtures', configureServer(vite) {
    vite.middlewares.use('/__inbox', async (_request, response) => {
      response.setHeader('Content-Type', 'text/html; charset=utf-8');
      response.end(await vite.transformIndexHtml('/__inbox', '<!doctype html><html lang="zh"><div id="root"></div><script type="module" src="/scripts/fixtures/workspace-conversation.tsx"></script>'));
    });
    vite.middlewares.use('/__plugin-question', (request, response) => {
      if (request.url === '/sdk.js' || request.url === '/panel.mjs') {
        response.setHeader('Content-Type', 'text/javascript; charset=utf-8');
        response.end(request.url === '/sdk.js' ? sdk : panel);
        return;
      }
      response.setHeader('Content-Type', 'text/html; charset=utf-8');
      response.end(pluginQuestionPreview());
    });
  }}],
  server: {host: '127.0.0.1', port: 0},
});
await server.listen();
const origin = `http://127.0.0.1:${server.httpServer.address().port}`;
if (process.argv.includes('--preview')) {
  console.log(origin + '/__inbox?queue=1&steer=1&workspace-preview=1&live-preview=1');
  console.log(origin + '/__plugin-question/');
  process.once('SIGINT', () => void server.close());
  process.once('SIGTERM', () => void server.close());
} else {
  await check();
}

function pluginQuestionPreview() {
  return `<!doctype html><html lang="zh-CN"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>插件对话 · 追问预览</title>
  <style>body{margin:0;background:#f5f5f7;font:14px system-ui,sans-serif;color:#191921}main{max-width:38rem;margin:5vh auto;padding:0 16px}header{font-size:12px;color:#5e5d70;margin-bottom:8px}</style>
  <main><header>插件对话 · 交互预览</header><div id="panel"></div></main>
  <script src="/__plugin-question/sdk.js"></script>
  <script type="module">
    import {mountConversationPanel} from '/__plugin-question/panel.mjs';
    const target = {kind:'asset',id:'clip-1',version:'3',label:'素材 1'};
    const requestId = 'fixture-preview-request';
    const schema = 'himind.fixture.proposal';
    const pending = new Set();
    const questions = [{id:'fixture-question-1',turn_id:'fixture-turn-1',questions:[
      {id:'order',question:'按什么顺序整理这段素材？',options:[{label:'拍摄顺序'},{label:'主题顺序'}],allow_custom:false},
      {id:'note',question:'还需要保留哪些内容？',options:[],allow_custom:true},
    ]}];
    let result = {state:'running',questions};
    window.__TAURI_INTERNALS__ = {invoke(command, args) {
      if (command === 'get_plugin_view_context') return Promise.resolve({workspace_root:'C:/preview'});
      const call = args.input;
      switch (call.operation) {
        case 'restore': return Promise.resolve({items:[{requestId,target,label:target.label,message:'整理这段素材',proposalSchema:schema,result}],next_cursor:null});
        case 'status': return Promise.resolve(result);
        case 'wait_change': return new Promise(resolve => {
          const finish = changed => { clearTimeout(timer); pending.delete(finish); resolve({changed}); };
          const timer = setTimeout(() => finish(false), 3000);
          pending.add(finish);
        });
        case 'answer_question':
          result = {state:'completed',proposal:{schema,text:'按' + call.answers.order + '整理素材。' + call.answers.note}};
          for (const finish of pending) finish(true);
          return Promise.resolve({submitted:true});
        default: return Promise.reject(new Error('当前预览仅演示回答追问'));
      }
    }};
    mountConversationPanel(document.querySelector('#panel'), {title:'素材对话',getTarget:() => target,onReview:() => {}});
  </script></html>`;
}

async function check() {
const browser = await chromium.launch({headless: true, executablePath: process.env.CHROMIUM_EXECUTABLE});
const cases = [];
const pageErrors = [];
const backend = page => page.evaluate(() => JSON.parse(localStorage.getItem('managed-conversation-browser-backend')));
const eventually = async (probe, message) => {
  for (let attempt = 0; attempt < 80; attempt++) {
    if (await probe()) return;
    await new Promise(resolve => setTimeout(resolve, 100));
  }
  assert.fail(message);
};
const snapshot = async (page, name) => page.screenshot({path: resolve(evidence, name + '.png')});
const geometry = [];
try {
  const diffPage = await browser.newPage({ viewport: { width: 1440, height: 900 } });
  diffPage.on('pageerror', error => pageErrors.push(error.message));
  await diffPage.goto(origin + '/__inbox?queue=1&workspace-preview=1');
  await diffPage.getByRole('button', {name:'查看变更', exact:true}).click();
  const changesPanel = diffPage.getByRole('region', {name:'文件变更', exact:true});
  const newLine = number => changesPanel.getByRole('button', {name:`批注修改后第 ${number} 行`, exact:true});
  await newLine(1).click();
  await newLine(2).click({ modifiers: ['Shift'] });
  await changesPanel.getByRole('textbox', {name:'批注内容'}).fill('把预检放到产物检查前。');
  await snapshot(diffPage, 'diff-inline-range-1440');
  await changesPanel.getByRole('button', {name:'加入对话草稿'}).click();
  await changesPanel.getByRole('button', {name:'工作区变更', exact:true}).click();
  const staged = changesPanel.getByRole('region', {name:'已暂存'});
  await staged.getByRole('button', {name:'批注修改后第 1 行', exact:true}).click();
  await changesPanel.getByRole('textbox', {name:'批注内容'}).fill('请检查这里的默认值。');
  await changesPanel.getByRole('button', {name:'加入对话草稿'}).click();
  await diffPage.reload();
  const commentCards = diffPage.getByRole('group', {name:'对话草稿批注'});
  await commentCards.getByText('请检查这里的默认值。', {exact:true}).waitFor();
  await commentCards.getByRole('button', {name:/定位批注 scripts\/verify-release/}).click();
  await changesPanel.getByRole('button', {name:'批注修改后第 1 行', exact:true}).waitFor();
  await diffPage.waitForFunction(() => document.activeElement?.getAttribute('aria-label') === '批注修改后第 1 行');
  await commentCards.getByRole('button', {name:'编辑批注', exact:true}).first().click();
  await commentCards.getByRole('textbox', {name:'编辑批注内容'}).fill('确认两项构建检查按顺序执行。');
  await commentCards.getByRole('button', {name:'保存批注', exact:true}).click();
  const composerText = diffPage.getByRole('textbox', {name:'消息', exact:true});
  await composerText.fill('请处理这两处反馈。');
  await commentCards.getByText('预览将发送的文字', {exact:true}).click();
  const payload = await commentCards.locator('pre').textContent();
  assert.ok(payload.includes('await verifyBuild();\\nawait verifyArtifacts();'));
  assert.ok(payload.includes('"stage": "staged"') && payload.includes('确认两项构建检查按顺序执行。'));
  await snapshot(diffPage, 'diff-draft-preview-1440');
  const send = diffPage.getByRole('button', {name:'发送', exact:true});
  const composerGeometry = await send.evaluate(button => {
    const box = button.getBoundingClientRect();
    const tools = button.parentElement.querySelector('.conversation-composer-controls').getBoundingClientRect();
    const attachments = button.parentElement.querySelector('.workspace-conversation-attachments summary')?.getBoundingClientRect();
    return { sendLeft: box.left, controlsRight: tools.right, receivesPointer: button.contains(document.elementFromPoint(box.x + box.width / 2, box.y + box.height / 2)),
      attachmentsShareRow: !attachments || Math.abs(attachments.top + attachments.height / 2 - box.top - box.height / 2) <= 2 };
  });
  assert.ok(composerGeometry.receivesPointer && composerGeometry.controlsRight <= composerGeometry.sendLeft + 1 && composerGeometry.attachmentsShareRow, JSON.stringify(composerGeometry));
  await send.click();
  await eventually(async () => (await backend(diffPage)).inbox?.filter(item => item.content === payload).length === 1,
    'The queue must receive the exact previewed payload once');
  await commentCards.waitFor({state:'detached'});
  cases.push('turn and staged Diff comments persist, locate original lines, edit and send one exact payload');
  await diffPage.close();

  const imagePage = await browser.newPage({ viewport: { width: 1440, height: 900 } });
  imagePage.on('pageerror', error => pageErrors.push(error.message));
  await imagePage.goto(origin + '/__inbox?v03=1&queue=1&steer=1');
  const imageInput = imagePage.getByRole('textbox', {name:'消息', exact:true});
  await imageInput.fill('请先处理当前轮次。');
  await imageInput.press('Enter');
  await imagePage.getByRole('button', {name:'停止本轮'}).waitFor();
  await imageInput.fill('下一轮请检查这张截图。');
  await imageInput.evaluate(input => {
    const transfer = new DataTransfer();
    transfer.items.add(new File(['fixture'], '截图.png', {type:'image/png'}));
    input.dispatchEvent(new ClipboardEvent('paste', {bubbles:true, clipboardData:transfer}));
  });
  const thumbnail = imagePage.getByRole('img', {name:'截图.png'});
  await thumbnail.waitFor();
  assert.ok(await imagePage.getByRole('button', {name:'追加到当前轮次'}).isDisabled());
  await imagePage.getByRole('button', {name:'加入队列', exact:true}).click();
  await thumbnail.waitFor({state:'detached'});
  await imagePage.reload();
  await imagePage.getByRole('region', {name:'待处理消息'}).getByText('下一轮请检查这张截图。', {exact:true}).waitFor();
  const queuedImage = (await backend(imagePage)).inbox.filter(item => item.had_attachments);
  assert.equal(queuedImage.length, 1);
  assert.equal(queuedImage[0].state, 'queued');
  assert.equal(queuedImage[0].turn_id, undefined);
  assert.equal(queuedImage[0].editable, false);
  cases.push('Codex image submits to the busy-session queue, clears only on admission, and remains one pending request after reload');
  await imagePage.close();

  const sidePage = await browser.newPage({ viewport: { width: 1440, height: 900 } });
  sidePage.on('pageerror', error => pageErrors.push(error.message));
  await sidePage.goto(origin + '/__inbox?queue=1&side-chat=1&side-scroll=1&workspace-preview=1');
  const mainDraft = sidePage.getByRole('textbox', {name:'消息', exact:true});
  await mainDraft.fill('主会话草稿');
  await sidePage.getByRole('button', {name:'会话操作', exact:true}).click();
  await sidePage.getByRole('menuitem', {name:'新建侧会话', exact:true}).click();
  const sideDraft = sidePage.getByRole('textbox', {name:'侧会话消息', exact:true});
  await sideDraft.fill('右栏独立草稿');
  assert.equal(await mainDraft.inputValue(), '主会话草稿');
  const sideRegion = sidePage.getByRole('region', {name:'侧会话对话'});
  const sideLog = sideRegion.getByRole('log', {name:'对话消息'});
  const sourceLog = sidePage.getByRole('log', {name:'对话消息'}).first();
  const sourceTop = await sourceLog.evaluate(log => log.scrollTop);
  await sideRegion.getByText('侧会话历史 18', {exact:false}).waitFor();
  await sideLog.evaluate(log => { log.scrollTop = 320; });
  await eventually(() => sidePage.evaluate(() => {
    const state = Object.keys(localStorage).filter(key => key.startsWith('workspace-conversation-ui.v1:'))
      .map(key => JSON.parse(localStorage.getItem(key)));
    return state.some(item => Object.values(item?.reading ?? {}).some(position => position.top === 320 && !position.follow));
  }), 'independent reading position must persist');
  await sidePage.getByRole('button', {name:'关闭标签页 侧会话', exact:true}).click();
  await sidePage.getByRole('button', {name:'会话操作', exact:true}).click();
  await sidePage.getByRole('menuitem', {name:'侧会话', exact:true}).click();
  await sidePage.getByRole('menuitem', {name:'侧会话', exact:true}).click();
  assert.equal(await sideDraft.inputValue(), '右栏独立草稿');
  await eventually(async () => Math.abs(await sideLog.evaluate(log => log.scrollTop) - 320) < 4, 'side pane restores its reading position');
  assert.equal(await sourceLog.evaluate(log => log.scrollTop), sourceTop);
  await sideRegion.getByText('侧会话独立回复', {exact:true}).waitFor();
  await sideRegion.getByText('侧会话独立回复', {exact:true}).hover();
  await snapshot(sidePage, 'side-chat-docked-1440');
  await sideRegion.getByText('侧会话独立回复', {exact:true}).locator('xpath=ancestor::article').getByRole('button', {name:'更多回复操作'}).press('Enter');
  await sidePage.getByRole('menuitem', {name:'带回来源草稿'}).click();
  await sidePage.waitForFunction(() => document.querySelector('textarea[aria-label="消息"]').value.includes('> 侧会话独立回复'));
  assert.ok((await mainDraft.inputValue()).startsWith('主会话草稿'));
  assert.equal(await sideDraft.inputValue(), '右栏独立草稿');
  assert.equal((await backend(sidePage)).inbox?.length ?? 0, 0);
  await sidePage.setViewportSize({width:780, height:850});
  await sidePage.getByRole('dialog').getByRole('textbox', {name:'侧会话消息', exact:true}).waitFor();
  await snapshot(sidePage, 'side-chat-compact-780');
  cases.push('Codex side chat opens alongside its source, restores its independent draft and reading position, and only brings back the selected reply');
  await sidePage.close();

  const findPage = await browser.newPage({ viewport: { width: 1440, height: 900 } });
  findPage.on('pageerror', error => pageErrors.push(error.message));
  await findPage.goto(origin + '/__inbox?queue=1');
  await findPage.evaluate(() => {
    const session_id = 'managed:' + crypto.randomUUID();
    const session = { session_id, runtime_provider: 'personal.codex', provider_session_id: 'find-native', workspace_ref: 'C:/fixture/项目目录', project_id: 'fixture-project' };
    const events = Array.from({ length: 260 }, (_, index) => ({ session_id, sequence: index + 1, observed_at: '1794981081', event: {
      provider_event_id: `find-${index}`, event_type: 'message.assistant', turn_id: `find-turn-${index}`,
      payload: { content: index === 17 || index === 256 ? `分页查找目标 ${index}` : `历史正文 ${index}` },
    } }));
    const sibling = { ...session, session_id: 'managed:' + crypto.randomUUID(), provider_session_id: 'find-project-sibling' };
    const foreign = { ...session, session_id: 'managed:' + crypto.randomUUID(), project_id:'another-project', provider_session_id:'find-other-project' };
    for (const [target, content] of [[sibling, '同项目专属正文'], [foreign, '外项目专属正文']]) {
      events.push({ ...events[0], session_id:target.session_id, event:{ ...events[0].event, payload:{content} } });
    }
    localStorage.setItem('managed-conversation-browser-backend', JSON.stringify({ sessions: [session, sibling, foreign], events, receipts: {}, interrupted: [] }));
    localStorage.setItem('workspace-conversation-ui.v1:fixture-project', JSON.stringify({ version: 1, selectedSessionId: session_id, drafts: {}, reading: {} }));
  });
  await findPage.reload();
  await findPage.getByText('分页查找目标 256', {exact:true}).waitFor();
  assert.ok(!await findPage.getByText('分页查找目标 17', {exact:true}).count());
  const findDraft = findPage.getByRole('textbox', {name:'消息', exact:true});
  await findDraft.fill('查找时保留草稿');
  await findDraft.press('Control+f');
  const findInput = findPage.getByRole('searchbox', {name:'查找消息'});
  await findInput.fill('分页查找目标');
  const nextMatch = findPage.getByRole('button', {name:'下一个匹配消息'});
  await nextMatch.click();
  await findPage.locator('article[data-find-match]').getByText('分页查找目标 256', {exact:true}).waitFor();
  await nextMatch.click();
  await findPage.locator('article[data-find-match]').getByText('分页查找目标 17', {exact:true}).waitFor();
  assert.equal(await findDraft.inputValue(), '查找时保留草稿');
  await findInput.focus();
  await findPage.keyboard.press('Escape');
  await findInput.waitFor({state:'detached'});
  assert.equal(await findDraft.evaluate(input => document.activeElement === input), true);
  cases.push('Ctrl+F finds current-session messages across unloaded pages, preserves the draft and restores focus');
  const oldMessage = findPage.getByText('分页查找目标 17', {exact:true});
  await oldMessage.hover();
  await oldMessage.locator('xpath=ancestor::article').getByRole('button', {name:'引用', exact:true}).click();
  assert.match(await findDraft.inputValue(), /消息引用 #18/);
  await findPage.getByRole('button', {name:'返回最新消息'}).click();
  await findPage.getByText('分页查找目标 256', {exact:true}).waitFor();
  const referenceLink = findPage.getByRole('button', {name:'消息 #18',exact:true});
  await referenceLink.click();
  await findPage.locator('article[data-find-match]').getByText('分页查找目标 17', {exact:true}).waitFor();
  await findPage.evaluate(() => {
    const state = JSON.parse(localStorage.getItem('workspace-conversation-ui.v1:fixture-project'));
    sessionStorage.setItem('fixture-hidden-message', `${state.selectedSessionId}:18`);
  });
  await referenceLink.click();
  await findPage.getByRole('status').getByText('该消息已不在可见历史中。', {exact:true}).waitFor();
  cases.push('message reference can reopen an unloaded source and reports when the original is removed from visible history');
  await findPage.getByRole('button', {name:'搜索项目消息'}).click();
  const projectInput = findPage.getByRole('searchbox', {name:'搜索消息正文'});
  await projectInput.fill('专属正文');
  const projectSearch = findPage.getByRole('dialog', {name:'搜索项目消息'});
  const siblingMatch = projectSearch.getByRole('button', {name:/同项目专属正文/});
  await siblingMatch.waitFor();
  assert.equal(await projectSearch.getByText('外项目专属正文', {exact:true}).count(), 0);
  await siblingMatch.click();
  await findPage.locator('article[data-find-match]').getByText('同项目专属正文', {exact:true}).waitFor();
  cases.push('project message search scopes results and opens the exact message in another conversation');
  await findPage.close();

  const handoffPage = await browser.newPage({viewport:{width:1440,height:900}});
  handoffPage.on('pageerror', error => pageErrors.push(error.message));
  const sourceDraftKey = 'workspace-conversation-draft.v2:fixture-project:firstDrafts:work-item%3Awi-handoff-fixture';
  const sourceDraftText = '保留工作项自己的草稿。';
  await handoffPage.addInitScript(({ key, text }) => localStorage.setItem(key, text), { key: sourceDraftKey, text: sourceDraftText });
  await handoffPage.goto(origin + '/__inbox?queue=1&workspace-preview=1&native-fork=1&native-revert=1&summary-branch=1&handoff-from-work-item=1');
  const answer = handoffPage.locator('article.assistant').first();
  await answer.hover();
  await answer.getByRole('button', {name:'更多回复操作'}).press('Enter');
  await handoffPage.getByRole('menuitem', {name:'带摘要新建对话', exact:true}).click();
  const handoff = handoffPage.getByRole('dialog', {name:'从这里新建对话'});
  await handoff.getByLabel('草稿预览').waitFor();
  const preview = await handoff.getByLabel('草稿预览').textContent();
  assert.match(preview, /截至事件 #\d+/);
  await handoff.getByRole('button', {name:'编辑摘要'}).click();
  await handoff.getByRole('textbox', {name:'摘要', exact:true}).fill('只带入已核对的交付说明。');
  const revisedPreview = await handoff.getByLabel('草稿预览').textContent();
  assert.notEqual(revisedPreview, preview);
  assert.match(revisedPreview, /只带入已核对的交付说明/);
  await handoff.getByRole('button', {name:'打开草稿'}).click();
  await handoff.waitFor({state:'detached'});
  assert.equal(await handoffPage.getByRole('textbox', {name:'消息', exact:true}).inputValue(), revisedPreview);
  assert.equal((await backend(handoffPage)).inbox?.length ?? 0, 0);
  assert.equal(await handoffPage.evaluate(key => localStorage.getItem(key), sourceDraftKey), sourceDraftText);
  const stagedDraftKey = 'workspace-conversation-draft.v2:fixture-project:firstDrafts:c%3A%2Ffixture%2Fdashboard-web';
  assert.equal(await handoffPage.evaluate(key => localStorage.getItem(key), stagedDraftKey), revisedPreview);
  cases.push('handoff persists an unsent workspace draft from the visible turn and preserves the separate work-item draft');
  await handoffPage.close();

  const instructionsPage = await browser.newPage({viewport:{width:1280,height:820}});
  await instructionsPage.goto(origin + '/__inbox?workspace-preview=1&context-instructions=1');
  await instructionsPage.locator('.conversation-toolbar-menu.is-context > summary').click();
  const instructions = instructionsPage.getByRole('group', {name:'上下文', exact:true});
  await instructions.getByRole('button', {name:'AGENTS.md', exact:true}).waitFor();
  assert.equal(await instructions.getByRole('button', {name:'CLAUDE.md', exact:true}).count(), 0);
  await snapshot(instructionsPage, 'desktop-context-instructions');
  await instructions.getByRole('button', {name:'AGENTS.md', exact:true}).click();
  await instructionsPage.getByLabel('文件内容', {exact:true}).getByText('保留工作区验收记录。', {exact:true}).waitFor();
  await instructionsPage.close();
  cases.push('context shows instruction files in the bound workspace root and opens the scoped file preview');
  const usagePage = await browser.newPage({ viewport:{ width:420, height:820 }, hasTouch:true, reducedMotion:'reduce' });
  await usagePage.goto(origin + '/__inbox?workspace-preview=1&context-preview=1');
  const contextTrigger = usagePage.locator('.conversation-toolbar-menu.is-context > summary');
  assert.equal(await usagePage.evaluate(() => sessionStorage.getItem('fixture-context-reads')), null);
  await contextTrigger.focus();
  await contextTrigger.press('Enter');
  const usagePanel = usagePage.getByRole('region', {name:'会话用量',exact:true});
  await usagePanel.getByText('8,240 / 128,000', {exact:true}).waitFor();
  await usagePanel.getByRole('region', {name:'本轮 Token',exact:true}).getByText('13',{exact:true}).waitFor();
  await usagePanel.getByRole('region', {name:'会话已记录 Token',exact:true}).getByText('112',{exact:true}).waitFor();
  const performance = usagePanel.getByRole('region',{name:'输出性能',exact:true});
  await performance.getByText('245 ms',{exact:true}).waitFor();
  await performance.getByText('24.5 tok/s',{exact:true}).waitFor();
  await performance.getByText('23 tok/s',{exact:true}).waitFor();
  await snapshot(usagePage, 'desktop-context-token-usage-420');
  await contextTrigger.press('Escape');
  await usagePanel.waitFor({state:'hidden'});
  assert.equal(await contextTrigger.evaluate(element => element === document.activeElement), true);
  await showSessionDetails(usagePage);
  const details = sessionDetails(usagePage);
  await details.getByText('创建时间',{exact:true}).waitFor();
  await details.getByText('最后活动',{exact:true}).waitFor();
  assert.equal(await details.locator('time[datetime]').count(), 2);
  await snapshot(usagePage, 'desktop-conversation-dates-420');
  await usagePage.close();
  cases.push('conversation dates and scoped token totals use their existing disclosures; keyboard close restores focus');
  const backgroundPage = await browser.newPage({ viewport: { width: 420, height: 840 } });
  await backgroundPage.goto(origin + '/__inbox?workspace-preview=1&background-activity=1');
  const activity = backgroundPage.locator('.conversation-composer-activity');
  await activity.getByText('后台终端 · 1', {exact: true}).click();
  await activity.getByRole('button', {name: '停止后台终端 12345', exact: true}).waitFor();
  await snapshot(backgroundPage, 'desktop-background-terminal');
  await activity.getByRole('button', {name: '停止后台终端 12345', exact: true}).click();
  await activity.waitFor({state: 'hidden'});
  assert.deepEqual(await backgroundPage.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-background-stop'))),
    {id: 'managed:workspace-preview', processId: '12345'});
  await backgroundPage.close();
  cases.push('a confirmed Codex terminal stays visible after turn completion and stops on its own scoped action');

  const effortPage = await browser.newPage({viewport:{width:1280,height:820}});
  effortPage.on('pageerror', error => pageErrors.push(error.message));
  await effortPage.addInitScript(() => {
    const key = 'conversation.reasoning.v1:fixture-project';
    if (!localStorage.getItem(key)) localStorage.setItem(key, JSON.stringify({'project:gpt-5.6-sol': 'low'}));
  });
  await effortPage.goto(origin + '/__inbox?workspace-preview=1');
  const effortTrigger = effortPage.locator('summary[data-executor="personal.codex"]');
  await effortTrigger.click();
  await effortPage.getByRole('button', {name:'GPT-5.6 Sol', exact:true}).click();
  await effortTrigger.click();
  const effortSelect = effortPage.getByRole('combobox', {name:'推理强度'});
  await effortSelect.waitFor();
  assert.deepEqual(await effortSelect.locator('option').allTextContents(), ['项目默认 · 低', '低', '高']);
  await effortSelect.selectOption('high');
  await snapshot(effortPage, 'desktop-reasoning-override');
  await effortPage.reload();
  await effortTrigger.click();
  await effortSelect.waitFor();
  assert.equal(await effortSelect.inputValue(), 'high');
  await effortPage.getByRole('textbox', {name:'消息', exact:true}).fill('按当前对话的强度处理。');
  await effortPage.getByRole('button', {name:'发送', exact:true}).click();
  await effortPage.waitForFunction(() => sessionStorage.getItem('fixture-send-attempts')?.includes('"effort":"high"'));
  assert.equal(await effortPage.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-send-attempts'))[0].model), 'gpt-5.6-sol');
  await effortPage.close();
  cases.push('Codex exposes only advertised effort choices, keeps the session override across reload and sends it with the exact model');

  const newEffortPage = await browser.newPage({viewport:{width:1280,height:820}});
  newEffortPage.on('pageerror', error => pageErrors.push(error.message));
  await newEffortPage.goto(origin + '/__inbox?workspace-preview=1&shell-entry=1');
  await newEffortPage.getByRole('button', {name:'新对话', exact:true}).click();
  const draftModelTrigger = newEffortPage.locator('.conversation-composer-model-menu > summary');
  await draftModelTrigger.click();
  await newEffortPage.getByRole('button', {name:'GPT-5.6 Sol', exact:true}).click();
  await draftModelTrigger.click();
  await newEffortPage.getByRole('combobox', {name:'推理强度'}).selectOption('low');
  const projectEffort = await newEffortPage.evaluate(() => JSON.parse(localStorage.getItem('conversation.reasoning.v1:fixture-project')));
  assert.deepEqual(projectEffort, {'project:gpt-5.6-sol':'low'});
  await newEffortPage.getByRole('textbox', {name:'消息', exact:true}).fill('用项目默认强度开始。');
  await newEffortPage.getByRole('button', {name:'发送', exact:true}).click();
  await newEffortPage.waitForFunction(() => sessionStorage.getItem('fixture-send-attempts')?.includes('"effort":"low"'));
  assert.equal(await newEffortPage.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-send-attempts'))[0].model), 'gpt-5.6-sol');
  await newEffortPage.close();
  cases.push('new conversation remembers project reasoning by model and carries it across create and first send');

  const revertPage = await browser.newPage({viewport:{width:1440,height:900}});
  revertPage.on('pageerror', error => pageErrors.push(error.message));
  await revertPage.goto(origin + '/__inbox?queue=1&workspace-preview=1&native-fork=1&native-revert=1&revert-reply-lost=1');
  const original = revertPage.locator('article.user').first();
  await original.hover();
  await original.getByRole('button', {name:'从这里编辑', exact:true}).click();
  const revert = revertPage.getByRole('dialog', {name:'从这里编辑'});
  const edited = await revert.locator('.conversation-revert-preview').textContent();
  assert.ok(edited?.trim());
  await revert.getByRole('button', {name:'撤回并编辑'}).click();
  const reconcile = revertPage.getByRole('button', {name:'刷新对话'});
  await reconcile.waitFor();
  await revertPage.reload();
  await reconcile.click();
  const restoredEdit = revertPage.getByRole('textbox', {name:'消息',exact:true});
  await revertPage.waitForFunction(text => document.querySelector('textarea[aria-label="消息"]').value === text, edited);
  assert.equal(await restoredEdit.inputValue(), edited);
  assert.equal(await original.count(), 0);
  assert.equal((await backend(revertPage)).inbox?.length ?? 0, 0);
  cases.push('edit and rollback restores the edited draft after recovery of the original request, without sending it');
  await revertPage.close();

  const acpPage = await browser.newPage({viewport: {width: 1440, height: 900}});
  acpPage.on('pageerror', error => pageErrors.push(error.message));
  await acpPage.goto(origin + '/__inbox?acp-commands=1&queue=1&live-preview=1');
  const acpInput = acpPage.getByRole('textbox', {name:'消息', exact:true});
  await acpInput.waitFor();
  await acpInput.pressSequentially('/sum');
  const summarize = acpPage.getByRole('option', {name:/\/summarize.*OpenCode.*主题/});
  await summarize.waitFor();
  const acpMenu = await summarize.boundingBox();
  assert.ok(acpMenu && acpMenu.x >= 0 && acpMenu.y >= 0 && acpMenu.x + acpMenu.width <= 1440);
  await snapshot(acpPage, 'desktop-acp-native-commands');
  await acpInput.press('Enter');
  assert.equal(await acpInput.inputValue(), '/summarize ');
  await acpInput.pressSequentially('scope');
  await acpInput.press('Enter');
  await acpPage.getByText('已运行执行器原生指令。', {exact:true}).waitFor();
  assert.equal((await backend(acpPage)).inbox.filter(item => item.native_command === 'acp').length, 1);
  assert.equal((await backend(acpPage)).inbox[0].content, '/summarize scope');
  await acpInput.fill('/tmp/report');
  await acpInput.press('Enter');
  await eventually(async () => (await backend(acpPage)).inbox.some(item => item.content === '/tmp/report' && !item.native_command), 'path text must use normal send');
  await acpPage.getByRole('button', {name:'停止本轮', exact:true}).waitFor();
  await acpInput.pressSequentially('/');
  await acpPage.getByText('会话空闲后可运行执行器指令', {exact:true}).waitFor();
  await acpInput.press('Escape');
  await acpInput.fill('');
  await acpPage.evaluate(() => window.dispatchEvent(new Event('fixture-queue-complete')));
  await acpPage.getByRole('button', {name:'停止本轮', exact:true}).waitFor({state:'hidden'});
  await acpInput.pressSequentially('/review');
  await acpPage.getByRole('option', {name:/\/review.*OpenCode/}).waitFor();
  await acpInput.press('Enter');
  await acpPage.evaluate(() => sessionStorage.setItem('fixture-acp-command-withdrawn', '2'.repeat(64)));
  await acpInput.press('Enter');
  const withdrawnCommand = acpPage.locator('.conversation-inline-feedback').filter({hasText:'执行器已更新这条指令，请重新选择。'});
  await withdrawnCommand.getByRole('button', {name:'编辑消息', exact:true}).click();
  assert.equal(await acpInput.inputValue(), '/review');
  assert.equal((await backend(acpPage)).inbox.filter(item => item.native_command === 'acp').length, 2);
  cases.push('ACP slash menu uses the bound provider and arguments, preserves paths and busy state, and restores withdrawn commands');
  await acpPage.close();

  const conversation = await browser.newPage({viewport: {width: 1440, height: 900}});
  conversation.on('pageerror', error => pageErrors.push(error.message));
  await conversation.goto(origin + '/__inbox?queue=1&steer=1&workspace-preview=1&live-preview=1&context-preview=1');
  const question = conversation.getByRole('region', {name: '执行器追问'});
  await question.getByText('这次优先核对哪一部分？', {exact:true}).waitFor();
  await conversation.reload();
  await question.getByRole('radio', {name: /发布前验证/}).check();
  const questionBox = await question.boundingBox();
  assert.ok(questionBox && questionBox.x >= 0 && questionBox.x + questionBox.width <= 1440 && questionBox.y + questionBox.height <= 900);
  await snapshot(conversation,'desktop-native-question');
  await question.getByRole('button', {name:'提交回答'}).click();
  const reply = conversation.getByText('收到。我会按「发布前验证」整理检查单。', {exact: true});
  await reply.waitFor();
  await question.waitFor({state:'hidden'});
  assert.equal(await reply.count(), 1);
  assert.equal(await conversation.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-question-answered')).priority), '发布前验证');
  cases.push('native question survives page reload; one authorized answer resumes the turn through the live cursor');
  const contextInput = conversation.getByRole('textbox', {name: '消息', exact: true});
  await contextInput.fill('保留这段草稿 ');
  await contextInput.press('End');
  await contextInput.pressSequentially('/context');
  await conversation.getByRole('option', {name: /查看上下文/}).waitFor();
  await contextInput.press('Enter');
  await conversation.getByRole('status').filter({hasText:'最近报告的上下文用量'}).getByText(/8,240 \/ 128,000 tokens/).waitFor();
  assert.equal(await contextInput.inputValue(), '保留这段草稿 ');
  assert.equal(await conversation.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-context-reads')).length), 1);
  assert.equal(await conversation.evaluate(() => sessionStorage.getItem('fixture-send-attempts')), null);
  await snapshot(conversation, 'desktop-native-context');
  await conversation.getByRole('button', {name:'关闭上下文用量', exact:true}).click();
  await contextInput.press('End');
  await contextInput.pressSequentially('/compact');
  await conversation.getByRole('option', {name:/压缩上下文/}).waitFor();
  await contextInput.press('Enter');
  await conversation.getByRole('region', {name:'待处理消息'}).getByText('正在压缩', {exact:true}).waitFor();
  assert.equal(await contextInput.inputValue(), '保留这段草稿 ');
  await snapshot(conversation, 'desktop-native-compact');
  await conversation.reload();
  await conversation.getByRole('button', {name:'核对压缩', exact:true}).waitFor();
  await conversation.evaluate(() => window.dispatchEvent(new Event('fixture-compact-complete')));
  await conversation.getByText('上下文压缩', {exact:true}).waitFor();
  assert.equal(await conversation.evaluate(() => sessionStorage.getItem('fixture-send-attempts')), null);
  cases.push('native compaction survives reload and records completion without submitting the draft');
  if (await conversation.getByRole('button', {name:'管理会话', exact:true}).count()) {
    await conversation.getByRole('button', {name:'管理会话', exact:true}).click();
    await conversation.getByRole('menuitem', {name:'压缩前保留交接', exact:true}).click();
    const compactHandoff = conversation.getByRole('dialog', {name:'压缩前保留交接', exact:true});
    await compactHandoff.getByRole('button', {name:'编辑交接内容', exact:true}).click();
    await compactHandoff.getByRole('textbox', {name:'交接内容', exact:true}).fill('压缩前手动保留这项约束。');
    await compactHandoff.getByRole('button', {name:'保留并压缩', exact:true}).click();
    await compactHandoff.waitFor({state:'detached'});
    await conversation.getByRole('button', {name:'管理会话', exact:true}).click();
    await conversation.getByRole('menuitem', {name:'取回压缩前的交接', exact:true}).click();
    await conversation.waitForFunction(() => document.querySelector('textarea[aria-label="消息"]').value.includes('压缩前手动保留这项约束。'));
    assert.equal(await conversation.evaluate(() => sessionStorage.getItem('fixture-send-attempts')), null);
    await conversation.evaluate(() => window.dispatchEvent(new Event('fixture-compact-complete')));
    cases.push('compaction can preserve an edited handoff and explicitly return it to the draft without sending it');
  }
  await contextInput.fill('');
  cases.push('Codex context command reads observed usage through a distinct route without submitting the draft');
  await conversation.getByRole('button',{name:'新建对话',exact:true}).click();
  const composer = conversation.getByRole('textbox', {name: '消息', exact: true});
  const commandList = conversation.getByRole('listbox', {name:'对话指令'});
  await composer.pressSequentially('/src/a.ts');
  assert.equal(await commandList.count(), 0);
  await composer.fill('');
  await composer.pressSequentially('$100');
  assert.equal(await commandList.count(), 0);
  assert.equal(await conversation.evaluate(() => sessionStorage.getItem('fixture-skill-catalog-reads')), null);
  await composer.fill('');
  await composer.pressSequentially('/');
  await commandList.waitFor();
  await snapshot(conversation,'desktop-slash-actions');
  await composer.press('Escape');
  await commandList.waitFor({state:'hidden'});
  await composer.fill('');
  await composer.pressSequentially('/model');
  await commandList.getByRole('option', {name:/选择模型/}).waitFor();
  await composer.evaluate(element => {
    element.dispatchEvent(new CompositionEvent('compositionstart', {bubbles:true}));
    element.dispatchEvent(new KeyboardEvent('keydown', {key:'Enter',isComposing:true,bubbles:true,cancelable:true}));
    element.dispatchEvent(new CompositionEvent('compositionend', {bubbles:true}));
  });
  assert.equal(await composer.inputValue(), '/model');
  await composer.press('End');
  await composer.press('Backspace');
  await composer.pressSequentially('l');
  await composer.press('Enter');
  await conversation.getByRole('group',{name:'对话模型',exact:true}).waitFor();
  assert.equal(await composer.inputValue(), '');
  const commandBackend = await backend(conversation);
  assert.ok(!commandBackend.events.some(row => row.event.payload.content === '/model'));
  cases.push('slash menu keeps paths and currency as text, respects IME, and opens the model picker without sending');
  await composer.click();
  await composer.pressSequentially('@release');
  const fileList = conversation.getByRole('listbox',{name:'工作区文件'});
  await fileList.getByRole('option',{name:'config/release.json'}).waitFor();
  await composer.press('Enter');
  const fileChip = conversation.getByRole('group', {name:'引用的工作区文件'});
  const removeFile = fileChip.getByRole('button', {name:'移除文件引用 config/release.json'});
  await removeFile.waitFor();
  assert.equal(await composer.inputValue(), '');
  await conversation.reload();
  await removeFile.waitFor();
  await snapshot(conversation, 'desktop-file-reference');
  await removeFile.click();
  await fileChip.waitFor({state:'hidden'});
  await composer.focus();
  cases.push('workspace file reference uses a removable chip and restores its identity with the draft');
  await composer.pressSequentially('/skills');
  await commandList.getByRole('option', {name:/浏览当前对话可用的技能/}).waitFor();
  await composer.press('Enter');
  await composer.pressSequentially('review');
  const skillList = conversation.getByRole('listbox', {name:'技能', exact:true});
  await skillList.getByRole('option', {name:/代码审查.*项目技能.*检查变更中的缺陷/}).waitFor();
  await snapshot(conversation, 'desktop-codex-skills');
  await conversation.getByRole('button', {name:'刷新技能列表'}).click();
  await skillList.getByRole('option', {name:/代码审查/}).waitFor();
  assert.equal(await conversation.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-skill-catalog-reads') || '[]').at(-1).forceReload), true);
  await composer.press('Enter');
  const skillChip = conversation.getByRole('button', {name:'移除技能引用 review'});
  await skillChip.waitFor();
  assert.equal(await composer.inputValue(), '');
  await conversation.reload();
  await skillChip.waitFor();
  await snapshot(conversation, 'desktop-codex-skill-reference');
  await skillChip.click();
  await skillChip.waitFor({state:'hidden'});
  cases.push('Codex skills refresh the workspace catalog, restore a removable reference, and avoid currency amounts');
  await conversation.getByText('发布前检查', {exact:true}).click();
  await conversation.evaluate(() => window.dispatchEvent(new Event('fixture-seed-failed-attachment')));
  const failedInbox = conversation.getByRole('log', {name:'对话消息'});
  const failedAttachment = failedInbox.locator('.conversation-inline-feedback').filter({hasText:'消息未发送，请重新添加附件'});
  await failedAttachment.getByRole('button', {name:'编辑消息', exact:true}).click();
  assert.equal(await composer.inputValue(), '检查刚才选的截图');
  await conversation.getByText('消息已放回草稿，原附件未保留，请重新添加后发送。', {exact:true}).waitFor();
  await composer.press('Control+A');
  await composer.press('Backspace');
  cases.push('failed queued attachments can recover the message text and explicitly require reselecting the attachment');
  await conversation.getByRole('textbox', {name:'消息',exact:true}).evaluate(element => {
    const transfer = new DataTransfer();
    transfer.items.add(new File(['fixture'], 'example.bin', {type:'application/octet-stream'}));
    element.dispatchEvent(new DragEvent('drop', {bubbles:true,cancelable:true,dataTransfer:transfer}));
  });
  await conversation.getByRole('alert').getByText('请拖入 PNG 或 JPEG 图片。').waitFor();
  cases.push('dropping an unsupported file retains the draft and reports the supported image types');
  await composer.fill('保留原稿');
  await composer.evaluate(element => {
    const transfer = new DataTransfer();
    transfer.items.add(new File(['交付验证样本'], '交付.txt', {type:'text/plain'}));
    element.dispatchEvent(new DragEvent('drop', {bubbles:true,cancelable:true,dataTransfer:transfer}));
  });
  await eventually(async () => (await composer.inputValue()) === '保留原稿\n\n附件摘录 · 交付.txt\n交付验证样本',
    'UTF-8 document must append to the existing editable draft');
  assert.equal((await backend(conversation)).events.some(row => row.event.payload.content?.includes('交付验证样本')), false);
  const pdfStream = 'BT /F1 12 Tf 10 22 Td (PDF import fixture) Tj ET\n';
  const pdfObjects = [
    '<< /Type /Catalog /Pages 2 0 R >>',
    '<< /Type /Pages /Kids [3 0 R] /Count 1 >>',
    '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 240 100] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>',
    '<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>',
    `<< /Length ${pdfStream.length} >>\nstream\n${pdfStream}endstream`,
  ];
  let pdf = '%PDF-1.4\n';
  const offsets = [0];
  for (const object of pdfObjects) {
    offsets.push(pdf.length);
    pdf += `${offsets.length - 1} 0 obj\n${object}\nendobj\n`;
  }
  const xref = pdf.length;
  pdf += 'xref\n0 6\n0000000000 65535 f \n';
  for (const offset of offsets.slice(1)) pdf += `${String(offset).padStart(10,'0')} 00000 n \n`;
  pdf += `trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n${xref}\n%%EOF\n`;
  await conversation.locator('input[type=file][accept$=".pdf"]').setInputFiles({name:'报告.pdf',mimeType:'application/pdf',buffer:Buffer.from(pdf)});
  await eventually(async () => (await composer.inputValue()).endsWith('附件摘录 · 报告.pdf · 1 页\n第 1 页\nPDF import fixture'),
    'PDF text must retain the source and page');
  assert.equal((await backend(conversation)).events.some(row => row.event.payload.content?.includes('PDF import fixture')), false);
  cases.push('explicit text and PDF excerpts extend the current draft without dispatching or granting file access');
  await conversation.close();

  const skillOnly = await browser.newPage({viewport:{width:1024,height:768}});
  skillOnly.on('pageerror', error => pageErrors.push(error.message));
  await skillOnly.goto(origin + '/__inbox?queue=1&steer=1&live-preview=1');
  await skillOnly.getByRole('button', {name:'新建对话', exact:true}).click();
  const skillOnlyInput = skillOnly.getByRole('textbox', {name:'消息', exact:true});
  await skillOnlyInput.pressSequentially('$review');
  await skillOnly.getByRole('option', {name:/代码审查/}).waitFor();
  await skillOnlyInput.press('Enter');
  await skillOnly.getByRole('button',{name:'移除技能引用 review'}).waitFor();
  assert.equal(await skillOnlyInput.inputValue(), '');
  await skillOnly.getByRole('button',{name:'发送',exact:true}).click();
  await eventually(async () => (await backend(skillOnly)).inbox?.[0]?.skill_references?.[0] === 'review', 'skill-only request did not reach the queue');
  const [skillOnlyItem] = (await backend(skillOnly)).inbox;
  assert.equal(skillOnlyItem.content, '');
  const [skillOnlySend] = await skillOnly.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-send-attempts')));
  assert.equal(skillOnlySend.skills[0].revision, 'd'.repeat(64));
  cases.push('a new skill-only draft enters the durable queue with a structured identity and no synthetic user text');
  await skillOnly.close();

  const approvalPage = await browser.newPage({viewport: {width: 1440, height: 900}});
  approvalPage.on('pageerror', error => pageErrors.push(error.message));
  await approvalPage.goto(origin + '/__inbox?queue=1&steer=1&workspace-preview=1&live-preview=1&approval-preview=1');
  const approval = approvalPage.getByRole('region', {name:'命令审批'});
  await approval.getByText('git status --short', {exact:true}).waitFor();
  await approval.getByRole('button', {name:'允许本次', exact:true}).waitFor();
  await snapshot(approvalPage, 'desktop-native-command-approval');
  await approval.getByRole('button', {name:'拒绝', exact:true}).click();
  await approvalPage.getByText('已拒绝执行该命令。', {exact:true}).waitFor();
  await approval.waitFor({state:'hidden'});
  assert.equal(await approvalPage.evaluate(() => sessionStorage.getItem('fixture-command-decision')), 'decline');
  cases.push('command approval shows the command and its directory, and decline settles the original request');
  await approvalPage.close();

  const desktop = await browser.newPage({viewport: {width: 1440, height: 900}});
  desktop.on('pageerror', error => pageErrors.push(error.message));
  await desktop.goto(origin + '/__inbox?queue=1&steer=1&live-preview=1');
  await desktop.getByRole('button', {name: '新建对话', exact: true}).click();
  const input = desktop.getByRole('textbox', {name: '消息', exact: true});
  await input.fill('检查当前会话');
  await input.press('Enter');
  await desktop.getByRole('button', {name: '停止本轮', exact: true}).waitFor();
  await desktop.getByRole('button', {name: '加入队列', exact: true}).waitFor();
  await input.fill('下一条待处理 ');
  await input.press('End');
  await input.pressSequentially('@release');
  await desktop.getByRole('listbox',{name:'工作区文件'}).getByRole('option',{name:'config/release.json'}).waitFor();
  await input.press('Enter');
  await desktop.getByRole('button',{name:'移除文件引用 config/release.json'}).waitFor();
  await input.press('End');
  await input.pressSequentially('$review');
  await desktop.getByRole('listbox',{name:'技能',exact:true}).getByRole('option',{name:/代码审查/}).waitFor();
  await input.press('Enter');
  await desktop.getByRole('button',{name:'移除技能引用 review'}).waitFor();
  assert.equal(await desktop.getByRole('button',{name:'追加到当前轮次',exact:true}).isDisabled(), true);
  await input.press('Enter');
  const inbox = desktop.getByRole('region', {name: '待处理消息'});
  const first = inbox.getByRole('textbox', {name: '待处理消息 1'});
  await inbox.getByText('下一条待处理', {exact:true}).waitFor();
  await inbox.getByText('config/release.json', {exact:true}).waitFor();
  await inbox.getByText('$review', {exact:true}).waitFor();
  await input.fill('这条稍后取消');
  await desktop.getByRole('button', {name: '加入队列', exact: true}).click();
  await inbox.getByText('这条稍后取消', {exact:true}).waitFor();
  const editFirst = inbox.getByRole('button', {name: '编辑待处理消息 1', exact:true});
  const originalContent = (await backend(desktop)).inbox.find(row => row.state === 'queued')?.content;
  await editFirst.click();
  await first.fill('编辑后的下一条');
  await first.evaluate(element => element.dispatchEvent(new KeyboardEvent('keydown', {
    key:'Enter',ctrlKey:true,isComposing:true,bubbles:true,cancelable:true,
  })));
  assert.equal((await backend(desktop)).inbox.find(row => row.state === 'queued')?.content, originalContent);
  await first.press('Escape');
  await first.waitFor({state:'hidden'});
  assert.equal(await editFirst.evaluate(element => element === document.activeElement), true);
  await editFirst.click();
  await first.press('Control+Enter');
  await eventually(async () => (await backend(desktop)).inbox.find(row => row.state === 'queued')?.content === '编辑后的下一条', 'queue edit was not saved');
  assert.deepEqual((await backend(desktop)).inbox.find(row => row.state === 'queued').file_references, ['config/release.json']);
  assert.deepEqual((await backend(desktop)).inbox.find(row => row.state === 'queued').skill_references, ['review']);
  await inbox.getByRole('button', {name: '上移待处理消息 2', exact: true}).click();
  await eventually(async () => (await backend(desktop)).inbox.find(row => row.state === 'queued')?.content === '这条稍后取消', 'queue order was not saved');
  await desktop.reload();
  await inbox.getByText('这条稍后取消', {exact:true}).waitFor();
  assert.deepEqual(await inbox.locator('.workspace-conversation-inbox-content').allTextContents(), ['这条稍后取消', '编辑后的下一条']);
  await inbox.getByRole('button', {name: '取消待处理消息'}).first().click();
  await eventually(async () => (await backend(desktop)).inbox.some(row => row.state === 'canceled'), 'second queued item was not canceled');
  await desktop.reload();
  await inbox.getByText('编辑后的下一条', {exact:true}).waitFor();
  await input.fill('补充当前轮次');
  await desktop.getByRole('button', {name: '追加到当前轮次', exact: true}).click();
  await eventually(async () => (await backend(desktop)).events.some(row => row.event.payload.content === '补充当前轮次'), 'steer not delivered');
  assert.equal((await backend(desktop)).events.filter(row => row.event.event_type === 'turn.started').length, 1);
  cases.push('desktop queue edit, adjacent reorder, cancel and reload persist; steer targets the existing turn');
  for (const [width, height] of [[1440,900], [1024,768], [360,680]]) {
    await desktop.setViewportSize({width,height});
    const rect = await inbox.evaluate(element => {
      const {left,right,top,bottom} = element.getBoundingClientRect();
      return {left,right,top,bottom,bodyWidth:document.documentElement.scrollWidth};
    });
    assert.ok(rect.left >= -1 && rect.right <= width + 1 && rect.top >= 0 && rect.bottom <= height && rect.bodyWidth <= width + 1, JSON.stringify(rect));
    geometry.push({width,height,...rect});
    await snapshot(desktop,`desktop-queue-${width}`);
  }
  await desktop.setViewportSize({width: 1440, height: 900});
  await desktop.getByRole('button', {name: '停止本轮', exact: true}).click();
  await inbox.getByRole('button', {name: '继续队列'}).click();
  await eventually(async () => (await backend(desktop)).events.some(row => row.event.payload.content === '编辑后的下一条'), 'edited FIFO head was not dispatched on resume');
  await input.fill('待核对的消息');
  await desktop.getByRole('button', {name: '加入队列', exact: true}).click();
  await inbox.getByText('待核对的消息', {exact:true}).waitFor();
  await desktop.evaluate(() => window.dispatchEvent(new Event('fixture-queue-unknown')));
  await desktop.getByText('消息可能已发送', {exact: true}).waitFor();
  await desktop.getByRole('button', {name: '更多发送操作'}).click();
  await desktop.getByRole('button', {name: '刷新状态'}).click();
  await eventually(() => desktop.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-request-reads') || '[]').some(call => call.reconcile)), 'original request was not reconciled');
  await desktop.evaluate(() => window.dispatchEvent(new Event('fixture-queue-complete')));
  assert.equal((await backend(desktop)).events.some(row => row.event.payload.content === '待核对的消息'), false);
  cases.push('desktop stop pauses; resume sends edited head; unknown delivery does not replay');

  const longQueue = await browser.newPage({viewport: {width: 360, height: 680}});
  longQueue.on('pageerror', error => pageErrors.push(error.message));
  await longQueue.goto(origin + '/__inbox?queue=1&workspace-preview=1');
  const longQueueInput = longQueue.getByRole('textbox', {name: '消息', exact: true});
  await longQueueInput.waitFor();
  await longQueue.evaluate(() => window.dispatchEvent(new Event('fixture-seed-long-inbox')));
  await longQueue.getByRole('button', {name: '更多发送操作'}).click();
  const longInbox = longQueue.getByRole('region', {name: '待处理消息'});
  const queueRows = longInbox.locator('.workspace-conversation-inbox-content');
  const expandQueue = longInbox.getByRole('button', {name: '还有 19 条'});
  await expandQueue.waitFor();
  assert.deepEqual(await queueRows.allTextContents(),
    [1, 2, 3].map(index => `待处理样本 ${index}`));
  assert.ok(await longQueueInput.isEditable());
  await snapshot(longQueue, 'mobile-long-queue-collapsed');
  await expandQueue.click();
  assert.equal(await queueRows.count(), 22);
  await longInbox.getByRole('button', {name: '上移待处理消息 22', exact: true}).click();
  await eventually(async () => (await backend(longQueue)).inbox[20]?.content === '待处理样本 22',
    'moving a previously collapsed item must preserve the true queue order');
  const movedItem = longInbox.locator('.workspace-conversation-inbox-item').filter({hasText: '待处理样本 22'});
  await movedItem.getByRole('button', {name: '取消待处理消息'}).click();
  await eventually(async () => (await backend(longQueue)).inbox.some(item => item.content === '待处理样本 22' && item.state === 'canceled'),
    'canceling a previously collapsed item must act on the original queue entry');
  await longInbox.getByRole('button', {name: '收起', exact: true}).click();
  assert.ok(await longQueueInput.isEditable());
  await longQueue.close();
  cases.push('long inbox shows three queued rows and excludes failure or unknown messages, with working controls in a narrow viewport');

  const promotion = await browser.newPage({viewport: {width: 1440, height: 900}});
  promotion.on('pageerror', error => pageErrors.push(error.message));
  await promotion.goto(origin + '/__inbox?queue=1&steer=1');
  const action = promotion.getByRole('button', {name: '新建对话', exact: true});
  const promotionInput = promotion.getByRole('textbox', {name: '开始对话', exact: false});
  if (await action.isVisible() && !await promotionInput.isVisible()) await action.click();
  const promotionComposer = promotion.getByRole('textbox', {name: '消息', exact: true});
  await promotionComposer.fill('运行中的轮次');
  await promotionComposer.press('Enter');
  const queueButton = promotion.getByRole('button', {name: '加入队列', exact: true});
  const promotionInbox = promotion.getByRole('region', {name: '待处理消息'});
  const row = value => promotionInbox.locator('.workspace-conversation-inbox-item').filter({hasText: value});
  for (const value of ['拒绝后保留', '待确认的追加', '直接追加']) {
    await queueButton.waitFor();
    await promotionComposer.fill(value);
    await queueButton.click();
    await row(value).waitFor();
  }
  const promote = value => row(value).getByRole('button', {name: /追加待处理消息 .* 到当前轮次/});
  await promotionComposer.fill('继续保留的草稿');
  await promote('直接追加').click();
  await row('直接追加').waitFor({state: 'detached'});
  assert.equal(await promotionComposer.inputValue(), '继续保留的草稿');
  await promote('拒绝后保留').click();
  await promotion.getByText('追加消息失败。', {exact: true}).waitFor();
  await expectQueuedPromotion();
  await promote('待确认的追加').click();
  await row('待确认的追加').getByText('追加状态未确认', {exact: true}).waitFor();
  await promotion.reload();
  const pendingPromotion = row('待确认的追加');
  await pendingPromotion.getByText('追加状态未确认', {exact: true}).waitFor();
  assert.equal(await pendingPromotion.getByRole('button', {name: /编辑待处理消息|取消待处理消息/}).count(), 0);
  await pendingPromotion.getByRole('button', {name: '刷新状态', exact: true}).click();
  await row('待确认的追加').waitFor({state: 'detached'});
  assert.equal(await promotionComposer.inputValue(), '继续保留的草稿');
  await expectQueuedPromotion();
  const promotionState = await backend(promotion);
  const steerCalls = await promotion.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-steer-calls') || '[]'));
  const requestReads = await promotion.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-request-reads') || '[]'));
  assert.equal(steerCalls.length, 2);
  assert.equal(new Set(steerCalls.map(call => call.expected)).size, 1);
  assert.equal(requestReads.filter(read => read.reconcile
    && read.id === steerCalls.find(call => call.content === '待确认的追加')?.request).length, 1);
  assert.equal(promotionState.events.filter(event => event.event.payload.content === '待确认的追加').length, 1);
  await snapshot(promotion, 'desktop-queue-steer-reconciled');
  await promotion.close();
  cases.push('queued messages can enter the exact turn once, return to the queue on rejection, and reconcile after reload');

  async function expectQueuedPromotion() {
    await row('拒绝后保留').getByText('排队中', {exact: true}).waitFor();
  }

  const plugin = await browser.newPage({viewport:{width:620,height:700}});
  plugin.on('pageerror', error => pageErrors.push(error.message));
  const turns = new Map();
  const calls = [];
  const waiting = new Set();
  let liveUnavailable = false;
  let pause = null;
  const target = {kind:'asset',id:'clip-1',version:'3'};
  const schema = 'himind.fixture.proposal';
  await plugin.exposeFunction('callHost', (command, envelope) => {
    if (command === 'get_plugin_view_context') return {workspace_root:'C:/fixture'};
    assert.equal(command, 'invoke_plugin_view_capability');
    assert.equal(envelope.capabilityId, 'host.plugin-conversation.v1');
    const request = envelope.input;
    calls.push(request);
    if (request.operation === 'context') return {target,label:'素材 1',proposal_schema:schema};
    if (request.operation === 'send') {
      const state = [...turns.values()].some(turn => turn.result.state === 'running') ? 'queued' : 'running';
      turns.set(request.request, {requestId:request.request,target,label:'素材 1',message:request.message,revision:1,proposalSchema:schema,result:{state,preview:{content:'正在整理素材…'}}});
      return {state:'queued'};
    }
    if (request.operation === 'restore') return {items:[...turns.values()],paused_reason:pause,next_cursor:null};
    if (request.operation === 'wait_change') {
      if (liveUnavailable) throw Error('Synthetic notification transport unavailable');
      assert.deepEqual(Object.keys(request).sort(), ['conversation','operation']);
      return new Promise(resolve => {
        const finish = changed => { clearTimeout(timer); waiting.delete(finish); resolve({changed}); };
        const timer = setTimeout(() => finish(false), 3000);
        waiting.add(finish);
      });
    }
    if (request.operation === 'status') {
      const turn = turns.get(request.request);
      return {...turn.result,revision:turn.revision,message:turn.message,paused_reason:pause,cursor:'managed:fixture:231'};
    }
    if (request.operation === 'answer_question') {
      const turn = turns.get(request.request);
      assert.equal(turn.result.questions?.[0]?.id, request.interaction_id);
      assert.equal(request.turn_id, 'plugin-native-turn-1');
      assert.deepEqual(request.answers, { order: '拍摄顺序', note: '保留片头' });
      turn.result = {state:'completed',text:'',proposal:{schema,text:'按照片段顺序整理。'}};
      for (const finish of waiting) finish(true);
      return {submitted:true};
    }
    if (request.operation === 'edit') {
      const turn = turns.get(request.request);
      assert.equal(turn.result.state, 'queued');
      assert.equal(request.revision, turn.revision);
      assert.equal(Object.hasOwn(request,'target'), false);
      turn.message = request.message;
      return {state:'queued',revision:++turn.revision};
    }
    if (request.operation === 'stop') {
      const turn = turns.get(request.request);
      if (turn.result.state === 'running') pause = 'interrupted';
      turn.result = {state:'canceled',paused_reason:pause};
      return turn.result;
    }
    if (request.operation === 'resume') {
      pause = null;
      return {state:'resumed'};
    }
    assert.fail('unexpected plugin operation ' + request.operation);
  });
  await plugin.addInitScript(() => { window.__TAURI_INTERNALS__ = {invoke:window.callHost}; });
  await plugin.route(origin + '/__plugin-inbox/**', route => route.fulfill({
    contentType:route.request().url().endsWith('.mjs') ? 'text/javascript; charset=utf-8' : 'text/html; charset=utf-8',
    body:route.request().url().endsWith('.mjs') ? panel : `<!doctype html><meta charset="utf-8"><div id="plugin"></div><script>${sdk}</script><script type="module">
      import {mountConversationPanel} from '/__plugin-inbox/panel.mjs';
      window.mountPanel = () => mountConversationPanel(document.querySelector('#plugin'), {
        getTarget: () => ({kind:'asset',id:'clip-1',version:'3'}), persistenceKey:'fixture', onReview: proposal => {window.reviewed = proposal;}
      });
      window.panel = window.mountPanel();
    </script>`,
  }));
  await plugin.goto(origin + '/__plugin-inbox/');
  const prompt = plugin.getByRole('textbox', {name:'你的要求'});
  await prompt.fill('整理第一段素材');
  await plugin.getByRole('button', {name:'发送',exact:true}).click();
  await plugin.getByText('正在整理素材…').waitFor();
  await eventually(() => waiting.size === 1, 'plugin did not subscribe for change hints');
  const firstRequest = calls.find(call => call.operation === 'send');
  turns.get(firstRequest.request).result.preview.content = '正在核对片段顺序…';
  for (const finish of waiting) finish(true);
  await plugin.getByText('正在核对片段顺序…').waitFor({timeout: 2300});
  await prompt.fill('补充第二段');
  await plugin.getByRole('button', {name:'加入队列',exact:true}).click();
  await plugin.getByRole('button', {name:'取消排队'}).waitFor();
  await plugin.getByRole('button', {name:'编辑', exact:true}).click();
  await plugin.getByRole('textbox', {name:'编辑排队消息'}).fill('更新第二段');
  await plugin.getByRole('button', {name:'保存', exact:true}).click();
  await plugin.getByText('更新第二段', {exact:true}).waitFor();
  const initialCalls = calls.filter(call => call.operation === 'send');
  turns.get(firstRequest.request).result.questions = [{ id:'plugin-question-1', turn_id:'plugin-native-turn-1', questions:[
    { id:'order', question:'按哪种顺序整理？', options:[{label:'拍摄顺序',description:'按时间排序'}], allow_custom:false },
    { id:'note', question:'还有什么要求？', options:[], allow_custom:true },
  ] }];
  liveUnavailable = true;
  await plugin.reload();
  await plugin.getByText('整理第一段素材', {exact:true}).waitFor();
  await plugin.getByText('更新第二段', {exact:true}).waitFor();
  assert.equal(calls.filter(call => call.operation === 'send').length, 2);
  assert.equal(calls.some(call => call.operation === 'stop'), false);
  assert.ok(calls.some(call => call.operation === 'restore' && call.conversation === initialCalls[0].conversation));
  await plugin.getByRole('button', {name:'取消排队'}).click();
  await plugin.getByText('已取消', {exact:true}).waitFor();
  const pluginQuestion = plugin.getByRole('region', {name:'执行器追问'});
  await pluginQuestion.getByRole('radio', {name:'拍摄顺序'}).check();
  await pluginQuestion.getByRole('textbox', {name:/还有什么要求/}).fill('保留片头');
  await snapshot(plugin,'plugin-native-question');
  await pluginQuestion.getByRole('button', {name:'提交回答'}).click();
  await plugin.getByText('按照片段顺序整理。', {exact:true}).waitFor();
  await pluginQuestion.waitFor({state:'hidden'});
  assert.equal(calls.filter(call => call.operation === 'answer_question').length, 1);
  await plugin.getByRole('button', {name:'审阅提案'}).click();
  assert.equal(await plugin.evaluate(() => window.reviewed.target.version), '3');
  await snapshot(plugin,'plugin-restored-proposal');
  assert.deepEqual(pageErrors,[]);
  cases.push('plugin remount restores original requests and preview without resend or stop, then reviews the frozen proposal');
  cases.push('plugin reads its authorized request on notification and keeps observing after notification transport failure');
  cases.push('plugin reload restores a native question and submits once with the original turn and interaction identifiers');
  await writeFile(resolve(evidence,'geometry.json'),JSON.stringify({cases,geometry},null,2));
  for (const item of cases) console.log(item);
} catch (error) {
  if (pageErrors.length) console.error(pageErrors);
  throw error;
} finally {
  await browser.close();
  await server.close();
}
}
