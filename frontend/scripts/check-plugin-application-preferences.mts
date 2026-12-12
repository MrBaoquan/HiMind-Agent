import assert from 'node:assert/strict';
import {migratePluginPins,normalizePluginPins,normalizePluginUsage} from '../src/pluginApplicationPreferences.ts';
assert.deepEqual(migratePluginPins(['a:view','b:view','a:view',null],['b:view']),['a:view']);
assert.deepEqual(migratePluginPins(['uninstalled:view'],null),['uninstalled:view'],'keep stable identities when a plugin is temporarily unavailable');
assert.deepEqual(normalizePluginPins([]),[],'explicit removal must not reapply legacy defaults');
assert.deepEqual(normalizePluginPins({}),[]);
assert.deepEqual(normalizePluginUsage({a:{count:2,lastUsed:20},b:{count:-1},c:{count:100000,lastUsed:'bad'},d:null}),{a:{count:2,lastUsed:20},c:{count:9999,lastUsed:0}});
assert.deepEqual(normalizePluginUsage([]),{});
console.log('Plugin application preferences: 6 migration, identity, empty and usage cases passed');
