import { useLayoutEffect, useRef, type ReactNode } from 'react';
import { createPortal } from 'react-dom';

/** Session metadata is a transient surface and never takes a transcript column. */
export function ConversationDetailsPopover({ anchor, titleId, onClose, onDismiss, className, align = 'header', children }: {
  anchor: HTMLElement | null; titleId: string; onClose: () => void; onDismiss: () => void;
  className?: string; align?: 'header' | 'anchor'; children: ReactNode;
}) {
  const panel = useRef<HTMLDivElement>(null);
  const callbacks = useRef({ onClose, onDismiss }); callbacks.current = { onClose, onDismiss };
  useLayoutEffect(() => {
    const node = panel.current;
    if (!node) return;
    const viewport = window.visualViewport;
    const place = () => {
      if (anchor && (!anchor.isConnected || !anchor.getClientRects().length)) { callbacks.current.onDismiss(); return; }
      const origin = align === 'header' ? anchor?.closest('.workspace-conversations')?.querySelector('.conversation-reading-header') || anchor : anchor;
      const margin = 8;
      const viewportLeft = viewport?.offsetLeft ?? 0;
      const viewportTop = viewport?.offsetTop ?? 0;
      const width = Math.min(document.documentElement.clientWidth, viewport?.width ?? innerWidth);
      const height = Math.min(document.documentElement.clientHeight, viewport?.height ?? innerHeight);
      const right = viewportLeft + width - margin;
      const bottom = viewportTop + height - margin;
      node.style.maxWidth = Math.max(0, width - 2 * margin) + 'px';
      node.style.maxHeight = Math.max(0, Math.min(640, height - 2 * margin)) + 'px';
      const bounds = origin?.getBoundingClientRect();
      const box = node.getBoundingClientRect();
      const left = align === 'anchor' && bounds && bounds.right + margin + box.width <= right
        ? bounds.right + margin : (bounds?.right ?? right) - box.width;
      node.style.left = Math.max(viewportLeft + margin, Math.min(left, right - box.width)) + 'px';
      node.style.top = Math.max(viewportTop + margin, Math.min((bounds?.bottom ?? 48) + margin, bottom - box.height)) + 'px';
    };
    place();
    const pointer = (event: PointerEvent) => {
      if (!node.contains(event.target as Node) && !anchor?.contains(event.target as Node)) callbacks.current.onDismiss();
    };
    const key = (event: KeyboardEvent) => {
      if (event.key === 'Escape' && !event.defaultPrevented && !event.isComposing
        && (!document.querySelector('dialog:modal') || Boolean(node.closest('dialog:modal')))) {
        event.preventDefault(); event.stopPropagation(); callbacks.current.onClose();
      }
    };
    const observer = new ResizeObserver(place); observer.observe(node);
    viewport?.addEventListener('resize', place); viewport?.addEventListener('scroll', place);
    window.addEventListener('resize', place); window.addEventListener('scroll', place, true);
    document.addEventListener('pointerdown', pointer, true); document.addEventListener('keydown', key);
    return () => {
      viewport?.removeEventListener('resize', place); viewport?.removeEventListener('scroll', place);
      observer.disconnect(); window.removeEventListener('resize', place); window.removeEventListener('scroll', place, true);
      document.removeEventListener('pointerdown', pointer, true); document.removeEventListener('keydown', key);
    };
  }, [anchor, align]);
  return createPortal(<div ref={panel} className={['conversation-details-popover', className].filter(Boolean).join(' ')} role="dialog" aria-labelledby={titleId}
    style={{ left: -9999, top: -9999 }} onBlur={event => {
      if (event.relatedTarget instanceof Node && !event.currentTarget.contains(event.relatedTarget) && !anchor?.contains(event.relatedTarget)) callbacks.current.onDismiss();
    }}>{children}</div>, anchor?.closest('dialog:modal') ?? document.body);
}
