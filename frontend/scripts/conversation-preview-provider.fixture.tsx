import React, { useState } from 'react';
import { createRoot } from 'react-dom/client';
import { agentApi } from '../src/services/agentApi';
import { ConversationManagedPreview } from '../src/pages/ConversationManagedPreview';
import type { ConversationWorkspaceState, ManagedPreviewBinding } from '../src/pages/ConversationWorkspace';

const workspace = 'F:\\ProviderFixtures\\Documentation';
const preview = 'Documentation Product';
const viewId = 'documentation.preview';
const fixtureWorkspace = workspace.split(String.fromCharCode(92)).join('/');
const artifactPath = `${fixtureWorkspace.replaceAll('/', String.fromCharCode(92))}${String.fromCharCode(92)}artifacts${String.fromCharCode(92)}web`;
const operations: string[] = [];

agentApi.workspaceRegistry = async () => ({
  projects: [{ id: 'docs', name: 'Documentation' }],
  workspaces: [{ id: 'docs-root', project_id: 'docs', path: fixtureWorkspace, role: 'root' }],
  tree: [], updated_at: 'fixture',
});
agentApi.invokeConversationPreviewCapability = async request => {
  operations.push(request.operation);
  return {
    schema: 'himind.conversation-preview/v1',
    operation: request.operation,
    source: preview,
    project_root: request.projectRoot,
    ok: true,
    ...(request.operation === 'start' || request.operation === 'status'
      ? { runtime: { id: 'docs-run-7', state: 'running', reused: request.operation === 'status', preview: { kind: 'web', url: window.__documentationPreviewUrl } } }
      : { details: { ok: true, errors: [] } }),
    ...(request.operation === 'build' ? { artifact: { path: artifactPath, sha256: 'a'.repeat(64) } } : {}),
  } as Awaited<ReturnType<typeof agentApi.invokeConversationPreviewCapability>>;
};
agentApi.openFolder = async path => { window.__openedArtifact = path; };

function Fixture() {
  const [binding, setBinding] = useState<ManagedPreviewBinding>();
  const [mountKey, setMountKey] = useState(0);
  const [state, setState] = useState<ConversationWorkspaceState>();
  window.__previewBinding = binding;
  window.__restorePreviewBinding = () => {
    setBinding({
      pluginId: 'com.example.documentation-preview', viewId, sessionId: 'docs-run-7', url: '',
      workspaceRoot: fixtureWorkspace, registeredRoot: fixtureWorkspace, label: '静态文档',
      browser: { history: [], index: -1 },
    });
    setMountKey(value => value + 1);
  };
  return <ConversationManagedPreview key={mountKey} workspaceRoot={fixtureWorkspace} plugins={[{
    id: 'com.example.documentation-preview', name: preview, kind: 'plugin', enabled: true,
    views: [{ id: viewId, title: '文档站', entry: 'ui/index.html', conversation_preview: {
      title: '静态文档', schema: 'himind.conversation-preview/v1', start_capability: 'docs.start', build_capability: 'docs.build',
      status_capability: 'docs.status', verify_capability: 'docs.verify', project_root_field: 'workspace_root',
    } }],
  }]} binding={binding} onBindingChange={next => { setBinding(next); window.__previewBinding = next; }}
  onAttach={async () => true} onComment={comment => {
    window.__previewComment = comment;
    return true;
  }} />;
}

declare global {
  interface Window {
    __documentationPreviewUrl: string;
    __previewBinding?: ManagedPreviewBinding;
    __previewComment?: { preview?: string; url: string; text: string };
    __openedArtifact?: string;
    __restorePreviewBinding?: () => void;
    __previewOperations: string[];
  }
}
window.__previewOperations = operations;
document.body.style.cssText = 'margin:0;width:700px;height:900px;background:#fff';
createRoot(document.getElementById('root')!).render(<Fixture />);
