import test from 'node:test';
import assert from 'node:assert/strict';
import { reviewPaths } from '../src/pages/workspaceNavigation.ts';
const paths = ['src/App.ts', 'docs/App.md', 'src/组件.ts'].map(path => ({ path }));
test('matches path segments across Windows separators without changing the Git path', () => {
  const view = reviewPaths(paths, ' SRC\\ 组件 ', 'docs/App.md');
  assert.deepEqual(view.entries, [paths[2]]);
  assert.equal(view.index, 0);
});
test('keeps selection and original order among matches', () => {
  const view = reviewPaths(paths, 'app', 'docs/App.md');
  assert.deepEqual(view.entries, paths.slice(0, 2));
  assert.equal(view.index, 1);
});
test('empty filter restores selection; absent selection falls back safely', () => {
  assert.equal(reviewPaths(paths, '', 'src/组件.ts').index, 2);
  assert.equal(reviewPaths(paths, '', 'gone').index, 0);
  assert.equal(reviewPaths(paths, 'missing').index, -1);
  assert.equal(reviewPaths([], '').index, -1);
});
