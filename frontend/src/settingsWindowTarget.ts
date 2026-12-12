import { SETTINGS_CATALOG } from './settingsCatalog.ts';
import { settingsRailNavigation, settingsRoute } from './settingsRoutes.ts';
import type { AiConnectionsTab } from './pages/aiConnectionsTabs';

/** Cold bootstrap and warm-window events use the same canonical field route. */
export function settingsWindowTarget(raw: { panel?: string | null; section?: string | null; tab?: string | null; aiTab?: string | null; field?: string | null }) {
  const field = SETTINGS_CATALOG.find(item => item.id === raw.field);
  const fieldRoute = field ? settingsRailNavigation(field.key) : null;
  const route = settingsRoute(fieldRoute ? { panel: fieldRoute.panel, section: fieldRoute.section, tab: field?.tab || fieldRoute.tab } : raw);
  const requestedAiTab = field?.aiTab || raw.aiTab;
  const aiTab: AiConnectionsTab = requestedAiTab === 'services' || requestedAiTab === 'gateway' || requestedAiTab === 'routes' || requestedAiTab === 'acp' ? requestedAiTab : 'mcp';
  return { ...route, aiTab, field: raw.field || undefined };
}
