import { useEffect, useRef } from 'react';
import { useNavigationPreference } from '../components/useNavigationPreference';
import { managedSessions } from '../services/managedSessions';
import { conversationDraftsProtectedFromArchive } from './managedConversationUiState';

const archiveKey = 'conversation.archive-after-days';
const interval = 15 * 60 * 1000;
function normalizeDays(value: unknown): 0 | 7 | 30 {
  return value === 7 || value === 30 ? value : 0;
}

export function useConversationArchivePreference() {
  return useNavigationPreference(archiveKey, normalizeDays);
}

export function useConversationAutoArchive(enabled: boolean, archived: (count: number) => void) {
  const { value: days } = useConversationArchivePreference();
  const callback = useRef(archived);
  callback.current = archived;
  useEffect(() => {
    if (!enabled || !days) return;
    let disposed = false;
    let busy = false;
    let cursor: string | undefined;
    const run = async () => {
      if (disposed || busy || !navigator.locks) return;
      busy = true;
      try {
        await navigator.locks.request(archiveKey, { ifAvailable: true }, async lock => {
          if (!lock || disposed) return;
          let total = 0;
          for (let page = 0; page < 4 && !disposed; page += 1) {
            const { session_ids } = await managedSessions.archiveCandidates(days, cursor);
            if (disposed) break;
            cursor = session_ids.length === 24 ? session_ids[session_ids.length - 1] : undefined;
            if (session_ids.length) {
              const protectedIds = conversationDraftsProtectedFromArchive(session_ids);
              if (disposed || normalizeDays(JSON.parse(localStorage.getItem(archiveKey) || 'null')) !== days) break;
              const result = await managedSessions.archiveCompleted(session_ids, protectedIds, true, days);
              total += result.eligible.length;
            }
            if (!cursor) break;
          }
          if (total && !disposed) {
            window.dispatchEvent(new Event('conversation:archived'));
            callback.current(total);
          }
        });
      } catch {
        // A later wake retries the policy without discarding any unsaved state.
        cursor = undefined;
      } finally {
        busy = false;
      }
    };
    const startup = window.setTimeout(() => void run(), 3000);
    const timer = window.setInterval(() => void run(), interval);
    return () => {
      disposed = true;
      window.clearTimeout(startup);
      window.clearInterval(timer);
    };
  }, [enabled, days]);
}
