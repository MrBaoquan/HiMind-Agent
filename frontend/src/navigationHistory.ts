import type { NavigationTarget } from './types';

export type NavigationLocation = Omit<Exclude<NavigationTarget, string>, 'navigation'>;
export type NavigationFrame = { target: NavigationLocation; label: string; focus?: { workId?: string; taskId?: string; buttonIndex?: number } };
export type NavigationMode = 'push' | 'root' | 'replace';
export function navigationLocation(target: NavigationTarget): NavigationLocation {
  if (typeof target === 'string') return { page: target };
  const { navigation: _intent, ...location } = target;
  return Object.fromEntries(Object.entries(location).filter(([, value]) => value !== undefined)) as NavigationLocation;
}
export function navigationIdentity(target: NavigationTarget) {
  const { workflowContext: _context, projectName: _name, ...location } = navigationLocation(target);
  if (location.runId) delete location.workflowId;
  if (location.sessionId) delete location.workspace;
  if (location.activityId) location.activitySource ||= 'local';
  return JSON.stringify(location, (_key, value) => value && typeof value === 'object' && !Array.isArray(value) ? Object.fromEntries(Object.entries(value).sort(([left], [right]) => left.localeCompare(right))) : value);
}
export function navigationMode(target: NavigationTarget): NavigationMode {
  if (typeof target === 'string') return 'root';
  return target.navigation || (target.missionId || target.runId || target.activityId || target.sessionId || target.projectId || target.newConversation || target.assetId || target.artifactId || target.helpSource || target.personalChat ? 'push' : 'root');
}
export function advanceNavigation(stack: NavigationFrame[], source: NavigationFrame, destination: NavigationTarget, mode = navigationMode(destination)): NavigationFrame[] {
  if (mode === 'root') return [];
  if (mode === 'replace' || navigationIdentity(source.target) === navigationIdentity(destination)) return stack;
  return [...stack, source].slice(-24);
}
export function popNavigation(stack: NavigationFrame[]) {
  return { frame: stack[stack.length - 1] || null, stack: stack.slice(0, -1) };
}
export function returnToNavigation(stack: NavigationFrame[], page: NavigationLocation['page'], accept: (frame: NavigationFrame) => boolean = () => true) {
  let index = stack.length - 1;
  while (index >= 0 && (stack[index].target.page !== page || !accept(stack[index]))) index -= 1;
  return index < 0 ? { frame: null, stack } : { frame: stack[index], stack: stack.slice(0, index) };
}
