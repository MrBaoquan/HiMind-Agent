import { useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type ReactNode, type SyntheticEvent, type KeyboardEvent, type MouseEvent } from 'react';
import { ArrowLeft, ChevronDown, ChevronRight, Folder, FolderOpen, FolderTree, MoreHorizontal, Plus, SquarePen, Settings, Search, X, Pencil, Trash2, Check } from 'lucide-react';
import { ContextMenuSurface } from '../components/ContextMenuSurface';
import { ActionMenuItem } from '../components/ActionMenu';
import type { WorkspaceRegistryProject } from '../services/agentApi';
import type { ManagedCatalog, ManagedSession } from '../services/managedSessions';
import { projectDisplayName } from './workspaceProjectModel';
import { ModalSurface } from '../components/ModalSurface';
import { useConfirm } from '../components/ConfirmDialog';
import { useNavigationPreference } from '../components/useNavigationPreference';
import { PROJECT_SECTIONS_KEY, normalizeProjectSections, removeProjectSection, sectionName } from '../navigationPreferences';
import { BusyIndicator } from '../components/BusyIndicator';

import { ConversationGitWorkspaceButton } from './ConversationGitWorkspaces';
import { useConversationDirectory } from './useConversationDirectory';
import type { ConversationWorkSnapshot } from '../work/conversationActions';

export type ConversationSelection = {
  session: ManagedSession;
  summary?: ManagedCatalog['summaries'][string];
  details?: boolean;
  fromProject?: boolean;
  messageSequence?: number;
  action?: { requestId: string; turnId: string };
  fromAttention?: boolean;
};

export type ConversationProjectNavigation = {
  projects: WorkspaceRegistryProject[];
  collapsed: ReadonlySet<string>;
  folderBusy: boolean;
  registryRevision?: string;
  conversationStates?: ConversationWorkSnapshot | null;
  onToggle: (id: string) => void;
  onOpenFolder: () => void;
  onNewChat: (id: string) => void;
  onManage?: (id: string) => void;
  onOpenProject?: (id: string) => void;
  onSelect: (id: string, selection: ConversationSelection) => void;
};

function ProjectChats({ id, revision, enabled, render }: {
  id: string; revision: number; enabled: boolean;
  render: (catalog: ManagedCatalog) => ReactNode;
}) {
  const { catalog, loading, failed, retry, more } = useConversationDirectory({ enabled, revision, projectId: id, limit: 24 });
  const next = catalog?.next_cursor;
  const readingMore = enabled && (loading || Boolean(next && !failed));
  useEffect(() => {
    if (enabled && next && !loading && !failed) more();
  }, [enabled, next, loading, failed, more]);
  return <div className="conversation-project-chats" aria-busy={readingMore}>
    {catalog ? render(catalog) : null}
    {failed ? <button type="button" className="conversation-project-more" disabled={loading} onClick={retry}>重试读取会话</button>
      : readingMore ? <p role="status"><BusyIndicator size={12} />{catalog ? '正在读取其余会话…' : '正在读取会话…'}</p>
      : catalog && !catalog.sessions.length && !next ? <p>暂无会话</p> : null}
  </div>;
}

export function ConversationProjectList({ navigation, currentProject, revision, enabled, disabled, section, render }: {
  navigation: ConversationProjectNavigation; currentProject: string; revision: number; enabled: boolean; disabled: boolean;
  section: { open: boolean; onToggle: (event: SyntheticEvent<HTMLDetailsElement>) => void };
  render: (catalog: ManagedCatalog) => ReactNode;
}) {
  const { projects, collapsed, folderBusy, onToggle, onOpenFolder, onNewChat, onManage, onOpenProject } = navigation;
  const preferences = useNavigationPreference(PROJECT_SECTIONS_KEY, normalizeProjectSections);
  const { sections, assignments } = preferences.value;
  const [directory, setDirectory] = useState(false);
  const [search, setSearch] = useState('');
  const [sectionFilter, setSectionFilter] = useState<string | null>(null);
  const [directoryPage, setDirectoryPage] = useState(0);
  const [form, setForm] = useState<{ id?: string; project?: string; name: string } | null>(null);
  const [formError, setFormError] = useState('');
  const [rowMenu, setRowMenu] = useState<{ kind: 'project' | 'section' | 'default'; id: string; name: string; x: number; y: number; trigger: HTMLElement } | null>(null);
  const [sectionMenu, setSectionMenu] = useState(false);
  useEffect(() => { if (!enabled) setRowMenu(null); }, [enabled]);
  function openMenu(event: MouseEvent<HTMLElement> | KeyboardEvent<HTMLElement>, kind: 'project' | 'section' | 'default', key: string, name: string) {
    if ('key' in event && event.key !== 'ContextMenu' && !(event.shiftKey && event.key === 'F10')) return;
    event.preventDefault(); event.stopPropagation(); const bounds = event.currentTarget.getBoundingClientRect();
    const trigger = event.target instanceof Element ? event.target.closest<HTMLElement>('button,summary') || event.currentTarget : event.currentTarget;
    const pointer = event.type === 'contextmenu' && 'clientX' in event;
    setSectionMenu(false);
    setRowMenu({ kind, id: key, name, trigger, x: pointer ? event.clientX : bounds.left, y: pointer ? event.clientY : bounds.bottom });
  }
  const id = useId();
  const confirm = useConfirm();
  const projectById = useMemo(() => new Map(projects.map(project => [project.id, project])), [projects]);
  const preferred = useMemo(() => [
    ...projects.filter(project => project.id === currentProject), ...projects.filter(project => project.id !== currentProject),
  ], [projects, currentProject]);
  const root = useRef<HTMLDivElement>(null);
  const projectEnd = useRef<HTMLDivElement>(null);
  const [capacity, setCapacity] = useState(6);
  const [extraProjects, setExtraProjects] = useState(0);
  useLayoutEffect(() => {
    const node = root.current, scroll = node?.closest<HTMLElement>('.conversation-history-rows');
    if (!node || !scroll) return;
    const measure = () => {
      if (!node.getClientRects().length || !scroll.clientHeight) return;
      const rowHeight = node.querySelector('.conversation-project-toggle')?.getBoundingClientRect().height || 32;
      const top = node.getBoundingClientRect().top - scroll.getBoundingClientRect().top + scroll.scrollTop;
      const headers = [...node.querySelectorAll(':scope > details > summary')].reduce((sum, header) => sum + header.getBoundingClientRect().height, 0);
      const stableProjects = new Set(preferred.slice(0, 6).map(project => project.id));
      const expanded = [...node.querySelectorAll<HTMLElement>('.conversation-project-group')]
        .filter(group => stableProjects.has(group.dataset.projectId || ''))
        .reduce((sum, group) => sum + (group.querySelector('.conversation-project-children')?.getBoundingClientRect().height || 0), 0);
      // Size the flat project list against the viewport. Expanded conversations
      // scroll normally instead of repeatedly mounting/unmounting project rows.
      setCapacity(Math.max(6, Math.min(24, Math.floor((scroll.clientHeight - top - headers - expanded - 16) / rowHeight))));
    };
    const observer = new ResizeObserver(measure); observer.observe(scroll); observer.observe(node);
    for (const sibling of scroll.children) observer.observe(sibling);
    measure(); return () => observer.disconnect();
  }, [projects.length, currentProject, enabled, sections.length]);
  const daily = preferred.slice(0, capacity + extraProjects);
  const openSections = new Set(sections.filter(group => !group.collapsed).map(group => group.id));
  const hasMore = preferred.slice(daily.length).some(project => {
    const group = assignments[project.id];
    return group ? openSections.has(group) : section.open;
  });
  useEffect(() => {
    const end = projectEnd.current;
    const scroll = root.current?.closest<HTMLElement>('.conversation-history-rows');
    if (!enabled || !hasMore || !end || !scroll) return;
    const observer = new IntersectionObserver(([entry]) => {
      if (!entry.isIntersecting) return;
      observer.disconnect();
      setExtraProjects(count => count + 12);
    }, { root: scroll, rootMargin: '0px 0px 80px' });
    observer.observe(end);
    return () => observer.disconnect();
  }, [enabled, hasMore, daily.length]);
  const matches = directory ? projects.filter(project => {
    if (sectionFilter !== null && (assignments[project.id] || '') !== sectionFilter) return false;
    const parent = projectById.get(project.parent_id || '');
    return [projectDisplayName(project), parent && projectDisplayName(parent), ...(project.aliases ?? [])].filter(Boolean).join(' ').toLocaleLowerCase().includes(search.trim().toLocaleLowerCase());
  }) : [];
  const pageSize = 24;
  const lastPage = Math.max(0, Math.ceil(matches.length / pageSize) - 1);
  const currentPage = Math.min(directoryPage, lastPage);
  function openDirectory(group: string | null = null) { setSectionFilter(group); setSearch(''); setDirectoryPage(0); setDirectory(true); }
  function openForm(value: { id?: string; project?: string; name: string }) { setFormError(''); setForm(value); }
  function assign(project: string, group: string) {
    preferences.update(current => ({ ...current, assignments: Object.fromEntries([...Object.entries(current.assignments).filter(([key]) => key !== project), ...(group ? [[project, group]] : [])]) }));
  }
  function saveSection() {
    if (!form) return;
    const name = sectionName(form.name);
    if (!name) { setFormError('请填写分区名称。'); return; }
    if (sections.some(group => group.id !== form.id && group.name === name)) { setFormError('已有同名分区。'); return; }
    const sectionId = form.id || crypto.randomUUID();
    preferences.update(current => ({ sections: form.id ? current.sections.map(group => group.id === form.id ? { ...group, name } : group) : [...current.sections, { id: sectionId, name, collapsed: false }],
      assignments: form.project ? { ...current.assignments, [form.project]: sectionId } : current.assignments }));
    setForm(null);
  }
  async function deleteSection(sectionId: string, name: string) {
    if (await confirm({ title: '移除分区“' + name + '”？', description: '其中的项目回到默认项目组，项目与会话都会保留。', confirmText: '移除分区', danger: false })) preferences.update(current => removeProjectSection(current, sectionId));
  }
  function projectActions(project: WorkspaceRegistryProject, close: () => void) {
    const name = projectDisplayName(project);
    if (sectionMenu) return <>
      <button type="button" role="menuitem" className="context-menu-back" aria-label="返回项目操作" onClick={() => setSectionMenu(false)}><ArrowLeft size={14} /><span>分区</span></button>
      <hr role="separator" />
      <div className="context-menu-caption" title={name}>{name}</div>
      <button type="button" role="menuitemradio" aria-checked={!assignments[project.id]} onClick={() => { assign(project.id, ''); close(); }}><Folder size={14} /><span>项目（未分区）</span>{!assignments[project.id] ? <Check size={14} /> : null}</button>
      {sections.map(group => <button type="button" role="menuitemradio" key={group.id} aria-checked={assignments[project.id] === group.id} onClick={() => { assign(project.id, group.id); close(); }}><Folder size={14} /><span title={group.name}>{group.name}</span>{assignments[project.id] === group.id ? <Check size={14} /> : null}</button>)}
      <hr role="separator" />
      {assignments[project.id] ? <ActionMenuItem icon={<X size={14} />} label="从分区移除" onClick={() => { assign(project.id, ''); close(); }} /> : null}
      <ActionMenuItem icon={<Plus size={14} />} label="新建分区" disabled={sections.length >= 32} onClick={() => { close(); openForm({ name: '', project: project.id }); }} />
    </>;
    return <>
      <ActionMenuItem icon={<SquarePen size={14} />} label="新建对话" disabled={disabled} onClick={() => { close(); onNewChat(project.id); }} />
      <ActionMenuItem icon={<FolderTree size={14} />} label="分区" badge={<ChevronRight size={14} />} onClick={() => setSectionMenu(true)} />
      {onManage ? <><hr role="separator" /><ActionMenuItem icon={<Settings size={15} />} label="管理项目" onClick={() => { close(); onManage(project.id); }} /></> : null}
    </>;
  }
  function sectionActions(group: { id: string; name: string }, close: () => void) {
    return <><ActionMenuItem icon={<Search size={14} />} label="搜索分区项目" onClick={() => { close(); openDirectory(group.id); }} />
      <ActionMenuItem icon={<Plus size={14} />} label="新建分区" disabled={sections.length >= 32} onClick={() => { close(); openForm({ name: '' }); }} />
      <ActionMenuItem icon={<Pencil size={14} />} label="重命名分区" onClick={() => { close(); openForm({ id: group.id, name: group.name }); }} />
      <ActionMenuItem icon={<Trash2 size={14} />} label="移除分区" danger onClick={() => { close(); void deleteSection(group.id, group.name); }} /></>;
  }
  function defaultActions(close: () => void) {
    return <><ActionMenuItem icon={<FolderOpen size={14} />} label="打开项目文件夹" disabled={disabled || folderBusy} onClick={() => { close(); onOpenFolder(); }} />
      <ActionMenuItem icon={<Search size={14} />} label="搜索项目" onClick={() => { close(); openDirectory(); }} />
      <ActionMenuItem icon={<Plus size={14} />} label="新建分区" disabled={sections.length >= 32} onClick={() => { close(); openForm({ name: '' }); }} /></>;
  }
  function projectRow(project: WorkspaceRegistryProject, groupOpen = true) {
    const open = !collapsed.has(project.id), name = projectDisplayName(project);
    const parent = projectById.get(project.parent_id || '');
    const Icon = open ? FolderOpen : Folder, Chevron = open ? ChevronDown : ChevronRight;
    return <div key={project.id} className="conversation-project-group" data-project-id={project.id}>
      <div className="conversation-project-row" data-current={currentProject === project.id}
        onContextMenu={event => openMenu(event, 'project', project.id, name)} onKeyDown={event => openMenu(event, 'project', project.id, name)}>
        <button type="button" className="conversation-project-toggle" aria-expanded={open} aria-current={currentProject === project.id ? 'location' : undefined}
          aria-label={name} title={(parent ? name + ' · 父项目：' + projectDisplayName(parent) : name) + ' · 右键管理项目'} onClick={() => onToggle(project.id)}>
          <Icon size={15} aria-hidden="true" /><span>{name}{parent ? <small className="conversation-project-parent">{projectDisplayName(parent)}</small> : null}</span><Chevron size={12} aria-hidden="true" /></button>
        <ConversationGitWorkspaceButton project={project.id} revision={navigation.registryRevision} label={name}
          active={enabled && groupOpen} snapshot={navigation.conversationStates} onSelect={selection => navigation.onSelect(project.id, selection)} />
        <div className="conversation-project-actions"><button type="button" className="btn btn-icon" aria-label={'项目操作 · ' + name}
          aria-haspopup="menu" aria-expanded={rowMenu?.kind === 'project' && rowMenu.id === project.id}
          onClick={event => openMenu(event, 'project', project.id, name)}><MoreHorizontal size={14} /></button></div>
      </div>
      <div className="conversation-project-children" hidden={!open}>
        <ProjectChats id={project.id} revision={revision} enabled={enabled && open && groupOpen} render={render} />
      </div>
    </div>;
  }
  return <div className="conversation-projects" ref={root} data-project-capacity={capacity}>
    {rowMenu ? <ContextMenuSurface label={(rowMenu.kind === 'project' ? '项目操作 · ' : '分区操作 · ') + rowMenu.name} anchor={rowMenu}
      pageKey={sectionMenu ? 'sections' : 'actions'} onClose={() => setRowMenu(null)}>
      {close => rowMenu.kind === 'project' ? projectById.has(rowMenu.id) ? projectActions(projectById.get(rowMenu.id)!, close) : null
        : rowMenu.kind === 'section' ? sectionActions(rowMenu, close)
        : defaultActions(close)}
    </ContextMenuSurface> : null}
    <details className="workspace-conversations-list-section" {...section}>
      <summary title="右键搜索或管理项目" onContextMenu={event => openMenu(event, 'default', '', '项目')} onKeyDown={event => openMenu(event, 'default', '', '项目')}>
        <span>项目</span><ChevronDown size={13} aria-hidden="true" />
        <button type="button" className="btn btn-icon project-section-actions" aria-label="项目列表操作" aria-haspopup="menu"
          aria-expanded={rowMenu?.kind === 'default'} onClick={event => openMenu(event, 'default', '', '项目')}><MoreHorizontal size={13} /></button>
      </summary>
      <div aria-label="项目列表" role="group">
        {daily.filter(project => !assignments[project.id]).map(project => projectRow(project, section.open))}
      </div>
    </details>
    {sections.map(group => <details className="conversation-project-section" data-section-id={group.id} key={group.id} open={!group.collapsed}
          onToggle={event => { const closed = !event.currentTarget.open; if (closed !== group.collapsed) preferences.update(current => ({ ...current, sections: current.sections.map(item => item.id === group.id ? { ...item, collapsed: closed } : item) })); }}>
          <summary title="右键管理分区" onContextMenu={event => openMenu(event, 'section', group.id, group.name)} onKeyDown={event => openMenu(event, 'section', group.id, group.name)}><span>{group.name}</span><ChevronDown size={12} />
            <button type="button" className="btn btn-icon project-section-actions" aria-label={'分区操作 · ' + group.name} aria-haspopup="menu"
              aria-expanded={rowMenu?.kind === 'section' && rowMenu.id === group.id}
              onClick={event => openMenu(event, 'section', group.id, group.name)}><MoreHorizontal size={13} /></button>
          </summary>
          {daily.filter(project => assignments[project.id] === group.id).map(project => projectRow(project, !group.collapsed))}
          {!projects.some(project => assignments[project.id] === group.id) ? <p className="project-section-empty">暂无项目</p> : null}
        </details>)}
      {hasMore ? <div ref={projectEnd} className="conversation-project-end" aria-hidden="true" /> : null}
      {preferences.error ? <p role="status">{preferences.error}</p> : null}
    {directory ? <ModalSurface className="navigation-directory" titleId={id + '-directory'} onClose={() => setDirectory(false)} dismissOnBackdrop>
      <header><h2 id={id + '-directory'}>全部项目</h2><button className="btn btn-icon" aria-label="关闭项目目录" onClick={() => setDirectory(false)}><X size={16} /></button></header>
      <label className="navigation-directory-search"><Search size={16} /><input type="search" data-initial-focus aria-label="搜索项目目录" placeholder="搜索项目或父项目" value={search} onChange={event => { setSearch(event.target.value); setDirectoryPage(0); }} /></label>
      <label className="navigation-directory-section-filter">分区<select aria-label="筛选项目分区" value={sectionFilter ?? '*'} onChange={event => { setSectionFilter(event.target.value === '*' ? null : event.target.value); setDirectoryPage(0); }}><option value="*">全部分区</option><option value="">项目（未分区）</option>{sections.map(group => <option key={group.id} value={group.id}>{group.name}</option>)}</select></label>
      <button type="button" className="btn" disabled={disabled || folderBusy} onClick={() => { setDirectory(false); onOpenFolder(); }}><FolderOpen size={15} aria-hidden="true" />打开项目文件夹</button>
      <div className="navigation-directory-list">{matches.slice(currentPage * pageSize, (currentPage + 1) * pageSize).map(project => {
        const parent = projectById.get(project.parent_id || '');
        return <div className="project-directory-row" key={project.id}><button type="button" className="navigation-directory-item" onClick={() => { setDirectory(false); onOpenProject?.(project.id); }}><strong>{projectDisplayName(project)}</strong><small>{parent ? '父项目：' + projectDisplayName(parent) : '独立项目'}</small></button>
          <select aria-label={'项目分区 · ' + projectDisplayName(project)} value={assignments[project.id] || ''} onChange={event => assign(project.id, event.target.value)}><option value="">项目（未分区）</option>{sections.map(group => <option key={group.id} value={group.id}>{group.name}</option>)}</select></div>;
      })}{!matches.length ? <p>没有匹配的项目。</p> : null}</div>
      <footer><span>{matches.length} 个项目 · 第 {currentPage + 1} / {lastPage + 1} 页</span><div><button className="btn" disabled={!currentPage} onClick={() => setDirectoryPage(value => value - 1)}>上一页</button><button className="btn" disabled={currentPage >= lastPage} onClick={() => setDirectoryPage(value => value + 1)}>下一页</button></div></footer>
    </ModalSurface> : null}
    {form ? <ModalSurface className="navigation-section-form" titleId={id + '-form'} onClose={() => setForm(null)} dismissOnBackdrop>
      <form onSubmit={event => { event.preventDefault(); saveSection(); }}><header><h2 id={id + '-form'}>{form.id ? '重命名分区' : '新建分区'}</h2></header>
        <label>分区名称<input data-initial-focus value={form.name} maxLength={40} onChange={event => { setForm({ ...form, name: event.target.value }); setFormError(''); }} /></label>
        <p>仅整理侧栏，不改变项目、目录或权限。</p>{formError ? <p role="alert">{formError}</p> : null}
        <footer><button className="btn" type="button" onClick={() => setForm(null)}>取消</button><button className="btn btn-primary" type="submit">保存分区</button></footer></form>
    </ModalSurface> : null}
  </div>;
}
