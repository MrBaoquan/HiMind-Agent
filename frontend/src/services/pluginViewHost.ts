import { invoke } from './agentApi';

export type PluginViewMode = 'embedded' | 'detached';
export type PluginViewState = {
  plugin_id: string; view_id: string; instance_id: string;
  presentation: PluginViewMode; visible: boolean; dirty: boolean;
  closed: boolean;
  supported: PluginViewMode[];
};
export type PluginViewBounds = { x: number; y: number; width: number; height: number };
export type PluginViewRequest =
  | { action: 'open'; plugin_id: string; view_id: string; initial_presentation?: PluginViewMode }
  | { action: 'state' | 'attach' | 'detach' | 'focus' | 'reload' | 'close'; instance_id: string }
  | { action: 'place'; instance_id: string; bounds: PluginViewBounds | null };
export const pluginViewHost = (request: PluginViewRequest) => invoke<PluginViewState>('plugin_view_host', {request});

/** Native siblings draw above HTML. Hide before an intersecting HTML overlay opens. */
export function pluginViewBounds(element: HTMLElement | null): PluginViewBounds | null {
  if (!element || document.hidden || !element.checkVisibility()) return null;
  const rect = element.getBoundingClientRect();
  const x = Math.max(0, rect.left), y = Math.max(0, rect.top);
  const right = Math.min(innerWidth, rect.right), bottom = Math.min(innerHeight, rect.bottom);
  if (right - x < 2 || bottom - y < 2) return null;
  for (const overlay of document.querySelectorAll('dialog[open],[role="dialog"],[role="menu"],[data-native-overlay]')) {
    if (element.contains(overlay)) continue;
    const box = overlay.getBoundingClientRect();
    if (box.width && box.height && box.left < right && box.right > x && box.top < bottom && box.bottom > y) return null;
  }
  const ratio = devicePixelRatio || 1;
  return {x: Math.round(x * ratio), y: Math.round(y * ratio), width: Math.round((right - x) * ratio), height: Math.round((bottom - y) * ratio)};
}
