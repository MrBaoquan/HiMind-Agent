import { useEffect, useState } from 'react';
import { APPEARANCE_KEY, LEGACY_THEME_KEY, DEFAULT_APPEARANCE, decodeAppearance, normalizeAppearance, sameAppearance } from './model';
import type { AppearancePatch, AppearancePreferences } from './model';

export type AppearanceSnapshot = { preferences: AppearancePreferences; saving: boolean; error: string };
export type AppearancePersistence = {
  load: () => Promise<unknown>;
  save: (patch: AppearancePatch) => Promise<unknown>;
  initialize?: (preferences: AppearancePreferences) => Promise<unknown>;
  subscribe?: (receive: (value: unknown) => void) => Promise<() => void>;
};

const listeners = new Set<() => void>();
let snapshot: AppearanceSnapshot = { preferences: { ...DEFAULT_APPEARANCE }, saving: false, error: '' };
let initialized = false;
let persistence: AppearancePersistence | undefined;
let localRevision = 0;
let writeQueue = Promise.resolve();
let hostPreferences = snapshot.preferences;
let hostRevision = -1;
const pendingPatches = new Map<number, { patch: AppearancePatch; failed: boolean }>();
const preferenceKeys = ['styleId', 'colorMode', 'density', 'conversationFontSize'] as const;

function cachedPreferences() {
  try { return decodeAppearance(localStorage.getItem(APPEARANCE_KEY), localStorage.getItem(LEGACY_THEME_KEY)); }
  catch { return { ...DEFAULT_APPEARANCE }; }
}

function apply(preferences: AppearancePreferences, systemPaletteChanged = false) {
  if (typeof document === 'undefined') return;
  const root = document.documentElement;
  // Commit the palette in one style pass. Ordinary control transitions would
  // otherwise blend the old background with the new foreground for ~100ms.
  const paletteChanged = systemPaletteChanged || Boolean(root.dataset.visualStyle &&
    (root.dataset.visualStyle !== preferences.styleId || root.dataset.colorMode !== preferences.colorMode));
  if (paletteChanged) root.dataset.appearanceChanging = '';
  root.dataset.visualStyle = preferences.styleId;
  root.dataset.density = preferences.density;
  root.dataset.colorMode = preferences.colorMode;
  root.style.colorScheme = preferences.colorMode === 'system' ? 'light dark' : preferences.colorMode;
  root.style.setProperty('--conversation-font-size', `${preferences.conversationFontSize}px`);
  if (preferences.colorMode === 'system') delete root.dataset.appTheme;
  else root.dataset.appTheme = preferences.colorMode;
  if (paletteChanged) {
    void root.offsetHeight;
    delete root.dataset.appearanceChanging;
  }
}

function publish(next: AppearanceSnapshot) {
  snapshot = next;
  apply(next.preferences);
  listeners.forEach(listener => listener());
}

function cache(preferences: AppearancePreferences) {
  localStorage.setItem(APPEARANCE_KEY, JSON.stringify(preferences));
  localStorage.setItem(LEGACY_THEME_KEY, preferences.colorMode);
}

function receiveHost(value: unknown, acknowledgment?: number) {
  if (acknowledgment !== undefined) {
    const acknowledged = pendingPatches.get(acknowledgment)?.patch;
    pendingPatches.delete(acknowledgment);
    // A newer successful edit supersedes a failed earlier edit of the same field.
    // Keep earlier failures of unrelated fields available for retry.
    if (acknowledged) for (const [id, item] of pendingPatches) {
      if (id >= acknowledgment) continue;
      for (const key of preferenceKeys) if (key in acknowledged) delete item.patch[key];
      if (!Object.keys(item.patch).length) pendingPatches.delete(id);
    }
  }
  const rawRevision = value && typeof value === 'object' ? (value as Record<string, unknown>).revision : undefined;
  const revision = typeof rawRevision === 'number' && Number.isSafeInteger(rawRevision) ? rawRevision : hostRevision + 1;
  if (revision >= hostRevision) {
    hostPreferences = normalizeAppearance(value);
    hostRevision = revision;
  }
  const pending = [...pendingPatches.values()];
  const preferences = normalizeAppearance(Object.assign({}, hostPreferences, ...pending.map(item => item.patch)));
  try { cache(preferences); } catch { /* The host is the persistent owner. */ }
  publish({ preferences, saving: pending.some(item => !item.failed), error: pending.some(item => item.failed) ? '外观已应用，保存失败；请重试。' : '' });
}

export function initializeAppearance() {
  if (initialized || typeof window === 'undefined') return;
  initialized = true;
  const bootstrap = (window as Window & { __HIMIND_APPEARANCE__?: unknown }).__HIMIND_APPEARANCE__;
  const preferences = bootstrap && typeof bootstrap === 'object' ? normalizeAppearance(bootstrap) : cachedPreferences();
  hostPreferences = preferences;
  if (bootstrap && typeof bootstrap === 'object') {
    const revision = (bootstrap as Record<string, unknown>).revision;
    if (typeof revision === 'number' && Number.isSafeInteger(revision) && revision >= 0) hostRevision = revision;
  }
  publish({ preferences, saving: false, error: '' });
  window.matchMedia('(prefers-color-scheme: dark)').addEventListener('change', () => {
    if (snapshot.preferences.colorMode === 'system') apply(snapshot.preferences, true);
  });
  window.addEventListener('storage', event => {
    if (persistence) return;
    if (event.key === LEGACY_THEME_KEY && event.newValue !== snapshot.preferences.colorMode) {
      updateAppearance({ colorMode: event.newValue === 'dark' || event.newValue === 'light' ? event.newValue : 'system' });
    } else if (event.key === APPEARANCE_KEY || event.key === null) {
      const preferences = cachedPreferences();
      if (!sameAppearance(preferences, snapshot.preferences)) publish({ preferences, saving: false, error: '' });
    }
  });
  window.addEventListener('himind:appearance', event => {
    const mode = (event as CustomEvent<unknown>).detail;
    if (mode === 'system' || mode === 'light' || mode === 'dark') updateAppearance({ colorMode: mode });
  });
}

export function updateAppearance(patch: AppearancePatch) {
  initializeAppearance();
  const base = persistence || snapshot.error ? snapshot.preferences : cachedPreferences();
  const failed = [...pendingPatches].filter(([, item]) => item.failed);
  const requested = Object.assign({}, ...failed.map(([, item]) => item.patch), patch) as AppearancePatch;
  const preferences = normalizeAppearance({ ...base, ...requested });
  if (sameAppearance(preferences, snapshot.preferences) && !snapshot.error) return;
  const revision = ++localRevision;
  let cacheError = '';
  try { cache(preferences); } catch { cacheError = '外观已应用，暂时无法保存本机偏好。'; }
  publish({ preferences, saving: Boolean(persistence), error: cacheError });
  if (!persistence) return;
  const adapter = persistence;
  const normalizedPatch = Object.fromEntries(preferenceKeys.filter(key => key in requested).map(key => [key, preferences[key]])) as AppearancePatch;
  failed.forEach(([id]) => pendingPatches.delete(id));
  pendingPatches.set(revision, { patch: normalizedPatch, failed: false });
  writeQueue = writeQueue.catch(() => {}).then(async () => {
    try {
      const stored = await adapter.save(normalizedPatch);
      if (adapter === persistence) receiveHost(stored, revision);
    } catch {
      const item = pendingPatches.get(revision);
      if (item) item.failed = true;
      if (adapter === persistence) publish({ preferences: snapshot.preferences, saving: [...pendingPatches.values()].some(item => !item.failed), error: '外观已应用，保存失败；请重试。' });
    }
  });
}

export async function attachAppearancePersistence(adapter: AppearancePersistence) {
  initializeAppearance();
  persistence = adapter;
  try {
    const stop = await adapter.subscribe?.(value => receiveHost(value));
    const stored = await adapter.load();
    if (stored && typeof stored === 'object') {
      receiveHost(stored);
    } else {
      receiveHost(await (adapter.initialize ? adapter.initialize(snapshot.preferences) : adapter.save(snapshot.preferences)));
    }
    return stop;
  } catch {
    publish({ ...snapshot, error: '正在使用已保存的外观，暂时无法读取共享配置。' });
  }
}

export function useAppearance() {
  initializeAppearance();
  const [value, setValue] = useState(snapshot);
  useEffect(() => {
    const receive = () => setValue(snapshot);
    listeners.add(receive);
    receive();
    return () => { listeners.delete(receive); };
  }, []);
  return { ...value, updateAppearance };
}
