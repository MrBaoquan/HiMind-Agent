import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { attachAppearancePersistence } from './store';

let connected = false;
export function connectNativeAppearance() {
  if (connected || typeof window === 'undefined' || !('__TAURI_INTERNALS__' in window)) return;
  connected = true;
  void attachAppearancePersistence({
    load: () => invoke('get_appearance_preferences'),
    save: patch => invoke('patch_appearance_preferences', { patch }),
    initialize: preferences => invoke('patch_appearance_preferences', { patch: { ...preferences, initializeIfMissing: true } }),
    subscribe: receive => listen('himind:appearance-changed', event => receive(event.payload)),
  });
}
