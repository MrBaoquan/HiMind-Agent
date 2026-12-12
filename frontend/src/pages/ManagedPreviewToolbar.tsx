import { Camera, Check, ChevronDown, Ellipsis, Hammer, Info, Monitor, MousePointer2, RotateCw, ScanLine, Search, Smartphone, Square, TriangleAlert, ZoomIn, ZoomOut } from 'lucide-react';
import type { RefObject } from 'react';
import { ActionMenu, ActionMenuItem } from '../components/ActionMenu';
import type { BrowserCaptureMode } from './WorkspaceBrowserCapture';

const pickModes = [
  { id: 'region', title: '框选区域', icon: ScanLine },
  { id: 'element', title: '点选元素', icon: MousePointer2 },
  { id: 'viewport', title: '截取可视区', icon: Camera },
] as const;

export type ManagedPreviewBrowserActions = {
  reload: () => void;
  diagnostics?: () => void;
  find?: () => void;
  toggleViewport?: () => void;
  mobile?: boolean;
  zoom?: { percent: number; change: (amount: -1 | 0 | 1) => void };
  pick?: {
    mode: BrowserCaptureMode;
    disabled: boolean;
    trigger: RefObject<HTMLButtonElement | null>;
    start: (mode: BrowserCaptureMode) => void;
  };
  ready: boolean;
};

export function ManagedPreviewToolbar({ project, path, status, health, details, detailsId, detailsOpen, detailsTrigger, build, stop, browser }: {
  project: string;
  path: string;
  status: string;
  health: boolean;
  details: () => void;
  detailsId: string;
  detailsOpen: boolean;
  detailsTrigger?: RefObject<HTMLButtonElement | null>;
  build?: () => void;
  stop?: () => void;
  browser: ManagedPreviewBrowserActions;
}) {
  const pick = browser.pick;
  const currentMode = pickModes.find(mode => mode.id === pick?.mode) ?? pickModes[0];
  const zoom = browser.zoom;
  return <div className="conversation-managed-preview-toolbar" role="group" aria-label="预览工具栏">
    <button type="button" className="btn conversation-managed-preview-project" title={path} ref={detailsTrigger}
      aria-controls={detailsOpen ? detailsId : undefined} aria-expanded={detailsOpen}
      onClick={details}><span>{project}</span><ChevronDown size={13} aria-hidden="true" /></button>
    <span className="conversation-managed-preview-state" data-running={health} role="status">{status}</span>
    {pick ? <div className="conversation-managed-preview-pick" role="group" aria-label="选取网页内容">
      <button type="button" className="btn" ref={pick.trigger} disabled={!browser.ready || pick.disabled}
        title={currentMode.title} aria-label={`选取 · ${currentMode.title}`} onClick={() => pick.start(currentMode.id)}>
        <currentMode.icon size={14} aria-hidden="true" /><span>选取</span>
      </button>
      <ActionMenu title="选取方式" icon={<ChevronDown size={13} aria-hidden="true" />} panelClassName="app-menu-dropdown managed-preview-menu" restoreFocusOnSelect
        disabled={!browser.ready || pick.disabled}>
        {close => pickModes.map(({ id, title, icon: Icon }) =>
          <ActionMenuItem key={id} icon={<Icon size={14} aria-hidden="true" />} label={title}
            badge={id === pick.mode ? <Check size={13} aria-hidden="true" /> : undefined}
            onClick={() => { close(); pick.start(id); }} />)}
      </ActionMenu>
    </div> : null}
    <ActionMenu label="更多" title="更多" icon={<Ellipsis size={15} aria-hidden="true" />} panelClassName="app-menu-dropdown managed-preview-menu" restoreFocusOnSelect>
      {close => {
        const item = (label: string, icon: React.ReactNode, action: () => void, disabled = false, state?: string) =>
          <ActionMenuItem key={label} icon={icon} label={label} state={state} disabled={disabled}
            onClick={() => { close(); action(); }} />;
        return <>
          <div role="group" aria-label="预览">
            {item('刷新预览', <RotateCw size={14} />, browser.reload, !browser.ready)}
            {browser.diagnostics ? item('回传浏览器错误', <TriangleAlert size={14} />, browser.diagnostics, !browser.ready) : null}
          </div>
          {browser.toggleViewport || browser.find || zoom ? <>
            <div className="app-menu-divider" role="separator" />
            <div role="group" aria-label="视口">
              {browser.toggleViewport ? item(browser.mobile ? '切换到桌面视口' : '切换到手机视口',
                browser.mobile ? <Monitor size={14} /> : <Smartphone size={14} />, browser.toggleViewport, !browser.ready) : null}
              {zoom ? <>
                {item('放大', <ZoomIn size={14} />, () => zoom.change(1), !browser.ready || zoom.percent >= 200)}
                {item('缩小', <ZoomOut size={14} />, () => zoom.change(-1), !browser.ready || zoom.percent <= 50)}
                {item('重置缩放', <ScanLine size={14} />, () => zoom.change(0), !browser.ready || zoom.percent === 100, `${zoom.percent}%`)}
              </> : null}
              {browser.find ? item('在网页中查找', <Search size={14} />, browser.find, !browser.ready, 'Ctrl+F') : null}
            </div>
          </> : null}
          <div className="app-menu-divider" role="separator" />
          <div role="group" aria-label="开发">
            {build ? item('构建与校验', <Hammer size={14} />, build) : null}
            {item('会话详情', <Info size={14} />, details)}
          </div>
          {stop ? <>
            <div className="app-menu-divider" role="separator" />
            <ActionMenuItem icon={<Square size={14} />} label="停止开发会话" danger onClick={() => { close(); stop(); }} />
          </> : null}
        </>;
      }}
    </ActionMenu>
  </div>;
}
