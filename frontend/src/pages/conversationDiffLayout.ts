type Line = { text: string; old?: number; new?: number; tone?: string; hunk: number; parts?: [string, string, string] };

function diffLines(value: string): Line[] {
  let before = 0;
  let after = 0;
  let oldRemaining = 0;
  let newRemaining = 0;
  let currentHunk = -1;
  return value.split('\n').map((text, index) => {
    const hunk = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/.exec(text);
    const prefix = text[0];
    const row: Line = { text, hunk: currentHunk };
    if (hunk) {
      before = Number(hunk[1]);
      after = Number(hunk[3]);
      oldRemaining = Number(hunk[2] ?? 1);
      newRemaining = Number(hunk[4] ?? 1);
      currentHunk = index;
      row.hunk = index;
    } else if (currentHunk >= 0 && [' ', '+', '-'].includes(prefix)) {
      if (prefix !== '+' && oldRemaining > 0) { row.old = before++; oldRemaining--; }
      if (prefix !== '-' && newRemaining > 0) { row.new = after++; newRemaining--; }
    } else if (prefix !== '\\') {
      currentHunk = -1;
    }
    row.tone = prefix === '+' && (!text.startsWith('+++') || row.new !== undefined) ? 'managed-diff-added'
      : prefix === '-' && (!text.startsWith('---') || row.old !== undefined) ? 'managed-diff-removed' : undefined;
    return row;
  });
}

// Keep the unified indexes for comments and hunk jumps, regardless of layout.
export type DiffRow = [number] | [number | null, number | null];

function highlight(left: Line, right: Line) {
  const a = Array.from(left.text.slice(1));
  const b = Array.from(right.text.slice(1));
  let start = 0;
  let end = 0;
  const limit = Math.min(a.length, b.length);
  while (start < limit && a[start] === b[start]) start++;
  while (end < limit - start && a[a.length - end - 1] === b[b.length - end - 1]) end++;
  function mark(line: Line, chars: string[]) {
    const stop = chars.length - end;
    if (stop > start) line.parts = [line.text[0] + chars.slice(0, start).join(''),
      chars.slice(start, stop).join(''), chars.slice(stop).join('')];
  }
  mark(left, a);
  mark(right, b);
}

export function compareDiff(value: string) {
  const lines = diffLines(value);
  const pairs: DiffRow[] = [];
  let i = 0;
  while (i < lines.length) {
    const { old, new: next } = lines[i];
    if ((old === undefined) === (next === undefined)) {
      pairs.push(old === undefined ? [i] : [i, i]);
      i++;
      continue;
    }
    let left = i;
    while (lines[i]?.old !== undefined && lines[i].new === undefined) i++;
    const middle = i;
    let right = middle;
    while (lines[i]?.new !== undefined && lines[i].old === undefined) i++;
    while (left < middle || right < i) {
      if (left < middle && right < i) highlight(lines[left], lines[right]);
      pairs.push([left < middle ? left++ : null, right < i ? right++ : null]);
    }
  }
  return { lines, pairs };
}
