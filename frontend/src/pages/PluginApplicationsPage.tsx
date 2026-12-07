import { Fragment, useEffect, useMemo, useRef, useState } from 'react';
import { ArrowUpRight, Check, Info, MoreHorizontal, PanelTop, Pin, PinOff, Search } from 'lucide-react';
import type { PluginQuickAccessView } from '../services/agentApi';
import type { PluginApplicationDefaults, PluginApplicationUsage } from '../pluginApplicationPreferences';
import type { PluginApplication } from '../data/quickAccess';
import { PluginApplicationMark, type ApplicationMark } from '../components/PluginApplicationMark';
import { pluginApplicationAnchor, type PluginApplicationAnchor, type PluginApplicationPreference } from '../components/PluginApplicationMenu';
import { SecondarySidebarPortal, useSecondarySidebar } from '../components/SecondarySidebarContext';
import { PluginViewSurface } from './PluginViewSurface';
import type { PluginViewState } from '../services/pluginViewHost';

export function PluginApplicationsPage({
  active, suspendView, applications, marks, pins, usage, defaults, error, selectedId, details, openError, onMenu, onDetails,
  onTogglePin, onPreference, onOpen, live, onState,
}: {
  active: boolean; suspendView: boolean; applications: PluginApplication[]; marks: Map<string, ApplicationMark>; pins: string[];
  usage: PluginApplicationUsage; defaults: PluginApplicationDefaults; error: string; selectedId: string;
  details: boolean; openError: string; onMenu: (anchor: PluginApplicationAnchor) => void; onDetails: (id: string) => void;
  onTogglePin: (id: string) => void; onPreference: (id: string, update: PluginApplicationPreference) => void;
  onOpen: (view: PluginQuickAccessView) => Promise<void>;
  live: PluginViewState | null; onState: (id: string, state: PluginViewState | null) => void;
}) {
  const [query, setQuery] = useState('');
  const sidebar = useSecondarySidebar();
  const search = useRef<HTMLInputElement>(null);
  const visible = useMemo(() => {
    const needle = query.trim().toLocaleLowerCase('zh-CN');
    return applications.filter(app => [app.name, app.id, ...app.views.map(view => `${view.title} ${view.short_title}`)]
      .join(' ').toLocaleLowerCase('zh-CN').includes(needle))
      .sort((a, b) => Number(pins.includes(b.id)) - Number(pins.includes(a.id))
        || (usage[b.id]?.lastUsed ?? 0) - (usage[a.id]?.lastUsed ?? 0)
        || a.name.localeCompare(b.name, 'zh-CN'));
  }, [applications, pins, usage, query]);
  const selected = applications.find(app => app.id === selectedId) ?? applications[0];
  const selectedLive = !details && live?.plugin_id === selected?.id ? live : null;
  const activeViewTitle = selectedLive && selected && selected.views.length > 1
    ? selected.views.find(view => view.view_id === selectedLive.view_id)?.title : undefined;
  const preference = selected ? defaults[selected.id] : undefined;
  const pinned = Boolean(selected && pins.includes(selected.id));
  const launch = (view: PluginQuickAccessView) => {
    sidebar?.close();
    void onOpen(view).catch(() => {});
  };
  useEffect(() => {
    if (!active) return;
    const focus = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.isComposing || event.shiftKey || event.altKey || !(event.ctrlKey || event.metaKey) || event.key.toLowerCase() !== 'f') return;
      if (!search.current?.getClientRects().length || event.target instanceof Element && event.target.closest('input,textarea,[contenteditable="true"]')) return;
      event.preventDefault(); search.current.focus();
    };
    window.addEventListener('keydown', focus);
    return () => window.removeEventListener('keydown', focus);
  }, [active]);
  const mark = (app: PluginApplication, size?: number) => <PluginApplicationMark mark={marks.get(app.id)!} size={size} />;
  const heading = <>
    <h2 title={activeViewTitle ? `${selected?.name} · ${activeViewTitle}` : undefined}>
      {selected?.name ?? '插件应用'}{activeViewTitle ? <small>{activeViewTitle}</small> : null}
    </h2>
    {selected ? <div className="plugin-view-controls">
      {selectedLive ? <button type="button" title="应用详情" aria-label="应用详情" onClick={() => onDetails(selected.id)}><Info size={17} /></button> : null}
      <button type="button" title={pinned ? '取消固定' : '固定到导航栏'} aria-label="固定到导航栏"
        aria-pressed={pinned} onClick={() => onTogglePin(selected.id)}>{pinned ? <PinOff size={16} /> : <Pin size={16} />}</button>
    </div> : null}
  </>;
  return <>
    <SecondarySidebarPortal region="plugin-apps">
      <header className="region-sidebar-heading"><h1>插件应用</h1></header>
      <label className="region-sidebar-search"><Search size={15} aria-hidden="true" />
        <input ref={search} type="search" aria-label="搜索插件应用" placeholder="搜索应用" value={query} onChange={event => setQuery(event.target.value)} />
      </label>
      <div className="plugin-application-groups" data-sidebar-scroll>
        {visible.map(app => <Fragment key={app.id}><div className="plugin-application-row" data-plugin-application={app.id}
          data-selected={selected?.id === app.id} onContextMenu={event => {
            const trigger = event.currentTarget.querySelector('button');
            if (trigger) { event.preventDefault(); onMenu(pluginApplicationAnchor(app.id, trigger, event.clientX, event.clientY)); }
          }}>
          <button type="button" title={app.name} aria-current={selected?.id === app.id ? 'true' : undefined}
            onClick={() => launch(app.defaultView)}
            onKeyDown={event => { if (event.key === 'ContextMenu' || event.shiftKey && event.key === 'F10') {
              event.preventDefault(); onMenu(pluginApplicationAnchor(app.id, event.currentTarget));
            } }}>
            {mark(app, 17)}<strong>{app.name}</strong>{pins.includes(app.id) ? <Pin className="plugin-application-pinned" size={12} aria-label="已固定" /> : null}
          </button>
          <button type="button" className="plugin-application-row-menu" aria-label={`应用操作 · ${app.name}`}
            aria-haspopup="menu" onClick={event => onMenu(pluginApplicationAnchor(app.id, event.currentTarget))}><MoreHorizontal size={15} aria-hidden="true" /></button>
        </div>
          {selected?.id === app.id && app.views.length > 1 && !query.trim() ? <div className="plugin-application-sidebar-views" role="group" aria-label={`${app.name}的视图`}>
            {app.views.map(view => <button type="button" className="btn btn-quiet" title={view.title} key={view.view_id}
              aria-current={selectedLive?.view_id === view.view_id ? 'true' : undefined} onClick={() => launch(view)}><span>{view.title}</span></button>)}
          </div> : null}
        </Fragment>)}
        {!visible.length ? <p className="region-sidebar-empty">{query.trim() ? '没有匹配的应用' : '暂无可用的插件应用'}</p> : null}
      </div>
    </SecondarySidebarPortal>
    <section className="plugin-applications-page" aria-label="插件应用内容" hidden={!active}>
      {!selectedLive ? <header className="region-content-heading">{heading}</header> : null}
      {openError || error ? <p className="plugin-view-error" role="status">{openError || error}</p> : null}
      {selectedLive ? <PluginViewSurface key={selectedLive.instance_id} state={selectedLive} active={active && !suspendView} header={heading}
        onState={state => onState(selectedLive.instance_id, state)} onClosed={() => onState(selectedLive.instance_id, null)} />
      : <div className="plugin-application-detail">
        {selected ? <>
          <div className="plugin-application-detail-head">
            <span className="plugin-application-detail-icon">{mark(selected, 26)}</span>
            <button type="button" className="btn btn-quiet" onClick={() => launch(selected.defaultView)}><ArrowUpRight size={16} />打开应用</button>
          </div>
          <dl className="plugin-application-settings">
            {selected.views.length > 1 ? <div><dt><label htmlFor="plugin-default-view">默认视图</label></dt>
              <dd><select id="plugin-default-view" value={selected.views.some(view => view.view_id === preference?.view) ? preference?.view : ''}
                onChange={event => onPreference(selected.id, { view: event.target.value || undefined })}>
                <option value="">跟随插件</option>{selected.views.map(view => <option key={view.view_id} value={view.view_id}>{view.title}</option>)}
              </select></dd></div> : null}
            <div><dt><label htmlFor={selected.defaultView.presentation ? 'plugin-default-mode' : undefined}>默认打开方式</label></dt>
              <dd>{selected.defaultView.presentation ? <select id="plugin-default-mode" value={preference?.mode ?? 'embedded'}
                onChange={event => onPreference(selected.id, { mode: event.target.value === 'detached' ? 'detached' : 'embedded' })}>
                <option value="embedded">主窗口</option><option value="detached">独立窗口</option>
              </select> : '独立窗口'}</dd></div>
          </dl>
          {selected.views.length > 1 ? <section className="plugin-application-views" aria-label="应用视图"><h3>视图</h3>
            {selected.views.map(view => <button type="button" className="btn btn-quiet" key={view.view_id} onClick={() => launch(view)}>
              <PanelTop size={16} /><span>{view.title}</span>{view === selected.defaultView ? <Check size={14} aria-label="默认视图" /> : <ArrowUpRight size={14} aria-hidden="true" />}
            </button>)}
          </section> : null}
        </> : <p>暂无插件应用</p>}
      </div>}
    </section>
  </>;
}
