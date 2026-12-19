type Change = { path: string; before: string | null; after: string | null; gap?: boolean };
export type Snapshot = { turnId: string; partial: boolean; concurrent: boolean; restoreEligible: boolean; files: Change[] };

export function accumulate(turns: Snapshot[]) {
  const paths = new Map<string, Change>();
  for (const turn of turns) for (const file of turn.files) {
    const prior = paths.get(file.path);
    paths.set(file.path, prior ? { ...prior, after: file.after, gap: prior.gap || prior.after !== file.before } : file);
  }
  return [...paths.values()].filter(file => file.gap || file.before !== file.after);
}

// Render only the changed interval; keep original offsets, including empty insertions.
export function snapshotPatch({ before, after }: Change) {
  if (before === after) return '首尾内容相同';
  if (before === null && after === '') return '新增空文件';
  if (after === null && before === '') return '删除空文件';
  const lines = (text: string | null) => text ? text.replace(/\r\n/g, '\n').replace(/\n$/, '').split('\n') : [];
  const a = lines(before), b = lines(after);
  let start = 0, endA = a.length, endB = b.length;
  while (start < endA && start < endB && a[start] === b[start]) start++;
  while (endA > start && endB > start && a[endA - 1] === b[endB - 1]) { endA--; endB--; }
  if (endA === start && endB === start) return '仅换行格式或文件末尾换行发生变化';
  if (endA + endB - 2 * start > 4000) return '变更区间超过 4000 行，无法预览。';
  const range = (end: number) => `${start + Number(end > start)},${end - start}`;
  return [`@@ -${range(endA)} +${range(endB)} @@`, ...a.slice(start, endA).map(s => '-' + s),
    ...b.slice(start, endB).map(s => '+' + s)].join('\n');
}
