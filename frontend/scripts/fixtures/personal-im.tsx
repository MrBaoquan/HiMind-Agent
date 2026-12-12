import { useState, type ComponentProps } from 'react';
import { createRoot } from 'react-dom/client';
import '../../styles.css';
import { ConfirmProvider } from '../../src/components/ConfirmDialog';
import { SettingsWindow } from '../../src/components/SettingsWindow';
import { SettingsPage } from '../../src/pages/SettingsPage';
import { PersonalImChat } from '../../src/components/PersonalImChat';
import { settingsRoute } from '../../src/settingsModel';

type SettingsProps = ComponentProps<typeof SettingsPage>;
const noop = () => {};
const asyncNoop = async () => {};
const callbacks = {
  onOpenLoginModal: noop,
  onCloseLoginModal: noop,
  onUsernameChange: noop,
  onPasswordChange: noop,
  onSaveLogin: noop,
  onLogoutLogin: noop,
  onOpenInnerAdmin: noop,
  onRevokeAuthorization: noop,
  onRefreshWorkbenchConnections: noop,
  onAddWorkbenchConnection: asyncNoop,
  onRenameWorkbenchConnection: asyncNoop,
  onRemoveWorkbenchConnection: noop,
  onSwitchWorkbenchConnection: noop,
  onEnrollWorkbenchConnection: asyncNoop,
  onProbeWorkbenchConnection: asyncNoop,
  onAuthorizeWorkbenchConnection: noop,
  onOpenAiServices: noop,
  onRemoteExecutionChange: noop,
  onRemoteClientsChange: noop,
  onRuleChange: noop,
  onApprovalProfileChange: noop,
  onApprovalNotificationModeChange: noop,
  onTimeoutChange: noop,
  onAutoStartChange: noop,
  onUnityEditorSettingsChange: noop,
  onOpenSvnModal: noop,
  onCloseSvnModal: noop,
  onSvnDraftChange: noop,
  onSaveSvnConnection: noop,
  onTestSvnConnection: noop,
  onRemoveSvnConnection: noop,
  onCheckUpdate: noop,
  onDownloadUpdate: noop,
  onCancelUpdateDownload: noop,
  onInstallUpdate: noop,
  onUpdatePreferences: noop,
  onExportDiagnostics: noop,
  onToggleExtensionAutoInstall: noop,
} satisfies Partial<SettingsProps>;

const query = new URLSearchParams(location.search);

function Fixture() {
  const [route, setRoute] = useState(() => settingsRoute({
    section: query.get('section'),
    tab: query.get('tab'),
  }));
  if (query.get('chat') === 'component') return <ConfirmProvider><SettingsWindow activeKey="channels" onSelect={noop}><section aria-label="个人微信"><PersonalImChat instanceId="synthetic-instance-a" generation={2} /></section></SettingsWindow></ConfirmProvider>;
  return (
    <ConfirmProvider>
      <SettingsWindow activeKey={route.railKey} onSelect={section => setRoute(settingsRoute({ section }))}>
        <SettingsPage
          {...callbacks}
          section={route.section}
          tab={route.tab}
          onTabChange={tab => setRoute(settingsRoute({ section: route.section, tab }))}
          settings={{ rules: {}, profile: 'balanced', notification_mode: 'popup' } as SettingsProps['settings']}
          remoteExecutionSettings={{
            enabled: false,
            access_mode: 'exhibit_linked',
            default_provider: 'personal.codex',
          } as SettingsProps['remoteExecutionSettings']}
          remoteClients={{ items: [] } as SettingsProps['remoteClients']}
          loginState={{ status: 'not_configured' } as SettingsProps['loginState']}
          loginModalOpen={false}
          loginUsername=""
          loginPassword=""
          identity={null}
          workbenchConnections={null}
          workbenchAuthorization={null}
          svnConnections={[]}
          svnModalOpen={false}
          svnDraft={{} as SettingsProps['svnDraft']}
          svnTesting={false}
          updateStatus={null}
          updateBusy={false}
          logs={[]}
          independentMode
          extensionAutoInstall={false}
        />
      </SettingsWindow>
    </ConfirmProvider>
  );
}

createRoot(document.getElementById('root')!).render(<Fixture />);
