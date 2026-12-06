import { useCallback, useEffect, useState } from 'react';
import { listen } from '@tauri-apps/api/event';
import { agentApi, type ExecutorDirectoryEntry } from './agentApi';

const directoryTtl = 20_000;
let cached: { rows: ExecutorDirectoryEntry[]; at: number } | undefined;
let pending: Promise<ExecutorDirectoryEntry[]> | undefined;

function readDirectory(force: boolean) {
  if (pending) return pending;
  if (!force && cached && Date.now() - cached.at < directoryTtl) return Promise.resolve(cached.rows);
  pending = Promise.resolve().then(() => agentApi.conversationExecutors()).then(rows => {
    cached = { rows, at: Date.now() };
    return rows;
  }).finally(() => { pending = undefined; });
  return pending;
}

export function useExecutorDirectory(active = true) {
  const [rows, setRows] = useState(cached?.rows);
  const [error, setError] = useState(false);
  const refresh = useCallback(async (force = false) => {
    try {
      setRows(await readDirectory(force));
      setError(false);
    } catch {
      setError(true);
    }
  }, []);
  useEffect(() => {
    if (!active) return;
    void refresh();
    let disposed = false;
    let unlisten: (() => void) | undefined;
    // If the event arrived during a passive read, refresh after it settles
    // so an older observation cannot become the new account/profile state.
    const changed = async () => {
      try { await pending; } catch { /* Refresh after the failed observation. */ }
      if (!disposed) void refresh(true);
    };
    void listen('himind:executor-directory-changed', () => void changed()).then(stop => {
      if (disposed) stop();
      else unlisten = stop;
    }).catch(() => {});
    const onFocus = () => { void refresh(); };
    window.addEventListener('focus', onFocus);
    return () => {
      disposed = true;
      unlisten?.();
      window.removeEventListener('focus', onFocus);
    };
  }, [active, refresh]);
  return { rows, error, refresh };
}
