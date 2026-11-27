export type MissionContinuationRequest = {
  mission_id: string; request_id: string; expected_plan_sha256: string; expires_at: number;
};

const memory = new Map<string, MissionContinuationRequest>();
const key = (id: string, plan: string, budget: string) => `mission-continuation:${JSON.stringify([id, plan, budget])}`;
export function pendingContinuationRequest(id: string, plan: string, budget: string) {
  const name = key(id, plan, budget);
  try {
    const value = JSON.parse(sessionStorage.getItem(name) || 'null') as MissionContinuationRequest | null;
    if (value?.mission_id === id && value.expected_plan_sha256 === plan
        && typeof value.request_id === 'string' && typeof value.expires_at === 'number') return value;
  } catch { /* Keep the exact request in memory when storage is unavailable. */ }
  return memory.get(name) || null;
}
export function retainContinuationRequest(request: MissionContinuationRequest, budget: string) {
  const name = key(request.mission_id, request.expected_plan_sha256, budget);
  memory.set(name, request);
  try { sessionStorage.setItem(name, JSON.stringify(request)); } catch { /* memory retained */ }
}
export function clearContinuationRequest(id: string, plan: string, budget: string) {
  const name = key(id, plan, budget);
  memory.delete(name);
  try { sessionStorage.removeItem(name); } catch { /* memory cleared */ }
}
