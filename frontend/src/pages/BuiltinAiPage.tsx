import { useState } from 'react';
import type { BuiltinAiWorkspaceTarget } from '../services/agentApi';
import { BuiltinAiProjectConversations } from './BuiltinAiProjectConversations';

type BuiltinAiPageProps = {
  onOpenHelp?: () => void;
  active: boolean;
  workspaceTarget: BuiltinAiWorkspaceTarget;
  workspaceRequestRevision: number;
  onOpenWorkflowRun?: (id: string) => void;
};

const lastProjectKey = 'himind.conversation.last-project.v1';

export function BuiltinAiPage({ active, workspaceTarget, workspaceRequestRevision, onOpenHelp, onOpenWorkflowRun }: BuiltinAiPageProps) {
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
    try { window.localStorage.setItem(lastProjectKey, project); }
    catch { /* Navigation remains available when storage is disabled. */ }
  }

  return <section className="builtin-ai-page" aria-label="AI 对话">
    {active ? <BuiltinAiProjectConversations
      key={requestKey}
      projectId={manuallySelected ? selection.project : initialProject}
      workspacePath={manuallySelected ? undefined : workspaceTarget?.path}
      onProjectChange={chooseProject}
      onOpenHelp={onOpenHelp}
      onOpenWorkflowRun={onOpenWorkflowRun}
    /> : null}
  </section>;
}
