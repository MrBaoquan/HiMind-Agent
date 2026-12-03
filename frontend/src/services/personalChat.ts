import { invoke } from '@tauri-apps/api/core';

/** Client transport for the existing private-channel owner, with no new state. */
export const personalChatApi = {
  request: <T>(action: Record<string, unknown>) => invoke<T>('plugin:personal-im|chat', { action }),
};
