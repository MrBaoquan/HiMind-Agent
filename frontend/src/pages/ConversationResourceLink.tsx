import { useEffect, useRef, useState, type ReactNode } from 'react';
import { ArrowUpRight, Copy, FileText, FolderOpen } from 'lucide-react';
import { ContextMenuSurface } from '../components/ContextMenuSurface';
import { copyText } from '../lib/clipboard';

export type ResourceAction = {
  label: string;
  icon: ReactNode;
  run: (trigger: HTMLButtonElement) => void | Promise<void>;
};

export function ConversationResourceLink({ children, path, open, actions = [] }: {
  children: ReactNode;
  path: string;
  open?: (trigger: HTMLButtonElement) => void | Promise<void>;
  actions?: ResourceAction[];
}) {
  const [menu, setMenu] = useState<{ x: number; y: number; trigger: HTMLButtonElement }>();
  const [issue, setIssue] = useState('');
  const inFlight = useRef(false);
  const touch = useRef(false);
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const mounted = useRef(false);
  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; clearTimeout(timer.current); };
  }, []);
  function showMenu(trigger: HTMLButtonElement, x?: number, y?: number) {
    const box = trigger.getBoundingClientRect();
    setMenu({ trigger, x: x ?? box.left, y: y ?? box.bottom });
  }
  async function run(action: ResourceAction['run'], trigger: HTMLButtonElement) {
    if (inFlight.current) return;
    inFlight.current = true;
    clearTimeout(timer.current);
    setIssue('');
    try {
      await action(trigger);
    } catch (error) {
      if (!mounted.current) return;
      const reason = String(error);
      setIssue(reason.includes('OUTSIDE_WORKSPACE') ? '路径超出会话工作区'
        : reason.includes('NOT_FOUND') ? '文件或目录已不存在'
        : /PATH_INVALID|REPARSE_POINT/.test(reason) ? '无法从对话访问此路径'
        : reason.includes('COPY_FAILED') ? '复制失败' : '无法打开，请重试');
      timer.current = setTimeout(() => setIssue(''), 4500);
    } finally {
      inFlight.current = false;
    }
  }
  if (!open && !actions.length) return <>{children}</>;
  return <span className="conversation-resource">
    <button type="button" className="conversation-resource-link" title={path} aria-haspopup="menu"
      onPointerDown={event => { touch.current = event.pointerType === 'touch'; }}
      onClick={event => {
        if (open && (event.detail === 0 || !touch.current)) void run(open, event.currentTarget);
        else showMenu(event.currentTarget);
      }}
      onContextMenu={event => { event.preventDefault(); showMenu(event.currentTarget, event.clientX, event.clientY); }}
      onKeyDown={event => {
        if ((event.shiftKey && event.key === 'F10') || event.key === 'ContextMenu') {
          event.preventDefault();
          event.stopPropagation();
          showMenu(event.currentTarget);
        }
      }}><FileText size={14} aria-hidden="true" />{children}</button>
    {menu ? <ContextMenuSurface label="文件操作" anchor={menu} onClose={() => setMenu(undefined)}>
      {close => (open ? [{ label: '在右侧打开', icon: <ArrowUpRight size={14} />, run: open }, ...actions] : actions)
        .map(action => <button key={action.label} type="button" role="menuitem" onClick={() => {
          close();
          void run(action.run, menu.trigger);
        }}>{action.icon}<span>{action.label}</span></button>)}
    </ContextMenuSurface> : null}
    {issue ? <span className="conversation-resource-issue" role="status">{issue}</span> : null}
  </span>;
}

export function resourceCopyAction(label: string, read: () => string | Promise<string>): ResourceAction {
  return { label, icon: <Copy size={14} />, run: async () => {
    if (!await copyText(await read())) throw new Error('COPY_FAILED');
  } };
}

export function resourceRevealAction(reveal: () => Promise<void>): ResourceAction {
  return { label: '在系统文件夹中查看', icon: <FolderOpen size={14} />, run: reveal };
}
