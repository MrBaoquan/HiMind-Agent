import { SETTINGS_CATALOG } from './settingsCatalog.ts';
import { isExecutorSettingsField } from './pages/aiConnectionsTabs.ts';
import { settingsRailNavigation, settingsRoute } from './settingsRoutes.ts';

/** Cold bootstrap and warm-window events use the same canonical field route. */
export function settingsWindowTarget(raw: { panel?: string | null; section?: string | null; tab?: string | null; aiTab?: string | null; field?: string | null }) {
  const field = SETTINGS_CATALOG.find(item => item.id === raw.field);
  const fieldRoute = field ? settingsRailNavigation(field.key) : null;
  const route = settingsRoute(fieldRoute ? {
    ...fieldRoute, tab: field?.tab || fieldRoute.tab, aiTab: field?.aiTab || fieldRoute.aiTab,
  } : raw.field && isExecutorSettingsField(raw.field) ? { panel: 'ai', aiTab: 'acp' } : raw);
  return { ...route, field: raw.field || undefined };
}
