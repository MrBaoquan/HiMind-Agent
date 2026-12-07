import assert from 'node:assert/strict';
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import react from '@vitejs/plugin-react';
import { chromium } from 'playwright';
import { createServer } from 'vite';
import { sessionAction, sessionDetails, showSessionDetails, waitForSessionFocus } from './fixtures/conversation-controls.mjs';

const root = fileURLToPath(new URL('../', import.meta.url));
const evidence = process.env.CONVERSATION_V03_EVIDENCE || resolve(root, '../target/conversation-v03-browser');
const reference = process.env.CONVERSATION_V03_REFERENCE || resolve(root, '../docs/ui-reviews/conversation-v03');
const sample = readFileSync(resolve(reference, 'sample-build.png')).toString('base64');
const buildTitle = '优化扩展构建反馈';
const releaseTitle = '梳理扩展发布计划';
const buildQuestion = '扩展构建时进度图标不转。能帮我看一下吗？';
const buildAnswer = '可以。把卡住时的截图贴到这里，我会先核对界面停在了哪个构建阶段。';
const pastedDraft = '这是卡住时的截图。';
const mount = '/__conversation-v03';
const dimensions = [[1440, 900], [1024, 768], [768, 720], [360, 680], [320, 680]];
const clipboardOnly = process.argv.includes('--clipboard-only');
const historyOnly = process.argv.includes('--history-only');
const receipts = [];
const screenshots = [];
const pairings = [];
const errors = [];
const geometryErrors = [];
mkdirSync(evidence, { recursive: true });

const server = await createServer({
  root, configFile: false, cacheDir: resolve(evidence, 'vite-cache'),
  plugins: [react(), {
    name: 'conversation-v03-fixture',
    configureServer(vite) {
      vite.middlewares.use(mount, async (_request, response) => {
        const html = '<!doctype html><html lang="zh-CN"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><link rel="icon" href="data:,"></head><body><div id="root"></div><script type="module" src="/scripts/fixtures/workspace-conversation.tsx"></script></body></html>';
        response.setHeader('Content-Type', 'text/html; charset=UTF-8');
        response.end(await vite.transformIndexHtml(mount, html));
      });
    },
  }],
  server: { host: '127.0.0.1', port: 0 },
});

const message = page => page.getByRole('textbox', { name: '消息', exact: true });
const send = page => page.getByRole('button', { name: '发送', exact: true });
const stop = page => page.getByRole('button', { name: '停止本轮', exact: true });
const thumb = page => page.locator('.workspace-conversation-thumbnail img');
const history = page => page.locator('button[aria-controls="shell-sidebar"], .conversation-history-toggle').first();
const newConversation = page => page.getByRole('button', { name: '新对话', exact: true });
const settingsPanel = sessionDetails;
const themeValues = {
  light: { background: 'rgb(254, 254, 255)', history: 'rgb(247, 247, 248)', text: 'rgb(25, 25, 33)', composerBorder: 'rgb(221, 221, 227)', accent: 'rgb(83, 57, 232)' },
  dark: { background: 'rgb(23, 23, 27)', history: 'rgb(32, 32, 36)', text: 'rgb(242, 241, 247)', composerBorder: 'rgb(72, 72, 81)', accent: 'rgb(184, 169, 255)' },
};

function usePage(context) {
  return context.newPage().then(page => {
    page.setDefaultTimeout(7000);
    page.on('pageerror', error => errors.push(error.message));
    return page;
  });
}

async function openFixture(page, url, extra = '') {
  await page.goto(url + extra, { waitUntil: 'domcontentloaded', timeout: 20_000 });
  await message(page).waitFor();
  if (!extra.includes('v03-fresh')) {
    await page.getByText(buildQuestion, { exact: true }).waitFor();
    await page.getByText(buildAnswer, { exact: true }).waitFor();
  }
  await page.evaluate(() => document.fonts.ready);
}

async function geometry(page) {
  return page.evaluate(() => {
    const box = selector => {
      const node = document.querySelector(selector);
      if (!node || node.getClientRects().length === 0) return null;
      const { x, y, width, height, right, bottom } = node.getBoundingClientRect();
      const style = getComputedStyle(node);
      const paddingLeft = parseFloat(style.paddingLeft) || 0;
      const paddingRight = parseFloat(style.paddingRight) || 0;
      return {
        x, y, width, height, right, bottom,
        hit: node.contains(document.elementFromPoint(x + width / 2, y + height / 2)),
        clientWidth: node.clientWidth,
        scrollWidth: node.scrollWidth,
        background: style.backgroundColor,
        color: style.color,
        border: style.borderTopColor,
        borderWidth: style.borderTopWidth,
        radius: style.borderTopLeftRadius,
        fontSize: style.fontSize,
        paddingLeft, paddingRight,
        contentLeft: x + node.clientLeft + paddingLeft,
        contentRight: x + node.clientLeft + node.clientWidth - paddingRight,
        scrollbarGutter: width - node.clientWidth - (parseFloat(style.borderLeftWidth) || 0) - (parseFloat(style.borderRightWidth) || 0),
      };
    };
    const color = value => value.match(/[\d.]+/g).slice(0, 3).map(Number).map(channel => {
      const linear = channel / 255;
      return linear <= 0.04045 ? linear / 12.92 : ((linear + 0.055) / 1.055) ** 2.4;
    }).reduce((sum, channel, index) => sum + channel * [0.2126, 0.7152, 0.0722][index], 0);
    const contrast = (foreground, background) => {
      const values = [color(foreground), color(background)];
      return Number(((Math.max(...values) + 0.05) / (Math.min(...values) + 0.05)).toFixed(2));
    };
    const page = box('.workspace-conversations');
    const sidebar = box('.conversation-main-sidebar') ?? box('.workspace-conversations-list');
    const transcript = box('.workspace-conversation-messages');
    const composer = box('.workspace-conversation-composer-card');
    const input = box('.workspace-conversation-composer-card textarea');
    const action = box('.workspace-conversation-send-action');
    const attachment = box('[aria-label="添加附件"]');
    const image = box('.workspace-conversation-thumbnail img');
    const settings = box('.workspace-conversation-settings');
    const settingsHeader = box('.workspace-conversation-settings-toolbar');
    const settingsBody = box('.workspace-conversation-settings-body');
    const settingsFacts = box('.workspace-conversation-settings-facts');
    const settingsLimits = box('.workspace-conversation-settings-limits');
    const settingsActions = box('.workspace-conversation-settings-actions');
    const settingsDrawer = box('.conversation-settings-drawer[open]');
    const detailsPopover = box('.conversation-details-popover');
    const userBubble = box('.managed-user-bubble');
    const userActions = box('article.user .managed-message-actions');
    const welcome = box('.workspace-conversation-welcome');
    return {
      viewport: { width: innerWidth, height: innerHeight, scrollWidth: document.documentElement.scrollWidth },
      page, sidebar, transcript, composer, input, action, attachment, image, settings, welcome,
      settingsHeader, settingsBody, settingsFacts, settingsLimits, settingsActions, settingsDrawer, detailsPopover, userBubble, userActions,
      contrast: {
        text: contrast(input.color, composer.background),
        action: contrast(action.color, action.background),
        settings: settings && contrast(settings.color, settings.background),
      },
    };
  });
}

function assertGeometry(measured, theme, state) {
  const { viewport, page, sidebar, transcript, composer, input, action, attachment, image, settings, contrast } = measured;
  const label = state + ' at ' + viewport.width + ' px, ' + theme;
  const palette = themeValues[theme];
  assert.equal(viewport.scrollWidth, viewport.width, 'document overflows: ' + label);
  assert.equal(page.background, palette.background, 'page background: ' + label);
  if (sidebar) assert.equal(sidebar.background, palette.history, 'history background: ' + label);
  assert.equal(input.color, palette.text, 'input text color: ' + label);
  assert.equal(input.fontSize, '14px', 'input type scale: ' + label);
  assert.equal(composer.radius, '16px', 'composer curvature follows the HiMind prototype: ' + label);
  assert.equal(composer.borderWidth, '1px', 'composer border width: ' + label);
  assert.equal(composer.border, palette.composerBorder, 'composer border color: ' + label);
  assert.equal(action.width, 32, 'action width: ' + label);
  assert.equal(action.height, 32, 'action height: ' + label);
  assert.ok(action.radius === '50%' || parseFloat(action.radius) >= 16, 'round action: ' + label);
  assert.ok(action.x - composer.x > composer.width / 2, 'action is in the lower right: ' + label);
  assert.ok(action.y >= input.bottom - 1, 'action is below the draft: ' + label);
  if (attachment) assert.ok(attachment.x - composer.x < 28 && attachment.bottom >= action.y + 30, 'attachment is in the lower left: ' + label);
  assert.ok(contrast.text >= 4.5, 'input contrast: ' + label);
  if (state === 'pasted' || state === 'generating') {
    assert.equal(action.background, palette.accent, 'action accent: ' + label);
    assert.ok(contrast.action >= 3, 'action icon contrast: ' + label);
  }
  if (state === 'pasted') {
    assert.ok(image?.width >= 64 && image?.height >= 56, 'thumbnail is legible: ' + label);
  }
  const { settingsDrawer, detailsPopover } = measured;
  if (measured.userBubble && measured.userActions) {
    assert.ok(measured.userActions.y >= measured.userBubble.bottom, 'message actions stay outside the bubble: ' + label);
    if (viewport.width === 1440) assert.ok(measured.userBubble.height <= 49, 'the sample message keeps its single-line density: ' + label);
  }
  for (const item of settingsDrawer ? [settingsDrawer, settings] : [input, action, attachment, image, settings]) {
    if (!item) continue;
    assert.ok(item.hit && item.x >= 0 && item.right <= viewport.width + 1 && item.y >= 0 && item.bottom <= viewport.height + 1,
      'control is covered or outside the viewport: ' + label);
  }
  const minimumWidth = viewport.width <= 360 ? page.width - 32 : settings ? 390 : 510;
  assert.ok(composer.width >= minimumWidth, 'composer width: ' + label);
  assert.ok(composer.x >= page.x && composer.right <= page.right, 'composer stays within the reading region: ' + label);
  if (settings) {
    assert.equal(settings.background, palette.background, 'shared settings theme: ' + label);
    const { settingsHeader, settingsBody, settingsFacts, settingsLimits, settingsActions } = measured;
    for (const region of [settingsHeader, settingsBody]) {
      assert.equal(region.paddingLeft, 16, 'settings left inset: ' + label);
      assert.equal(region.paddingRight, 16, 'settings right inset: ' + label);
    }
    assert.ok(Math.abs(settingsHeader.contentLeft - settingsBody.contentLeft) <= 1, 'settings title/body left baseline: ' + label);
    assert.ok(Math.abs(settingsHeader.contentRight - settingsBody.contentRight) <= 1, 'settings title/body scrollbar-aware right baseline: ' + label);
    for (const block of [settingsFacts, settingsLimits]) {
      assert.ok(Math.abs(block.x - settingsBody.contentLeft) <= 1, 'settings full-width left baseline: ' + label);
      assert.ok(Math.abs(block.right - settingsBody.contentRight) <= 1, 'settings full-width right baseline: ' + label);
    }
    assert.ok(Math.abs(settingsActions.right - settingsBody.contentRight) <= 1, 'settings action right baseline: ' + label);
    assert.ok(contrast.settings >= 4.5 && settings.scrollWidth <= settings.clientWidth + 1, 'settings text is legible: ' + label);
    if (settingsDrawer) {
      assert.ok(!input.hit && !action.hit && settingsDrawer.height === viewport.height, 'settings drawer owns the viewport and pointer: ' + label);
    } else if (detailsPopover) {
      assert.ok(detailsPopover.hit && detailsPopover.x >= 0 && detailsPopover.right <= viewport.width
        && detailsPopover.y >= 0 && detailsPopover.bottom <= viewport.height, 'session details fit in the viewport: ' + label);
      assert.ok(detailsPopover.bottom <= input.y, 'session details leave the composer available: ' + label);
    } else {
      assert.ok(transcript.height >= 120 && transcript.hit, 'settings leave space to read: ' + label);
      assert.ok(settings.right <= input.x + 1 || settings.x >= input.right - 1 || settings.bottom <= input.y + 1,
        'settings leave the composer available: ' + label);
    }
  }
}

async function screenshot(page, theme, state, referenceState) {
  const { width, height } = page.viewportSize();
  const kind = state + '-' + theme + '-' + width;
  const path = resolve(evidence, 'product-' + kind + '.png');
  await page.screenshot({ path, animations: 'disabled' });
  const measured = await geometry(page);
  screenshots.push({ state, theme, width, height, path, measured, referenceState });
  try {
    assertGeometry(measured, theme, state);
  } catch (error) {
    geometryErrors.push({ state, theme, width, message: error.message });
  }
  return measured;
}

async function clipboardPaste(page, type) {
  const input = message(page);
  await input.focus();
  await page.evaluate(async ({ type, sample }) => {
    if (type === 'text') {
      await navigator.clipboard.writeText('普通文字粘贴');
      return;
    }
    const bytes = Uint8Array.from(atob(sample), char => char.charCodeAt(0));
    await navigator.clipboard.write([new ClipboardItem({ 'image/png': new Blob([bytes], { type: 'image/png' }) })]);
  }, { type, sample });
  await page.keyboard.press('Control+v');
}

async function waitForInputValue(page, expected) {
  await page.waitForFunction(value => document.querySelector('textarea[aria-label="消息"]')?.value === value, expected);
}

async function waitForThumbnail(page) {
  await thumb(page).waitFor();
  await page.waitForFunction(() => {
    const image = document.querySelector('.workspace-conversation-thumbnail img');
    return image instanceof HTMLImageElement && image.complete && image.naturalWidth > 0 && image.naturalHeight > 0;
  });
}

async function openThread(page, title) {
  if (await history(page).getAttribute('aria-expanded') === 'false') await history(page).click();
  await page.locator('.workspace-conversations-list').getByRole('button', { name: new RegExp('^' + title) }).first().click();
  await message(page).waitFor();
}

async function openSettings(page) {
  await showSessionDetails(page);
  await settingsPanel(page).getByRole('heading', { name: '会话详情', exact: true }).waitFor();
  await settingsPanel(page).getByText(/existing-codex-model/).waitFor();
  const capability = settingsPanel(page).locator('details').filter({ has: page.getByText('详细能力', { exact: true }) });
  assert.equal(await capability.getAttribute('open'), null, 'long capability details start folded');
  assert.equal(await settingsPanel(page).locator('details[aria-label="执行器实例记录"]').getAttribute('open'), null, 'instance details start folded');
}

const imageActions = page => page.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-v03-image-actions') || '[]'));
const sentTurns = page => page.evaluate(() => JSON.parse(localStorage.getItem('managed-conversation-browser-backend') || '{}').events
  .filter(row => row.event.event_type === 'message.user' && !row.event.turn_id.endsWith(':initial')));

async function verifyPastingAndIsolation(page) {
  const input = message(page);
  await clipboardPaste(page, 'text');
  await waitForInputValue(page, '普通文字粘贴');
  assert.deepEqual(await imageActions(page), []);
  await input.press('End');
  await input.press('Shift+Enter');
  await waitForInputValue(page, '普通文字粘贴\n');
  await input.fill('中文输入法候选词');
  const defaultPrevented = await input.evaluate(element => {
    element.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true, data: '' }));
    element.dispatchEvent(new CompositionEvent('compositionupdate', { bubbles: true, data: '中文输入法候选词' }));
    const enter = new KeyboardEvent('keydown', { bubbles: true, cancelable: true, key: 'Enter', code: 'Enter', isComposing: true });
    element.dispatchEvent(enter);
    element.dispatchEvent(new CompositionEvent('compositionend', { bubbles: true, data: '中文输入法候选词' }));
    return enter.defaultPrevented;
  });
  assert.equal(defaultPrevented, false, 'Enter is left to the composing input method');
  assert.deepEqual(await sentTurns(page), []);
  await waitForInputValue(page, '中文输入法候选词');
  await page.reload();
  await waitForInputValue(page, '中文输入法候选词');
  await clipboardPaste(page, 'image');
  await waitForThumbnail(page);
  const [removed] = await imageActions(page);
  assert.equal(removed.action, 'issued');
  await page.getByRole('button', { name: /移除图片/ }).click();
  await thumb(page).waitFor({ state: 'hidden' });
  assert.deepEqual((await imageActions(page)).at(-1), { ...removed, action: 'released' });
  await waitForInputValue(page, '中文输入法候选词');
  await clipboardPaste(page, 'image');
  await waitForThumbnail(page);
  const firstImage = (await imageActions(page)).at(-1);
  await clipboardPaste(page, 'image');
  await page.getByRole('button', { name: '移除第 2 张图片', exact: true }).waitFor();
  const secondImage = (await imageActions(page)).at(-1);
  assert.equal(secondImage.action, 'issued');
  assert.notEqual(secondImage.grant, firstImage.grant);
  await page.reload();
  await waitForInputValue(page, '中文输入法候选词');
  await page.getByRole('button', { name: '移除第 2 张图片', exact: true }).waitFor();
  assert.deepEqual((await imageActions(page)).slice(-2), [firstImage, secondImage]);
  await openThread(page, releaseTitle);
  await waitForInputValue(page, '');
  await thumb(page).waitFor({ state: 'hidden' });
  await input.fill('另一个会话的独立草稿');
  await openThread(page, buildTitle);
  await waitForInputValue(page, '中文输入法候选词');
  await page.getByRole('button', { name: '移除第 2 张图片', exact: true }).waitFor();
  await openThread(page, releaseTitle);
  await waitForInputValue(page, '另一个会话的独立草稿');
  await openThread(page, buildTitle);
  await waitForInputValue(page, '中文输入法候选词');
  await input.fill(pastedDraft);
  await send(page).click();
  await stop(page).waitFor();
  await thumb(page).waitFor({ state: 'hidden' });
  assert.deepEqual((await imageActions(page)).at(-1), { ...secondImage, action: 'consumed' });
  await stop(page).click();
  await send(page).waitFor();
  await input.fill('下一轮只发送文字');
  await input.press('Enter');
  await stop(page).waitFor();
  const sent = await sentTurns(page);
  assert.deepEqual(sent.map(row => [row.session_id, row.event.payload.content, row.event.payload.image_count]), [
    ['managed:v03-build', pastedDraft, 2],
    ['managed:v03-build', '下一轮只发送文字', undefined],
  ]);
  assert.deepEqual((await imageActions(page)).filter(event => event.action === 'consumed'),
    [firstImage, secondImage].map(event => ({ ...event, action: 'consumed' })));
  receipts.push({
    name: 'Clipboard keyboard paste, removable thumbnail, composition guard, Shift+Enter, Enter, reload, draft isolation, and authorization release or one-time use',
    clipboard: 'Chromium Clipboard API + Control+v',
    inputMethod: 'synthetic browser composition events; Windows native IME not exercised',
    authorization: 'isolated backend fixture; native authorization tested separately',
    imageActions: await imageActions(page),
  });
}

async function verifyNewAndUnsupported(browser, url) {
  for (const unsupported of [false, true]) {
    const context = await browser.newContext({ viewport: { width: 1024, height: 768 }, permissions: ['clipboard-read', 'clipboard-write'] });
    try {
      const page = await usePage(context);
      await openFixture(page, url, unsupported ? '&image-unsupported' : '&v03-fresh');
      if (unsupported) {
        await openSettings(page);
        await page.keyboard.press('Escape');
        await clipboardPaste(page, 'image');
        await page.getByRole('alert').getByText('此会话不能粘贴图片。', { exact: true }).waitFor();
        assert.deepEqual(await imageActions(page), []);
        await clipboardPaste(page, 'text');
        await waitForInputValue(page, '普通文字粘贴');
        receipts.push({ name: 'Runtime with no reported image capability rejects image paste and accepts text paste' });
      } else {
        await page.getByRole('heading', { name: '想在这个工作区做什么？' }).waitFor();
        await message(page).fill(pastedDraft);
        await clipboardPaste(page, 'image');
        await waitForThumbnail(page);
        await waitForInputValue(page, pastedDraft);
        const [grant] = await imageActions(page);
        assert.equal(grant.action, 'issued');
        assert.match(grant.session, /^managed:/);
        await send(page).click();
        await stop(page).waitFor();
        assert.deepEqual((await imageActions(page)).at(-1), { ...grant, action: 'consumed' });
        receipts.push({ name: 'Paste into a fresh workspace creates its conversation and keeps the first text draft', imageActions: await imageActions(page) });
      }
    } finally {
      await context.close();
    }
  }
}

async function pairScreenshots(browser) {
  for (const result of screenshots.filter(row => row.referenceState)) {
    const ref = resolve(reference, 'reference-' + result.referenceState + '-' + result.theme + '.png');
    assert.ok(existsSync(ref), 'missing approved reference ' + ref);
    const images = [ref, result.path].map(path => 'data:image/png;base64,' + readFileSync(path).toString('base64'));
    const path = resolve(evidence, 'comparison-' + result.state + '-' + result.theme + '-' + result.width + '.png');
    const page = await browser.newPage({ viewport: { width: result.width * 2 + 48, height: result.height + 64 } });
    try {
      await page.setContent('<!doctype html><html lang="zh-CN"><head><meta charset="utf-8"><style>body{margin:16px;background:#252531;color:#f4f3f8;font:15px system-ui,sans-serif;display:flex;gap:16px}figure{margin:0}figcaption{padding:0 0 8px}img{display:block}</style></head><body>' +
        images.map((image, index) => '<figure><figcaption>' + [
          result.state === 'settings' ? '认可预览（未设计设置面板）' : '认可预览', 'HiMind 浏览器隔离界面',
        ][index] +
          ' · ' + result.width + ' × ' + result.height + '</figcaption><img src="' + image + '"></figure>').join('') + '</body></html>');
      const sizes = await page.locator('img').evaluateAll(nodes => Promise.all(nodes.map(async node => {
        await node.decode();
        return [node.naturalWidth, node.naturalHeight];
      })));
      assert.deepEqual(sizes, [[result.width, result.height], [result.width, result.height]]);
      await page.screenshot({ path, fullPage: true });
      pairings.push({ state: result.state, theme: result.theme, width: result.width, height: result.height, path, reference: ref, product: result.path });
    } finally {
      await page.close();
    }
  }
}

let browser;
try {
  await server.listen();
  browser = await chromium.launch({
    headless: true,
    ...(process.env.CHROMIUM_EXECUTABLE ? { executablePath: process.env.CHROMIUM_EXECUTABLE } : {}),
  });
  const url = 'http://127.0.0.1:' + server.httpServer.address().port + mount + '?shell-entry&v03';
  if (!clipboardOnly) {
    for (const theme of ['light', 'dark']) {
      const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, colorScheme: theme, reducedMotion: 'reduce' });
      try {
        const page = await usePage(context);
        await openFixture(page, url);
        await page.evaluate(() => {
          const key = 'managed-conversation-browser-backend';
          const data = JSON.parse(localStorage.getItem(key));
          const original = data.sessions[0];
          data.sessions = Array.from({ length: 30 }, (_, i) => ({ ...original, session_id: i ? 'managed:metadata-' + i : original.session_id, runtime_provider: 'acp.deepseek-harness' }));
          for (const session of data.sessions) data.organization[session.session_id] = { title: 'Long history title for metadata overflow regression ' + session.session_id };
          localStorage.setItem(key, JSON.stringify(data));
        });
        await openFixture(page, url);
        for (const width of [1440, 1024, 768, 420, 320]) {
          await page.setViewportSize({ width, height: 900 });
          await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(resolve)))));
          if (await history(page).getAttribute('aria-expanded') !== 'true') await history(page).click();
          const scroll = page.locator('.workspace-conversations-list .conversation-history-rows');
          const project = scroll.locator('.conversation-project-group[data-project-id="fixture-project"]');
          await project.locator('.conversation-session-link').first().waitFor();
          await scroll.evaluate(node => { node.scrollTop = node.scrollHeight; });
          await project.locator('[data-session-row="managed:metadata-29"]').waitFor();
          await scroll.evaluate(node => { node.scrollTop = 0; });
          await page.screenshot({ path: resolve(evidence, 'history-metadata-' + theme + '-' + width + '.png'), animations: 'disabled' });
          const measured = await scroll.evaluate(node => ({
            clientWidth: node.clientWidth, scrollWidth: node.scrollWidth, clientHeight: node.clientHeight, scrollHeight: node.scrollHeight,
            rows: [...node.querySelectorAll('.conversation-project-group[data-project-id="fixture-project"] .conversation-session-link')].map(button => {
              const metadata = button.querySelector('.sr-only');
              return { buttonRight: button.getBoundingClientRect().right, metadataRight: metadata.getBoundingClientRect().right, provider: metadata.textContent };
            }),
          }));
          receipts.push({ check: 'long provider history has no horizontal overflow with vertical scrolling', theme, width, measured });
          assert.ok(measured.scrollHeight > measured.clientHeight && measured.rows.length === 30, 'history regression must exercise vertical scrolling');
          assert.ok(measured.rows[0].provider.includes('DeepSeek Harness'), 'history regression must use long real provider label');
          assert.ok(measured.scrollWidth <= measured.clientWidth, 'history sidebar overflows horizontally: ' + theme + ' at ' + width + 'px (' + measured.scrollWidth + '>' + measured.clientWidth + ')');
          assert.ok(measured.rows.every(row => row.metadataRight <= row.buttonRight), 'history metadata must stay within its real row');
        }
      } finally {
        await context.close();
      }
    }
    for (const theme of historyOnly ? [] : ['light', 'dark']) {
      const context = await browser.newContext({ viewport: { width: 1024, height: 900 }, colorScheme: theme, reducedMotion: 'reduce' });
      try {
        const page = await usePage(context);
        await openFixture(page, url);
        await (await sessionAction(page, '重命名')).click();
        const longTitle = 'Native permission acceptance R166. Use only this disposable acceptance sample and the exact new marker files';
        await page.getByRole('textbox', { name: '会话标题', exact: true }).fill(longTitle);
        await page.getByRole('dialog', { name: '重命名对话' }).getByRole('button', { name: '保存', exact: true }).click();
        await page.getByRole('textbox', { name: '会话标题', exact: true }).waitFor({ state: 'hidden' });
        for (const width of [1024, 900, 800, 768, 720, 640, 560, 420]) {
          await page.setViewportSize({ width, height: 900 });
          await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(resolve)))));
          if (await history(page).getAttribute('aria-expanded') === 'true') await history(page).click();
          await newConversation(page).waitFor({ state: 'hidden' });
          await page.screenshot({ path: resolve(evidence, `collapsed-toolbar-${theme}-${width}.png`), animations: 'disabled' });
          await history(page).click();
          const create = newConversation(page);
          await create.waitFor();
          const bounds = await create.evaluate(node => {
            const rect = node.getBoundingClientRect();
            return { x: rect.x, right: rect.right, width: rect.width,
              hit: node.contains(document.elementFromPoint(rect.x + rect.width / 2, rect.y + rect.height / 2)) };
          });
          receipts.push({ check: 'new conversation is reachable by reopening the sidebar', theme, width, bounds });
          assert.ok(bounds.x >= 0 && bounds.right <= width && bounds.hit,
            `new conversation clipped in the sidebar: ${theme} at ${width}px (${bounds.x}–${bounds.right})`);
        }
      } finally {
        await context.close();
      }
    }
  }
  for (const [width, height] of clipboardOnly || historyOnly ? [] : dimensions) {
    for (const theme of ['light', 'dark']) {
      const context = await browser.newContext({
        viewport: { width, height }, colorScheme: theme, reducedMotion: 'reduce', permissions: ['clipboard-read', 'clipboard-write'],
      });
      try {
        const page = await usePage(context);
        await openFixture(page, url);
        const reading = await screenshot(page, theme, width < 768 ? 'narrow' : 'desktop', width === 1440 ? 'desktop' : width === 360 ? 'narrow' : undefined);
        await openSettings(page);
        const details = await screenshot(page, theme, 'settings', width === 1440 ? 'desktop' : width === 360 ? 'narrow' : undefined);
        assert.ok(details.detailsPopover, 'session details open as a floating panel');
        for (const region of ['transcript', 'composer']) {
          for (const coordinate of ['x', 'y', 'width', 'height']) {
            assert.ok(Math.abs(details[region][coordinate] - reading[region][coordinate]) <= 1,
              `session details moved ${region} ${coordinate} at ${width}px (${theme})`);
          }
        }
        await page.keyboard.press('Escape');
        await settingsPanel(page).waitFor({ state: 'hidden' });
        await waitForSessionFocus(page);

        if (width === 1440 || width === 360) {
          await message(page).fill(pastedDraft);
          await clipboardPaste(page, 'image');
          await waitForThumbnail(page);
          const pasted = await screenshot(page, theme, 'pasted', width === 1440 ? 'pasted' : 'pasted-narrow');
          await send(page).click();
          await stop(page).waitFor();
          await page.getByRole('log', { name: '对话消息' }).getByText('生成中', { exact: true }).waitFor();
          await page.mouse.move(0, 0);
          const generating = await screenshot(page, theme, 'generating', width === 1440 ? 'generating' : undefined);
          assert.ok(Math.abs(pasted.action.x - generating.action.x) <= 1 && Math.abs(pasted.action.y - generating.action.y) <= 1,
            'Stop takes the same place as Send');
          await stop(page).click();
          await page.getByText('本轮已停止', { exact: true }).waitFor();
        }
      } finally {
        await context.close();
      }
    }
  }
  for (const [width, height] of clipboardOnly || historyOnly ? [] : [dimensions[0], dimensions[3]]) {
    for (const theme of ['light', 'dark']) {
      const context = await browser.newContext({ viewport: { width, height }, colorScheme: theme, reducedMotion: 'reduce' });
      try {
        const page = await usePage(context);
        await openFixture(page, url);
        if (width === 360) {
          assert.equal(await history(page).getAttribute('aria-expanded'), 'false');
          await page.keyboard.press('Control+n');
        } else {
          await newConversation(page).click();
        }
        await page.getByRole('heading', { name: '想在这个工作区做什么？' }).waitFor();
        await page.mouse.move(0, 0);
        await screenshot(page, theme, 'empty', width === 1440 ? 'empty' : undefined);
        assert.equal(await send(page).isEnabled(), false);
      } finally {
        await context.close();
      }
    }
  }
  if (!historyOnly) {
    const clipboardContext = await browser.newContext({ viewport: { width: 1024, height: 768 }, permissions: ['clipboard-read', 'clipboard-write'] });
    try {
      const page = await usePage(clipboardContext);
      await openFixture(page, url);
      await verifyPastingAndIsolation(page);
    } finally {
      await clipboardContext.close();
    }
    await verifyNewAndUnsupported(browser, url);
    await pairScreenshots(browser);
  }
  assert.deepEqual(errors, []);
  assert.deepEqual(geometryErrors, []);
  console.log(historyOnly ? 'Conversation v0.3 history: ' + receipts.length + ' scrollbar geometry checks passed.'
    : 'Conversation v0.3: ' + screenshots.length + ' audited screenshots, ' + pairings.length + ' direct comparisons. Clipboard, IME guard, draft isolation and one-turn attachment handling passed.');
} finally {
  writeFileSync(resolve(evidence, 'geometry.json'), JSON.stringify({ origin: 'isolated frontend fixture', receipts, screenshots, pairings, errors, geometryErrors }, null, 2));
  await browser?.close();
  await server.close();
}
