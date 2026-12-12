export type PersonalChatTarget = { instanceId?: string; generation?: number; sessionId?: string };
export const PERSONAL_CHAT_OPEN_EVENT = 'himind:personal-chat-navigate';
export function personalChatTarget(value: unknown): PersonalChatTarget | null {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return null;
  const target = value as Record<string, unknown>;
  if (Object.keys(target).some(key => !['instanceId', 'generation', 'sessionId'].includes(key))) return null;
  const id = (value: unknown): value is string => typeof value === 'string' && value.length > 0 && value.length <= 512 && !/[\u0000-\u001f\u007f]/.test(value);
  if (target.sessionId !== undefined) return id(target.sessionId) && target.instanceId === undefined && target.generation === undefined ? { sessionId: target.sessionId } : null;
  if (target.instanceId === undefined && target.generation === undefined) return {};
  return id(target.instanceId) && Number.isSafeInteger(target.generation) && Number(target.generation) >= 0 ? { instanceId: target.instanceId, generation: Number(target.generation) } : null;
}
