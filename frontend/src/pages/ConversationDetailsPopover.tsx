import { useLayoutEffect, useRef, type ReactNode } from 'react';
import { createPortal } from 'react-dom';

/** Session metadata is a transient surface and never takes a transcript column. */
export function ConversationDetailsPopover({ anchor, titleId, onClose, onDismiss, children }: {
  anchor: HTMLElement | null; titleId: string; onClose: () => void; onDismiss: () => void; children: ReactNode;
}) {
  const panel = useRef<HTMLDivElement>(null);
  const callbacks = useRef({ onClose, onDismiss }); callbacks.current = { onClose, onDismiss };
  useLayoutEffect(() => {
    const node = panel.current;
    if (!node) return;
    const place = () => {
      const origin = anchor?.closest('.workspace-conversations')?.querySelector('.conversation-reading-header') || anchor;
      const bounds = origin?.getBoundingClientRect(), box = node.getBoundingClientRect();
      node.style.left = Math.max(8, Math.min((bounds?.right ?? innerWidth - 8) - box.width, innerWidth - box.width - 8)) + 'px';
      node.style.top = Math.max(8, Math.min((bounds?.bottom ?? 48) + 8, innerHeight - box.height - 8)) + 'px';
    };
    place();
    const pointer = (event: PointerEvent) => {
      if (!node.contains(event.target as Node) && !anchor?.contains(event.target as Node)) callbacks.current.onDismiss();
    };
    const key = (event: KeyboardEvent) => {
      if (event.key === 'Escape' && !event.defaultPrevented && !event.isComposing) {
        event.preventDefault(); event.stopPropagation(); callbacks.current.onClose();
      }
    };
    const observer = new ResizeObserver(place); observer.observe(node);
    window.addEventListener('resize', place); window.addEventListener('scroll', place, true);
    document.addEventListener('pointerdown', pointer, true); document.addEventListener('keydown', key);
    return () => {
      observer.disconnect(); window.removeEventListener('resize', place); window.removeEventListener('scroll', place, true);
      document.removeEventListener('pointerdown', pointer, true); document.removeEventListener('keydown', key);
    };
  }, [anchor]);
  return createPortal(<div ref={panel} className="conversation-details-popover" role="dialog" aria-labelledby={titleId}
    style={{ left: -9999, top: -9999 }} onBlur={event => {
      if (event.relatedTarget instanceof Node && !event.currentTarget.contains(event.relatedTarget) && !anchor?.contains(event.relatedTarget)) callbacks.current.onDismiss();
    }}>{children}</div>, document.body);
}
