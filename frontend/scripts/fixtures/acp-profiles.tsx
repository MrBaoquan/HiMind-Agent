import React, { useLayoutEffect, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { AiConnectionsPage } from '../../src/pages/AiConnectionsPage';
import { ConfirmProvider } from '../../src/components/ConfirmDialog';
import type { AcpRuntimeProfileSnapshot, ExecutorDirectoryEntry } from '../../src/services/agentApi';
import { agentApi } from '../../src/services/agentApi';
import '../../styles.css';

const actions: string[] = [];
const snapshotLabels: string[][] = [];
const fail = async (action: string): Promise<never> => { actions.push(action); throw new Error(`Unexpected fixture operation: ${action}`); };
Object.assign(window, { fixtureActions: actions, fixtureSnapshotLabels: snapshotLabels, __TAURI_INTERNALS__: { invoke: (command: string) => command.startsWith('plugin:event|') ? Promise.resolve(1) : fail(command), transformCallback: () => 1 } });
const executorDirectoryPresentation = new URLSearchParams(location.search).has('onboarding');
let workBuddyState: ExecutorDirectoryEntry['state'] = 'missing';
agentApi.conversationExecutors = async () => {
  if (!executorDirectoryPresentation) throw new Error('Directory unavailable in legacy fixture');
  const openCode = {
    instance_id: 'acp.opencode', label: 'OpenCode', state: 'installed', source: 'desktop_update', version: '2.4.4',
    configured_version: '2.2.7', configured_executable: 'C:/Old/OpenCode/2.2.7-x64/opencode-cli.exe',
    resolved_executable: 'C:/OpenCode/2.4.4-x64/opencode-cli.exe',
  } as const;
  return [
    { provider_id: 'personal.codex', state: 'installed' },
    { provider_id: 'personal.claude', state: 'missing' },
    { provider_id: 'acp.deepseek-harness', state: 'installed' },
    { provider_id: 'acp.opencode', ...openCode, instances: [openCode] },
    { provider_id: 'acp.workbuddy', state: workBuddyState },
  ];
};
agentApi.setupWorkBuddy = async action => {
  actions.push(action);
  await new Promise(resolve => setTimeout(resolve, 200));
  workBuddyState = action === 'install' ? 'sign_in' : action === 'login' ? 'check_account' : 'ready';
  return { provider_id: 'acp.workbuddy', state: workBuddyState };
};
const profile = { provider_id: 'acp.diagnostic', display_name: '诊断示例', executable: 'npx', args: ['-y', '@example/adapter@configured-1.0'], version: 'configured-1.0', permission_policy: 'prompt', enabled: true };
const longPath = 'C:\\Program Files\\工具安装目录\\' + 'long-installation-path\\'.repeat(9) + 'npx.cmd';
const installation = {
  schema_version: 'runtime_installation.v1', provider_id: profile.provider_id, instance_id: profile.provider_id,
  execution_type: 'acp', configuration_source: 'agent', configured_executable: profile.executable,
  resolved_executable: longPath, executable_kind: 'bootstrap', configured_version: profile.version,
  detected_version: null, detected_version_source: null, checked_at: '2026-11-25T13:00:00Z', readiness_scope: 'configuration_only',
  checks: {
    configuration: { status: 'passed', reason: 'permission_policy_valid' },
    executable: { status: 'found', reason: 'absolute_file_resolved' },
    process: { status: 'not_probed', reason: 'configuration_refresh_does_not_launch_commands' },
    adapter: { status: 'not_probed', reason: 'launcher_presence_does_not_verify_adapter' },
    authentication: { status: 'not_probed', reason: 'no_authentication_observation' },
    protocol: { status: 'not_probed', reason: 'no_acp_initialize_observation' },
    inference: { status: 'not_probed', reason: 'no_prompt_sent' },
  },
};
function snapshot(kind: string): AcpRuntimeProfileSnapshot {
  const report = structuredClone(installation) as Record<string, any>;
  let status = 'ready';
  if (kind === 'missing') { report.resolved_executable = null; report.checks.executable = { status: 'unavailable', reason: 'executable_not_resolved' }; }
  if (['initialized', 'timeout', 'spawn', 'no-version', 'cleanup-failed'].includes(kind)) {
    report.readiness_scope = 'initialize_only';
    report.checks.process = { status: 'started', reason: 'owned_process_spawned' };
    report.checks.adapter = { status: 'reported', reason: 'initialize_agent_info' };
    report.checks.protocol = { status: 'passed', reason: 'initialize_accepted' };
    report.detected_version = 'actual-2.0'; report.detected_version_source = 'acp_initialize';
  }
  if (kind === 'timeout') { report.checks.protocol = { status: 'failed', reason: 'initialize_timeout' }; status = 'unavailable'; }
  if (kind === 'spawn') { report.checks.process = { status: 'failed', reason: 'process_spawn_failed' }; report.checks.protocol = { status: 'not_probed', reason: 'no_acp_initialize_observation' }; }
  if (kind === 'no-version') { report.detected_version = null; report.detected_version_source = null; report.checks.adapter = { status: 'not_reported', reason: 'initialize_omitted_agent_info' }; }
  if (kind === 'cleanup-failed') report.checks.cleanup = { status: 'failed', reason: 'owned_transport_finish_failed' };
  if (kind === 'invalid-policy') report.checks.configuration = { status: 'failed', reason: 'permission_policy_invalid' };
  if (kind === 'wrong-instance') report.instance_id = 'acp.someone-else';
  if (kind === 'unknown-reason') report.checks.adapter = { status: 'not_probed', reason: 'PRIVATE_ERROR_NOT_FOR_DISPLAY' };
  return {
    profiles: kind === 'empty' ? [] : [{ ...profile, enabled: kind !== 'disabled' }],
    providers: kind === 'empty' ? [] : [{ provider: profile.provider_id, status, version: 'legacy-version-not-detected', capabilities: kind === 'legacy' ? {} : { installation: kind === 'malformed' ? ['PRIVATE_ERROR_NOT_FOR_DISPLAY'] : report } }],
    executables: {},
  };
}
let pendingProbe: { resolve: (result: Record<string, unknown>) => void; reject: (error: Error) => void } | null = null;
agentApi.probeAcpRuntimeProfile = async providerId => {
  actions.push(`probe:${providerId}`);
  return new Promise((resolve, reject) => { pendingProbe = { resolve, reject }; });
};
Object.assign(window, { completeProbe: (kind: string) => {
  if (!pendingProbe) throw new Error('No diagnostic probe pending');
  const pending = pendingProbe; pendingProbe = null;
  if (kind === 'error') pending.reject(new Error('PRIVATE_PROBE_ERROR'));
  else pending.resolve(snapshot(kind).providers[0].capabilities!.installation as Record<string, unknown>);
} });
function Fixture() {
  const [kind, setKind] = useState(new URLSearchParams(location.search).get('case') || 'passive');
  Object.assign(window, { setInstallationCase: setKind });
  // Observe the first committed frame, before passive effects discard old probes.
  useLayoutEffect(() => {
    snapshotLabels.push([...document.querySelectorAll('.acp-profile-row > .pill')].map(element => element.textContent || ''));
  }, [kind]);
  const props = {
    initialTab: 'gateway', identity: null, dashboardEnabled: false, targets: [], testResult: null,
    busyAction: null, aiServices: null, aiServiceTemplates: null, gatewayStatus: null, gatewayProfiles: [],
    gatewayBusy: false, acpProfiles: snapshot(kind),
    onOpenAccount: () => void fail('account'), onRefresh: () => void fail('refresh'),
    onSaveAcpProfile: () => fail('save'), onSetAcpProfileEnabled: () => fail('enable'), onRemoveAcpProfile: () => fail('remove'),
  } as React.ComponentProps<typeof AiConnectionsPage>;
  return <ConfirmProvider><main className="settings-window-content" style={{ height: '100vh' }}><div className="settings-window-pane"><AiConnectionsPage {...props} /></div></main></ConfirmProvider>;
}
createRoot(document.getElementById('root')!).render(<Fixture />);
