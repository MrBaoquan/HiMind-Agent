import { ArrowDown, ArrowLeft, ArrowRight, ArrowUp, Camera, ExternalLink, Hand, Monitor, MousePointer2, Quote, RotateCw, Search, Smartphone, TriangleAlert } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import { flushSync } from 'react-dom';
import { agentApi, invoke } from '../services/agentApi';
import type { WorkspaceBrowserJump, WorkspaceBrowserState } from './WorkspaceBrowser';
import type { ManagedPreviewBrowserActions } from './ManagedPreviewToolbar';
import { WorkspaceBrowserCapture, type BrowserCapture, type BrowserCaptureMode, type BrowserElement, type BrowserPick, type Point } from './WorkspaceBrowserCapture';
import { WorkspaceBrowserPicker } from './WorkspaceBrowserPicker';

type Bounds = { x: number; y: number; width: number; height: number };
type BrowserState = { url: string | null; can_back: boolean; can_forward: boolean; shared?: boolean };
const zoomLevels = [50, 75, 100, 125, 150, 200];
export type BrowserConsoleDiagnostic = { kind: string; message: string };
type Action = { action: 'navigate'; url: string; bounds: Bounds; managed_preview?: boolean } | { action: 'show'; bounds: Bounds } |
  { action: 'hide' | 'close' | 'state' | 'back' | 'forward' | 'focus' } | { action: 'reload'; managed_preview?: boolean } |
  { action: 'zoom'; percent: number } | { action: 'find'; text: string; backwards: boolean } |
  { action: 'share' | 'take_over'; session_id: string } | { action: 'diagnostics' };

function command<T = BrowserState | null>(tab: string, action: Action | { action: 'capture' } |
  { action: 'element' | 'scroll'; url: string; x: number; y: number } | { action: 'position' | 'selection'; url: string }) {
  return invoke<T>('invoke_managed_session', { operation: 'browser.native', input: { tab, ...action } });
}

export function closeNativeWorkspaceBrowser(tab: string) {
  return command(tab, { action: 'close' }).catch(() => null);
}

function viewportBounds(element: HTMLElement | null): Bounds | undefined {
  const rect = element?.getBoundingClientRect();
  if (!element || !rect || document.hidden || rect.width < 2 || rect.height < 2) return undefined;
  const modals = document.querySelectorAll('dialog:modal');
  const topModal = modals[modals.length - 1];
  if (topModal && !topModal.contains(element)) return undefined;
  const x = Math.max(0, rect.left);
  const y = Math.max(0, rect.top);
  const right = Math.min(window.innerWidth, rect.right);
  const bottom = Math.min(window.innerHeight, rect.bottom);
  if (right <= x || bottom <= y) return undefined;
  const top = document.elementFromPoint((x + right) / 2, (y + bottom) / 2);
  if (!top || !element.contains(top)) return undefined;
  const scale = window.devicePixelRatio || 1;
  return { x: Math.round(x * scale), y: Math.round(y * scale),
    width: Math.round((right - x) * scale), height: Math.round((bottom - y) * scale) };
}

export function NativeWorkspaceBrowser({ state, jump, controlledSession, managedPreview = false, renderToolbar, onNavigate, parseAddress, onAttach, onComment, onDiagnostics }: {
  state: WorkspaceBrowserState;
  jump?: WorkspaceBrowserJump;
  controlledSession?: string;
  managedPreview?: boolean;
  renderToolbar?: (actions: ManagedPreviewBrowserActions) => React.ReactNode;
  onNavigate: (value: WorkspaceBrowserState) => void;
  parseAddress: (value: string) => URL | undefined;
  onAttach?: (image: File) => Promise<boolean>;
  onComment?: React.ComponentProps<typeof WorkspaceBrowserCapture>['onComment'];
  onDiagnostics?: (items: BrowserConsoleDiagnostic[]) => boolean;
}) {
  const [tab] = useState(() => state.nativeId ?? crypto.randomUUID());
  const current = state.history[state.index] ?? '';
  const [address, setAddress] = useState(current);
  const [live, setLive] = useState<BrowserState | null>(null);
  const [notice, setNotice] = useState('');
  const [mobile, setMobile] = useState(state.mobile ?? false);
  const [zoom, setZoom] = useState(state.zoom ?? 100);
  const [finding, setFinding] = useState(false);
  const [query, setQuery] = useState('');
  const [capture, setCapture] = useState<BrowserCapture>();
  const [captureMode, setCaptureMode] = useState<BrowserCaptureMode>();
  const [menuPreview, setMenuPreview] = useState<BrowserCapture>();
  const [capturePending, setCapturePending] = useState(false);
  const [pick, setPick] = useState<BrowserPick>();
  const [sharing, setSharing] = useState(false);
  const findInput = useRef<HTMLInputElement>(null);
  const viewport = useRef<HTMLDivElement>(null);
  const browserRoot = useRef<HTMLDivElement>(null);
  const pickTrigger = useRef<HTMLButtonElement>(null);
  const captureInProgress = useRef(false);
  const captureSurface = useRef(false);
  const pickMode = state.pickMode ?? 'region';
  const lastJump = useRef('');
  const snapshot = useRef({ state, onNavigate });
  snapshot.current = { state, onNavigate };

  function sync(result: BrowserState | null) {
    if (!result) return;
    setLive(result);
    const saved = snapshot.current.state;
    if (!result.url || (saved.history[saved.index] === result.url && saved.nativeId === tab)) return;
    setAddress(result.url);
    snapshot.current.onNavigate({ ...saved, nativeId: tab, history: [result.url], index: 0 });
  }

  useEffect(() => {
    let running = false;
    let disposed = false;
    let lastBounds = '';
    let restored = false;
    let menuPreviewReady = false;
    const previewMenuOpen = () => Boolean(browserRoot.current?.querySelector('.managed-preview-menu'));
    const update = async () => {
      if (running || disposed) return;
      running = true;
      try {
        if (previewMenuOpen() && !menuPreviewReady && !captureSurface.current) {
          menuPreviewReady = true;
          try {
            const screenshot = await command<BrowserCapture>(tab, { action: 'capture' });
            if (!disposed && screenshot && previewMenuOpen() && !captureSurface.current) {
              flushSync(() => setMenuPreview(screenshot));
              await viewport.current?.querySelector<HTMLImageElement>('.managed-preview-menu-preview img')?.decode();
            }
          } catch {
            if (!disposed) setMenuPreview(undefined);
          }
        }
        if (disposed) return;
        const menuOpen = previewMenuOpen();
        const bounds = captureSurface.current || menuOpen ? undefined : viewportBounds(viewport.current);
        const token = JSON.stringify(bounds) ?? '';
        if (lastBounds !== token) {
          await command(tab, bounds ? { action: 'show', bounds } : { action: 'hide' });
          lastBounds = token;
        }
        if (!menuOpen && menuPreviewReady) {
          menuPreviewReady = false;
          setMenuPreview(undefined);
        }
        let result = await command(tab, { action: 'state' });
        if (!restored && bounds) {
          restored = true;
          const saved = snapshot.current.state;
          const target = parseAddress(saved.history[saved.index] ?? '');
          if (!result && target) {
            result = await command(tab, { action: 'navigate', url: target.href, bounds, managed_preview: managedPreview });
            if (saved.zoom && saved.zoom !== 100) await command(tab, { action: 'zoom', percent: saved.zoom });
          }
        }
        if (!disposed) sync(result);
        else if (bounds) await command(tab, { action: 'hide' });
      } catch {
        if (!disposed) setNotice('浏览器暂时无法更新。');
      } finally {
        running = false;
      }
    };
    const observer = new ResizeObserver(() => { void update(); });
    if (viewport.current) observer.observe(viewport.current);
    const clock = window.setInterval(() => { void update(); }, 180);
    void update();
    return () => {
      disposed = true;
      observer.disconnect();
      window.clearInterval(clock);
      void command(tab, { action: 'hide' }).catch(() => {});
    };
  }, [tab, managedPreview]);

  useEffect(() => {
    const position = jump?.comment.position;
    if (!jump || !position || jump.id === lastJump.current || live?.url !== jump.comment.url) return;
    let canceled = false;
    const url = jump.comment.url;
    setMobile(position.mobile);
    setZoom(position.zoom);
    const frame = requestAnimationFrame(async () => {
      const bounds = viewportBounds(viewport.current);
      if (!bounds || canceled) return;
      lastJump.current = jump.id;
      try {
        await command(tab, { action: 'show', bounds });
        await command(tab, { action: 'zoom', percent: position.zoom });
        for (let attempt = 0; attempt < 20 && !canceled; attempt++) {
          const done = await command<boolean>(tab, { action: 'scroll', url, x: position.x, y: position.y });
          if (done) {
            snapshot.current.onNavigate({ ...snapshot.current.state, mobile: position.mobile, zoom: position.zoom });
            return;
          }
          await new Promise(resolve => setTimeout(resolve, 150));
        }
        if (!canceled) setNotice('网页已打开。原批注位置暂时无法恢复。');
      } catch {
        if (!canceled) setNotice('网页已打开。原批注位置暂时无法恢复。');
      }
    });
    return () => { canceled = true; cancelAnimationFrame(frame); };
  }, [jump, live?.url, tab]);

  async function run(action: Action) {
    setNotice('');
    try { sync(await command(tab, action)); }
    catch { setNotice('浏览器没有完成这项操作。'); }
  }

  async function navigate() {
    const target = parseAddress(address);
    const bounds = viewportBounds(viewport.current);
    if (!target || !bounds) {
      setNotice(target ? '请先显示浏览器页面。' : '请输入 HTTP 或 HTTPS 地址。');
      return;
    }
    snapshot.current.onNavigate({ ...snapshot.current.state, nativeId: tab });
    await run({ action: 'navigate', url: target.href, bounds, managed_preview: managedPreview });
  }

  async function openExternal() {
    if (!live?.url) return;
    await agentApi.openExternalUrl(live.url).catch(() => setNotice('系统浏览器未能打开此地址。'));
  }

  async function openCapture(mode?: BrowserCaptureMode) {
    if (captureInProgress.current) return;
    captureInProgress.current = true;
    setCapturePending(true);
    setNotice('');
    try {
      const screenshot = await command<BrowserCapture>(tab, { action: 'capture' });
      const position = await command<{ x: number; y: number }>(tab, { action: 'position', url: screenshot.url }).catch(() => null);
      captureSurface.current = true;
      await command(tab, { action: 'hide' });
      setCaptureMode(mode);
      setPick(undefined);
      setCapture({ ...screenshot, ...(position ? { position: { ...position, mobile, zoom } } : {}) });
      if (mode && snapshot.current.state.pickMode !== mode) {
        snapshot.current.onNavigate({ ...snapshot.current.state, pickMode: mode });
      }
    } catch {
      captureSurface.current = false;
      setNotice('无法截取当前网页。');
    } finally {
      captureInProgress.current = false;
      setCapturePending(false);
    }
  }

  function closeCapture() {
    captureSurface.current = false;
    setCapture(undefined);
    setPick(undefined);
    if (captureMode) requestAnimationFrame(() => pickTrigger.current?.focus({ preventScroll: true }));
  }

  function findPage() {
    setFinding(true);
    requestAnimationFrame(() => findInput.current?.focus());
  }

  function changeZoom(percent: number) {
    setZoom(percent);
    snapshot.current.onNavigate({ ...snapshot.current.state, zoom: percent });
    void run({ action: 'zoom', percent });
  }

  async function addSelection() {
    if (!live?.url || !onComment) return;
    setNotice('');
    try {
      const url = live.url;
      const selection = await command<string>(tab, { action: 'selection', url });
      if (!selection) { setNotice('请先选中网页上的文字。'); return; }
      const position = await command<{ x: number; y: number }>(tab, { action: 'position', url }).catch(() => null);
      if (onComment({ url, selection, text: '参考这段网页正文。', ...(position ? { position: { ...position, mobile, zoom } } : {}) })) {
        setNotice('选中的网页文字已加入草稿。');
      }
    } catch { setNotice('无法读取网页选区。'); }
  }

  async function toggleSharing() {
    if (!controlledSession || !live?.url || sharing) return;
    setSharing(true);
    setNotice('');
    try {
      await command(tab, { action: live.shared ? 'take_over' : 'share', session_id: controlledSession });
      sync(await command(tab, { action: 'state' }));
    } catch { setNotice('无法切换浏览器控制。'); }
    finally { setSharing(false); }
  }

  async function reportDiagnostics() {
    if (!live?.url || !onDiagnostics) return;
    setNotice('');
    try {
      const entries = await command<BrowserConsoleDiagnostic[]>(tab, { action: 'diagnostics' });
      if (!entries?.length) { setNotice('此会话没有收集到浏览器错误。'); return; }
      if (onDiagnostics(entries)) setNotice(`已将 ${entries.length} 条浏览器错误加入当前对话草稿。`);
    } catch { setNotice('无法读取此会话的浏览器错误。'); }
  }

  function toggleViewport() {
    const next = !mobile;
    setMobile(next);
    snapshot.current.onNavigate({ ...snapshot.current.state, mobile: next });
  }

  const reload = () => void run({ action: 'reload', ...(managedPreview ? { managed_preview: true } : {}) });
  const inspect = (point: Point) => command<BrowserElement | null>(tab, { action: 'element', url: capture!.url, ...point });
  const picking = capture && captureMode && captureMode !== 'viewport' && !pick;
  const findForm = finding ? <form className="conversation-native-browser-find" onSubmit={event => {
    event.preventDefault();
    if (query.trim()) void run({ action: 'find', text: query.trim(), backwards: false });
  }}>
    <input ref={findInput} aria-label="查找网页文字" value={query} maxLength={128} onChange={event => setQuery(event.target.value)}
      onKeyDown={event => {
        if (event.key !== 'Escape') return;
        event.stopPropagation();
        setFinding(false);
        browserRoot.current?.querySelector<HTMLButtonElement>('[aria-label="更多"]')?.focus();
      }} />
    <button type="button" className="btn btn-icon" aria-label="上一个匹配" disabled={!query.trim()}
      onClick={() => void run({ action: 'find', text: query.trim(), backwards: true })}><ArrowUp size={14} /></button>
    <button type="submit" className="btn btn-icon" aria-label="下一个匹配" disabled={!query.trim()}><ArrowDown size={14} /></button>
  </form> : null;

  return <div ref={browserRoot} className={`conversation-workspace-browser${renderToolbar ? ' managed-preview-browser' : ''}`} onKeyDown={event => {
    if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'f') {
      event.preventDefault(); findPage();
    }
  }}>
    {renderToolbar ? <>
      {renderToolbar({
        ready: Boolean(live?.url),
        reload,
        find: findPage,
        diagnostics: onDiagnostics ? () => void reportDiagnostics() : undefined,
        toggleViewport,
        mobile,
        zoom: { percent: zoom, change: step => changeZoom(step === 0 ? 100 : zoomLevels[Math.min(zoomLevels.length - 1, Math.max(0, zoomLevels.indexOf(zoom) + step))]) },
        pick: onAttach || onComment ? {
          mode: pickMode, trigger: pickTrigger, disabled: capturePending || Boolean(capture),
          start: mode => void openCapture(mode),
        } : undefined,
      })}
      {findForm}
    </> : <><form className="conversation-workspace-address" onSubmit={event => { event.preventDefault(); void navigate(); }}>
      <button type="button" className="btn btn-icon" aria-label="后退" title="后退" disabled={!live?.can_back} onClick={() => void run({ action: 'back' })}><ArrowLeft size={14} /></button>
      <button type="button" className="btn btn-icon" aria-label="前进" title="前进" disabled={!live?.can_forward} onClick={() => void run({ action: 'forward' })}><ArrowRight size={14} /></button>
      <button type="button" className="btn btn-icon" aria-label="刷新网页" title="刷新网页" disabled={!live?.url} onClick={reload}><RotateCw size={14} /></button>
      {managedPreview ? <span className="conversation-workspace-address-locked" title={live?.url ?? ''}>{live?.url ? new URL(live.url).host : '受管预览'}</span>
        : <input aria-label="网页地址" placeholder="输入网址" value={address} spellCheck={false} onChange={event => setAddress(event.target.value)} />}
      {!managedPreview ? <button type="button" className="btn btn-icon" aria-label="在系统浏览器中打开" title="在系统浏览器中打开" disabled={!live?.url} onClick={() => void openExternal()}><ExternalLink size={14} /></button> : null}
    </form>
    <div className="conversation-native-browser-tools">
      <button type="button" className="btn btn-icon" aria-label="在网页中查找" title="在网页中查找" aria-expanded={finding}
        disabled={!live?.url} onClick={() => { setFinding(!finding); requestAnimationFrame(() => findInput.current?.focus()); }}><Search size={14} /></button>
      <button type="button" className="btn btn-icon" aria-label={mobile ? '切换到桌面视口' : '切换到手机视口'} title={mobile ? '桌面视口' : '手机视口'}
        onClick={toggleViewport}>{mobile ? <Monitor size={14} /> : <Smartphone size={14} />}</button>
      {onComment || onAttach ? <button type="button" className="btn btn-icon" aria-label="批注网页" title="截取当前网页并批注"
        disabled={!live?.url} onClick={() => void openCapture()}><Camera size={14} /></button> : null}
      {onComment ? <button type="button" className="btn btn-icon" aria-label="引用网页选区" title="把选中的网页文字加入对话草稿"
        disabled={!live?.url} onClick={() => void addSelection()}><Quote size={14} /></button> : null}
      {managedPreview && onDiagnostics ? <button type="button" className="btn btn-icon" aria-label="回传浏览器错误" title="把收集到的浏览器错误加入当前对话草稿"
        disabled={!live?.url} onClick={() => void reportDiagnostics()}><TriangleAlert size={14} /></button> : null}
      {controlledSession ? <button type="button" className="btn btn-icon" aria-label={live?.shared ? '人工接管浏览器' : '允许 Codex 操作此标签页'}
        title={live?.shared ? '人工接管浏览器' : '允许 Codex 操作当前网站'} aria-pressed={live?.shared ?? false}
        disabled={!live?.url || sharing} onClick={() => void toggleSharing()}>{live?.shared ? <Hand size={14} /> : <MousePointer2 size={14} />}</button> : null}
      <select aria-label="网页缩放" value={zoom} disabled={!live?.url} onChange={event => changeZoom(Number(event.target.value))}>
        {zoomLevels.map(percent => <option key={percent} value={percent}>{percent}%</option>)}</select>
      {findForm}
    </div></>}
    {notice ? <p className="conversation-workspace-notice" role="status">{notice}</p> : null}
    <div className="conversation-native-browser-stage">
      <div ref={viewport} className="conversation-native-browser-viewport" data-mobile={mobile}
        tabIndex={live?.url && !capture ? 0 : -1} aria-label="网页内容" onFocus={event => { if (event.target === event.currentTarget && live?.url && !capture) void run({ action: 'focus' }); }}>
        {menuPreview ? <div className="managed-preview-menu-preview" aria-hidden="true">
          <img src={`data:image/png;base64,${menuPreview.png}`} alt="" />
        </div> : null}
        {!live?.url ? <p className="conversation-workspace-notice">{managedPreview ? '正在加载预览…' : '输入网址打开网页'}</p> : null}
        {picking ? <WorkspaceBrowserPicker capture={capture} mode={captureMode} inspect={inspect} onPick={setPick} onCancel={closeCapture} /> : null}
      </div>
      {capture && captureMode && !picking ? <WorkspaceBrowserCapture capture={capture} onClose={closeCapture} onAttach={onAttach}
        selection={{ mode: captureMode, pick }} onReselect={pick ? () => setPick(undefined) : undefined}
        onComment={onComment} onElement={inspect} /> : null}
    </div>
    {capture && !captureMode ? <WorkspaceBrowserCapture capture={capture} onClose={closeCapture} onAttach={onAttach}
      onComment={onComment} onElement={inspect} /> : null}
  </div>;
}
