import assert from 'node:assert/strict';
import { buildLocalProject } from '../src/services/extensionBuild.ts';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { dirname, join } from 'node:path';

const root = dirname(dirname(fileURLToPath(import.meta.url)));
const page = readFileSync(join(root, 'src/pages/ExtensionDevelopmentPage.tsx'), 'utf8');
const main = readFileSync(join(root, 'src/main.tsx'), 'utf8');
const builder = readFileSync(join(root, 'src/services/extensionBuild.ts'), 'utf8');
const css = readFileSync(join(root, 'styles.css'), 'utf8');

// A frozen indeterminate spinner looks like a stalled build. Keep its
// 0.8-second rotation even when the rest of the interface reduces motion.
const reducedMotionSelector = css.indexOf('.nav-live-dot, .workflow-run-pulse');
const reducedMotionStart = css.lastIndexOf('@media (prefers-reduced-motion: reduce)', reducedMotionSelector);
assert.ok(reducedMotionSelector >= 0 && reducedMotionStart >= 0, 'busy-indicator must remain inside the reduced-motion policy');
const reducedMotionOpen = css.indexOf('{', reducedMotionStart);
let reducedMotionDepth = 0;
let reducedMotionEnd = -1;
for (let index = reducedMotionOpen; index < css.length; index += 1) {
  if (css[index] === '{') reducedMotionDepth += 1;
  if (css[index] === '}' && --reducedMotionDepth === 0) {
    reducedMotionEnd = index;
    break;
  }
}
assert.ok(reducedMotionEnd > reducedMotionOpen, 'reduced-motion policy must have a closed CSS block');
const reducedMotionCss = css.slice(reducedMotionOpen + 1, reducedMotionEnd);
assert.match(reducedMotionCss, /\.busy-indicator\s*\{\s*animation:\s*spin \.8s linear infinite !important;\s*\}/,
  'indeterminate build feedback must keep rotating when reduced motion is enabled');
assert.match(page, /function workspaceBuildStatus\(progress: WorkspaceBuildProgress\)[\s\S]*?progress\.stage === 'confirming'[\s\S]*?正在测试并冻结候选[\s\S]*?progress\.stage === 'refreshing'[\s\S]*?正在刷新项目状态/,
  'workspace status must distinguish candidate confirmation and final refresh from compilation');
assert.match(page, /function workspaceBuildButtonLabel\(progress: WorkspaceBuildProgress\)[\s\S]*?progress\.stage === 'confirming'[\s\S]*?确认候选 \$\{progress\.done\}\/\$\{progress\.total\}[\s\S]*?progress\.stage === 'refreshing'[\s\S]*?刷新状态/,
  'the primary action must keep a truthful phase label while a batch build is running');
assert.match(main, /const reportProgress = \(stage: ExtensionBuildStage\)[\s\S]*?stage,[\s\S]*?await buildOneProjectAutomatically\(project\.id, reportProgress, true\)/,
  'workspace build must relay the actual compile/candidate-confirmation/refresh stage from each project');
assert.match(main, /onProgress\?\.\(\{[\s\S]*?done: projects\.length,[\s\S]*?stage: 'refreshing'/,
  'batch build must announce its final derived-state refresh');

// 状态事实条现在是「字段名 + 值」的纯文本（<em> 承载字段名），不再是四枚药丸。
// 保留的断言是语义：可见性/发布必须始终出现，候选只在未确认时补一句，
// 且这行不能退回药丸（不许有 999px 圆角与底色）。
for (const label of ['可见性', '发布']) {
  assert.ok(page.includes(`<em>${label}</em>`), `activation facts must expose ${label}`);
}
assert.match(page, /confirmed \? null : <span data-state="waiting"><em>候选<\/em>未确认<\/span>/,
  'activation facts must only mention 候选 when it is unconfirmed');
assert.doesNotMatch(page, /运行时：\{active/, 'activation facts must not repeat the runtime state already shown in the summary');
assert.match(css, /\.development-build-summary > \.development-activation-facts > span \{[^}]*color: var\(--text\);[^}]*line-height: 1\.5;/, 'fact entries must be plain text, not pills');
assert.doesNotMatch(css, /\.development-activation-facts > span \{[^}]*border-radius: 999px/, 'fact entries must not fall back to pill styling');
assert.ok(page.includes('title={`${project.name} · ${listMeta(project)}`}'), 'truncated project rows must expose the full name on hover');
assert.match(builder, /replace\(\/\^\\\/\\\/\\\?\\\/UNC\\\//, 'Windows verbatim UNC paths must normalize');
assert.match(builder, /replace\(\/\^\\\/\\\/\\\?\\\//, 'Windows verbatim drive paths must normalize');
assert.match(page, /clients\.length \? `\$\{clients\.length\} 个客户端`/, 'visibility facts must summarize clients instead of listing every client');
assert.match(page, /title=\{visibilityTitle \|\| undefined\}/, 'visibility facts must keep the complete surface list in a tooltip');
assert.ok(!page.includes('恢复上一开发版'), 'development detail must not expose the rollback action');
assert.ok(!page.includes('onRefreshActivationSurfaces'), 'rollback-only refresh wiring must be removed with the action');
assert.match(main, /singleFlight\('development',[\s\S]*?\{ force \}\)/, 'development refresh must honor force');
assert.match(main, /refreshDevelopment\(true\)/, 'build completion must use a forced development refresh');
assert.match(css, /\.development-build-summary > \.development-activation-facts > span \{[^}]*width: auto;[^}]*height: auto;[^}]*min-width: 0;[^}]*max-width: 100%;[^}]*flex: 0 1 auto;[^}]*overflow: hidden;[^}]*text-overflow: ellipsis;/, 'fact entries must shrink and ellipsize instead of overflowing the detail pane');
assert.match(css, /\.development-detail-header \{[^}]*display: flex;/, 'development detail header must remain a flex layout');
assert.match(css, /@container agent-main \(max-width: 880px\) \{[\s\S]*?\.development-rail-head \{ display: none; \}/, 'compact workspace rail must not consume vertical reading space');
assert.match(css, /@container agent-main \(max-width: 880px\) \{[\s\S]*?\.instruction-panel-head \{ min-height: 36px; \}/, 'compact project rules must retain a usable detail viewport');
assert.match(css, /@container detail-pane \(min-width: 500px\) and \(max-width: 640px\) \{[\s\S]*?\.development-detail-header \{[^}]*flex-direction: row;/, 'minimum desktop detail header must keep title and actions on one row');
assert.match(css, /@container detail-pane \(min-width: 500px\) and \(max-width: 640px\) \{[\s\S]*?\.development-detail-actions \{[^}]*width: auto;[^}]*margin: 0 0 0 auto;/, 'minimum desktop actions must not reserve a second row');

assert.match(page, /progress\.stage === 'activating'.*正在启用本机开发版/);
assert.match(main, /await buildLocalProject\(agentApi, projectId, onProgress\)/);

async function localBuild(kind: string, fault = '') {
  const calls: string[] = [];
  const progress: string[] = [];
  const sha = 'a'.repeat(64);
  const workspace = 'F:\\repo';
  const source = workspace + '\\project';
  const manifest = { id: 'sample', version: '1.2.3' };
  const api = new Proxy({}, {
    get(_, method: string) {
      return async (...args: unknown[]) => {
        calls.push(method);
        if (method === 'buildExtensionProject') {
          return { kind, draft: { manifest, definition: manifest, package_id: manifest.id, version: manifest.version,
            candidate_sha256: sha, workspace_path: workspace, source_root: source, workspace_root: workspace } };
        }
        if (method === 'activateExtensionCandidate') {
          assert.deepEqual(args, [kind, { ...manifest, workspace_root: workspace, candidate_sha256: sha }]);
          const target = kind === 'workflow' ? source : workspace;
          return { activation: { kind, version: manifest.version, extension_id: manifest.id,
            candidate_sha256: fault === 'wrong-sha' ? 'b'.repeat(64) : sha,
            target: { workspace_root: fault === 'other-root' ? 'F:\\other' : '\\\\?\\' + target },
            status: fault === 'partial' ? 'partial' : 'active' } };
        }
        assert.deepEqual(args, [manifest.id, manifest.version, sha]);
        if (fault && method.startsWith(fault)) throw new Error(fault);
      };
    },
  }) as Parameters<typeof buildLocalProject>[0];
  const run = buildLocalProject(api, 'local', stage => progress.push(stage));
  if (fault) await assert.rejects(run, /test|confirm|收据|未完全启用/);
  else await run;
  return { calls, progress };
}

for (const [kind, name] of [['plugin', 'Plugin'], ['skill', 'Skill'], ['workflow', 'Workflow'], ['expert', 'Expert'], ['instruction', 'InstructionPack']]) {
  const auto = ['plugin', 'skill', 'workflow'].includes(kind);
  const { calls, progress } = await localBuild(kind);
  assert.deepEqual(calls, ['buildExtensionProject', 'test' + name + 'Draft', 'confirm' + name + 'Draft', ...(auto ? ['activateExtensionCandidate'] : [])]);
  assert.deepEqual(progress, ['building', 'confirming', ...(auto ? ['activating'] : [])]);
}
for (const fault of ['test', 'confirm', 'wrong-sha', 'other-root', 'partial']) {
  const { calls } = await localBuild('skill', fault);
  assert.equal(calls.includes('activateExtensionCandidate'), !['test', 'confirm'].includes(fault));
}

console.log('extension activation UI checks passed');
