export type VisualStyle = 'himind' | 'graphite' | 'paper';
export type ColorMode = 'system' | 'light' | 'dark';
export type InformationDensity = 'compact' | 'comfortable';
export type ConversationFontSize = 14 | 16 | 18;

export type AppearancePreferences = {
  schemaVersion: 2;
  styleId: VisualStyle;
  colorMode: ColorMode;
  density: InformationDensity;
  conversationFontSize: ConversationFontSize;
};
export type AppearancePatch = Partial<Omit<AppearancePreferences, 'schemaVersion'>>;

export const APPEARANCE_KEY = 'himind.appearance.v2';
export const LEGACY_THEME_KEY = 'himind.appearance.theme';
export const DEFAULT_APPEARANCE: Readonly<AppearancePreferences> = Object.freeze({
  schemaVersion: 2, styleId: 'himind', colorMode: 'system', density: 'compact', conversationFontSize: 16,
});

export function normalizeAppearance(value: unknown, legacyMode?: unknown): AppearancePreferences {
  const input = value && typeof value === 'object' && !Array.isArray(value) ? value as Record<string, unknown> : {};
  const mode = input.colorMode ?? legacyMode;
  return {
    schemaVersion: 2,
    styleId: input.styleId === 'graphite' || input.styleId === 'paper' ? input.styleId : 'himind',
    colorMode: mode === 'light' || mode === 'dark' ? mode : 'system',
    density: input.density === 'comfortable' ? 'comfortable' : 'compact',
    conversationFontSize: input.conversationFontSize === 14 || input.conversationFontSize === 18 ? input.conversationFontSize : 16,
  };
}

export function decodeAppearance(serialized: string | null, legacyMode?: unknown): AppearancePreferences {
  try { return normalizeAppearance(serialized ? JSON.parse(serialized) : null, legacyMode); }
  catch { return normalizeAppearance(null, legacyMode); }
}

export function sameAppearance(left: AppearancePreferences, right: AppearancePreferences) {
  return left.styleId === right.styleId && left.colorMode === right.colorMode
    && left.density === right.density && left.conversationFontSize === right.conversationFontSize;
}
