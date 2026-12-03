export const PLUGIN_APP_PINS_KEY = 'himind.plugin-applications.pins.v1';
export const PLUGIN_APP_USAGE_KEY = 'himind.quick-access.usage';
export type PluginApplicationUsage = Record<string, { count: number; lastUsed: number }>;
export function normalizePluginPins(value: unknown): string[] {
  return Array.isArray(value) ? [...new Set(value.filter((item): item is string => typeof item === 'string' && item.length > 0))] : [];
}
export function migratePluginPins(favorites: unknown, hidden: unknown): string[] {
  const excluded = new Set(normalizePluginPins(hidden));
  return normalizePluginPins(favorites).filter(key => !excluded.has(key));
}
export function normalizePluginUsage(value: unknown): PluginApplicationUsage {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return {};
  return Object.fromEntries(Object.entries(value).flatMap(([key, raw]) => {
    if (!raw || typeof raw !== 'object') return [];
    const { count, lastUsed } = raw as { count?: unknown; lastUsed?: unknown };
    const number = Number(count), stamp = Number(lastUsed);
    return Number.isFinite(number) && number > 0 ? [[key, { count: Math.min(Math.floor(number),9999), lastUsed: Number.isFinite(stamp) ? stamp : 0 }]] : [];
  }));
}
