export const managedProviderNames = {
  'himind.builtin': 'HiMind AI',
  'personal.codex': 'Codex',
  'personal.claude': 'Claude Code',
  'acp.deepseek-harness': 'DeepSeek Harness',
} as const;

export type ManagedProvider = keyof typeof managedProviderNames;

export const managedCreatableProviders = [
  'personal.codex',
  'personal.claude',
  'acp.deepseek-harness',
] as const satisfies readonly ManagedProvider[];
