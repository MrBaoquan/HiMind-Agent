import type { CSSProperties, ReactNode } from 'react';
import { useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { Search, X } from 'lucide-react';
import { SETTINGS_CATALOG, SETTINGS_RAIL_GROUPS, settingsFieldMatches, settingsSearchPath, settingsRailItemMatch, settingsRailItemMatches, splitSettingsRailLabel, type SettingsRailKey, type SettingsSearchResult } from '../settingsModel';
import { isExecutorSettingsField } from '../pages/aiConnectionsTabs';
import { PanelSplitter } from './PanelSplitter';
import { useAppTheme } from './useAppTheme';
import { usePanelWidth } from './usePanelWidth';
import './ProductWorkspace.css';
import './SettingsWorkspace.css';

type SettingsWindowProps = {
  activeKey: SettingsRailKey;
  onSelect: (key: SettingsRailKey, field?: SettingsSearchResult) => void;
  children: ReactNode;
  fieldRequest?: { id: string; revision: number };
};

/**
 * Low-frequency management surfaces live in a dedicated desktop window so the
 * main window can keep the current conversation and project sidebar.
 * One vertical rail owns every surface and the right pane renders exactly one
 * of them, matching how ChatGPT and other desktop tools structure settings.
 */
export function SettingsWindow({ activeKey, onSelect, children, fieldRequest }: SettingsWindowProps) {
  useAppTheme();
  const railId = useId();
  const rail = usePanelWidth('himind.settings-rail.width', { initial: 208, min: 168, max: 300, contentMin: 520 });
  const content = useRef<HTMLElement>(null);
  const [target, setTarget] = useState<{ id: string; label: string } | null>(null);
  const [lookupNotice, setLookupNotice] = useState('');
  useEffect(() => {
    const id = fieldRequest?.id;
    const field = SETTINGS_CATALOG.find(item => item.id === id);
    const destination = field ?? (id && isExecutorSettingsField(id) ? { id, label: '执行器实例' } : null);
    setTarget(destination ? { id: destination.id, label: destination.label } : null);
    setLookupNotice(id && !destination ? '此设置项暂不可用，已保留所在页面。' : '');
  }, [fieldRequest?.id, fieldRequest?.revision]);
  useLayoutEffect(() => {
    if (content.current) content.current.scrollTop = 0;
  }, [activeKey]);
  useEffect(() => {
    const pane = content.current;
    if (!pane || !target) return;
    const focusField = () => {
      const field = pane.querySelector<HTMLElement>(`[data-setting="${CSS.escape(target.id)}"]`);
      if (!field) return false;
      if (field instanceof HTMLDetailsElement) field.open = true;
      for (let owner = field.parentElement; owner && owner !== pane; owner = owner.parentElement) {
        if (owner instanceof HTMLDetailsElement) owner.open = true;
      }
      if (!field.matches('button,input,select,textarea,a[href]')) field.tabIndex = -1;
      field.scrollIntoView({ block: 'center' });
      field.focus({ preventScroll: true });
      return true;
    };
    if (focusField()) return;
    const observer = new MutationObserver(() => { if (focusField()) { observer.disconnect(); window.clearTimeout(timeout); } });
    const timeout = window.setTimeout(() => { observer.disconnect(); setLookupNotice(`已打开「${target.label}」所在页面，当前设置项暂不可用。`); }, 5000);
    observer.observe(pane, { childList: true, subtree: true });
    return () => { observer.disconnect(); window.clearTimeout(timeout); };
  }, [target]);
  return (
    <div className="settings-window-root" ref={rail.host} style={{ '--settings-rail-width': `${rail.width}px` } as CSSProperties}>
      <SettingsRail id={railId} activeKey={activeKey} onSelect={(key, field) => {
        onSelect(key, field);
        setLookupNotice('');
        setTarget(field ? { id: field.id, label: field.label } : null);
      }} />
      <PanelSplitter label="调整设置分类宽度" controls={railId} width={rail.width} min={168} max={rail.max} defaultWidth={208}
        side="left" onResize={rail.resize} onSave={rail.save} />
      {/* 容器查询要量的是「整列可用宽度」，和主窗口 .main 一样把内边距算进去，
          否则阈值会比主窗口提前约 56px 命中，通用/审批这些页在默认尺寸下就被
          压成竖排。所以内边距挪到里层，外层只负责滚动与容器身份。 */}
      <main ref={content} className="settings-window-content" aria-label="设置内容">
        {lookupNotice ? <p className="settings-locate-status" role="status">{lookupNotice}</p> : null}
        <div className="settings-window-pane">{children}</div>
      </main>
    </div>
  );
}

/**
 * 四组十二项各有稳定身份，但用户脑子里的词还是旧的（SVN、Unity、日志）。
 * 检索走 keywords 别名，不靠把菜单拆回去找回发现性。
 */
function SettingsRail({ id, activeKey, onSelect }: { id: string; activeKey: SettingsRailKey; onSelect: SettingsWindowProps['onSelect'] }) {
  const [query, setQuery] = useState('');
  const [filter, setFilter] = useState('');
  const searchRef = useRef<HTMLInputElement>(null);
  const clearSearch = () => {
    setQuery('');
    searchRef.current?.focus();
  };
  // 输入即过滤会让左栏每敲一个字都重排一次；200ms 足够盖住连续输入。
  useEffect(() => {
    const timer = window.setTimeout(() => setFilter(query.trim()), 200);
    return () => window.clearTimeout(timer);
  }, [query]);

  const groups = useMemo(() => SETTINGS_RAIL_GROUPS
    .map(group => ({ label: group.label, items: group.items.filter(item => settingsRailItemMatches(item, filter)) }))
    .filter(group => group.items.length > 0), [filter]);
  const fields = settingsFieldMatches(filter);
  const matchCount = groups.reduce((total, group) => total + group.items.length, fields.length);
  const searching = filter.length > 0;

  return (
    <aside className="settings-rail" id={id} aria-label="设置导航">
      <div className="settings-rail-heading">设置</div>
      <label className="settings-rail-search">
        <Search size={14} aria-hidden="true" />
        <span className="sr-only">搜索设置</span>
        <input
          ref={searchRef}
          type="search"
          aria-label="搜索设置"
          value={query}
          placeholder="搜索设置"
          autoComplete="off"
          onChange={event => setQuery(event.target.value)}
          onKeyDown={event => {
            if (event.nativeEvent.isComposing || event.keyCode === 229) return;
            if (event.key === 'Escape') {
              event.preventDefault();
              clearSearch();
              return;
            }
            // 回车直接进第一条命中项，省掉「搜索 → 看清 → 再点」这一步。
            if (event.key === 'Enter' && query.trim()) {
              const field = settingsFieldMatches(query)[0];
              if (field) { event.preventDefault(); onSelect(field.key, field); return; }
              const matches = SETTINGS_RAIL_GROUPS.flatMap(group => group.items).filter(item => settingsRailItemMatches(item, query));
              const firstMatch = matches.find(item => settingsRailItemMatch(item, query).alias === null) ?? matches[0];
              if (!firstMatch) return;
              event.preventDefault();
              onSelect(firstMatch.key);
            }
          }}
        />
        {query ? <button type="button" className="settings-rail-search-clear" title="清除搜索" aria-label="清除搜索" onClick={clearSearch}><X size={13} /></button> : null}
      </label>
      <nav className="settings-rail-nav" aria-label="设置分类">
        {fields.length ? <div className="settings-rail-group">
          <span className="settings-rail-group-label">设置项</span>
          {fields.map(field => <button key={field.id} className="settings-field-hit" type="button" onClick={() => onSelect(field.key, field)}>
            <Search size={14} aria-hidden="true" /><span><strong>{field.label}</strong><small>{settingsSearchPath(field)}</small></span>
          </button>)}
        </div> : null}
        {groups.map(group => (
          <div className="settings-rail-group" key={group.label}>
            <span className="settings-rail-group-label">{group.label}</span>
            {group.items.map(item => {
              const Icon = item.icon;
              const active = activeKey === item.key;
              const alias = settingsRailItemMatch(item, filter).alias;
              return (
                <button
                  type="button"
                  key={item.key}
                  className={active ? 'active' : ''}
                  onClick={() => onSelect(item.key)}
                  aria-current={active ? 'page' : undefined}
                  title={item.label}
                >
                  <Icon size={16} strokeWidth={1.8} aria-hidden="true" />
                  <span className="settings-rail-item-text">
                    <span>
                      {splitSettingsRailLabel(item.label, filter).map((part, index) => (
                        part.hit ? <mark key={index}>{part.text}</mark> : <span key={index}>{part.text}</span>
                      ))}
                    </span>
                    {alias ? <small className="settings-rail-alias">匹配「{alias}」</small> : null}
                  </span>
                </button>
              );
            })}
          </div>
        ))}
      </nav>
      {searching && !matchCount ? <p className="settings-rail-empty">没有匹配的设置</p> : null}
      <span className="sr-only" role="status" aria-live="polite">{searching ? `${fields.length} 个设置项，${matchCount - fields.length} 个分类` : ''}</span>
    </aside>
  );
}
