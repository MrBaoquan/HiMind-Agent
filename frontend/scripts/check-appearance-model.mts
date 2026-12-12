import { strict as assert } from 'node:assert';
import { DEFAULT_APPEARANCE, decodeAppearance, normalizeAppearance, sameAppearance } from '../src/appearance/model.ts';

assert.deepEqual(decodeAppearance(null, 'dark'), { ...DEFAULT_APPEARANCE, colorMode: 'dark' });
assert.deepEqual(decodeAppearance('{broken', 'light'), { ...DEFAULT_APPEARANCE, colorMode: 'light' });
assert.deepEqual(normalizeAppearance({ styleId: 'unknown', colorMode: 'dark', density: 'comfortable', conversationFontSize: 18 }),
  { ...DEFAULT_APPEARANCE, colorMode: 'dark', density: 'comfortable', conversationFontSize: 18 });
assert.deepEqual(normalizeAppearance(['paper']), DEFAULT_APPEARANCE);
assert.equal(normalizeAppearance({ styleId: 'paper', conversationFontSize: 10 }).conversationFontSize, 16);
const paper = normalizeAppearance({ styleId: 'paper', colorMode: 'system', density: 'comfortable', conversationFontSize: 18 });
assert.deepEqual(normalizeAppearance({ ...paper, colorMode: 'light' }), { ...paper, colorMode: 'light' });
assert.equal(sameAppearance(paper, normalizeAppearance(JSON.parse(JSON.stringify(paper)))), true);
assert.equal(sameAppearance(paper, normalizeAppearance({ ...paper, density: 'compact' })), false);
console.log('Appearance model: legacy migration, malformed input, independent preferences and round-trip checks passed.');
