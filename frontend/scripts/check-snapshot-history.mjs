import { test } from 'node:test';
import assert from 'node:assert/strict';
import { accumulate, snapshotPatch } from '../src/pages/snapshotHistory.ts';
const turn = (before, after) => ({ files: [{ path: 'a', before, after }] });
test('dirty baseline and net cancellations', () => {
  assert.deepEqual(accumulate([turn('dirty','b'), turn('b','dirty')]), []);
  assert.deepEqual(accumulate([turn(null,''), turn('',null)]), []);
});
test('external discontinuity survives cancellation', () => {
  assert.equal(accumulate([turn('a','b'), turn('external','a')])[0].gap, true);
});
test('real line offsets, empty files and terminal newline', () => {
  assert.equal(snapshotPatch({before:'x\na',after:'x\nb'}), '@@ -2,1 +2,1 @@\n-a\n+b');
  assert.match(snapshotPatch({before:null,after:''}), /新增空文件/);
  assert.match(snapshotPatch({before:'a',after:'a\n'}), /换行/);
});
