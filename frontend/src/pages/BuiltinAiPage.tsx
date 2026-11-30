import { useState } from 'react';
import type { BuiltinAiWorkspaceTarget } from '../services/agentApi';
import { BuiltinAiProjectConversations } from './BuiltinAiProjectConversations';

type BuiltinAiPageProps = {
  active: boolean;
  workspaceTarget: BuiltinAiWorkspaceTarget;
  workspaceRequestRevision: number;
  onOpenWorkflowRun?: (id: string) => void;
  onManageProject?: (id: string) => void;
  onProjectChange?: (id: string) => void;
};

const lastProjectKey = 'himind.conversation.last-project.v1';

export function BuiltinAiPage({ active, workspaceTarget, workspaceRequestRevision, onOpenWorkflowRun, onManageProject, onProjectChange }: BuiltinAiPageProps) {
  const requestKey = JSON.stringify([workspaceRequestRevision, workspaceTarget?.kind, workspaceTarget?.path, workspaceTarget?.kind === 'project' ? workspaceTarget.projectId : null]);
  const [selection, setSelection] = useState<{ request: string; project: string } | null>(null);
  const [lastProject, setLastProject] = useState(() => {
    try { return window.localStorage.getItem(lastProjectKey) || ''; }
    catch { return ''; }
  });
  const manuallySelected = selection?.request === requestKey;
  const initialProject = workspaceTarget ? (workspaceTarget.kind === 'project' ? workspaceTarget.projectId : '') : lastProject;

  function chooseProject(project: string) {
    setSelection({ request: requestKey, project });
    setLastProject(project);
    onProjectChange?.(project);
    try { window.localStorage.setItem(lastProjectKey, project); }
    catch { /* Navigation remains available when storage is disabled. */ }
  }

  return <section className="builtin-ai-page" aria-label="AI 对话">
    <BuiltinAiProjectConversations
      active={active}
      requestKey={requestKey}
      chooseUniqueProject={!workspaceTarget && !manuallySelected}
      projectId={manuallySelected ? selection.project : initialProject}
      workspacePath={manuallySelected ? undefined : workspaceTarget?.path}
      onProjectChange={chooseProject}
      onOpenWorkflowRun={onOpenWorkflowRun}
      onManageProject={onManageProject}
    />
  </section>;
}
