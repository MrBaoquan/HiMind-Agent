import assert from 'node:assert/strict';
import test from 'node:test';
import { compareDiff } from '../src/pages/conversationDiffLayout.ts';

test('preserves hunk anchors, context, uneven changes and original row numbers', () => {
  const { lines, pairs } = compareDiff('--- a\n+++ b\n@@ -5,3 +8,2 @@\n-aa\n-bb\n+ab\n same\n@@ -9,0 +13 @@\n+new');
  assert.deepEqual(pairs, [[0], [1], [2], [3, 5], [4, null], [6, 6], [7], [null, 8]]);
  assert.deepEqual(lines.map((l, i) => l.hunk === i ? i : null).filter(i => i !== null), [2, 7]);
  assert.equal(lines[6].old, 7);
  assert.equal(lines[6].new, 9);
  assert.equal(lines[8].new, 13);
});

test('highlights Unicode changes without splitting surrogate pairs or altering source', () => {
  const { lines } = compareDiff('@@ -1,2 +1,2 @@\n-😀!\n-abc\n+😁!\n+ab中c');
  assert.deepEqual(lines[1].parts, ['-', '😀', '!']);
  assert.deepEqual(lines[3].parts, ['+', '😁', '!']);
  assert.deepEqual(lines[4].parts, ['+ab', '中', 'c']);
  for (const line of lines) if (line.parts) assert.equal(line.parts.join(''), line.text);
});
