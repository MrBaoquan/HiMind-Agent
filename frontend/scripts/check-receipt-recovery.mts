import assert from 'node:assert/strict';
import { watchReceipts } from '../src/pages/receiptRecovery.ts';
const page = Object.assign(new EventTarget(), { hidden: true });
let tick;
const host = Object.assign(new EventTarget(), {
  setTimeout(fn, ms) { assert.equal(tick, undefined); tick = fn; return 1; },
  clearTimeout() { tick = undefined; },
});
const calls = [];
const stop = watchReceipts([500, 1500], async attempt => {
  calls.push(attempt);
  return false;
}, page, host);
assert.equal(tick, undefined);
page.hidden = false;
page.dispatchEvent(new Event('visibilitychange'));
host.dispatchEvent(new Event('online'));
await Promise.resolve();
assert.deepEqual(calls, [1]);
page.hidden = true;
page.dispatchEvent(new Event('visibilitychange'));
assert.equal(tick, undefined);
page.hidden = false;
page.dispatchEvent(new Event('visibilitychange'));
await Promise.resolve();
assert.deepEqual(calls, [1, 2]);
assert.equal(tick, undefined);
host.dispatchEvent(new Event('online'));
await Promise.resolve();
assert.deepEqual(calls, [1, 2, 1]);
stop();
host.dispatchEvent(new Event('online'));
assert.equal(tick, undefined);
assert.equal(calls.length, 3);
console.log('receipt recovery passed');
const { validCatchupPage } = await import('../src/pages/receiptRecovery.ts');
const batch = { cursor: 'managed:a:3', has_more: true, events: [{ session_id: 'managed:a' }] };
const valid = next => validCatchupPage('managed:a', 'managed:a:2', next);
assert.ok(valid(batch));
assert.ok(!valid({ ...batch, cursor: 'managed:a:2' }));
assert.ok(!valid({ ...batch, cursor: 'managed:a:1' }));
assert.ok(!valid({ ...batch, events: [{ session_id: 'managed:b' }] }));
assert.ok(valid({ cursor: 'managed:a:2', has_more: false, events: [] }));
