import type { PageKey } from './types';

export const GLOBAL_PINS_KEY = 'himind.navigation.pins.v1';
export const PROJECT_SECTIONS_KEY = 'himind.navigation.project-sections.v1';
export const CORE_GLOBAL_ENTRIES: PageKey[] = ['builtin-ai', 'schedules', 'workflows'];
export const DEFAULT_GLOBAL_PINS: PageKey[] = ['plugin-apps','installed'];
const pinKeys = new Set<PageKey>(['work','tasks','results','personal-chat','workspaces','plugin-apps','installed','extensions','development']);

export function normalizeGlobalPins(value: unknown): PageKey[] {
  if (!Array.isArray(value)) return [...DEFAULT_GLOBAL_PINS];
  return [...new Set(value.filter((key): key is PageKey => typeof key === 'string' && pinKeys.has(key as PageKey)))];
}

export type ProjectSection = { id: string; name: string; collapsed: boolean };
export type ProjectSections = { sections: ProjectSection[]; assignments: Record<string, string> };
export const EMPTY_PROJECT_SECTIONS: ProjectSections = { sections: [], assignments: {} };
export function sectionName(value: string) { return value.trim().replace(/\s+/g, ' ').slice(0, 40); }
export function normalizeProjectSections(value: unknown): ProjectSections {
  if (!value || typeof value !== 'object') return { sections: [], assignments: {} };
  const raw = value as Record<string, unknown>, ids = new Set<string>(), names = new Set<string>();
  const sections: ProjectSection[] = [];
  for (const item of Array.isArray(raw.sections) ? raw.sections : []) {
    if (!item || typeof item !== 'object' || typeof item.id !== 'string' || typeof item.name !== 'string') continue;
    const name = sectionName(item.name);
    if (!name || !item.id || ids.has(item.id) || names.has(name) || sections.length >= 32) continue;
    ids.add(item.id); names.add(name); sections.push({ id: item.id, name, collapsed: item.collapsed === true });
  }
  const assignments = Object.fromEntries(Object.entries(raw.assignments && typeof raw.assignments === 'object' ? raw.assignments : {})
    .filter(([key, id]) => key && typeof id === 'string' && ids.has(id)));
  return { sections, assignments };
}
export function removeProjectSection(current: ProjectSections, id: string): ProjectSections {
  return { sections: current.sections.filter(section => section.id !== id),
    assignments: Object.fromEntries(Object.entries(current.assignments).filter(([, group]) => group !== id)) };
}
