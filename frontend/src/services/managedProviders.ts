export const managedProviderNames = {
  'himind.builtin': 'HiMind AI',
  'personal.codex': 'Codex',
  'personal.claude': 'Claude Code',
  'acp.deepseek-harness': 'DeepSeek Harness',
  'acp.opencode': 'OpenCode',
} as const;

export type ManagedProvider = keyof typeof managedProviderNames;

export const managedCreatableProviders = [
  'personal.codex',
  'personal.claude',
  'acp.deepseek-harness',
  'acp.opencode',
] as const satisfies readonly ManagedProvider[];
