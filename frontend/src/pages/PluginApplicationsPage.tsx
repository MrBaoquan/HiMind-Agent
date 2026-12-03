import { useEffect, useMemo, useRef, useState } from 'react';
import { ExternalLink, MoreHorizontal, Pin, PinOff, Search } from 'lucide-react';
import type { PluginQuickAccessView } from '../services/agentApi';
import type { PluginApplicationUsage } from '../pluginApplicationPreferences';
import { quickAccessKey, quickAccessLabel } from '../data/quickAccess';
import { pluginApplicationIcon } from '../components/PluginApplicationIcon';
import { SecondarySidebarPortal, useSecondarySidebar } from '../components/SecondarySidebarContext';
import { ContextMenuSurface } from '../components/ContextMenuSurface';
import { ActionMenuItem } from '../components/ActionMenu';
import { PluginViewSurface } from './PluginViewSurface';
import type { PluginViewState } from '../services/pluginViewHost';
import { listen } from '@tauri-apps/api/event';

export function PluginApplicationsPage({ active, views, pins, usage, error, onTogglePin, onOpen, live, onState }: {
  active: boolean; views: PluginQuickAccessView[]; pins: string[]; usage: PluginApplicationUsage; error: string;
  onTogglePin: (view: PluginQuickAccessView) => void;
  onOpen: (view: PluginQuickAccessView) => Promise<void>;
  live?: PluginViewState | null; onState?: (state: PluginViewState | null) => void;
}) {
  const [query,setQuery] = useState('');
  const [selectedKey,setSelectedKey] = useState('');
  const [opening,setOpening] = useState(false), [openError,setOpenError] = useState('');
  const [menu,setMenu] = useState<{ view: PluginQuickAccessView; x: number; y: number; trigger: HTMLElement } | null>(null);
  const sidebar = useSecondarySidebar();
  const search = useRef<HTMLInputElement>(null);
  const selected = views.find(view => quickAccessKey(view) === (live ? live.plugin_id + ':' + live.view_id : selectedKey)) || (!selectedKey && !live ? views[0] : undefined);
  const visible = useMemo(() => views.filter(view => [view.short_title,view.title,view.plugin_name,view.plugin_id,view.view_id].join(' ').toLocaleLowerCase('zh-CN').includes(query.trim().toLocaleLowerCase('zh-CN'))),[views,query]);
  const pinned = visible.filter(view => pins.includes(quickAccessKey(view)));
  const recent = [...visible].filter(view => usage[quickAccessKey(view)]).sort((a,b) => usage[quickAccessKey(b)].lastUsed - usage[quickAccessKey(a)].lastUsed).slice(0,5);
  useEffect(() => { if (!active) setMenu(null); },[active]);
  useEffect(() => { if (live) setSelectedKey(live.plugin_id + ':' + live.view_id); },[live?.instance_id]);
  useEffect(() => {
    let disposed = false;
    const stop = listen<PluginViewState>('plugin-view-host-changed',event => {
      if (live?.instance_id === event.payload.instance_id) onState?.(event.payload.closed ? null : event.payload);
    }).catch(() => () => {});
    void stop.then(unlisten => { if (disposed) unlisten(); });
    return () => { disposed = true; void stop.then(unlisten => unlisten()); };
  },[live?.instance_id,onState]);
  useEffect(() => {
    if (!active) return;
    const focus = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.isComposing || event.shiftKey || event.altKey || !(event.ctrlKey || event.metaKey) || event.key.toLowerCase() !== 'f') return;
      if (event.target instanceof Element && event.target.closest('input,textarea,[contenteditable="true"]')) return;
      event.preventDefault(); search.current?.focus();
    };
    window.addEventListener('keydown',focus); return () => window.removeEventListener('keydown',focus);
  },[active]);
  const openMenu = (view: PluginQuickAccessView, trigger: HTMLElement, x?: number, y?: number) => {
    const r = trigger.getBoundingClientRect(); setMenu({view,trigger,x:x ?? r.right,y:y ?? r.top});
  };
  const choose = (view: PluginQuickAccessView) => {
    if (!view.presentation) setSelectedKey(quickAccessKey(view)); setOpenError(''); sidebar?.close();
    if (view.presentation) void onOpen(view).catch(() => setOpenError('应用未打开，请重试。'));
    else onState?.(null);
  };
  const row = (view: PluginQuickAccessView, group: string) => {
    const key = quickAccessKey(view), Icon = pluginApplicationIcon(view.icon);
    return <div className="plugin-application-row" key={group + key} data-plugin-application={key} data-selected={Boolean(selected && quickAccessKey(selected) === key)}
      onContextMenu={event => { event.preventDefault(); openMenu(view,event.currentTarget.querySelector('button')!,event.clientX,event.clientY); }}>
      <button type="button" aria-pressed={Boolean(selected && quickAccessKey(selected) === key)} title={`${view.plugin_name} · ${view.title}`} onClick={() => choose(view)}
        onKeyDown={event => { if (event.key === 'ContextMenu' || event.shiftKey && event.key === 'F10') { event.preventDefault(); openMenu(view,event.currentTarget); } }}>
        <Icon size={17} aria-hidden="true" /><span><strong>{quickAccessLabel(view)}</strong><small>{view.plugin_name}</small></span>
      </button>
      <button type="button" className="plugin-application-row-menu" aria-label={`应用操作 · ${view.plugin_name} · ${view.title}`} onClick={event => openMenu(view,event.currentTarget)}><MoreHorizontal size={15} aria-hidden="true" /></button>
    </div>;
  };
  const section = (label: string, entries: PluginQuickAccessView[]) => entries.length ? <section className="plugin-application-group" aria-label={label}><h3>{label}</h3>{entries.map(view => row(view,label))}</section> : null;
  const Icon = selected ? pluginApplicationIcon(selected.icon) : Search;
  return <>
    <SecondarySidebarPortal region="plugin-apps">
      <header className="region-sidebar-heading"><h1>插件应用</h1><span>{views.length}</span></header>
      <label className="region-sidebar-search"><Search size={15} aria-hidden="true" /><input ref={search} type="search" aria-label="搜索插件应用" placeholder="搜索应用" value={query} onChange={event => setQuery(event.target.value)} /></label>
      <div className="plugin-application-groups" data-sidebar-scroll>
        {!query.trim() ? <>{section('已固定',pinned)}{section('最近使用',recent)}</> : null}
        {section(query.trim() ? '搜索结果' : '全部应用',visible)}
        {!visible.length ? <p className="region-sidebar-empty">{query.trim() ? '没有匹配的应用' : '暂无可用的插件应用'}</p> : null}
      </div>
    </SecondarySidebarPortal>
    <section className="plugin-applications-page" aria-label="插件应用内容" hidden={!active}>
      <header className="region-content-heading"><h2>{selected ? quickAccessLabel(selected) : '插件应用'}</h2>
        {selected && !live ? <button type="button" className="btn btn-quiet" title={pins.includes(quickAccessKey(selected)) ? '取消固定' : '固定到导航栏'} aria-label={pins.includes(quickAccessKey(selected)) ? '取消固定' : '固定到导航栏'} aria-pressed={pins.includes(quickAccessKey(selected))} onClick={() => onTogglePin(selected)}>{pins.includes(quickAccessKey(selected)) ? <PinOff size={15} /> : <Pin size={15} />}</button> : null}
      </header>
      {live && openError ? <p className="plugin-view-error" role="status">{openError}</p> : null}
      {live ? <PluginViewSurface state={live} active={active && !menu} onState={state => onState?.(state)} onClosed={() => onState?.(null)} /> : <div className="plugin-application-detail">
        <span className="plugin-application-detail-icon"><Icon size={26} aria-hidden="true" /></span>
        <h3>{selected ? selected.title : selectedKey ? '此应用当前不可用' : '暂无插件应用'}</h3>
        <p>{selected ? selected.plugin_name : selectedKey ? '插件可能已停用或移除，请从列表选择其他应用。' : '已启用插件提供的应用入口会显示在这里。'}</p>
        {selected ? <button type="button" className="btn btn-primary" disabled={opening} onClick={async () => {
          if (opening) return; setOpening(true); setOpenError('');
          try { await onOpen(selected); } catch { setOpenError('应用未打开，请重试。'); } finally { setOpening(false); }
        }}><ExternalLink size={15} />{opening ? '正在打开…' : '打开应用'}</button> : null}
        {openError || error ? <p role="status">{openError || error}</p> : null}
      </div>}
    </section>
    {active && menu ? <ContextMenuSurface label={`应用操作 · ${menu.view.plugin_name} · ${menu.view.title}`} anchor={menu} onClose={() => setMenu(null)}>{close => <>
      <ActionMenuItem icon={<ExternalLink size={15} />} label="打开应用" onClick={() => { close(); void onOpen(menu.view).catch(() => setOpenError('应用未打开，请重试。')); }} />
      <ActionMenuItem icon={pins.includes(quickAccessKey(menu.view)) ? <PinOff size={15} /> : <Pin size={15} />} label={pins.includes(quickAccessKey(menu.view)) ? '从导航栏移除' : '固定到导航栏'} onClick={() => { onTogglePin(menu.view); close(); }} />
    </>}</ContextMenuSurface> : null}
  </>;
}
