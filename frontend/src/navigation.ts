import { BriefcaseBusiness, CalendarClock, FolderTree, Hammer, Library, ListTodo, MessageCircle, MessagesSquare, Store, Workflow, type LucideIcon } from 'lucide-react';
import type { NavigationTarget, PageKey } from './types';

/**
 * Agent UI 的导航唯一事实源。
 *
 * 侧栏和顶部“查看”菜单消费同一份模型，避免每个壳组件各自维护一套页面
 * 清单；pageLabel 提供不在菜单里的页面标题（例如设置窗口里的诊断页）。
 * badgeKey 只表达领域状态的来源，不在这里读取状态。
 */
export type NavigationBadgeKey = 'inbox';

export type NavigationVisibilityContext = {
  dashboardEnabled: boolean;
};

export type NavigationItem = {
  key: PageKey;
  label: string;
  icon: LucideIcon;
  target?: NavigationTarget;
  badgeKey?: NavigationBadgeKey;
  visibleIf?: (context: NavigationVisibilityContext) => boolean;
};

export type NavigationSection = {
  id: string;
  /** 侧栏和“查看”菜单中的可选分组标题；直接入口可以不显示标题。 */
  label?: string;
  items: NavigationItem[];
};

export const navigationSections: NavigationSection[] = [
  {
    id: 'work', label: '工作',
    items: [
      { key: 'work', icon: BriefcaseBusiness, label: '最近工作', target: { page: 'work', workView: 'recent' } },
      { key: 'builtin-ai', icon: MessageCircle, label: '对话' },
      { key: 'tasks', icon: ListTodo, label: '协作任务', target: { page: 'tasks', taskView: 'missions' } },
      { key: 'results', icon: Library, label: '交付物' },
      { key: 'personal-chat', icon: MessagesSquare, label: '微信' },
    ],
  },
  {
    id: 'projects',
    label: '项目',
    items: [{ key: 'workspaces', icon: FolderTree, label: '项目' }],
  },
  {
    id: 'automation',
    label: '自动化',
    items: [
      { key: 'workflows', icon: Workflow, label: '工作流' },
      { key: 'schedules', icon: CalendarClock, label: '定时计划' },
    ],
  },
  {
    id: 'capability',
    label: '扩展',
    items: [
      { key: 'installed', icon: Library, label: '能力库' },
      { key: 'extensions', icon: Store, label: '市场' },
      { key: 'development', icon: Hammer, label: '开发工作区' },
    ],
  },
];

export const navigationItems = navigationSections.flatMap(section => section.items);

export const primaryNavigationItems: Array<NavigationItem & { pages: PageKey[] }> = [
  { key: 'work', label: '工作', icon: BriefcaseBusiness, pages: ['work', 'builtin-ai', 'tasks', 'results', 'personal-chat'] },
  { key: 'workspaces', label: '项目', icon: FolderTree, pages: ['workspaces'] },
  { key: 'workflows', label: '自动化', icon: Workflow, pages: ['workflows', 'schedules'] },
  { key: 'installed', label: '扩展', icon: Library, pages: ['extensions', 'installed', 'development'] },
];

export function visibleNavigationSections(context: NavigationVisibilityContext) {
  return navigationSections
    .map(section => ({ ...section, items: section.items.filter(item => !item.visibleIf || item.visibleIf(context)) }))
    .filter(section => section.items.length > 0);
}

export function navigationSectionForPage(page: PageKey) {
  return navigationSections.find(section => section.items.some(item => item.key === page));
}

export function pageLabel(page: PageKey) {
  return navigationItems.find(item => item.key === page)?.label
    || ({
      'builtin-ai': 'AI 对话',
      work: '工作',
      tasks: '协作任务',
      inbox: '待处理',
      approvals: '审批',
      dashboard: '运行状态',
      ai: 'AI 连接',
      settings: '设置',
      logs: '日志与诊断',
      schedules: '定时计划',
      workflows: '工作流',
      extensions: '市场',
      development: '开发工作区',
      help: '帮助',
    } as Partial<Record<PageKey, string>>)[page]
    || page;
}
