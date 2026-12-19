import { useId, useLayoutEffect, useRef, useState, type ReactNode } from 'react';
import { createPortal } from 'react-dom';
import { ChevronDown, Folder } from 'lucide-react';

export function ConversationHeaderContext({ label, path, active = true, children }: { label: string; path?: string; active?: boolean; children: ReactNode }) {
  const [open, setOpen] = useState(false);
  const panelId = useId();
  const focusOnOpen = useRef(false);
  const trigger = useRef<HTMLButtonElement>(null), panel = useRef<HTMLDivElement>(null);
  const close = (focus = true) => { setOpen(false); if (focus) trigger.current?.focus({ preventScroll: true }); };
  useLayoutEffect(() => { if (!active) setOpen(false); }, [active]);
  useLayoutEffect(() => {
    if (!open || !panel.current || !trigger.current) return;
    const node = panel.current;
    const place = () => { const anchor = trigger.current?.getBoundingClientRect(); if (!anchor) return; const box = node.getBoundingClientRect();
      node.style.left = Math.max(8, Math.min(anchor.left, innerWidth - box.width - 8)) + 'px';
      node.style.top = Math.max(8, Math.min(anchor.bottom + 6, innerHeight - box.height - 8)) + 'px'; };
    place();
    if (focusOnOpen.current) node.querySelector<HTMLElement>('select,button:not(:disabled),input:not(:disabled)')?.focus({ preventScroll: true });
    const pointer = (event: PointerEvent) => { if (!node.contains(event.target as Node) && !trigger.current?.contains(event.target as Node)) close(false); };
    const key = (event: KeyboardEvent) => { if (event.key === 'Escape') { event.preventDefault(); event.stopPropagation(); close(); } };
    const observer = new ResizeObserver(place); observer.observe(node);
    window.addEventListener('resize', place); window.addEventListener('scroll', place, true);
    document.addEventListener('pointerdown', pointer, true); document.addEventListener('keydown', key, true);
    return () => { observer.disconnect(); window.removeEventListener('resize', place); window.removeEventListener('scroll', place, true); document.removeEventListener('pointerdown', pointer, true); document.removeEventListener('keydown', key, true); };
  }, [open]);
  const directory = path?.split(/[\\/]/).filter(Boolean).pop();
  return <div className="conversation-heading-context conversation-header-context">
    <button ref={trigger} type="button" aria-label="项目与目录" aria-controls={panelId} aria-expanded={open} title={path || label} onClick={event => { focusOnOpen.current = event.detail === 0; setOpen(value => !value); }}><Folder size={12} aria-hidden="true" /><span>{label}{directory && directory !== label && !/^[a-f0-9]{32}$/.test(directory) ? ' · ' + directory : ''}</span><ChevronDown size={12} aria-hidden="true" /></button>
    {open && active ? createPortal(<div ref={panel} id={panelId} className="conversation-header-context-panel" role="region" aria-label="项目与目录" style={{ left: -9999, top: -9999 }} onBlur={event => {
      if (event.relatedTarget instanceof Node && !event.currentTarget.contains(event.relatedTarget) && !trigger.current?.contains(event.relatedTarget)) close(false);
    }}>{children}</div>, document.body) : null}
  </div>;
}
