import assert from 'node:assert/strict';
import {mkdir, readFile, writeFile} from 'node:fs/promises';
import {dirname, resolve} from 'node:path';
import {fileURLToPath} from 'node:url';
import {createServer} from 'vite';
import react from '@vitejs/plugin-react';
import {chromium} from 'playwright';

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
  await diffPage.getByRole('button', {name:'发送', exact:true}).click();
  await eventually(async () => (await backend(diffPage)).inbox?.filter(item => item.content === payload).length === 1,
    'The queue must receive the exact previewed payload once');
  await commentCards.waitFor({state:'detached'});
  cases.push('turn and staged Diff comments persist, locate original lines, edit and send one exact payload');
  await diffPage.close();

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
  await acpPage.getByText('执行器已更新这条指令，请重新选择。', {exact:true}).waitFor();
  await acpPage.getByRole('button', {name:'带回草稿', exact:true}).click();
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
  await conversation.getByRole('region', {name:'待处理消息'}).getByText('等待 Codex 确认').waitFor();
  assert.equal(await contextInput.inputValue(), '保留这段草稿 ');
  await snapshot(conversation, 'desktop-native-compact');
  await conversation.reload();
  await conversation.getByRole('button', {name:'核对压缩', exact:true}).waitFor();
  await conversation.evaluate(() => window.dispatchEvent(new Event('fixture-compact-complete')));
  await conversation.getByText('上下文压缩', {exact:true}).waitFor();
  assert.equal(await conversation.evaluate(() => sessionStorage.getItem('fixture-send-attempts')), null);
  cases.push('native compaction survives reload and records completion without submitting the draft');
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
  await commandList.getByRole('option', {name:/Codex 技能/}).waitFor();
  await composer.press('Enter');
  await composer.pressSequentially('review');
  const skillList = conversation.getByRole('listbox', {name:'Codex 技能'});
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
  const failedInbox = conversation.getByRole('region', {name:'待处理消息'});
  await failedInbox.getByText('未送达 · 需重新添加附件', {exact:true}).waitFor();
  await failedInbox.getByRole('button', {name:'带回草稿'}).click();
  assert.equal(await composer.inputValue(), '检查刚才选的截图');
  await conversation.getByText('消息已放回草稿，原附件未保留，请重新添加后发送。', {exact:true}).waitFor();
  await composer.press('Control+A');
  await composer.press('Backspace');
  cases.push('failed queued attachments can recover the message text and explicitly require reselecting the attachment');
  await conversation.getByRole('textbox', {name:'消息',exact:true}).evaluate(element => {
    const transfer = new DataTransfer();
    transfer.items.add(new File(['fixture'], 'example.txt', {type:'text/plain'}));
    element.dispatchEvent(new DragEvent('drop', {bubbles:true,cancelable:true,dataTransfer:transfer}));
  });
  await conversation.getByRole('alert').getByText('请一次拖入一张 PNG 或 JPEG 图片。').waitFor();
  cases.push('dropping an unsupported file retains the draft and reports the supported image types');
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
  await desktop.getByRole('listbox',{name:'Codex 技能'}).getByRole('option',{name:/代码审查/}).waitFor();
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
  await inbox.getByRole('button', {name: '编辑待处理消息 1', exact:true}).click();
  await first.fill('编辑后的下一条');
  await inbox.getByRole('button', {name: '保存待处理消息'}).click();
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
  await inbox.getByText('投递未知', {exact: true}).waitFor();
  await inbox.getByRole('button', {name: '核对原请求'}).click();
  await eventually(() => desktop.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-request-reads') || '[]').some(call => call.reconcile)), 'original request was not reconciled');
  await desktop.evaluate(() => window.dispatchEvent(new Event('fixture-queue-complete')));
  assert.equal((await backend(desktop)).events.some(row => row.event.payload.content === '待核对的消息'), false);
  cases.push('desktop stop pauses; resume sends edited head; unknown delivery does not replay');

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
  await promotion.getByText('未能追加待处理消息。', {exact: true}).waitFor();
  await expectQueuedPromotion();
  await promote('待确认的追加').click();
  await row('待确认的追加').getByText('追加待核对', {exact: true}).waitFor();
  await promotion.reload();
  await row('待确认的追加').getByRole('button', {name: '核对追加', exact: true}).click();
  await row('待确认的追加').waitFor({state: 'detached'});
  assert.equal(await promotionComposer.inputValue(), '继续保留的草稿');
  await expectQueuedPromotion();
  const promotionState = await backend(promotion);
  const steerCalls = await promotion.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-steer-calls') || '[]'));
  assert.equal(steerCalls.length, 2);
  assert.equal(new Set(steerCalls.map(call => call.expected)).size, 1);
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
