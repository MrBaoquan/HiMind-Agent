import { ArrowLeft, ArrowRight, ExternalLink, PanelsTopLeft, RotateCw } from 'lucide-react';
import { useEffect, useState } from 'react';
import { agentApi } from '../services/agentApi';
import { NativeWorkspaceBrowser, type BrowserConsoleDiagnostic } from './NativeWorkspaceBrowser';
import type { WebComment } from './conversationReviewComments';
import type { ManagedPreviewBrowserActions } from './ManagedPreviewToolbar';
import type { BrowserCaptureMode } from './WorkspaceBrowserCapture';

export type WorkspaceBrowserState = { history: string[]; index: number; nativeId?: string; mobile?: boolean; zoom?: number; pickMode?: BrowserCaptureMode };
export type WorkspaceBrowserJump = { id: string; comment: WebComment };
export const emptyWorkspaceBrowser: WorkspaceBrowserState = { history: [], index: -1 };

function addressOf(value: string): URL | undefined {
  const draft = value.trim();
  if (!draft || draft.length > 2048) return;
  const withScheme = /^(localhost|127\.0\.0\.1)(?:[/:?#]|$)/i.test(draft) ? 'http://' + draft : draft;
  try {
    const url = new URL(withScheme);
    if (/^https?:$/.test(url.protocol) && !url.username && !url.password) return url;
  } catch {
    return undefined;
  }
}

function canEmbed(url: URL) {
  return ['127.0.0.1', 'localhost'].includes(url.hostname) && url.origin !== location.origin;
}

export function WorkspaceBrowser({ state, jump, controlledSession, managedPreview = false, renderToolbar, onNavigate, onAttach, onComment, onDiagnostics }: {
  state: WorkspaceBrowserState;
  jump?: WorkspaceBrowserJump;
  controlledSession?: string;
  managedPreview?: boolean;
  renderToolbar?: (actions: ManagedPreviewBrowserActions) => React.ReactNode;
  onNavigate: (state: WorkspaceBrowserState) => void;
  onAttach?: (image: File) => Promise<boolean>;
  onComment?: React.ComponentProps<typeof NativeWorkspaceBrowser>['onComment'];
  onDiagnostics?: (items: BrowserConsoleDiagnostic[]) => boolean;
}) {
  return '__TAURI_INTERNALS__' in window
    ? <NativeWorkspaceBrowser state={state} jump={jump} controlledSession={controlledSession} managedPreview={managedPreview}
        renderToolbar={renderToolbar} onNavigate={onNavigate} parseAddress={addressOf} onAttach={onAttach} onComment={onComment} onDiagnostics={onDiagnostics} />
    : <PreviewWorkspaceBrowser state={state} onNavigate={onNavigate} managedPreview={managedPreview} renderToolbar={renderToolbar} />;
}

function PreviewWorkspaceBrowser({ state, onNavigate, managedPreview, renderToolbar }: {
  state: WorkspaceBrowserState;
  onNavigate: (state: WorkspaceBrowserState) => void;
  managedPreview: boolean;
  renderToolbar?: (actions: ManagedPreviewBrowserActions) => React.ReactNode;
}) {
  const current = state.history[state.index] ?? '';
  const [draft, setDraft] = useState(current);
  const [notice, setNotice] = useState('');
  const [reload, setReload] = useState(0);
  const target = current ? addressOf(current) : undefined;
  const embedded = target && canEmbed(target);
  const previewUrl = embedded && managedPreview && reload > 0 ? (() => {
    const value = new URL(target.href);
    value.searchParams.set('__himind_preview_refresh', String(reload));
    return value.href;
  })() : target?.href;
  useEffect(() => setDraft(current), [current]);

  function submit() {
    setNotice('');
    const url = addressOf(draft);
    if (!url) {
      setNotice('请输入 HTTP 或 HTTPS 地址。');
      return;
    }
    if (url.origin === location.origin) {
      setNotice('请输入另一个端口上的开发服务地址。');
      return;
    }
    if (url.href === current) {
      setDraft(url.href);
      setReload(value => value + 1);
      return;
    }
    const history = [...state.history.slice(0, state.index + 1), url.href].slice(-50);
    onNavigate({ history, index: history.length - 1 });
  }
  function move(index: number) {
    setNotice('');
    onNavigate({ ...state, index });
  }
  async function launch() {
    if (!target) return;
    try {
      await agentApi.openExternalUrl(target.href);
      setNotice('');
    } catch {
      setNotice('系统浏览器未能打开此地址。');
    }
  }

  const refresh = () => setReload(value => value + 1);
  return <div className={`conversation-workspace-browser${renderToolbar ? ' managed-preview-browser' : ''}`}>
    {renderToolbar ? renderToolbar({ ready: Boolean(embedded), reload: refresh }) :
    <form className="conversation-workspace-address" onSubmit={event => { event.preventDefault(); submit(); }}>
      <button type="button" className="btn btn-icon" aria-label="后退" title="后退" disabled={state.index < 1} onClick={() => move(state.index - 1)}><ArrowLeft size={14} /></button>
      <button type="button" className="btn btn-icon" aria-label="前进" title="前进" disabled={state.index >= state.history.length - 1} onClick={() => move(state.index + 1)}><ArrowRight size={14} /></button>
      <button type="button" className="btn btn-icon" aria-label="刷新网页" title="刷新网页" disabled={!embedded} onClick={refresh}><RotateCw size={14} /></button>
      {managedPreview ? <span className="conversation-workspace-address-locked" title={current}>{target?.host ?? '受管预览'}</span>
        : <input aria-label="网页地址" placeholder="http://localhost:3000" value={draft} spellCheck={false} onChange={event => setDraft(event.target.value)} />}
      {!managedPreview ? <button type="button" className="btn btn-icon" aria-label="在系统浏览器中打开" title="在系统浏览器中打开" disabled={!target} onClick={() => void launch()}><ExternalLink size={14} /></button> : null}
    </form>}
    {notice ? <p className="conversation-workspace-notice" role="status">{notice}</p> : null}
    {embedded ? <iframe key={current + reload} className="conversation-workspace-webpage" title="本地网页预览" src={previewUrl}
      sandbox="allow-scripts allow-forms" referrerPolicy="no-referrer" /> : <div className="conversation-workspace-empty">
      <PanelsTopLeft size={22} aria-hidden="true" />
      {target ? <button type="button" className="btn" onClick={() => void launch()}>在系统浏览器中打开</button>
        : <p>输入本地开发服务的地址</p>}
    </div>}
  </div>;
}
