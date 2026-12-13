import { Bell, Cable, Database, Layers3, Terminal, KeyRound, MessagesSquare, Monitor, PlugZap, Power, ShieldAlert, Stethoscope, Wrench, type LucideIcon } from 'lucide-react';
import { AI_CONNECTIONS_TAB_LABELS } from './pages/aiConnectionsTabs';
import { isSettingsSection, settingsSectionTabs } from './settingsRoutes';
import type { SettingsRailKey, SettingsSection, SettingsWindowPanel } from './settingsRoutes';
import type { SettingsSearchResult } from './settingsCatalog';
export * from './settingsRoutes';
export { SETTINGS_CATALOG, settingsFieldMatches } from './settingsCatalog';
export type { SettingsSearchResult } from './settingsCatalog';

export type SettingsRailItem = {
  key: SettingsRailKey; label: string; description: string; keywords: string[]; icon: LucideIcon; panel: SettingsWindowPanel;
};

/** Navigation, field search and legacy routes share stable identities. */
export const SETTINGS_RAIL_GROUPS: Array<{ label: string; items: SettingsRailItem[] }> = [
  { label: '应用偏好', items: [
    { key: 'appearance', label: '外观', description: '', keywords: ['主题', '风格', '石墨', '纸感', '密度', '字号', '深色', '浅色'], icon: Monitor, panel: 'settings' },
    { key: 'general', label: '启动与更新', description: '', keywords: ['通用', '开机自启', '开机启动', '软件更新', '版本'], icon: Power, panel: 'settings' },
    { key: 'notifications', label: '通知', description: '选择提醒方式和需要接收的事件。', keywords: ['提醒', '审批提醒', '运行失败', '定时结果', '订阅', '推送', '事件通知'], icon: Bell, panel: 'settings' },
  ] },
  { label: '账号与接入', items: [
    { key: 'accounts', label: '账号与凭据', description: '管理本机需要的账号和凭据。', keywords: ['himind', '工作台', '内网', 'svn', 'git', 'github', '凭据', '登录', '授权'], icon: KeyRound, panel: 'settings' },
    { key: 'channels', label: '消息通道', description: '管理接收消息和发送通知的连接。', keywords: ['微信', '个人消息', 'Webhook', '通知通道', '钉钉机器人', '飞书机器人', '通知地址'], icon: MessagesSquare, panel: 'settings' },
    { key: 'connectors', label: '工作流连接器', description: '', keywords: ['连接器', '连接器凭据', '本机连接器'], icon: PlugZap, panel: 'settings' },
  ] },
  { label: '模型与工具', items: [
    { key: 'executors', label: AI_CONNECTIONS_TAB_LABELS.acp, description: '', keywords: ['Codex', 'Claude Code', 'OpenCode', 'DeepSeek Harness', 'WorkBuddy', 'ACP', '登录', '安装'], icon: Terminal, panel: 'ai' },
    { key: 'model-services', label: AI_CONNECTIONS_TAB_LABELS.services, description: '', keywords: ['AI 服务', 'AI服务', '大模型', 'LLM', '模型供应商', '模型服务商', '服务商', '模型管理', '模型目录', '模型接入', '模型中转', 'API Key', 'API密钥', '中转站', '网关', '能力路由'], icon: Layers3, panel: 'ai' },
    { key: 'tool-integrations', label: AI_CONNECTIONS_TAB_LABELS.mcp, description: '', keywords: ['MCP', '客户端接入', 'Codex 工具'], icon: Cable, panel: 'ai' },
  ] },
  { label: '执行与权限', items: [
    { key: 'automation', label: '远程任务', description: '作用于当前账号发给这台电脑的工作台任务。', keywords: ['接受远程任务', '远程接收', '工作台任务', '访问范围', '执行工具'], icon: Monitor, panel: 'settings' },
    { key: 'approval', label: '操作审批', description: '管理经过 HiMind 的受控操作确认。', keywords: ['权限与审批', '审批策略', '确认', '超时', '完全放行'], icon: ShieldAlert, panel: 'settings' },
    { key: 'tooling', label: '本机工具', description: '', keywords: ['路径', 'unity', 'unreal', '引擎', '编辑器', '技能', '远程控制', '目录', '写入', '安装'], icon: Wrench, panel: 'settings' },
  ] },
  { label: '数据与维护', items: [
    { key: 'data', label: '数据与备份', description: '', keywords: ['存储', '数据目录', '迁移', '清理', '备份', '恢复'], icon: Database, panel: 'settings' },
    { key: 'diagnostics', label: '运行诊断', description: '', keywords: ['日志', '诊断', '导出', '排查', '运行状态', '本机服务'], icon: Stethoscope, panel: 'settings' },
  ] },
];

const RAIL_ITEMS = SETTINGS_RAIL_GROUPS.flatMap(group => group.items);
export function isSettingsRailKey(value: string): value is SettingsRailKey { return RAIL_ITEMS.some(item => item.key === value); }
export function settingsSectionMeta(section: SettingsSection): SettingsRailItem {
  return RAIL_ITEMS.find(item => item.key === (section === 'services' ? 'connectors' : section)) || RAIL_ITEMS[0];
}
export function settingsRailItemMatches(item: SettingsRailItem, query: string) { return settingsRailItemMatch(item, query).matched; }
export function settingsRailItemMatch(item: SettingsRailItem, query: string): { matched: boolean; alias: string | null } {
  const needle = query.trim().toLocaleLowerCase();
  if (!needle || item.label.toLocaleLowerCase().includes(needle)) return { matched: true, alias: null };
  const alias = item.keywords.find(text => text.toLocaleLowerCase().includes(needle)) ?? null;
  return { matched: alias !== null, alias };
}
export function settingsSearchPath(field: SettingsSearchResult) {
  const item = RAIL_ITEMS.find(item => item.key === field.key);
  const tab = field.aiTab ? AI_CONNECTIONS_TAB_LABELS[field.aiTab]
    : field.tab && isSettingsSection(field.key) ? settingsSectionTabs(field.key).find(tab => tab.key === field.tab)?.label : '';
  return [item?.label, tab].filter(Boolean).filter((value, index, all) => all.indexOf(value) === index).join(' / ');
}
export function splitSettingsRailLabel(label: string, query: string): Array<{ text: string; hit: boolean }> {
  const needle = query.trim().toLocaleLowerCase();
  const index = needle ? label.toLocaleLowerCase().indexOf(needle) : -1;
  if (index < 0) return [{ text: label, hit: false }];
  return [
    ...(index > 0 ? [{ text: label.slice(0, index), hit: false }] : []),
    { text: label.slice(index, index + needle.length), hit: true },
    ...(index + needle.length < label.length ? [{ text: label.slice(index + needle.length), hit: false }] : []),
  ];
}
