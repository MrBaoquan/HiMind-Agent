import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { execFileSync } from 'node:child_process';
import { createRequire } from 'node:module';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';

const [repo, evidence, debugPort = '9340', localPort = '18788'] = process.argv.slice(2);
assert.ok(repo && evidence, 'usage: node check-conversation-v03-installed.mjs <repo> <evidence-dir> [debug-port] [local-port]');
mkdirSync(evidence, { recursive: true });

const require = createRequire(resolve(repo, 'frontend/package.json'));
const { chromium } = require('playwright');
const health = await fetch(`http://127.0.0.1:${localPort}/health`).then(response => {
  assert.ok(response.ok, `isolated health endpoint returned ${response.status}`);
  return response.json();
});
const head = execFileSync('git', ['rev-parse', 'HEAD'], { cwd: repo, encoding: 'utf8' }).trim();
assert.equal(health.profile, 'conversation-v03-installed', 'refusing to test a non-isolated profile');
assert.equal(health.local_port, Number(localPort));
assert.equal(health.build?.commit, head.slice(0, 7), 'installed build must match the task source commit');
assert.ok(health.executable_path?.includes('conversation-v03-installed'), 'installed executable must be isolated');
const executableHash = createHash('sha256').update(readFileSync(health.executable_path)).digest('hex');

const browser = await chromium.connectOverCDP(`http://127.0.0.1:${debugPort}`);
const results = [];
const loadReceipt = name => {
  try {
    return JSON.parse(readFileSync(resolve(evidence, name), 'utf8'));
  } catch {
    return null;
  }
};
const matchesInstalledBuild = receipt => receipt?.result === 'PASS'
  && receipt.profile === health.profile
  && receipt.version === health.version
  && receipt.commit === health.build.commit
  && receipt.executableSha256?.toLowerCase() === executableHash;
for (const [file, name] of [
  ['installed-draft-isolation-r1.json', 'draft isolation across installed conversations'],
  ['installed-ime-receipt-r1.json', 'native Microsoft Pinyin composition and Enter guard'],
]) {
  const receipt = loadReceipt(file);
  if (matchesInstalledBuild(receipt)) results.push({ name, evidence: file, reused: true });
}
let page;
let cdp;
try {
  const context = browser.contexts()[0];
  page = context.pages().find(candidate => ['http://tauri.localhost/', 'https://tauri.localhost/', 'tauri://localhost/'].includes(candidate.url()));
  assert.ok(page, 'installed Tauri WebView2 page required');
  page.setDefaultTimeout(15000);
  cdp = await context.newCDPSession(page);

  const input = page.getByRole('textbox', { name: '消息', exact: true });
  const send = page.getByRole('button', { name: '发送', exact: true });
  const stop = page.getByRole('button', { name: /停止(本轮|会话)/ });
  const settings = page.getByRole('button', { name: '会话设置', exact: true });
  const settingsPanel = page.getByRole('region', { name: '会话设置', exact: true });
  const thumbnail = page.locator('.workspace-conversation-thumbnail img');
  const transcript = page.getByRole('log', { name: '对话消息' });
  const newConversation = page.getByRole('button', { name: '新建对话', exact: true });

  const metric = () => page.evaluate(() => {
    const rect = selector => {
      const element = document.querySelector(selector);
      if (!element || !element.getClientRects().length) return null;
      const box = element.getBoundingClientRect();
      const style = getComputedStyle(element);
      return {
        x: box.x, y: box.y, width: box.width, height: box.height, right: box.right, bottom: box.bottom,
        radius: style.borderRadius, borderWidth: style.borderTopWidth, border: style.borderTopColor,
        background: style.backgroundColor, color: style.color,
        hit: element.contains(document.elementFromPoint(box.x + box.width / 2, box.y + box.height / 2)),
      };
    };
    return {
      viewport: { width: innerWidth, height: innerHeight, documentWidth: document.documentElement.scrollWidth, bodyWidth: document.body.scrollWidth },
      theme: { className: document.documentElement.className, dataTheme: document.documentElement.dataset.theme },
      header: rect('.workspace-conversations-toolbar'), sidebar: rect('.workspace-conversations-list'),
      transcript: rect('.workspace-conversation-transcript'), composer: rect('.workspace-conversation-composer-card'),
      input: rect('.workspace-conversation-compose textarea'), action: rect('.workspace-conversation-send-action'),
      attachment: rect('[aria-label="添加附件"]'), thumbnail: rect('.workspace-conversation-thumbnail img'),
      settings: rect('.workspace-conversation-settings'),
      page: rect('.workspace-conversations'),
    };
  });

  const capture = async (name, { requireAttachment = true } = {}) => {
    const measured = await metric();
    assert.ok(measured.composer, `${name}: composer is visible`);
    assert.ok(measured.action?.hit, `${name}: send or stop action is reachable`);
    if (requireAttachment) assert.ok(measured.attachment?.hit, `${name}: attachment action is reachable`);
    assert.ok(measured.viewport.documentWidth <= measured.viewport.width, `${name}: no document horizontal overflow`);
    assert.ok(measured.viewport.bodyWidth <= measured.viewport.width, `${name}: no body horizontal overflow`);
    assert.equal(measured.composer.radius, '24px', `${name}: composer radius`);
    assert.equal(measured.composer.borderWidth, '1px', `${name}: composer border`);
    assert.equal(measured.action.width, 40, `${name}: action width`);
    assert.equal(measured.action.height, 40, `${name}: action height`);
    if (measured.transcript) {
      assert.ok(Math.abs(measured.transcript.x - measured.composer.x) <= 1, `${name}: transcript/composer left alignment`);
      assert.ok(Math.abs(measured.transcript.width - measured.composer.width) <= 1, `${name}: transcript/composer width alignment`);
    }
    await page.screenshot({ path: resolve(evidence, `${name}.png`) });
    results.push({ name, measured });
    return measured;
  };

  const setViewport = async (width, height, colorScheme = 'light') => {
    await cdp.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile: false });
    await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: colorScheme }] });
    await page.waitForFunction(([expectedWidth, expectedHeight]) => innerWidth === expectedWidth && innerHeight === expectedHeight, [width, height]);
    await page.evaluate(() => new Promise(resolveFrame => requestAnimationFrame(() => requestAnimationFrame(resolveFrame))));
  };

  const project = page.getByLabel('项目', { exact: true });
  await project.selectOption({ label: 'HiMind-Agent' });
  await newConversation.click();
  await input.waitFor({ state: 'visible' });
  await page.waitForFunction(() => {
    const field = document.querySelector('.workspace-conversation-compose textarea');
    return field && !field.disabled;
  });
  assert.equal(await input.inputValue(), '', 'new conversation starts with an empty draft');

  await setViewport(1440, 900, 'light');
  await input.evaluate(element => element.blur());
  await capture('installed-empty-light-1440');

  await settings.click();
  await settingsPanel.getByText('权限与运行限制', { exact: true }).waitFor();
  const settingsBox = await capture('installed-settings-light-1440');
  assert.ok(settingsBox.settings, 'settings panel is visible');
  await page.keyboard.press('Escape');
  await settingsPanel.waitFor({ state: 'detached' });
  assert.ok(await settings.evaluate(element => document.activeElement === element), 'Escape restores focus to settings trigger');
  results.push({ name: 'Escape closed settings and restored focus' });

  await context.grantPermissions(['clipboard-read', 'clipboard-write']);
  await input.focus();
  await page.evaluate(async () => navigator.clipboard.writeText('这是卡住时的截图。'));
  await page.keyboard.press('Control+v');
  await page.waitForFunction(() => document.querySelector('.workspace-conversation-compose textarea')?.value === '这是卡住时的截图。');
  assert.equal(await input.inputValue(), '这是卡住时的截图。', 'plain clipboard text is preserved');

  const pngPath = resolve(repo, 'docs/ui-reviews/conversation-v03/sample-build.png');
  const png = readFileSync(pngPath).toString('base64');
  await page.evaluate(async encoded => {
    const bytes = Uint8Array.from(atob(encoded), character => character.charCodeAt(0));
    const blob = new Blob([bytes], { type: 'image/png' });
    await navigator.clipboard.write([new ClipboardItem({ 'image/png': blob })]);
  }, png);
  await page.keyboard.press('Control+v');
  await thumbnail.waitFor({ state: 'visible' });
  assert.equal(await input.inputValue(), '这是卡住时的截图。', 'image paste does not replace the text draft');
  assert.ok(await thumbnail.evaluate(image => image.complete && image.naturalWidth > 0 && image.naturalHeight > 0), 'pasted image renders a real thumbnail');
  await input.evaluate(element => element.blur());
  await capture('installed-pasted-light-1440');
  await page.getByRole('button', { name: '移除图片', exact: true }).click();
  await thumbnail.waitFor({ state: 'detached' });
  assert.equal(await input.inputValue(), '这是卡住时的截图。', 'removing image preserves text');

  await page.evaluate(async encoded => {
    const bytes = Uint8Array.from(atob(encoded), character => character.charCodeAt(0));
    const blob = new Blob([bytes], { type: 'image/png' });
    await navigator.clipboard.write([new ClipboardItem({ 'image/png': blob })]);
  }, png);
  await page.keyboard.press('Control+v');
  await thumbnail.waitFor({ state: 'visible' });
  await input.fill('这是卡住时的截图。');
  const before = (await metric()).action;
  await send.click();
  await stop.waitFor({ state: 'visible', timeout: 20000 });
  await page.getByText('包含 1 张图片', { exact: true }).waitFor({ timeout: 30000 });
  await input.fill('停止后保留的草稿');
  const generating = (await capture('installed-generating-light-1440', { requireAttachment: false })).action;
  assert.deepEqual([generating.x, generating.y, generating.width, generating.height], [before.x, before.y, before.width, before.height], 'stop action occupies the send action position');
  await stop.click();
  await stop.waitFor({ state: 'hidden', timeout: 30000 });
  await send.waitFor({ state: 'visible' });
  assert.equal(await input.inputValue(), '停止后保留的草稿', 'stopping preserves the next-turn draft');
  results.push({ name: 'stop restored send and preserved draft', transcript: await transcript.innerText() });

  const sentText = '这是卡住时的截图。';
  await page.reload();
  await input.waitFor({ state: 'visible' });
  await transcript.locator('article.user').filter({ hasText: sentText }).waitFor({ timeout: 30000 });
  assert.equal(await input.inputValue(), '停止后保留的草稿', 'draft survives a WebView reload');
  results.push({ name: 'conversation restored after WebView reload', sentText, draft: await input.inputValue() });

  const followUpText = '下一轮只发送文字';
  await input.fill(followUpText);
  await send.click();
  await stop.waitFor({ state: 'visible', timeout: 20000 });
  const followUpMessage = transcript.locator('article.user').filter({ hasText: followUpText }).last();
  await followUpMessage.waitFor({ timeout: 30000 });
  const followUpContent = await followUpMessage.innerText();
  assert.doesNotMatch(followUpContent, /包含\s*1\s*张图片/, 'the next text-only turn has no image attachment');
  assert.equal(await thumbnail.count(), 0, 'the image preview is cleared after its authorized turn');
  await capture('installed-text-only-follow-up-1440', { requireAttachment: false });
  await stop.click();
  await stop.waitFor({ state: 'hidden', timeout: 30000 });
  await send.waitFor({ state: 'visible' });
  results.push({
    name: 'one-turn image authorization is consumed before the next text-only request',
    firstTurn: { content: sentText, imageCount: 1 },
    nextTurn: { content: followUpText, imageCount: 0 },
  });

  await input.fill('');
  await newConversation.click();
  await page.waitForFunction(() => !document.querySelector('.workspace-conversation-compose textarea')?.disabled);
  for (const width of [1024, 768, 420, 360, 320]) {
    await setViewport(width, width <= 420 ? 680 : 768, width <= 360 ? 'dark' : 'light');
    await capture(`installed-empty-${width}-${width <= 360 ? 'dark' : 'light'}`);
  }
  await setViewport(360, 680, 'dark');
  await settings.click();
  const narrowSettings = await capture('installed-settings-dark-360');
  assert.ok(narrowSettings.settings, 'settings drawer is visible at 360px');
  const composer = narrowSettings.composer;
  const panel = narrowSettings.settings;
  const overlapsComposer = panel.x < composer.right && panel.right > composer.x && panel.y < composer.bottom && panel.bottom > composer.y;
  assert.equal(overlapsComposer, false, 'narrow settings do not cover the composer');
  await page.keyboard.press('Escape');
  await settingsPanel.waitFor({ state: 'detached' });
  assert.ok(await settings.evaluate(element => document.activeElement === element), 'narrow Escape restores focus');

  const summary = {
    title: 'HiMind conversation v0.3 installed WebView2 validation',
    testedAt: new Date().toISOString(),
    classification: 'isolated native Tauri WebView2 installation; not the production profile',
    installed: {
      version: health.version, profile: health.profile, localPort: health.local_port,
      commit: health.build.commit, sourceHead: head, executablePath: health.executable_path, executableSha256: executableHash,
    },
    checks: results,
    reusedReceipts: results.filter(result => result.reused).map(result => result.evidence),
    limits: [
      'The real Codex image and follow-up text requests were stopped after acceptance; attachment dispatch and one-turn consumption were verified, not completed image reasoning.',
      'The production profile on port 18181 was not interacted with.',
    ],
  };
  const comparisonPairs = [
    ['comparison-empty-light-1440.png', 'installed-empty-light-1440.png', 'reference-empty-light.png', 1440, 900],
    ['comparison-pasted-light-1440.png', 'installed-pasted-light-1440.png', 'reference-pasted-light.png', 1440, 900],
    ['comparison-generating-light-1440.png', 'installed-generating-light-1440.png', 'reference-generating-light.png', 1440, 900],
    ['comparison-empty-dark-360.png', 'installed-empty-360-dark.png', 'reference-narrow-dark.png', 360, 680],
    ['comparison-settings-light-1440.png', 'installed-settings-light-1440.png', 'reference-desktop-light.png', 1440, 900],
    ['comparison-settings-dark-360.png', 'installed-settings-dark-360.png', 'reference-narrow-dark.png', 360, 680],
  ];
  const comparisonBrowser = await chromium.launch({ channel: 'msedge', headless: true });
  try {
    const comparisonPage = await comparisonBrowser.newPage({ viewport: { width: 2880, height: 960 }, deviceScaleFactor: 1 });
    for (const [name, installedName, referenceName, width, height] of comparisonPairs) {
      const installed = readFileSync(resolve(evidence, installedName)).toString('base64');
      const reference = readFileSync(resolve(repo, 'docs/ui-reviews/conversation-v03', referenceName)).toString('base64');
      await comparisonPage.setViewportSize({ width: width * 2, height: height + 36 });
      await comparisonPage.setContent(`<!doctype html><meta charset="utf-8"><style>*{box-sizing:border-box}body{margin:0;background:#FEFEFF;color:#191921;font:14px "Segoe UI",sans-serif}.pair{display:grid;grid-template-columns:${width}px ${width}px;grid-template-rows:36px ${height}px;width:${width * 2}px}.pair strong{padding:9px 12px;font-weight:600}.pair img{display:block;width:${width}px;height:${height}px}</style><div class="pair"><strong>HiMind Agent · 安装版 ${width} × ${height}</strong><strong>认可 v0.3 预览 ${width} × ${height}</strong><img src="data:image/png;base64,${installed}"><img src="data:image/png;base64,${reference}"></div>`);
      await comparisonPage.screenshot({ path: resolve(evidence, name) });
      results.push({ name, comparison: [installedName, `docs/ui-reviews/conversation-v03/${referenceName}`] });
    }
  } finally {
    await comparisonBrowser.close();
  }
  writeFileSync(resolve(evidence, 'installed-geometry-r4.json'), JSON.stringify(summary, null, 2));
  const markdown = [
    '# Installed WebView2 conversation v0.3 check',
    '',
    `Captured: ${summary.testedAt}`,
    `Installed: ${health.version} / ${health.profile} / commit ${health.build.commit}`,
    `Executable SHA-256: ${executableHash}`,
    '',
    '## Results',
    '',
    ...results.map(result => `- PASS: ${result.name}`),
    '',
    '## Evidence',
    '',
    ...results.filter(result => result.measured).map(result => `- ${result.name}.png`),
    ...results.filter(result => result.evidence).map(result => `- ${result.evidence} (matching executable receipt reused)`),
    '- installed-geometry-r4.json',
    '',
    '## Approved preview mapping',
    '',
    '- installed-empty-light-1440.png -> docs/ui-reviews/conversation-v03/reference-empty-light.png',
    '- installed-settings-light-1440.png -> docs/ui-reviews/conversation-v03/reference-desktop-light.png (settings state is product-specific)',
    '- installed-pasted-light-1440.png -> docs/ui-reviews/conversation-v03/reference-pasted-light.png',
    '- installed-generating-light-1440.png -> docs/ui-reviews/conversation-v03/reference-generating-light.png',
    '- installed-empty-360-dark.png -> docs/ui-reviews/conversation-v03/reference-narrow-dark.png',
    '- installed-settings-dark-360.png -> docs/ui-reviews/conversation-v03/reference-narrow-dark.png (settings state is product-specific)',
    ...comparisonPairs.map(([name]) => `- ${name}`),
    '',
    '## Limits',
    '',
    ...summary.limits.map(limit => `- ${limit}`),
    '',
    'This report is for the real isolated Tauri WebView2 installation. It is not evidence from a browser fixture and does not claim the production profile was validated.',
    '',
  ].join('\n');
  writeFileSync(resolve(evidence, 'installed-review-r4.md'), markdown, 'utf8');
  console.log(markdown);
} catch (error) {
  writeFileSync(resolve(evidence, 'installed-geometry-r4.json'), JSON.stringify({
    origin: 'isolated native Tauri WebView2',
    profile: health.profile,
    version: health.version,
    commit: health.build?.commit,
    executableSha256: executableHash,
    completedChecks: results,
    failure: String(error?.stack ?? error),
  }, null, 2));
  throw error;
} finally {
  if (cdp) {
    await cdp.send('Emulation.clearDeviceMetricsOverride').catch(() => {});
    await cdp.send('Emulation.setEmulatedMedia', { features: [] }).catch(() => {});
    await cdp.detach().catch(() => {});
  }
  await browser.close();
}
