import assert from 'node:assert/strict';
import { isSelectAll } from '../src/desktopInteraction.ts';
const key = { key: 'a', ctrlKey: true };
assert.ok(isSelectAll(key));
assert.ok(isSelectAll({ key: 'A', metaKey: true }));
for (const override of [{ ctrlKey: false }, { key: 'c' }, { altKey: true }, { shiftKey: true }, { isComposing: true }, { defaultPrevented: true }]) {
  assert.ok(!isSelectAll({ ...key, ...override }));
}
