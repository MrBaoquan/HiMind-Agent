import { useState } from 'react';
import type { BuiltinAiWorkspaceTarget } from '../services/agentApi';
import { BuiltinAiProjectConversations } from './BuiltinAiProjectConversations';

type BuiltinAiPageProps = {
  active: boolean;
  workspaceTarget: BuiltinAiWorkspaceTarget;
  workspaceRequestRevision: number;
  onOpenHelp?: () => void;
};

export function BuiltinAiPage({ active, workspaceTarget, workspaceRequestRevision, onOpenHelp }: BuiltinAiPageProps) {
  const requestKey = JSON.stringify([workspaceRequestRevision, workspaceTarget?.kind, workspaceTarget?.path, workspaceTarget?.kind === 'project' ? workspaceTarget.projectId : null]);
  const [selection, setSelection] = useState<{ request: string; project: string } | null>(null);
  const manuallySelected = selection?.request === requestKey;
  return <section className="builtin-ai-page" aria-label="AI 对话">
    {active ? <BuiltinAiProjectConversations
      key={requestKey}
      projectId={manuallySelected ? selection.project : workspaceTarget?.kind === 'project' ? workspaceTarget.projectId : ''}
      workspacePath={manuallySelected ? undefined : workspaceTarget?.path}
      onProjectChange={project => setSelection({ request: requestKey, project })}
      onOpenHelp={onOpenHelp}
    /> : null}
  </section>;
}
