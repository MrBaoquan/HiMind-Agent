import type { VisualStyle } from '../appearance/model';

export const visualStyles: ReadonlyArray<{ id: VisualStyle; name: string; description: string }> = [
  { id: 'himind', name: 'HiMind', description: '中性灰与鸢尾紫' },
  { id: 'graphite', name: 'Graphite 石墨', description: '冷中性、清晰边界' },
  { id: 'paper', name: 'Paper 纸感', description: '暖中性、柔和层次' },
];
