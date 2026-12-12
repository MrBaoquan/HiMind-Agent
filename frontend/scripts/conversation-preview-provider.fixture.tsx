import React, { useState } from 'react';
import { createRoot } from 'react-dom/client';
import { agentApi } from '../src/services/agentApi';
import { ConversationManagedPreview } from '../src/pages/ConversationManagedPreview';
import type { ManagedPreviewBinding } from '../src/pages/ConversationWorkspace';
import '../styles.css';
import '../src/pages/ConversationWorkspace.css';
import { ManagedPreviewToolbar } from '../src/pages/ManagedPreviewToolbar';
import { WorkspaceBrowserPicker } from '../src/pages/WorkspaceBrowserPicker';
import { WorkspaceBrowserCapture, browserElementRegion, captureRegion, type BrowserCapture, type BrowserCaptureMode, type BrowserElement, type BrowserPick, type Region } from '../src/pages/WorkspaceBrowserCapture';

const workspace = 'F:\\ProviderFixtures\\Documentation';
const preview = 'Documentation Product';
const viewId = 'documentation.preview';
const fixtureWorkspace = workspace.split(String.fromCharCode(92)).join('/');
const artifactPath = `${fixtureWorkspace.replaceAll('/', String.fromCharCode(92))}${String.fromCharCode(92)}artifacts${String.fromCharCode(92)}web`;
const operations: string[] = [];
const fixtureElement: BrowserElement = { tag: 'button', role: 'button', label: '主要操作', box: [0.2, 0.25, 0.3, 0.18] };

function ToolbarContract() {
  const [mode, setMode] = useState<BrowserCaptureMode>('region');
  const trigger = React.useRef<HTMLButtonElement>(null);
  return <section className="conversation-managed-preview managed-preview-toolbar-contract" aria-label="预览工具栏合同"
    style={{ display: 'flex', width: '100vw', height: '100vh', flexDirection: 'column', containerType: 'inline-size' }}>
    <ManagedPreviewToolbar project="Documentation Product Preview Fixture with a Long Project Name"
      path={fixtureWorkspace} status="运行中" health detailsId="fixture-details" detailsOpen={false}
      details={() => { window.__toolbarDetailsOpened = true; }}
      build={() => { window.__toolbarBuildOpened = true; }} stop={() => { window.__toolbarStopped = true; }}
      browser={{
        ready: true,
        reload: () => { window.__toolbarReloaded = true; },
        diagnostics: () => { window.__toolbarDiagnosticsRequested = true; },
        find: () => { window.__toolbarFindOpened = true; },
        toggleViewport: () => { window.__toolbarViewportToggled = true; },
        mobile: false,
        zoom: { percent: 100, change: amount => { window.__toolbarZoomChanged = amount; } },
        pick: {
          mode,
          disabled: false,
          trigger,
          start: next => { window.__pickedModes.push(next); setMode(next); },
        },
      }} />
    <div style={{ flex: 1 }} />
  </section>;
}

function ToolbarContractHost() {
  const [open, setOpen] = useState(false);
  window.__openToolbarContract = () => setOpen(true);
  window.__closeToolbarContract = () => setOpen(false);
  return open ? <div className="managed-preview-toolbar-contract-host" style={{ position: 'fixed', inset: 0, zIndex: 1000, background: 'var(--surface)' }}><ToolbarContract /></div> : null;
}

agentApi.workspaceRegistry = async () => ({
  projects: [{ id: 'docs', name: 'Documentation' }],
  workspaces: [{ id: 'docs-root', project_id: 'docs', path: fixtureWorkspace, role: 'root' }],
  tree: [], updated_at: 'fixture',
});
agentApi.invokeConversationPreviewCapability = async request => {
  operations.push(request.operation);
  const failed = request.operation === 'verify' && window.__failPreviewVerify;
  return {
    schema: 'himind.conversation-preview/v1',
    operation: request.operation,
    source: preview,
    project_root: request.projectRoot,
    ok: !failed,
    exit_code: failed ? 1 : 0,
    ...(failed ? { summary: { message: 'Document title is missing.' } } : {}),
    ...(request.operation === 'start' || request.operation === 'status'
      ? { runtime: { id: 'docs-run-7', state: 'running', reused: request.operation === 'status', preview: { kind: 'web', url: window.__documentationPreviewUrl } } }
      : { details: { ok: true, errors: [] } }),
    ...(request.operation === 'build' ? { artifact: { path: artifactPath, sha256: 'a'.repeat(64), file_count: 12 } } : {}),
  } as Awaited<ReturnType<typeof agentApi.invokeConversationPreviewCapability>>;
};
agentApi.openFolder = async path => { window.__openedArtifact = path; };

function Fixture() {
  const [binding, setBinding] = useState<ManagedPreviewBinding>();
  const [mountKey, setMountKey] = useState(0);
  const [capture, setCapture] = useState<BrowserCapture>();
  const [pickMode, setPickMode] = useState<BrowserCaptureMode>();
  const [picked, setPicked] = useState<BrowserPick>();
  window.__previewBinding = binding;
  window.__restorePreviewBinding = () => {
    setBinding({
      pluginId: 'com.example.documentation-preview', viewId, sessionId: 'docs-run-7', url: '',
      workspaceRoot: fixtureWorkspace, registeredRoot: fixtureWorkspace, label: '静态文档',
      browser: { history: [], index: -1 },
    });
    setMountKey(value => value + 1);
  };
  window.__openPreviewPicker = (mode: BrowserCaptureMode) => {
    window.__pickerConfirmation = undefined;
    window.__previewAttachment = undefined;
    window.__previewComment = undefined;
    const canvas = document.createElement('canvas');
    canvas.width = 1280; canvas.height = 720;
    const context = canvas.getContext('2d')!;
    context.fillStyle = '#172435'; context.fillRect(0, 0, canvas.width, canvas.height);
    context.fillStyle = '#43d0dc'; context.fillRect(230, 180, 410, 170);
    context.fillStyle = '#fff'; context.font = '48px sans-serif'; context.fillText('Preview target', 270, 280);
    setCapture({ png: canvas.toDataURL('image/png').split(',')[1], url: window.__documentationPreviewUrl });
    setPickMode(mode); setPicked(undefined);
  };
  window.__previewPickerGeometry = {
    captureRegion: captureRegion({ x: .8, y: .7 }, { x: .2, y: .1 }),
    elementRegion: browserElementRegion(fixtureElement),
    invalidElement: browserElementRegion({ ...fixtureElement, box: [2, 2, 0.1, 0.1] }),
  };
  return <>
  <ConversationManagedPreview key={mountKey} workspaceRoot={fixtureWorkspace} plugins={[{
    id: 'com.example.documentation-preview', name: preview, kind: 'plugin', enabled: true,
    views: [{ id: viewId, title: '文档站', entry: 'ui/index.html', conversation_preview: {
      title: '静态文档', schema: 'himind.conversation-preview/v1', start_capability: 'docs.start', build_capability: 'docs.build',
      status_capability: 'docs.status', verify_capability: 'docs.verify', project_root_field: 'workspace_root',
    } }],
  }]} binding={binding} onBindingChange={next => { setBinding(next); window.__previewBinding = next; }}
  onAttach={async file => { window.__previewAttachment = { name: file.name, type: file.type, size: file.size }; return true; }} onComment={comment => {
    window.__previewComment = comment;
    return true;
  }} />
  {capture ? <div className="preview-picker-fixture conversation-workspace-browser managed-preview-browser"
    style={{ position: 'fixed', top: 60, right: 0, bottom: 0, width: 'min(100%, 527px)' }}>
    <div className="conversation-native-browser-stage">
      <div className="conversation-native-browser-viewport" role="group" aria-label="预览选取区域">
        {pickMode && pickMode !== 'viewport' && !picked ? <WorkspaceBrowserPicker capture={capture} mode={pickMode}
          inspect={async () => fixtureElement} onPick={setPicked} onCancel={() => { setCapture(undefined); setPickMode(undefined); setPicked(undefined); }} /> : null}
      </div>
      {capture && pickMode && (pickMode === 'viewport' || picked) ? <WorkspaceBrowserCapture capture={capture}
        selection={{ mode: pickMode, pick: picked }} onClose={() => { setCapture(undefined); setPickMode(undefined); setPicked(undefined); }}
        onReselect={() => setPicked(undefined)} onElement={async () => fixtureElement}
        onAttach={async file => { window.__previewAttachment = { name: file.name, type: file.type, size: file.size }; return true; }}
        onComment={comment => {
          window.__previewComment = comment;
          window.__pickerConfirmation = { mode: pickMode, pick: picked, comment };
          return true;
        }} /> : null}
    </div>
  </div> : null}
  <ToolbarContractHost />
  </>;
}

declare global {
  interface Window {
    __documentationPreviewUrl: string;
    __previewBinding?: ManagedPreviewBinding;
    __previewComment?: { preview?: string; url: string; text: string };
    __openedArtifact?: string;
    __restorePreviewBinding?: () => void;
    __previewOperations: string[];
    __failPreviewVerify?: boolean;
    __openPreviewPicker: (mode: BrowserCaptureMode) => void;
    __previewPickerGeometry?: { captureRegion: Region; elementRegion?: Region; invalidElement?: Region };
    __pickerConfirmation?: { mode: BrowserCaptureMode; pick?: BrowserPick; comment: unknown };
    __previewAttachment?: { name: string; type: string; size: number };
    __openToolbarContract?: () => void;
    __closeToolbarContract?: () => void;
    __pickedModes: BrowserCaptureMode[];
    __toolbarDetailsOpened?: boolean;
    __toolbarBuildOpened?: boolean;
    __toolbarStopped?: boolean;
    __toolbarReloaded?: boolean;
    __toolbarDiagnosticsRequested?: boolean;
    __toolbarFindOpened?: boolean;
    __toolbarViewportToggled?: boolean;
    __toolbarZoomChanged?: number;
  }
}
window.__previewOperations = operations;
window.__pickedModes = [];
document.body.style.cssText = 'margin:0;background:#fff';
document.getElementById('root')!.style.cssText = 'height:100vh;display:flex';
createRoot(document.getElementById('root')!).render(<Fixture />);
