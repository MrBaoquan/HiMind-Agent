import { useState } from 'react';
import { createRoot } from 'react-dom/client';
import '../../styles.css';
import { ConfirmProvider } from '../../src/components/ConfirmDialog';
import { SettingsPage } from '../../src/pages/SettingsPage';
import { AiProvidersPanel } from '../../src/pages/AiProvidersPanel';
import { AcpProfilesPanel } from '../../src/pages/AcpProfilesPanel';
import { agentApi } from '../../src/services/agentApi';

const deprecatedCalls: string[] = [];
const writes: unknown[] = [];
for (const key of ['builtinAiRuntimeInstallationStatus', 'checkBuiltinAiRuntimeUpdate', 'startBuiltinAiRuntimeInstall', 'builtinAiToolContextSummary', 'reloadBuiltinAiToolContext'] as const) {
  (agentApi as any)[key] = async () => { deprecatedCalls.push(key); throw new Error('Retired runtime call: ' + key); };
}
const noop = () => {};
const callbacks = Object.fromEntries(['onOpenLoginModal','onCloseLoginModal','onUsernameChange','onPasswordChange','onSaveLogin','onLogoutLogin','onOpenInnerAdmin','onRevokeAuthorization','onRefreshWorkbenchConnections','onAddWorkbenchConnection','onRenameWorkbenchConnection','onRemoveWorkbenchConnection','onSwitchWorkbenchConnection','onEnrollWorkbenchConnection','onProbeWorkbenchConnection','onAuthorizeWorkbenchConnection','onRemoteClientsChange','onRuleChange','onApprovalProfileChange','onApprovalNotificationModeChange','onTimeoutChange','onAutoStartChange','onUnityEditorSettingsChange','onOpenSvnModal','onCloseSvnModal','onSvnDraftChange','onSaveSvnConnection','onTestSvnConnection','onRemoveSvnConnection','onCheckUpdate','onDownloadUpdate','onCancelUpdateDownload','onInstallUpdate','onUpdatePreferences','onExportDiagnostics','onToggleExtensionAutoInstall'].map(key => [key, noop]));
function Fixture() {
  const params = new URLSearchParams(location.search);
  const [page, setPage] = useState('automation');
  const [remote, setRemote] = useState({ enabled: false, access_mode: 'exhibit_linked', default_provider: params.has('legacy') ? 'himind.builtin' : 'personal.codex' });
  const runtimeSnapshot = {
    profiles: params.has('empty') ? [] : [{ provider_id: 'acp.deepseek-harness', display_name: '官方 Harness', executable: 'harness', args: ['acp'], version: 'fixture', permission_policy: 'prompt', enabled: true }],
    providers: [
      { provider: 'himind.builtin', status: params.has('stale') ? 'ready' : 'retired' },
      { provider: 'other.retired', status: 'retired' },
      ...(params.has('empty') ? [] : [{ provider: 'personal.codex', status: 'ready' }, { provider: 'personal.github-copilot', status: 'unavailable' }, { provider: 'acp.deepseek-harness', status: 'ready' }]),
    ],
    executables: {},
  };
  (window as any).retirementFixture = { writes, deprecatedCalls };
  return <ConfirmProvider><main style={{ minWidth: 0, padding: 20, container: 'agent-main / inline-size' }}>
    <nav style={{ display: 'flex', flexWrap: 'wrap', gap: 8, marginBottom: 12 }}>
      <button type="button" className="btn" onClick={() => setPage('automation')}>自动化设置</button>
      <button type="button" className="btn" onClick={() => setPage('ai')}>AI 服务目录</button>
      <button type="button" className="btn" onClick={() => setPage('runtime')}>运行环境目录</button>
    </nav>
    {page === 'automation' ? <SettingsPage {...callbacks as any}
      section="automation" extensionAutoInstall={false}
      settings={{ rules: {}, profile: 'balanced', notification_mode: 'popup' } as any}
      remoteExecutionSettings={remote as any} remoteClients={{ items: [] } as any}
      loginState={{ status: 'not_configured' } as any} loginModalOpen={false} loginUsername="" loginPassword=""
      identity={null} workbenchConnections={null} workbenchAuthorization={null}
      onOpenAiServices={() => setPage('ai')}
      onRemoteExecutionChange={next => { writes.push(next); setRemote(next); }}
      svnConnections={[]} svnModalOpen={false} svnDraft={{} as any} svnTesting={false}
      updateStatus={null} updateBusy={false} logs={[]} independentMode
    /> : page === 'runtime' ? <AcpProfilesPanel snapshot={runtimeSnapshot} busyAction={null} onSave={async input => { writes.push(input); }} onSetEnabled={async (...input) => { writes.push(input); }} onRemove={async input => { writes.push(input); }} /> : <AiProvidersPanel aiServices={{ custom: { services: [] }, managed: { available: false }, clients: { targets: [] } } as any} templates={null} onRefresh={noop} onSaveAIService={noop as any} onRemoveAIService={noop as any} onCloneAIService={noop as any} onOpenAccount={noop} onFetchModels={noop as any} onFetchSavedModels={noop as any} onFetchBalance={noop as any} />}
  </main></ConfirmProvider>;
}
createRoot(document.getElementById('root')!).render(<Fixture />);
