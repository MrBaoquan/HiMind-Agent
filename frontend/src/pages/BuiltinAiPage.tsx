import { useState } from 'react';
import type { BuiltinAiWorkspaceTarget } from '../services/agentApi';
import { BuiltinAiProjectConversations } from './BuiltinAiProjectConversations';
import type { NavigationTarget } from '../types';
import type { ConversationWorkSnapshot } from '../work/conversationActions';

type BuiltinAiPageProps = {
  active: boolean;
  conversationStates?: ConversationWorkSnapshot | null;
  workspaceTarget: BuiltinAiWorkspaceTarget;
  workspaceRequestRevision: number;
  newConversationRequest?: number;
  workItemRequest?: string;
  onOpenWorkflowRun?: (id: string) => void;
  onOpenWorkflow?: (workflow: import('./ConversationCapabilities').ConversationWorkflowSelection) => void;
  onManageSkills?: () => void;
  onManageProject?: (id: string) => void;
  onOpenMission?: (id: string) => void;
  onBackToProjectActivity?: () => void;
  onProjectChange?: (id: string) => void;
  onLocationChange?: (target: NavigationTarget) => void;
};

const lastProjectKey = 'himind.conversation.last-project.v1';

export function BuiltinAiPage({ active, conversationStates, workspaceTarget, workspaceRequestRevision, newConversationRequest = 0, workItemRequest, onOpenWorkflowRun, onOpenWorkflow, onManageSkills, onManageProject, onOpenMission, onBackToProjectActivity, onProjectChange, onLocationChange }: BuiltinAiPageProps) {
  const requestKey = JSON.stringify([workspaceRequestRevision, newConversationRequest, workspaceTarget?.kind, workspaceTarget?.path, workspaceTarget?.kind === 'project' ? workspaceTarget.projectId : null]);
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
      conversationStates={conversationStates}
      requestKey={requestKey}
      draftRequestKey={String(newConversationRequest)}
      requestDraft={newConversationRequest > 0 && !manuallySelected && !(workspaceTarget?.kind === 'project' && workspaceTarget.sessionId)}
      workItemRequest={manuallySelected ? undefined : workItemRequest}
      chooseUniqueProject={!workspaceTarget && !manuallySelected}
      projectId={manuallySelected ? selection.project : initialProject}
      workspacePath={manuallySelected ? undefined : workspaceTarget?.path}
      sessionId={!manuallySelected && workspaceTarget?.kind === 'project' ? workspaceTarget.sessionId : undefined}
      actionTarget={!manuallySelected && workspaceTarget?.kind === 'project' && workspaceTarget.sessionId ? workspaceTarget.action : undefined}
      messageSequence={!manuallySelected && workspaceTarget?.kind === 'project' ? workspaceTarget.messageSequence : undefined}
      onProjectChange={chooseProject}
      onOpenWorkflowRun={onOpenWorkflowRun}
      onOpenWorkflow={onOpenWorkflow}
      onManageSkills={onManageSkills}
      onManageProject={onManageProject}
      onOpenMission={onOpenMission}
      onBackToProjectActivity={onBackToProjectActivity}
      onLocationChange={onLocationChange}
    />
  </section>;
}
