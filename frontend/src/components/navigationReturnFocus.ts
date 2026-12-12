import type { NavigationFrame } from '../navigationHistory';

/** Wait for a restored lazy page; a subsequent navigation cancels this work. */
export function restoreNavigationFocus(frame: NavigationFrame): () => void {
  if (!frame.focus?.workId && !frame.focus?.taskId) return () => {};
  const attribute = frame.focus.workId ? 'data-work-id' : 'data-task-id';
  const id = frame.focus.workId || frame.focus.taskId || '';
  let stopped = false;
  let animation = 0;
  const observer = new MutationObserver(() => schedule());
  const cleanup = () => { stopped = true; observer.disconnect(); window.clearTimeout(timeout); window.cancelAnimationFrame(animation); };
  const restore = () => {
    if (stopped) return;
    const row = [...document.querySelectorAll<HTMLElement>(`[${attribute}="${CSS.escape(id)}"]`)].find(element => element.getClientRects().length);
    if (!row) return;
    const target = row.matches('button') ? row : row.querySelectorAll<HTMLElement>('button')[frame.focus?.buttonIndex || 0];
    if (!target) return;
    target.focus({ preventScroll: true }); cleanup();
  };
  const schedule = () => { window.cancelAnimationFrame(animation); animation = window.requestAnimationFrame(() => { animation = window.requestAnimationFrame(restore); }); };
  const timeout = window.setTimeout(cleanup, 1500);
  observer.observe(document.body, { subtree: true, childList: true, attributes: true, attributeFilter: ['hidden', 'class'] });
  schedule();
  return cleanup;
}
