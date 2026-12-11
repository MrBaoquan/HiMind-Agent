export const managedProviderNames = {
  'himind.builtin': 'HiMind AI',
  'personal.codex': 'Codex',
  'personal.claude': 'Claude Code',
  'acp.deepseek-harness': 'DeepSeek Harness',
  'acp.opencode': 'OpenCode',
  'acp.workbuddy': 'WorkBuddy Code CLI',
  'acp.antigravity': 'Google Antigravity',
} as const;

export type ManagedProvider = keyof typeof managedProviderNames;

export const managedCreatableProviders = [
  'personal.codex',
  'personal.claude',
  'acp.deepseek-harness',
  'acp.opencode',
  'acp.workbuddy',
  'acp.antigravity',
] as const satisfies readonly ManagedProvider[];
