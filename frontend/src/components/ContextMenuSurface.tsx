import { useLayoutEffect, useRef, type ReactNode } from 'react';
import { createPortal } from 'react-dom';
import './ContextMenuSurface.css';

/** Pointer and keyboard actions share the same menu; anchored to the source row. */
export function ContextMenuSurface({ label, anchor, onClose, pageKey, children }: {
  label: string; anchor: { x: number; y: number; trigger: HTMLElement }; onClose: () => void;
  pageKey?: string; children: (close: () => void) => ReactNode;
}) {
  const panel = useRef<HTMLDivElement>(null);
  const latestClose = useRef(onClose); latestClose.current = onClose;
  const close = () => { onClose(); if (anchor.trigger.isConnected) anchor.trigger.focus({ preventScroll: true }); };
  useLayoutEffect(() => {
    const node = panel.current; if (!node) return;
    const place = () => { const bounds = node.getBoundingClientRect(); node.style.left = Math.max(8, Math.min(anchor.x, innerWidth - bounds.width - 8)) + 'px'; node.style.top = Math.max(8, Math.min(anchor.y, innerHeight - bounds.height - 8)) + 'px'; };
    place(); (node.querySelector<HTMLElement>('button:not(:disabled),summary') ?? node).focus({ preventScroll: true });
    const pointer = (event: PointerEvent) => { if (!node.contains(event.target as Node)) latestClose.current(); };
    const resize = () => latestClose.current(); const observer = new ResizeObserver(place); observer.observe(node);
    document.addEventListener('pointerdown', pointer, true); window.addEventListener('resize', resize);
    return () => { observer.disconnect(); document.removeEventListener('pointerdown', pointer, true); window.removeEventListener('resize', resize); };
  }, [anchor, pageKey]);
  return createPortal(<div className="row-context-menu" role="menu" aria-label={label} tabIndex={-1} ref={panel} style={{ position: 'fixed', left: anchor.x, top: anchor.y }} onKeyDown={event => {
    if (event.key === 'Escape' || event.key === 'Tab') { if (event.key === 'Escape') { event.preventDefault(); event.stopPropagation(); } close(); return; }
    if (!['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(event.key)) return;
    const nodes = [...event.currentTarget.querySelectorAll<HTMLElement>('button:not(:disabled),summary')].filter(node => node.getClientRects().length);
    const index = nodes.indexOf(document.activeElement as HTMLElement); if (!nodes.length) return; event.preventDefault();
    nodes[event.key === 'Home' ? 0 : event.key === 'End' ? nodes.length - 1
      : index < 0 ? (event.key === 'ArrowUp' ? nodes.length - 1 : 0)
      : (index + (event.key === 'ArrowUp' ? -1 : 1) + nodes.length) % nodes.length]?.focus();
  }}>{children(close)}</div>, anchor.trigger.closest('dialog:modal') ?? document.body);
}
