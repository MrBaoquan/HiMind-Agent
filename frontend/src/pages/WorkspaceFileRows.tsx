import { createContext, useContext, useEffect, useMemo, useState, type ReactNode } from 'react';
import { FileCode2, FileImage, FileJson, FileText, Sheet, Copy, FolderOpen, Plus, FileDiff } from 'lucide-react';
import { ContextMenuSurface } from '../components/ContextMenuSurface';
import { copyText } from '../lib/clipboard';
import { managedSessions, type WorkspaceGitEntry } from '../services/managedSessions';

type Anchor = { trigger: HTMLElement; x: number; y: number; path: string };
const Rows = createContext<{ git: Map<string, WorkspaceGitEntry>; show: (anchor: Anchor) => void } | null>(null);

export function FileRows({ workspace, changes, onOpen, onReference, onReview, children }: {
  workspace: string; changes?: WorkspaceGitEntry[]; children: ReactNode;
  onOpen: (path: string) => void; onReference?: (path: string) => Promise<boolean>; onReview: (path: string) => void;
}) {
  const [menu, show] = useState<Anchor>();
  const [notice, setNotice] = useState('');
  const context = useMemo(() => ({ git: new Map(changes?.map(item => [item.path, item])), show }), [changes]);
  useEffect(() => {
    if (!menu) return;
    const dismiss = (event: Event) => {
      if (event.target instanceof Element && event.target.contains(menu.trigger)) show(undefined);
    };
    document.addEventListener('scroll', dismiss, true);
    return () => document.removeEventListener('scroll', dismiss, true);
  }, [menu]);
  useEffect(() => {
    if (!notice) return;
    const timer = window.setTimeout(() => setNotice(''), 3000);
    return () => window.clearTimeout(timer);
  }, [notice]);
  const path = menu?.path ?? '';
  return <Rows.Provider value={context}>
    {notice && <p role="status" className="conversation-workspace-notice">{notice}</p>}
    {children}
    {menu && <ContextMenuSurface anchor={menu} label={`文件操作 · ${path}`} onClose={() => show(undefined)}>{close => <>
      <button type="button" role="menuitem" onClick={() => { close(); onOpen(path); }}><FileText size={15}/>打开预览</button>
      {context.git.has(path) && <button type="button" role="menuitem" onClick={() => { close(); onReview(path); }}><FileDiff size={15}/>查看文件变更</button>}
      {onReference && !path.split('/').some(part => part.startsWith('.')) && <button type="button" role="menuitem" onClick={async () => {
        close(); setNotice(await onReference(path).catch(() => false) ? '已引用到草稿' : '无法引用该文件');
      }}><Plus size={15}/>引用到草稿</button>}
      <button type="button" role="menuitem" onClick={async () => {
        close(); setNotice(await copyText(path).catch(() => false) ? '已复制相对路径' : '无法复制路径');
      }}><Copy size={15}/>复制相对路径</button>
      <button type="button" role="menuitem" onClick={() => {
        close(); void managedSessions.workspaceReveal(workspace, path).catch(() => setNotice('无法定位该文件'));
      }}><FolderOpen size={15}/>在文件夹中定位</button>
    </>}</ContextMenuSurface>}
  </Rows.Provider>;
}

export function WorkspaceFileRow({ path, name, onOpen }: { path: string; name: string; onOpen: (path: string) => void }) {
  const context = useContext(Rows)!;
  const entry = context.git.get(path);
  const status = entry && (entry.staged === '?' ? '?' : (entry.staged + entry.unstaged).trim());
  const Icon = /\.(png|gif|jpe?g|webp|svg)$/i.test(path) ? FileImage : /\.jsonc?$/i.test(path) ? FileJson
    : /\.(md|txt|pdf|log)$/i.test(path) ? FileText : /\.(csv|xlsx?)$/i.test(path) ? Sheet : FileCode2;
  return <button type="button" className="btn" title={path} aria-haspopup="menu" onClick={() => onOpen(path)}
    onContextMenu={event => { event.preventDefault(); context.show({ trigger: event.currentTarget, path, x: event.clientX, y: event.clientY }); }}
    onKeyDown={event => {
      if (event.key !== 'ContextMenu' && !(event.shiftKey && event.key === 'F10')) return;
      event.preventDefault(); event.stopPropagation();
      const trigger = event.currentTarget, rect = trigger.getBoundingClientRect();
      context.show({ trigger, path, x: rect.left, y: rect.bottom });
    }}>
    <Icon size={14} aria-hidden="true"/><span>{name}</span>
    {status && <small aria-hidden="true" className="workspace-file-status" title={status === '?' ? '未跟踪' : `Git 状态：${entry?.staged}${entry?.unstaged}`}>{status}</small>}
  </button>;
}
