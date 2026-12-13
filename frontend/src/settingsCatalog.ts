import type { SettingsRailKey, SettingsTab } from './settingsRoutes';
import type { AiConnectionsTab } from './pages/aiConnectionsTabs';

export type SettingsSearchResult = {
  id: string; label: string; key: SettingsRailKey; terms: string[]; tab?: SettingsTab; aiTab?: AiConnectionsTab;
  scope?: 'device' | 'account-device' | 'source'; effect?: 'immediate' | 'new-task' | 'restart';
};

export const SETTINGS_CATALOG: readonly SettingsSearchResult[] = [
  { id: 'visual-style', label: '视觉风格', key: 'appearance', terms: ['主题风格', 'HiMind', 'Graphite', '石墨', 'Paper', '纸感'], scope: 'device', effect: 'immediate' },
  { id: 'theme', label: '明暗模式', key: 'appearance', terms: ['界面主题', '颜色', '深色', '浅色', '跟随系统'], effect: 'immediate' },
  { id: 'density', label: '信息密度', key: 'appearance', terms: ['紧凑', '舒适', '间距', '列表密度'], effect: 'immediate' },
  { id: 'conversation-font', label: '对话阅读字号', key: 'appearance', terms: ['字体大小', '阅读大小', '文字大小'], effect: 'immediate' },
  { id: 'update-check', label: '自动检查更新', key: 'general', terms: ['自动更新', '检查版本'] },
  { id: 'update-download', label: '自动下载更新', key: 'general', terms: ['自动更新', '下载更新'] },
  { id: 'auto-start', label: '开机自启', key: 'general', terms: ['开机启动', '启动设置', '自动启动'] },
  { id: 'software-update', label: '软件更新', key: 'general', terms: ['当前版本', '升级', '重启并更新'] },
  { id: 'notification-mode', label: '审批提醒', key: 'notifications', terms: ['提醒方式', '弹窗', '怎么提醒我', '托盘'] },
  { id: 'notification-subscriptions', label: '通知订阅', key: 'notifications', terms: ['运行失败通知', '定时协作结束', '结果通知', '外部通知', '推送哪些事件', '推送订阅', '事件通知', 'Webhook 通知'] },
  { id: 'credentials', label: '账号与凭据', key: 'accounts', terms: ['内网', 'SVN', '密码', '账号', '登录'] },
  { id: 'workbench-account', label: '工作台账号', key: 'accounts', terms: ['连接工作台', '授权工作台', 'HiMind账号'] },
  { id: 'github-account', label: 'GitHub 发布账号', key: 'accounts', terms: ['GitHub', '发布账号', '个人令牌', 'GitHub App'] },
  { id: 'model-services', label: '模型服务', key: 'model-services', aiTab: 'services', terms: ['模型', '大模型', 'LLM', 'AI 服务', 'AI服务', '供应商', '服务商', '模型供应商', '模型服务商', '模型管理', '模型目录', '模型接入', 'API Key', 'API密钥', 'API 密钥', '服务地址', 'Base URL', '中转站', '中转服务', '模型中转'] },
  { id: 'model-runtime', label: '本机执行器', key: 'executors', aiTab: 'acp', terms: ['运行环境', '执行器', 'ACP', 'OpenCode', 'DeepSeek Harness', 'WorkBuddy', 'Codex', 'Claude Code'] },
  { id: 'model-tools', label: '工具接入', key: 'tool-integrations', aiTab: 'mcp', terms: ['MCP', '连接Codex', '客户端接入'] },
  { id: 'model-gateway', label: '模型网关', key: 'model-services', aiTab: 'gateway', terms: ['网关', '聚合', '端口'] },
  { id: 'model-routes', label: '能力路由', key: 'model-services', aiTab: 'routes', terms: ['路由', '模型回退', '能力选择'] },
  { id: 'personal-im', label: '个人微信', key: 'channels', tab: 'personal-im', terms: ['微信', '个人消息', '扫码', '配对', '验证发送者'] },
  { id: 'outbound-channels', label: '外部通知连接', key: 'channels', tab: 'outbound', terms: ['Webhook', 'Webhook 地址', '通知通道', '通知连接', '钉钉', '钉钉机器人', '飞书', '飞书机器人', '企业微信', 'Slack', 'Discord', '通知地址'] },
  { id: 'workflow-connectors', label: '工作流连接器', key: 'connectors', terms: ['连接器', '连接器凭据', '撤销连接器'] },
  { id: 'remote-accept', label: '接受远程任务', key: 'automation', terms: ['远程接收', '工作台任务'], scope: 'account-device', effect: 'new-task' },
  { id: 'remote-access', label: '远程任务访问范围', key: 'automation', terms: ['目录限制', '全部文件', '仅限项目目录'], effect: 'new-task' },
  { id: 'remote-provider', label: '执行工具', key: 'automation', terms: ['默认执行工具', '远程任务执行器', '自动选择'], effect: 'new-task' },
  { id: 'approval-profile', label: '操作审批策略', key: 'approval', terms: ['什么时候需要我确认', '完全放行', '标准模式', '确认程度', '自动通过', '自动批准', '免审批', '授权时长', '永久授权'], scope: 'account-device' },
  { id: 'approval-effective', label: '当前实际行为', key: 'approval', terms: ['生效规则', '实际权限', '可信工作区', '范围授权'] },
  { id: 'approval-timeout', label: '等待确认时间', key: 'approval', terms: ['超时', '自动拒绝', '审批等待时间'] },
  { id: 'unity-editor', label: 'Unity 编辑器路径', key: 'tooling', tab: 'tools', terms: ['Unity', 'Unity.exe', 'Unity.exe 路径', '引擎与编辑器'] },
  { id: 'unreal-editor', label: 'Unreal 编辑器路径', key: 'tooling', tab: 'tools', terms: ['Unreal', 'UnrealEditor.exe 路径', '虚幻引擎'] },
  { id: 'remote-clients', label: '远程控制客户端', key: 'tooling', tab: 'remote-clients', terms: ['远程控制', '远程工具路径', 'ToDesk', '向日葵'] },
  { id: 'skill-sync', label: '技能写入方式', key: 'tooling', tab: 'skills', terms: ['技能', '复制文件', '链接文件', '技能目录', '安装方式'] },
  { id: 'backup-export', label: '导出备份包', key: 'data', tab: 'backup', terms: ['备份', '导出配置'] },
  { id: 'backup-passphrase', label: '备份包口令', key: 'data', tab: 'backup', terms: ['口令', '备份密码'] },
  { id: 'backup-device', label: '包含设备身份', key: 'data', tab: 'backup', terms: ['本机重装', '换机恢复'] },
  { id: 'backup-inspect', label: '查看备份包', key: 'data', tab: 'backup', terms: ['备份包内容', '检查备份'] },
  { id: 'backup-restore', label: '从备份包恢复', key: 'data', tab: 'backup', terms: ['恢复配置', '恢复账号'] },
  { id: 'data-storage', label: '数据与存储', key: 'data', tab: 'storage', terms: ['存储占用', '数据目录', '数据位置', '迁移', '清理历史内容'] },
  { id: 'runtime-status', label: '运行状态', key: 'diagnostics', tab: 'status', terms: ['本机服务', '连接状态', '运行诊断'] },
  { id: 'runtime-environment', label: '运行环境', key: 'diagnostics', tab: 'environment', terms: ['外部工具环境', '环境存储', '环境依赖', '工具缺失', '环境根目录'] },
  { id: 'runtime-logs', label: '运行日志', key: 'diagnostics', tab: 'logs', terms: ['记录', '日志', '诊断导出'] },
];

export function settingsFieldMatches(query: string): SettingsSearchResult[] {
  const needle = query.trim().toLocaleLowerCase();
  if (!needle) return [];
  const tokens = needle.split(/\s+/);
  const score = (field: SettingsSearchResult) => field.label.toLocaleLowerCase() === needle ? 0 : field.terms.some(term => term.toLocaleLowerCase() === needle) ? 1 : 2;
  return SETTINGS_CATALOG.filter(field => tokens.every(token => [field.label, ...field.terms].some(value => value.toLocaleLowerCase().includes(token))))
    .sort((left, right) => score(left) - score(right));
}
