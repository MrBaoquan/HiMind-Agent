import { invoke } from '@tauri-apps/api/core';
import { emitTo } from '@tauri-apps/api/event';
import { PERSONAL_CHAT_OPEN_EVENT, personalChatTarget, type PersonalChatTarget } from '../work/personalChatNavigation';
import type { ProviderSettingsView } from '../components/ChannelSettingsFields';

export type PersonalImReceiveHealth = {
  last_success_at: number | null;
  last_failure_at: number | null;
  retry_at: number | null;
};

export type PersonalImInstance = {
  instance_id: string;
  generation: number;
  sender_verified: boolean;
  active?: boolean;
  managed_session_id?: string;
  execution_provider_id?: string;
  execution_provider_health?: 'ready' | 'pin_missing' | 'unavailable' | 'version_drift' | 'unverifiable';
  reconnect_required?: boolean;
  receive_health?: PersonalImReceiveHealth;
  respond_permission?: PersonalImPermission | null;
  interrupt_permission?: PersonalImPermission | null;
};

type PersonalImPermission = { enabled: boolean; revision: number };
export type PersonalImControl = 'respond' | 'interrupt';

export type PersonalImExecutionProvider = {
  provider_id: string;
  label: string;
  available: boolean;
};

type PersonalImActivation = {
  state: 'active';
  instance: PersonalImInstance & { sender_verified: true; active: true; managed_session_id: string };
};

type PersonalImDisconnection = { state: 'disconnected'; instance_id: string };

export type PersonalImStatus = {
  state: 'waiting_for_scan' | 'scanned' | 'staged' | 'waiting_for_sender' | 'sender_verified' | 'expired' | 'reconnect_required' | 'cancelled' | 'failed';
  instance?: PersonalImInstance;
};

export type PersonalImQrStart = { attempt_id: string; expires_in_seconds: number; display_payload: string };
export type PersonalImSenderStart = { attempt_id: string; challenge: string };

type PersonalImAction =
  | { operation: 'execution_providers' | 'providers' | 'list' | 'qr_begin' }
  | { operation: 'qr_poll' | 'qr_cancel' | 'sender_poll' | 'sender_cancel'; attempt_id: string }
  | { operation: 'sender_begin'; instance_id: string }
  | { operation: 'activate'; instance_id: string; generation: number; execution_provider_id: string }
  | { operation: 'disconnect'; instance_id: string; generation: number }
  | { operation: 'set_control'; instance_id: string; generation: number; expected_revision: number; enabled: boolean; control: PersonalImControl };

function pairing<T>(action: PersonalImAction) {
  return invoke<T>('plugin:personal-im|pairing', { action });
}

export const personalImApi = {
  openWork: async (target: PersonalChatTarget = {}) => {
    const selected = personalChatTarget(target);
    if (!selected) throw new Error('PERSONAL_CHAT_TARGET_INVALID');
    await emitTo('main', PERSONAL_CHAT_OPEN_EVENT, selected);
    await invoke('show_main_window');
  },
  executionProviders: () => pairing<{ execution_providers: PersonalImExecutionProvider[] }>({
    operation: 'execution_providers',
  }),
  providers: () => pairing<{ providers: ProviderSettingsView[] }>({ operation: 'providers' }),
  list: () => pairing<{ instances: PersonalImInstance[] }>({ operation: 'list' }),
  beginQr: () => pairing<PersonalImQrStart>({ operation: 'qr_begin' }),
  beginSender: (instance_id: string) => pairing<PersonalImSenderStart>({ operation: 'sender_begin', instance_id }),
  activate: (instance_id: string, generation: number, execution_provider_id: string) => pairing<PersonalImActivation>({
    operation: 'activate', instance_id, generation, execution_provider_id,
  }),
  disconnect: (instance_id: string, generation: number) => pairing<PersonalImDisconnection>({
    operation: 'disconnect', instance_id, generation,
  }),
  setControl: (instance_id: string, generation: number, control: PersonalImControl, expected_revision: number, enabled: boolean) =>
    pairing<{ instance_id: string; generation: number; permission: PersonalImPermission }>({
      operation: 'set_control', instance_id, generation, control, expected_revision, enabled,
    }),
  poll: (kind: 'qr' | 'sender', attempt_id: string) => pairing<PersonalImStatus>({
    operation: kind === 'qr' ? 'qr_poll' : 'sender_poll', attempt_id,
  }),
  cancel: (kind: 'qr' | 'sender', attempt_id: string) => pairing<PersonalImStatus>({
    operation: kind === 'qr' ? 'qr_cancel' : 'sender_cancel', attempt_id,
  }),
};

export function personalImErrorText(error: unknown, fallback = '暂时无法完成个人微信设置，请稍后重试。') {
  switch (error) {
    case 'PERSONAL_IM_DESKTOP_REQUIRED':
      return '请从桌面应用的设置打开个人微信。';
    case 'WEIXIN_PAIRING_HOST_BUSY':
      return '微信仍在处理上一次操作，请稍后重试。';
    case 'WEIXIN_PAIRING_HOST_WIRE_UNAVAILABLE':
      return '暂时无法连接微信，请检查网络后重试。';
    case 'WEIXIN_PAIRING_HOST_ACCOUNT_NOT_PENDING':
    case 'WEIXIN_PAIRING_HOST_ACCOUNT_CHANGED':
    case 'PERSONAL_IM_ACTIVATION_STALE':
    case 'PERSONAL_IM_DISCONNECT_STALE':
      return '微信账号状态已变更，请刷新列表后重试。';
    case 'PERSONAL_IM_ATTEMPT_UNAVAILABLE':
    case 'WEIXIN_PAIRING_HOST_ATTEMPT_UNKNOWN':
      return '本次验证已失效，请重新开始。';
    case 'PERSONAL_CHAT_EXECUTION_PROVIDER_UNAVAILABLE':
      return '所选执行 Provider 当前不可用，请刷新后选择其他项。';
    case 'PERSONAL_CHAT_EXECUTION_PROVIDER_VERSION_DRIFT':
      return '所选 Provider 的安装版本已变化，请刷新后重新选择。';
    case 'PERSONAL_CHAT_EXECUTION_PROVIDER_PIN_REQUIRED':
    case 'PERSONAL_CHAT_PROVIDER_PIN_REQUIRED':
      return '此会话缺少安全的 Provider 安装绑定，请断开微信并重新连接。';
    case 'PERSONAL_CHAT_PROFILE_INVALID':
    case 'PERSONAL_CHAT_PROVIDER_PIN_INVALID':
      return '此会话的 Provider 绑定无法验证，请断开微信并重新连接。';
    case 'PERSONAL_IM_EXECUTION_PROVIDER_PINNED':
      return '此微信会话已固定到其他执行 Provider，请刷新账号查看当前设置。';
    default:
      return fallback;
  }
}
