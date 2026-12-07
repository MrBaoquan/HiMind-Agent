import type { WorkspaceRegistrySnapshot } from '../services/agentApi';
import type { InstalledKind, NavigationTarget } from '../types';
import type { WorkItem } from '../work/model';
import type { ResultItem } from '../work/results';
import { settingsFieldMatches } from '../settingsCatalog.ts';
import { workflowLibraryContext } from '../work/viewContext.ts';
import { workTimestamp } from '../work/timestamp.ts';

export const searchCategories = { work: '工作', projects: '项目', results: '交付物', capabilities: '能力', settings: '设置', commands: '快捷入口' } as const;
export type SearchCategory = keyof typeof searchCategories;
export type SearchCapability = { id: string; sourceIdentity?: string; kind: InstalledKind; kindLabel?: string; target?: NavigationTarget; name: string; description?: string; source?: string; status?: string; version?: string };
export type SearchAction = { kind: 'navigate'; target: NavigationTarget } | { kind: 'setting'; fieldId: string } | { kind: 'plugin'; pluginId: string };
export type SearchApplication = { id: string; name: string; views: { title: string; short_title: string }[] };
export type SearchEntry = { id: string; category: SearchCategory; title: string; detail: string; search: string; action: SearchAction; updatedAt?: string };
const sectionLabels: Record<string, string> = { appearance: '外观', general: '启动与更新', notifications: '通知', accounts: '账号与凭据', ai: 'AI 与执行器', channels: '消息通道', connectors: '工作流连接器', automation: '远程任务', approval: '操作审批', tooling: '本机工具', data: '数据与备份', diagnostics: '运行诊断' };
const capabilityLabels: Record<InstalledKind, string> = { plugin: '插件', skill: '技能', workflow: '工作流', expert: '专家', instruction: '项目规则', asset_pack: '素材', mcp: 'MCP 工具', policy: '组织管理' };
const commands: SearchEntry[] = [
  { id: 'command:conversation', title: '新对话', detail: '开始一份对话草稿', target: { page: 'builtin-ai', newConversation: true } },
  { id: 'command:mission', title: '新协作任务', detail: '打开任务创建表单', target: { page: 'tasks', taskView: 'create' } },
  { id: 'command:workflow', title: '运行工作流', detail: '选择可用工作流', target: { page: 'workflows', workflowContext: workflowLibraryContext() } },
  { id: 'command:inbox', title: '查看待处理', detail: '审批、提问和等待你处理的工作', target: { page: 'inbox' } },
  { id: 'command:wechat', title: '打开微信会话', detail: '在工作中接续个人通道会话', target: { page: 'personal-chat' } },
  { id: 'command:projects', title: '打开项目', detail: '项目与目录', target: { page: 'workspaces' } },
  { id: 'command:results', title: '打开交付物', detail: '输出文件、证据与正式结果', target: { page: 'results' } },
  { id: 'command:capabilities', title: '打开能力库', detail: '查看已拥有的能力', target: { page: 'installed' } },
].map(item => ({ id: item.id, category: 'commands', title: item.title, detail: item.detail, search: `${item.title} ${item.detail}`, action: { kind: 'navigate', target: { ...item.target, navigation: 'push' } as NavigationTarget } }));

export function searchCatalog(query: string, input: { work: WorkItem[]; conversationMatches?: WorkItem[]; results: ResultItem[]; registry: WorkspaceRegistrySnapshot | null; capabilities: SearchCapability[]; applications?: SearchApplication[] }): SearchEntry[] {
  const needle = query.trim().toLocaleLowerCase(), tokens = needle.split(/\s+/).filter(Boolean);
  const nativeIds = new Set(input.conversationMatches?.map(item => item.id));
  const work = new Map<string, WorkItem>();
  for (const item of [...input.work, ...input.conversationMatches || []]) if (!work.has(item.id)) work.set(item.id, item);
  const rows: SearchEntry[] = [...commands];
  for (const item of work.values()) rows.push({ id: `work:${item.id}`, category: 'work', title: item.title, detail: [item.statusLabel, input.registry?.projects.find(project => project.id === item.projectId)?.name, item.workspace].filter(Boolean).join(' · '), search: item.search, updatedAt: item.updatedAt, action: { kind: 'navigate', target: item.target } });
  for (const project of input.registry?.projects || []) {
    const paths = input.registry?.workspaces.filter(workspace => workspace.project_id === project.id).map(workspace => workspace.path) || [];
    rows.push({ id: `project:${project.id}`, category: 'projects', title: project.name, detail: paths.join(' · ') || project.id, search: [project.name, project.id, ...paths].join(' '), action: { kind: 'navigate', target: { page: 'workspaces', projectId: project.id } } });
  }
  for (const item of input.results) rows.push({ id: `result:${item.id}`, category: 'results', title: item.title, detail: `${item.stale ? '上次记录 · ' : ''}${item.stateLabel} · ${item.workspace || '未确认目录'}`, search: item.search, updatedAt: item.updatedAt, action: { kind: 'navigate', target: item.target } });
  for (const item of input.capabilities) rows.push({ id: `capability:${item.kind}:${item.sourceIdentity || item.id}`, category: 'capabilities', title: item.name, detail: [item.kindLabel || capabilityLabels[item.kind], item.source, item.status, item.version].filter(Boolean).join(' · '), search: [item.id, item.name, item.description, item.source, item.status, item.kindLabel || capabilityLabels[item.kind]].join(' '), action: { kind: 'navigate', target: item.target || { page: 'installed', kind: item.kind, assetId: item.id } } });
  for (const app of input.applications ?? []) rows.push({ id: `application:${app.id}`, category: 'commands', title: app.name, detail: '打开插件应用',
    search: [app.id, ...app.views.flatMap(view => [view.title, view.short_title])].join(' '), action: { kind: 'plugin', pluginId: app.id } });
  for (const field of settingsFieldMatches(needle)) rows.push({ id: `setting:${field.id}`, category: 'settings', title: field.label, detail: sectionLabels[field.key] || '设置', search: [field.label, ...field.terms].join(' '), action: { kind: 'setting', fieldId: field.id } });
  const score = (item: SearchEntry) => item.title.toLocaleLowerCase() === needle ? 0 : item.title.toLocaleLowerCase().startsWith(needle) ? 1 : 2;
  const categories = Object.keys(searchCategories);
  return [...new Map(rows.filter(item => !needle || item.category === 'work' && nativeIds.has(item.id.slice(5)) || tokens.every(token => `${item.title} ${item.detail} ${item.search}`.toLocaleLowerCase().includes(token))).map(item => [item.id, item])).values()]
    .sort((left, right) => score(left) - score(right) || categories.indexOf(left.category) - categories.indexOf(right.category) || workTimestamp(right.updatedAt || '') - workTimestamp(left.updatedAt || '') || left.id.localeCompare(right.id));
}

export function isGlobalSearchShortcut(event: { key: string; ctrlKey: boolean; metaKey: boolean; altKey: boolean; isComposing: boolean; defaultPrevented: boolean; repeat: boolean }, editable: boolean, modal: boolean) {
  return !editable && !modal && !event.defaultPrevented && !event.isComposing && !event.repeat && !event.altKey && (event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'k';
}
