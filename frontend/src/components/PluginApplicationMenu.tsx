import { useState } from 'react';
import { ArrowLeft, ArrowUpRight, Check, ChevronRight, Info, PanelTop, Pin, PinOff } from 'lucide-react';
import { ActionMenuItem } from './ActionMenu';
import { ContextMenuSurface } from './ContextMenuSurface';
import type { PluginApplication } from '../data/quickAccess';
import type { PluginQuickAccessView } from '../services/agentApi';
import type { PluginApplicationDefaults } from '../pluginApplicationPreferences';

export type PluginApplicationAnchor = { id: string; x: number; y: number; trigger: HTMLElement };
export type PluginApplicationPreference = PluginApplicationDefaults[string];

export function pluginApplicationAnchor(id: string, trigger: HTMLElement, x?: number, y?: number): PluginApplicationAnchor {
  const bounds = trigger.getBoundingClientRect();
  return { id, trigger, x: x ?? bounds.right + 4, y: y ?? bounds.top };
}

export function PluginApplicationMenu({ app, anchor, pinned, preference, onOpen, onDetails, onTogglePin, onPreference, onClose }: {
  app: PluginApplication; anchor: PluginApplicationAnchor; pinned: boolean; preference?: PluginApplicationPreference;
  onOpen: (view: PluginQuickAccessView) => void; onDetails: () => void; onTogglePin: () => void;
  onPreference: (update: PluginApplicationPreference) => void; onClose: () => void;
}) {
  const [pane, setPane] = useState<'actions' | 'views' | 'mode'>('actions');
  const checked = (selected: boolean) => selected ? <Check size={14} aria-label="已选" /> : null;
  return <ContextMenuSurface label={`应用操作 · ${app.name}`} anchor={anchor} pageKey={pane} onClose={onClose}>{close => {
    if (pane === 'views') return <>
      <ActionMenuItem icon={<ArrowLeft size={15} />} label="默认视图" onClick={() => setPane('actions')} />
      <hr role="separator" />
      <ActionMenuItem icon={<PanelTop size={15} />} label="跟随插件" badge={checked(!preference?.view)}
        onClick={() => { onPreference({ view: undefined }); close(); }} />
      {app.views.map(view => <ActionMenuItem key={view.view_id} icon={<PanelTop size={15} />} label={view.title}
        badge={checked(preference?.view === view.view_id)} onClick={() => { onPreference({ view: view.view_id }); close(); }} />)}
    </>;
    if (pane === 'mode') return <>
      <ActionMenuItem icon={<ArrowLeft size={15} />} label="默认打开方式" onClick={() => setPane('actions')} />
      <hr role="separator" />
      {([{ mode: 'embedded', label: '主窗口', Icon: PanelTop }, { mode: 'detached', label: '独立窗口', Icon: ArrowUpRight }] as const).map(({ mode, label, Icon }) =>
        <ActionMenuItem key={mode} icon={<Icon size={15} />} label={label} badge={checked((preference?.mode ?? 'embedded') === mode)}
          onClick={() => { onPreference({ mode }); close(); }} />)}
    </>;
    return <>
      <ActionMenuItem icon={<ArrowUpRight size={15} />} label="打开应用" onClick={() => { close(); onOpen(app.defaultView); }} />
      {app.views.length > 1 ? app.views.filter(view => view !== app.defaultView).map(view =>
        <ActionMenuItem key={view.view_id} icon={<PanelTop size={15} />} label={view.title} onClick={() => { close(); onOpen(view); }} />) : null}
      <hr role="separator" />
      <ActionMenuItem icon={pinned ? <PinOff size={15} /> : <Pin size={15} />} label={pinned ? '从导航栏移除' : '固定到导航栏'}
        onClick={() => { close(); onTogglePin(); }} />
      {app.views.length > 1 ? <ActionMenuItem icon={<PanelTop size={15} />} label="默认视图" badge={<ChevronRight size={14} />} onClick={() => setPane('views')} /> : null}
      {app.defaultView.presentation ? <ActionMenuItem icon={<ArrowUpRight size={15} />} label="默认打开方式" badge={<ChevronRight size={14} />} onClick={() => setPane('mode')} /> : null}
      <ActionMenuItem icon={<Info size={15} />} label="应用详情" onClick={() => { close(); onDetails(); }} />
    </>;
  }}</ContextMenuSurface>;
}
