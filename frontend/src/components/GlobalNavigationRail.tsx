import { useRef, useState, type ReactNode } from 'react';
import { CalendarClock, MessageCircle, MoreHorizontal, Pin, PinOff, Workflow, type LucideIcon } from 'lucide-react';
import { visibleNavigationSections, type NavigationItem } from '../navigation';
import { CORE_GLOBAL_ENTRIES, GLOBAL_PINS_KEY, normalizeGlobalPins } from '../navigationPreferences';
import type { NavigationTarget, PageKey } from '../types';
import { ActionMenu, ActionMenuItem } from './ActionMenu';
import { useNavigationPreference } from './useNavigationPreference';
import { ContextMenuSurface } from './ContextMenuSurface';

export function GlobalNavigationRail({ currentPage, dashboardEnabled, inert, onNavigate, pluginPins = [], children }: {
  currentPage: PageKey; dashboardEnabled: boolean; inert: boolean; onNavigate: (target: NavigationTarget) => void; children: ReactNode;
  pluginPins?: { key: string; label: string; icon: LucideIcon; onOpen: () => void; onRemove: () => void }[];
}) {
  const { value: pins, update, error } = useNavigationPreference(GLOBAL_PINS_KEY, normalizeGlobalPins);
  const more = useRef<HTMLDivElement>(null);
  const [remove, setRemove] = useState<{ label: string; action: () => void; x: number; y: number; trigger: HTMLElement } | null>(null);
  const items = visibleNavigationSections({ dashboardEnabled }).flatMap(section => section.items).filter(item => !CORE_GLOBAL_ENTRIES.includes(item.key))
    .map(item => ({ ...item, label: item.key === 'installed' ? '能力与工具' : item.label }));
  const pinned = pins.flatMap(key => { const item = items.find(item => item.key === key); return item ? [item] : []; });
  const active = (item: NavigationItem) => item.key === currentPage
    || item.key === 'installed' && ['extensions','development'].includes(currentPage) && !pins.includes(currentPage);
  const toggle = (key: PageKey) => update(current => current.includes(key) ? current.filter(item => item !== key) : [...current, key]);
  function openRemoval(label: string, action: () => void, trigger: HTMLElement) {
    const bounds = trigger.getBoundingClientRect();
    setRemove({ label, action, trigger, x: bounds.right + 6, y: Math.min(bounds.top, innerHeight - 60) });
  }
  return <aside className="product-nav-rail global-navigation-rail" aria-label="全局导航" inert={inert}>
    <nav aria-label="全局区域">
      <div className="global-rail-core" aria-label="核心区域">{[
        { key: 'builtin-ai', label: '对话', icon: MessageCircle, shortcut: '1' },
        { key: 'schedules', label: '定时任务', icon: CalendarClock, shortcut: '2' },
        { key: 'workflows', label: '工作流', icon: Workflow, shortcut: '3' },
      ].map(item => <button key={item.key} type="button" className={currentPage === item.key ? 'active' : ''}
        aria-label={item.label} title={item.label + '（Ctrl+Shift+' + item.shortcut + '）'}
        aria-keyshortcuts={'Control+Shift+' + item.shortcut + ' Meta+Shift+' + item.shortcut}
        aria-current={currentPage === item.key ? 'page' : undefined} onClick={() => onNavigate(item.key as PageKey)}><item.icon size={20} aria-hidden="true" /></button>)}</div>
      <div className="global-rail-divider" role="separator" />
      <div className="global-rail-actions"><div className="global-rail-pins">{pinned.map(item => <button key={item.key} type="button" aria-label={item.label}
        title={`${item.label} · 右键移除快捷入口`}
        className={active(item) ? 'active' : ''} aria-current={active(item) ? 'page' : undefined}
        onContextMenu={event => { event.preventDefault(); openRemoval(item.label, () => toggle(item.key), event.currentTarget); }}
        onKeyDown={event => { if (event.key === 'ContextMenu' || event.shiftKey && event.key === 'F10') { event.preventDefault(); openRemoval(item.label, () => toggle(item.key), event.currentTarget); } }}
        onClick={() => onNavigate(item.target || item.key)}><item.icon size={20} aria-hidden="true" /></button>)}
        {pluginPins.length ? <div className="global-rail-plugin-pins" aria-label="固定插件应用">{pluginPins.map(item => <button key={item.key} type="button" aria-label={item.label} title={`${item.label} · 右键移除快捷入口`} onClick={item.onOpen}
          onContextMenu={event => { event.preventDefault(); openRemoval(item.label,item.onRemove,event.currentTarget); }}
          onKeyDown={event => { if (event.key === 'ContextMenu' || event.shiftKey && event.key === 'F10') { event.preventDefault(); openRemoval(item.label,item.onRemove,event.currentTarget); } }}><item.icon size={20} aria-hidden="true" /></button>)}</div> : null}</div>
        <div ref={more}><ActionMenu icon={<MoreHorizontal size={20} />} title="更多入口" align="start" topBoundary=".app-menu-bar"
          className={`main-more-menu${!CORE_GLOBAL_ENTRIES.includes(currentPage) && !pinned.some(active) ? ' active' : ''}`}>
          {close => <>{items.map(item => <div className="global-navigation-choice" role="none" key={item.key}>
            <ActionMenuItem icon={<item.icon size={16} />} label={item.label} onClick={() => { close(); onNavigate(item.target || item.key); }} />
            <button type="button" role="menuitemcheckbox" aria-checked={pins.includes(item.key)}
              className="global-navigation-pin" title={pins.includes(item.key) ? '从导航栏移除' : '固定到导航栏'}
              aria-label={pins.includes(item.key) ? `从导航栏移除${item.label}` : `固定${item.label}到导航栏`}
              onClick={() => toggle(item.key)}>{pins.includes(item.key) ? <PinOff size={14} /> : <Pin size={14} />}</button>
          </div>)}<p className="global-navigation-hint">移除只取消快捷入口，功能仍在这里。</p>{error ? <p role="status" className="global-navigation-hint">{error}</p> : null}</>}
        </ActionMenu></div>
      </div>
    </nav>
    {remove ? <ContextMenuSurface label={`${remove.label}快捷入口`} anchor={remove} onClose={() => setRemove(null)}>{close => <ActionMenuItem icon={<PinOff size={15} />} label="从导航栏移除" onClick={() => { remove.action(); close(); more.current?.querySelector('button')?.focus(); }} />}</ContextMenuSurface> : null}
    {children}
  </aside>;
}
