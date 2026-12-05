import { useEffect, useRef } from 'react';
import { managedSessions, type ManagedEventPage } from '../services/managedSessions';

const INTENT_DELAY = 150;
const MAX_AGE = 1500;
type Target = { project: string; session: string; anchor?: number };
type HeldRead = Target & {
  started: number;
  read: Promise<ManagedEventPage | undefined>;
};

export function useConversationIntentPrefetch(project: string, active: boolean) {
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const held = useRef<HeldRead | undefined>(undefined);
  const inFlight = useRef(false);
  const scope = useRef({ project, active });
  scope.current = { project, active };
  useEffect(() => () => {
    clearTimeout(timer.current);
    held.current = undefined;
  }, [project, active]);

  const same = (entry: HeldRead | undefined, session: string, anchor?: number) =>
    entry?.session === session && entry.project === project && entry.anchor === anchor
      && Date.now() - entry.started < MAX_AGE;

  function start(session: string, anchor?: number) {
    if (inFlight.current || !scope.current.active || scope.current.project !== project || document.hidden
      || same(held.current, session, anchor)) return;
    const cursor = anchor ? session + ':' + Math.max(0, anchor - 24) : undefined;
    inFlight.current = true;
    const read = managedSessions.events(session, cursor, anchor ? 'after' : 'latest', 100)
      .catch(() => undefined)
      .finally(() => { inFlight.current = false; });
    held.current = { project, session, anchor, started: Date.now(), read };
  }

  return {
    hover(session: string, anchor?: number) {
      clearTimeout(timer.current);
      timer.current = setTimeout(() => start(session, anchor), INTENT_DELAY);
    },
    cancelHover() {
      clearTimeout(timer.current);
    },
    press(session: string, anchor?: number) {
      clearTimeout(timer.current);
      start(session, anchor);
    },
    take(session: string, anchor?: number) {
      clearTimeout(timer.current);
      const candidate = held.current;
      held.current = undefined;
      return same(candidate, session, anchor) ? candidate?.read : undefined;
    },
  };
}
