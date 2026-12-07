import type { AiConnectionsTab } from './pages/aiConnectionsTabs';

export type SettingsWindowPanel = 'settings' | 'ai';
export type SettingsSection = 'appearance' | 'general' | 'notifications' | 'accounts' | 'channels' | 'connectors'
  | 'automation' | 'approval' | 'tooling' | 'data' | 'diagnostics' | 'services';
export type SettingsTab = 'connectors' | 'remote-clients' | 'personal-im' | 'outbound' | 'tools' | 'skills' | 'backup' | 'storage' | 'logs' | 'status' | 'environment';
export type AiSettingsRailKey = 'executors' | 'model-services' | 'tool-integrations';
export type SettingsRailKey = Exclude<SettingsSection, 'services'> | AiSettingsRailKey;

const AI_SETTINGS_DEFAULT_TABS = {
  executors: 'acp', 'model-services': 'services', 'tool-integrations': 'mcp',
} as const satisfies Record<AiSettingsRailKey, AiConnectionsTab>;

function isAiRailKey(key: string): key is AiSettingsRailKey {
  return Object.prototype.hasOwnProperty.call(AI_SETTINGS_DEFAULT_TABS, key);
}

export const SETTINGS_SECTIONS: SettingsSection[] = ['appearance', 'general', 'notifications', 'accounts', 'channels', 'connectors', 'automation', 'approval', 'tooling', 'data', 'diagnostics', 'services'];
export const SETTINGS_TABS: SettingsTab[] = ['connectors', 'remote-clients', 'personal-im', 'outbound', 'tools', 'skills', 'backup', 'storage', 'logs', 'status', 'environment'];
const SECTION_TABS: Partial<Record<SettingsSection, Array<{ key: SettingsTab; label: string }>>> = {
  channels: [{ key: 'personal-im', label: '个人微信' }, { key: 'outbound', label: '外部通知连接' }],
  tooling: [{ key: 'tools', label: '引擎与编辑器' }, { key: 'remote-clients', label: '远程控制客户端' }, { key: 'skills', label: '技能写入方式' }],
  data: [{ key: 'storage', label: '数据与存储' }, { key: 'backup', label: '备份与恢复' }],
  diagnostics: [{ key: 'status', label: '运行状态' }, { key: 'environment', label: '运行环境' }, { key: 'logs', label: '运行日志' }],
  // Directly embedded older consumers remain readable while native links are canonicalized below.
  services: [{ key: 'connectors', label: '工作流连接器' }, { key: 'remote-clients', label: '远程控制' }, { key: 'personal-im', label: '个人消息' }],
};
const LEGACY_SECTIONS: Record<string, { section: SettingsSection; tab?: SettingsTab }> = {
  remote: { section: 'automation' }, 'remote-tools': { section: 'tooling', tab: 'remote-clients' },
  tools: { section: 'tooling', tab: 'tools' }, skills: { section: 'tooling', tab: 'skills' },
  environment: { section: 'diagnostics', tab: 'environment' },
  backup: { section: 'data', tab: 'backup' }, logs: { section: 'diagnostics', tab: 'logs' },
};
export function isSettingsSection(value: string): value is SettingsSection { return SETTINGS_SECTIONS.includes(value as SettingsSection); }
export function isSettingsTab(value: string): value is SettingsTab { return SETTINGS_TABS.includes(value as SettingsTab); }
export function settingsSectionTabs(section: SettingsSection) { return SECTION_TABS[section] || []; }
export function settingsSectionTabFor(section: SettingsSection, requested?: SettingsTab | string | null): SettingsTab | null {
  const tabs = settingsSectionTabs(section);
  return tabs.length ? tabs.find(tab => tab.key === requested)?.key ?? tabs[0].key : null;
}
export function settingsRailNavigation(key: SettingsRailKey): { panel: SettingsWindowPanel; section: SettingsSection | null; tab: SettingsTab | null; aiTab?: AiConnectionsTab } {
  if (isAiRailKey(key)) return { panel: 'ai', section: null, tab: null, aiTab: AI_SETTINGS_DEFAULT_TABS[key] };
  return { panel: 'settings', section: key, tab: settingsSectionTabFor(key) };
}
export function settingsRailKey(panel: SettingsWindowPanel, section: SettingsSection, aiTab: AiConnectionsTab = 'mcp'): SettingsRailKey {
  if (panel === 'ai') return aiTab === 'acp' ? 'executors' : aiTab === 'mcp' ? 'tool-integrations' : 'model-services';
  return section === 'services' ? 'connectors' : section;
}
export function settingsRoute(raw: { panel?: string | null; section?: string | null; tab?: string | null; aiTab?: string | null }): {
  panel: SettingsWindowPanel; section: SettingsSection; tab: SettingsTab | null; aiTab: AiConnectionsTab; railKey: SettingsRailKey;
} {
  const sectionRaw = (raw.section || '').trim(), tabRaw = (raw.tab || '').trim();
  const legacy = LEGACY_SECTIONS[sectionRaw];
  const aiSection = isAiRailKey(sectionRaw) ? AI_SETTINGS_DEFAULT_TABS[sectionRaw] : undefined;
  const panel: SettingsWindowPanel = raw.panel === 'ai' || sectionRaw === 'ai' || aiSection ? 'ai' : 'settings';
  const requestedAiTab = raw.aiTab || aiSection;
  const aiTab: AiConnectionsTab = requestedAiTab === 'services' || requestedAiTab === 'gateway' || requestedAiTab === 'routes' || requestedAiTab === 'acp' ? requestedAiTab : 'mcp';
  let section: SettingsSection = isSettingsSection(sectionRaw) ? sectionRaw : legacy?.section || 'general';
  let requested: SettingsTab | string | undefined = tabRaw || legacy?.tab;
  if (sectionRaw === 'services') {
    section = tabRaw === 'remote-clients' ? 'tooling' : tabRaw === 'personal-im' ? 'channels' : 'connectors';
  } else if (sectionRaw === 'diagnostics' && (tabRaw === 'backup' || tabRaw === 'storage')) section = 'data';
  if (raw.panel === 'logs') { section = 'diagnostics'; requested = 'logs'; }
  const tab = settingsSectionTabFor(section, requested);
  return { panel, section, tab, aiTab, railKey: settingsRailKey(panel, section, aiTab) };
}
