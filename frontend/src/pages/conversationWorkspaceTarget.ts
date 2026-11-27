import type { WorkspaceRegistryBinding, WorkspaceRegistrySnapshot } from '../services/agentApi';

export function conversationPathKey(path?: string | null): string {
  const value = (path || '').trim().replace(/\\/g, '/').replace(/\/+$/, '');
  return /^[a-z]:\//i.test(value) || value.startsWith('//') ? value.toLowerCase() : value;
}

/** Resolve an explicit directory through an existing registration, without creating a project. */
export function conversationWorkspaceBinding(registry: WorkspaceRegistrySnapshot | null, workspacePath?: string, projectId?: string): WorkspaceRegistryBinding | undefined {
  const requested = conversationPathKey(workspacePath);
  if (!registry || !requested || requested.split('/').some(part => part === '.' || part === '..')) return undefined;
  return registry.workspaces.filter(binding => {
    if (projectId && binding.project_id !== projectId) return false;
    const root = conversationPathKey(binding.path);
    return root && (requested === root || requested.startsWith(root + '/'));
  }).sort((left, right) => conversationPathKey(right.path).length - conversationPathKey(left.path).length)[0];
}
