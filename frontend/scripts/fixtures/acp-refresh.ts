import { agentApi } from '../../src/services/agentApi';
import type { AcpRuntimeProfile, AcpRuntimeProfileInput } from '../../src/services/agentApi';

// Mount the production App, including its real refresh coordinator and callbacks.
// Only the native service boundary is replaced; no native processes or models run.
const state = {
  profiles: [{ provider_id: 'acp.refresh', display_name: '刷新示例', executable: 'node', args: [], version: '', permission_policy: 'deny', enabled: true }] as AcpRuntimeProfile[],
  reads: 0,
  mutations: [] as string[],
  holdNext: false,
  failMutation: false,
  release: null as null | ((reject?: boolean) => void),
  holdSave: false,
  releaseSave: null as null | ((reject?: boolean) => void),
};
const snapshot = () => ({ profiles: structuredClone(state.profiles), providers: [], executables: {} });
Object.assign(window, {
  acpRefreshFixture: state,
  __TAURI_INTERNALS__: {
    metadata: { currentWindow: { label: 'settings' }, currentWebview: { label: 'settings' } },
    transformCallback: () => 1,
    unregisterCallback: () => {},
    invoke: async (command: string) => {
      if (command === 'plugin:event|listen') return 1;
      if (command === 'plugin:event|unlisten') return;
      throw new Error(`Unexpected native operation: ${command}`);
    },
  },
});
agentApi.getExtensionDevSettings = async () => ({ auto_install_after_build: false });
agentApi.dashboardIdentity = async () => ({ state: 'independent' } as never);
agentApi.mcpTargets = async () => [];
agentApi.listAIServices = async () => ({ services: [] } as never);
agentApi.listGatewayProfiles = async () => [];
agentApi.inferenceGatewayStatus = async () => null as never;
agentApi.listAIServiceTemplates = async () => ({ templates: [] } as never);
agentApi.remoteExecutionSettings = async () => ({} as never);
agentApi.acpRuntimeProfiles = async () => {
  state.reads += 1;
  const captured = snapshot();
  if (!state.holdNext) return captured;
  state.holdNext = false;
  return new Promise((resolve, reject) => {
    state.release = fail => {
      state.release = null;
      if (fail) reject(new Error('Delayed profile read failed'));
      else resolve(captured);
    };
  });
};
function mutate(kind: string, operation: () => void) {
  state.mutations.push(kind);
  if (state.failMutation) throw new Error('Fixture save rejected');
  operation();
  return {} as never;
}
agentApi.saveAcpRuntimeProfile = async (input: AcpRuntimeProfileInput) => {
  if (state.holdSave) {
    state.mutations.push('save');
    await new Promise<void>((resolve, reject) => {
      state.releaseSave = fail => {
        state.releaseSave = null;
        if (fail) reject(new Error('Fixture delayed save rejected'));
        else resolve();
      };
    });
  }
  return mutate(state.holdSave ? 'save-settled' : 'save', () => {
  const provider_id = input.providerId.startsWith('acp.') ? input.providerId : `acp.${input.providerId}`;
  state.profiles = state.profiles.filter(p => p.provider_id !== provider_id);
  state.profiles.push({ provider_id, display_name: input.displayName, executable: input.executable, args: input.args, version: input.version, permission_policy: input.permissionPolicy, enabled: input.enabled });
  });
};
agentApi.setAcpRuntimeProfileEnabled = async (id, enabled) => mutate(enabled ? 'enable' : 'disable', () => {
  state.profiles = state.profiles.map(p => p.provider_id === id ? { ...p, enabled } : p);
});
agentApi.removeAcpRuntimeProfile = async id => mutate('remove', () => {
  state.profiles = state.profiles.filter(p => p.provider_id !== id);
});
await import('../../src/main');
