import { useEffect, useRef } from 'react';
import { isGlobalSearchShortcut } from './model';
export function useGlobalSearchShortcut(enabled: boolean, onOpen: () => void) {
  const open = useRef(onOpen); open.current = onOpen;
  useEffect(() => {
    if (!enabled) return;
    const keydown = (event: KeyboardEvent) => {
      const editable = event.target instanceof Element && Boolean(event.target.closest('input,textarea,select,[contenteditable="true"],[role="textbox"]'));
      const modal = [...document.querySelectorAll('dialog[open],[aria-modal="true"]')].some(element => element.getClientRects().length > 0);
      if (isGlobalSearchShortcut(event, editable, modal)) { event.preventDefault(); open.current(); }
    };
    window.addEventListener('keydown', keydown); return () => window.removeEventListener('keydown', keydown);
  }, [enabled]);
}
