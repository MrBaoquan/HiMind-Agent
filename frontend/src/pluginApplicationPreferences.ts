import type { PluginViewMode } from './services/pluginViewHost';

export const PLUGIN_APP_PINS_KEY = 'himind.plugin-applications.pins.v1';
export const PLUGIN_APP_USAGE_KEY = 'himind.quick-access.usage';
export const PLUGIN_APP_DEFAULTS_KEY = 'himind.plugin-applications.defaults.v1';
export type PluginApplicationUsage = Record<string, { count: number; lastUsed: number }>;
export type PluginApplicationDefaults = Record<string, { view?: string; mode?: PluginViewMode }>;

function pluginId(key: string) { return key.split(':', 1)[0]; }

export function normalizePluginPins(value: unknown): string[] {
  return Array.isArray(value) ? [...new Set(value.flatMap(item =>
    typeof item === 'string' && pluginId(item) ? [pluginId(item)] : []))] : [];
}
export function migratePluginPins(favorites: unknown, hidden: unknown): string[] {
  const excluded = new Set(Array.isArray(hidden) ? hidden : []);
  return normalizePluginPins(Array.isArray(favorites) ? favorites.filter(key => !excluded.has(key)) : []);
}
export function normalizePluginDefaults(value: unknown): PluginApplicationDefaults {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return {};
  return Object.fromEntries(Object.entries(value).flatMap(([key, item]) => {
    if (!item || typeof item !== 'object') return [];
    const { view, mode } = item as { view?: unknown; mode?: unknown };
    const preference: PluginApplicationDefaults[string] = {
      ...(typeof view === 'string' && view ? { view } : {}),
      ...(mode === 'embedded' || mode === 'detached' ? { mode } : {}),
    };
    return preference.view || preference.mode ? [[key, preference]] : [];
  }));
}
export function normalizePluginUsage(value: unknown): PluginApplicationUsage {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return {};
  const entries = new Map<string, PluginApplicationUsage[string]>();
  for (const [key, raw] of Object.entries(value)) {
    if (!raw || typeof raw !== 'object') continue;
    const { count, lastUsed } = raw as { count?: unknown; lastUsed?: unknown };
    const number = Number(count), stamp = Number(lastUsed);
    const id = pluginId(key);
    if (!id || !Number.isFinite(number) || number <= 0) continue;
    const previous = entries.get(id);
    entries.set(id, { count: Math.min(Math.floor(number) + (previous?.count ?? 0), 9999),
      lastUsed: Math.max(Number.isFinite(stamp) ? stamp : 0, previous?.lastUsed ?? 0) });
  }
  return Object.fromEntries(entries);
}
