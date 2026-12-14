// Browser fixture only; never substitutes for production Agent acceptance.
import { createRoot } from 'react-dom/client';
import { useState } from 'react';
import '../../styles.css';
import { HelpCenterPage } from '../../src/pages/HelpCenterPage';
import { helpApi, type HelpDetail } from '../../src/services/help';
import { agentApi } from '../../src/services/agentApi';
import { managedSessions, type ManagedSession } from '../../src/services/managedSessions';

const mode = new URLSearchParams(location.search).get('mode') || '';
const base: HelpDetail = {
  id: 'help:fixture:inspect', local_id: 'inspect', kind: 'task', title: '检查项目状态', summary: '读取状态并整理检查结果。',
  subject_kind: 'plugin', question: '如何检查项目？', scenario: '项目状态需要核对时。', limitations: [],
  keywords: ['检查'], source_id: 'fixture', source_name: '示例插件', source_version: '1.0.0', source_kind: 'extension',
  status: 'needs_check', blocked_reasons: [], content_sha256: 'fixture-digest', required_capabilities: ['demo.status'], risk_levels: ['read_only'],
  content: '# 检查项目状态\n先检查条件，再读取状态。\n\n![不会加载的图片](https://invalid.example/image.png)\n<script>throw 1</script>',
  prompt_template: '检查 {{date}} 的 {{scope}}', expected_output: '一份状态摘要。', expected_result: '一份状态摘要。', prerequisites: ['项目已登记。'],
  arguments_schema: { type: 'object', properties: {
    date: { type: 'string', title: '日期', format: 'date' },
    optionalDate: { type: 'string', title: '截止日期', format: 'date' },
    scope: { type: 'string', title: '范围', enum: ['当前项目', '全部项目'] },
  }, required: ['date', 'scope'] },
};
const blocked: HelpDetail = { ...base, id: 'help:fixture:blocked', local_id: 'blocked', title: '处理不可用插件', status: 'blocked', blocked_reasons: ['插件未启用'] };
const topic: HelpDetail = { ...base, id: 'help:core:manual', local_id: 'manual', kind: 'topic', title: '开始使用', source_id: 'core', source_name: 'HiMind Agent', status: 'readable', arguments_schema: { type: 'object', properties: {} } };
const later = { ...base, id: 'help:fixture:later', local_id: 'later', title: '不应混入搜索的后续条目' };
const sourceIssues = Array.from({ length: 25 }, (_, index) => {
  const sourceId = index === 0 ? 'broken' : `broken-${index}`;
  return {
    source_id: sourceId,
    source_name: index === 0 ? '损坏指南' : `损坏来源 ${index}`,
    message: index === 0 ? '目录无效' : `目录无效：${sourceId}`,
  };
});
const extensionTask: HelpDetail = { ...base, id: 'help:plugin:extension-authoring', local_id: 'extension-authoring',
  source_state: 'development',
  subject_kind: 'plugin', package_sha256: 'a'.repeat(64), capability_refs: ['extension.authoring.preflight'],
  required_capabilities: ['extension.authoring.preflight'] };
const entries = (['extension-task', 'extension-workspace-invalid', 'extension-workspace-drift'].includes(mode)
  ? [extensionTask] : [base, blocked, topic]).map(item => mode === 'long-content' ? {
  ...item, title: item.title.repeat(8), summary: '用于检查超长内容是否挤出列表或详情。'.repeat(12),
  source_name: 'LongSourceWithoutWordBreak'.repeat(8), expected_output: 'long-output-'.repeat(80),
} : item);
const calls: Array<{ name: string; input?: unknown }> = [];
let searchFailed = false;
let sourceRetries = 0;
let detailFailed = false;
let delayRender = false;
let releaseRender: (() => void) | undefined;
let releaseMore: (() => void) | undefined;
let extensionWorkspaceReads = 0;
Object.assign(window, { helpFixture: {
  calls, delayNextRender: () => { delayRender = true; }, releaseRender: () => releaseRender?.(), releaseMore: () => releaseMore?.(),
} });
helpApi.search = async input => {
  calls.push({ name: 'search', input });
  if (mode === 'source-issue' && input.source === 'broken') {
    sourceRetries += 1;
    if (sourceRetries > 1) return { schema_version: 1, generation: 'same', items: [{ ...base, id: 'help:broken:recovered', local_id: 'recovered', title: '恢复读取的指南', source_id: 'broken', source_name: '损坏指南' }], total: 1, next_offset: null, issues: [] };
  }
  if (mode === 'search-error' && !searchFailed) { searchFailed = true; throw new Error('fixture'); }
  if (mode === 'loading') await new Promise(resolve => setTimeout(resolve, 500));
  if (input.offset) { await new Promise<void>(resolve => { releaseMore = resolve; }); return { schema_version: 1, generation: 'same', items: [later], total: 3, next_offset: null, issues: [] }; }
  const items = entries.filter(item => item.kind === input.kind && (!input.source || item.source_id === input.source)
    && (!input.query || item.title.includes(input.query)));
  return { schema_version: 1, generation: 'same', items, total: items.length, next_offset: mode === 'pagination' && !input.query ? 100 : null,
    issues: mode === 'source-issue' ? sourceIssues : [] };
};
helpApi.get = async id => {
  if (mode === 'detail-error' && !detailFailed) { detailFailed = true; throw new Error('fixture'); }
  return entries.find(item => item.id === id)!;
};
helpApi.render = async (id, args) => {
  calls.push({ name: 'render', input: { id, args } });
  if (args.optionalDate === '') throw new Error('An empty optional date is invalid; omit it.');
  if (delayRender) { delayRender = false; await new Promise<void>(resolve => { releaseRender = resolve; }); }
  const item = entries.find(item => item.id === id)!;
  return { id, text: `检查 ${args.date} 的 ${args.scope}`, status: item.status, blocked_reasons: item.blocked_reasons,
    source_id: item.source_id, source_version: item.source_version, package_sha256: item.package_sha256,
    content_sha256: item.content_sha256, executed: false };
};
const session: ManagedSession = { session_id: 'help-target', project_id: 'help-project', runtime_provider: 'personal.codex', provider_session_id: 'native-target', workspace_ref: 'C:/extensions' };
agentApi.extensionWorkspace = async () => {
  extensionWorkspaceReads += 1;
  return mode === 'extension-workspace-invalid'
    ? { configured: false, valid: false, root: '', catalog_path: '', repository: '', default_branch: '', extension_count: 0, error: '未选择扩展开发工作区' }
    : { configured: true, valid: true, root: mode === 'extension-workspace-drift' && extensionWorkspaceReads > 1 ? 'C:/other-extensions' : 'C:/extensions', catalog_path: 'C:/extensions/extensions.json', repository: '', default_branch: '', extension_count: 1, error: '' };
};
agentApi.workspaceRegistry = async () => ({ projects: mode === 'no-project' ? [] : [
  { id: 'help-project', name: '示例项目', aliases: [] } as never,
  { id: 'ordinary-project', name: '普通项目', aliases: [] } as never,
], tree: [], workspaces: [
  { id: 'root', project_id: 'help-project', path: 'C:/extensions', role: 'root', source: 'fixture', confidence: 'verified', created_at: '1' },
  { id: 'ordinary-root', project_id: 'ordinary-project', path: 'C:/ordinary', role: 'root', source: 'fixture', confidence: 'verified', created_at: '1' },
], updated_at: '1' });
managedSessions.list = async () => ({ sessions: mode === 'no-session' ? [] : [session], total: 1,
  summaries: { 'help-target': { title: '目标会话', created_at: '1', updated_at: '1', custom_title: null, pinned: false, archived: false } } });
managedSessions.get = async () => ({ session, turn_state: { active_turn: mode === 'busy' ? { turn_id: 'running' } : null }, pending_input: [] } as never);
managedSessions.send = async () => { calls.push({ name: 'SEND_FORBIDDEN' }); throw new Error('Help must never send'); };
if (mode === 'draft') localStorage.setItem('workspace-conversation-ui.v1:help-project', JSON.stringify({ version: 1, drafts: { 'help-target': '保留原草稿' }, reading: {} }));
function Fixture() {
  const [source, setSource] = useState(mode === 'source-empty' ? 'unknown' : '');
  const [opened, setOpened] = useState('');
  return <main style={{ display: 'flex', height: '100vh', padding: 16, boxSizing: 'border-box', minWidth: 0 }}>
    {opened ? <div role="status">已打开目标：{opened}</div> : <HelpCenterPage source={source} onClearSource={() => setSource('')}
      onOpenConversation={project => setOpened(project)} />}
  </main>;
}
createRoot(document.getElementById('root')!).render(<Fixture />);
