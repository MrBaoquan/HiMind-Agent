import assert from 'node:assert/strict';
import { mkdirSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import react from '@vitejs/plugin-react';
import { chromium } from 'playwright';
import { createServer } from 'vite';
import { permissionTrigger, sessionDetails, showSessionDetails, waitForSessionFocus } from './fixtures/conversation-controls.mjs';

const root = fileURLToPath(new URL('../', import.meta.url));
const evidence = process.env.CONVERSATION_SHELL_EVIDENCE || resolve(root, '../target/conversation-shell-browser');
mkdirSync(evidence, { recursive: true });
const mount = '/__conversation-shell';
const server = await createServer({
  root, configFile: false, cacheDir: resolve(evidence, 'vite-cache'),
  plugins: [react(), {
    name: 'conversation-shell-fixture',
    configureServer(vite) {
      vite.middlewares.use(mount, async (_request, response) => {
        const html = '<!doctype html><html lang="zh-CN"><head><link rel="icon" href="data:,"></head><body><div id="root"></div><script type="module" src="/scripts/fixtures/workspace-conversation.tsx"></script></body></html>';
        response.setHeader('Content-Type', 'text/html');
        response.end(await vite.transformIndexHtml(mount, html));
      });
    },
  }],
  server: { host: '127.0.0.1', port: 0 },
});

const screenshots = [];
const settingsAudit = [];
const emptyPickerAudit = [];
const feedbackAudit = [];
const errors = [];
let browser;

async function measureSettings(page) {
  return page.evaluate(() => {
    const measure = selector => {
      const node = document.querySelector(selector);
      const style = getComputedStyle(node);
      const { left, right, top, bottom, width, height } = node.getBoundingClientRect();
      const paddingLeft = parseFloat(style.paddingLeft);
      const paddingRight = parseFloat(style.paddingRight);
      return {
        left, right, top, bottom, width, height, paddingLeft, paddingRight,
        contentLeft: left + paddingLeft + parseFloat(style.borderLeftWidth),
        contentRight: right - paddingRight - parseFloat(style.borderRightWidth),
        hits: node.contains(document.elementFromPoint((left + right) / 2, (top + bottom) / 2)),
        scrollWidth: node.scrollWidth, clientWidth: node.clientWidth,
      };
    };
    const style = selector => getComputedStyle(document.querySelector(selector));
    const panelStyle = style('.workspace-conversation-settings');
    const toggleStyle = style('.is-permission > summary');
    const background = panelStyle.backgroundColor;
    const canvas = document.createElement('canvas').getContext('2d', { willReadFrequently: true });
    const luminance = value => {
      canvas.clearRect(0, 0, 1, 1);
      canvas.fillStyle = value;
      canvas.fillRect(0, 0, 1, 1);
      const [r, g, b] = [...canvas.getImageData(0, 0, 1, 1).data].map(channel => {
        const normalized = channel / 255;
        return normalized <= .04045 ? normalized / 12.92 : ((normalized + .055) / 1.055) ** 2.4;
      });
      return .2126 * r + .7152 * g + .0722 * b;
    };
    const contrast = (foreground, backdrop) => {
      const values = [luminance(foreground), luminance(backdrop)];
      return (Math.max(...values) + .05) / (Math.min(...values) + .05);
    };
    return {
      documentWidth: document.documentElement.scrollWidth,
      panel: measure('.workspace-conversation-settings'),
      drawer: document.querySelector('.conversation-settings-drawer[open]') ? measure('.conversation-settings-drawer[open]') : null,
      stage: measure('.workspace-conversation-stage'),
      head: measure('.workspace-conversation-settings-toolbar'),
      title: measure('.workspace-conversation-settings-toolbar h3'),
      actions: measure('.workspace-conversation-settings-actions'),
      body: measure('.workspace-conversation-settings-body'),
      facts: measure('.workspace-conversation-settings-facts'),
      limits: measure('.workspace-conversation-settings-limits'),
      toggle: measure('.is-permission > summary'),
      toggleLabel: document.querySelector('.is-permission > summary > span')?.textContent?.trim(),
      draft: measure('.workspace-conversation-compose textarea'),
      send: measure('.workspace-conversation-compose button[type="submit"]'),
      log: measure('.workspace-conversation-messages'),
      background,
      activeColor: toggleStyle.color,
      contrast: {
        text: contrast(panelStyle.color, background),
        secondary: contrast(style('.workspace-conversation-settings-facts dt').color, background),
        activeIcon: contrast(toggleStyle.color, getComputedStyle(document.querySelector('.workspace-conversation-composer-card')).backgroundColor),
        closeIcon: contrast(style('[aria-label="关闭会话详情"]').color, background),
        focus: contrast(style('[aria-label="关闭会话详情"]').outlineColor, background),
      },
      focusWidth: style('[aria-label="关闭会话详情"]').outlineWidth,
      expectedPadding: parseFloat(panelStyle.getPropertyValue('--space-4')),
    };
  });
}
try {
  await server.listen();
  browser = await chromium.launch({
    headless: true,
    ...(process.env.CHROMIUM_EXECUTABLE ? { executablePath: process.env.CHROMIUM_EXECUTABLE } : {}),
  });
  const url = 'http://127.0.0.1:' + server.httpServer.address().port + mount + '?shell-entry&markdown';
  for (const width of [1440, 1024, 768, 420, 360, 320]) {
    const context = await browser.newContext({ viewport: { width, height: 820 }, reducedMotion: 'reduce' });
    try {
      const page = await context.newPage();
      await page.goto(url + '&registry-error');
      await page.getByRole('alert').filter({ hasText: '无法读取项目，请重试。' }).waitFor();
      await page.locator('.workspace-feedback summary').click();
      for (const theme of ['dark', 'light']) {
        await page.emulateMedia({ colorScheme: theme });
        await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
        const measured = await page.locator('.workspace-feedback').evaluate(root => {
          const background = getComputedStyle(root).backgroundColor;
          const canvas = document.createElement('canvas').getContext('2d', { willReadFrequently: true });
          const luminance = color => {
            canvas.fillStyle = color;
            canvas.fillRect(0, 0, 1, 1);
            const [r, g, b] = [...canvas.getImageData(0, 0, 1, 1).data].map(channel => {
              const value = channel / 255;
              return value <= .04045 ? value / 12.92 : ((value + .055) / 1.055) ** 2.4;
            });
            return .2126 * r + .7152 * g + .0722 * b;
          };
          const blocks = ['summary', 'pre', 'p', '.btn'].map(selector => {
            const el = root.querySelector(selector), style = getComputedStyle(el), rect = el.getBoundingClientRect();
            const backdrop = style.backgroundColor === 'rgba(0, 0, 0, 0)' ? background : style.backgroundColor;
            const values = [luminance(style.color), luminance(backdrop)];
            return { selector, color: style.color, background: backdrop,
              contrast: (Math.max(...values) + .05) / (Math.min(...values) + .05), left: rect.left, right: rect.right };
          });
          return { documentWidth: document.documentElement.scrollWidth, blocks };
        });
        feedbackAudit.push({ width, theme, ...measured });
        writeFileSync(resolve(evidence, 'feedback-error-geometry.json'), JSON.stringify(feedbackAudit, null, 2));
        for (const block of measured.blocks) {
          assert.ok(block.contrast >= 4.5, `${theme} registry error ${block.selector} text contrast: ${block.contrast}`);
          assert.ok(block.left >= 0 && block.right <= width, 'registry error controls stay inside viewport');
        }
        assert.equal(measured.documentWidth, width, 'registry error has no document overflow');
      }
      await page.getByRole('button', { name: '重试', exact: true }).click();
      if (width <= 610) await page.getByRole('button', { name: '返回对话', exact: true }).click();
      await page.getByRole('textbox', { name: '消息', exact: true }).waitFor();
      assert.equal(await page.getByRole('alert').count(), 0, 'registry retry clears the error');
    } finally {
      await context.close();
    }
  }
  for (const [width, height] of [[1440, 900], [1024, 768], [768, 720], [420, 680], [360, 680], [320, 680]]) {
    const context = await browser.newContext({ viewport: { width, height }, reducedMotion: 'reduce' });
    try {
      const page = await context.newPage();
      page.setDefaultTimeout(10000);
      page.on('pageerror', error => errors.push(error.message));
      await page.goto(url + '&target=home&multiple-projects');
      const compactHistory = width <= 610;
      const defaultHistory = page.getByRole('complementary', { name: '对话列表', exact: true });
      await defaultHistory.getByRole('searchbox', { name: '搜索对话', exact: true }).waitFor();
      const projectToggle = defaultHistory.locator('.conversation-project-toggle').first();
      await projectToggle.waitFor();
      assert.equal(await projectToggle.getAttribute('aria-expanded'), 'true', 'projects load expanded without a click');
      if (compactHistory) await page.getByRole('button', { name: '返回对话', exact: true }).click();
      const project = page.getByRole('combobox', { name: '项目', exact: true });
      await project.waitFor();
      assert.equal(await project.inputValue(), '');
      await page.getByRole('heading', { name: '开始新对话', exact: true }).waitFor();
      for (const theme of ['light', 'dark']) {
        await page.emulateMedia({ colorScheme: theme });
        await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
        const pickerColors = await project.evaluate(select => {
          const root = select.closest('.builtin-ai-project-conversations');
          const label = select.closest('label');
          const canvas = document.createElement('canvas').getContext('2d', { willReadFrequently: true });
          const luminance = color => {
            canvas.fillStyle = color;
            canvas.fillRect(0, 0, 1, 1);
            const [r, g, b] = [...canvas.getImageData(0, 0, 1, 1).data].map(channel => {
              const value = channel / 255;
              return value <= .04045 ? value / 12.92 : ((value + .055) / 1.055) ** 2.4;
            });
            return .2126 * r + .7152 * g + .0722 * b;
          };
          const background = getComputedStyle(root).backgroundColor;
          const contrast = node => {
            const values = [luminance(getComputedStyle(node).color), luminance(background)];
            return (Math.max(...values) + .05) / (Math.min(...values) + .05);
          };
          const rect = select.getBoundingClientRect();
          return { selectContrast: contrast(select), labelContrast: contrast(label),
            left: rect.left, right: rect.right, viewport: innerWidth,
            documentWidth: document.documentElement.scrollWidth };
        });
        emptyPickerAudit.push({ width, theme, ...pickerColors });
        assert.ok(pickerColors.selectContrast >= 4.5, `${theme} empty project selector text contrast: ${pickerColors.selectContrast}`);
        assert.ok(pickerColors.labelContrast >= 4.5, `${theme} empty project label contrast: ${pickerColors.labelContrast}`);
        assert.ok(pickerColors.left >= 0 && pickerColors.right <= width, 'empty project selector stays inside viewport');
        assert.equal(pickerColors.documentWidth, width, 'empty project selection has no document overflow');
      }
      await page.emulateMedia({ colorScheme: null });
      await project.selectOption('fixture-project');
      if (compactHistory) await page.getByRole('button', { name: '返回对话', exact: true }).click();
      const mainNav = page.getByRole('button', { name: '主导航', exact: true });
      const history = page.getByRole('button', { name: '对话列表', exact: true });
      const search = page.getByRole('searchbox', { name: '搜索对话', exact: true });
      const newConversation = page.getByRole('button', { name: '新建对话', exact: true });
      await newConversation.waitFor();
      if (width >= 1024) await page.getByRole('navigation', { name: '主导航', exact: true }).getByRole('button', { name: '项目', exact: true }).waitFor();
      const emptyScreenshot = resolve(evidence, 'empty-' + width + '.png');
      const input = page.getByRole('textbox', { name: '消息', exact: true });
      const send = page.getByRole('button', { name: '发送', exact: true });
      await input.waitFor();
      assert.equal(await send.isDisabled(), true, 'blank composer requires a message');
      assert.equal(await page.evaluate(() => sessionStorage.getItem('fixture-last-create-input')), null,
        'opening a fresh composer does not create an executor session');
      await page.screenshot({ path: emptyScreenshot });
      await input.fill('检查对话阅读列、代码与工具状态在当前窗口的布局。');
      if (width === 1440) {
        await page.reload();
        await input.waitFor();
        assert.equal(await input.inputValue(), '检查对话阅读列、代码与工具状态在当前窗口的布局。');
      }
      await input.press('Enter');
      const transcript = page.getByRole('log', { name: '对话消息' });
      await transcript.getByRole('heading', { name: '预览标题', exact: true }).waitFor();
      await page.evaluate(() => {
        window.dispatchEvent(new Event('fixture-complete-turn'));
        window.dispatchEvent(new Event('fixture-end-turn'));
      });
      await transcript.getByRole('heading', { name: '回答标题', exact: true }).waitFor();
      assert.deepEqual(await page.evaluate(() => {
        const state = JSON.parse(localStorage.getItem('managed-conversation-browser-backend'));
        return [state.sessions.length, state.events.filter(row => row.event.event_type === 'message.user').length];
      }), [1, 1], 'first send creates one correctly bound conversation and one user message');
      await send.waitFor();

      const layout = await page.evaluate(() => {
        const boxOf = selector => {
          const element = document.querySelector(selector);
          if (!element) throw new Error('Missing layout element ' + selector);
          const { x, y, width, height, top, right, bottom, left } = element.getBoundingClientRect();
          const hits = element.contains(document.elementFromPoint(x + width / 2, y + height / 2));
          return { top, right, bottom, left, width, height, hits };
        };
        return {
          width: innerWidth, height: innerHeight, total: document.documentElement.scrollWidth,
          panel: boxOf('.workspace-conversations'), stage: boxOf('.workspace-conversation-stage'), transcript: boxOf('.workspace-conversation-transcript'),
          log: boxOf('.workspace-conversation-messages'), composer: boxOf('.workspace-conversation-composer-card'),
          input: boxOf('.workspace-conversation-composer-card textarea'),
          send: boxOf('.workspace-conversation-composer-card button[type="submit"]'),
          project: boxOf('.conversation-project-toggle[aria-current="location"]:not(.workspace-conversations-list[hidden] *) , select[aria-label="项目"]'), history: boxOf('button[aria-label="对话列表"]'),
          minimize: boxOf('button[aria-label="最小化"]'),
          maximize: boxOf('button[aria-label="最大化或还原"]'),
          close: boxOf('button[aria-label="关闭窗口"]'),
          quickAccess: boxOf('.quick-access-bar'),
          tool: boxOf('.quick-access-items button'),
          allTools: boxOf('.quick-access-all-button'),
        };
      });
      assert.equal(layout.total, width, 'page must not overflow horizontally at ' + width);
      const railWidth = width > 610 ? 52 : 0;
      const settingsUseDrawer = width < 1200;
      assert.equal(Math.round(layout.panel.width), width - railWidth, 'compact product navigation leaves the rest of the window to the workspace');
      assert.ok(layout.quickAccess.bottom <= layout.panel.top + 1, 'plugin shortcuts stay above the conversation panel');
      for (const key of ['composer', 'input', 'send', 'project', 'history', 'tool', 'allTools', 'minimize', 'maximize', 'close']) {
        const item = layout[key];
        assert.ok(item.hits && item.left >= 0 && item.right <= width && item.top >= 0 && item.bottom <= height, key + ' is clipped or covered at ' + width);
      }
      assert.ok(layout.composer.width >= Math.min(610, layout.stage.width - 68), `composer uses the available reading pane at ${width}px`);
      if (!compactHistory) assert.ok(layout.stage.width >= 400, 'the docked history reserves 400px for reading');
      assert.ok(Math.abs(layout.composer.left - layout.transcript.left) <= 25, 'composer and transcript should share a column');
      assert.ok(layout.log.bottom <= layout.composer.top, 'composer should remain after the independently scrolling transcript');
      assert.ok(layout.composer.bottom >= height - 72, 'composer should stay near the bottom on a populated session');
      if (width === 1440 || width === 320) {
        const allTools = page.getByRole('button', { name: '打开全部工具并搜索' });
        await allTools.click();
        await page.getByRole('searchbox', { name: '搜索快捷工具', exact: true }).waitFor();
        await page.keyboard.press('Escape');
        assert.ok(await allTools.evaluate(button => button === document.activeElement));
      }
      assert.ok(Math.abs((layout.log.left + layout.log.right) / 2 - (layout.composer.left + layout.composer.right) / 2) < 2, 'reading column should be centered within its pane');
      if (width === 768) {
        const widths = [];
        for (const resized of [760, 761]) {
          await page.setViewportSize({ width: resized, height });
          await page.waitForFunction(w => innerWidth === w, resized);
          widths.push(await page.locator('.workspace-conversation-composer-card').evaluate(node => node.getBoundingClientRect().width));
        }
        assert.ok(widths[1] >= widths[0] && widths[1] - widths[0] <= 1, 'growing the window keeps the reading column continuous');
        await page.setViewportSize({ width, height });
        await page.waitForFunction(w => innerWidth === w, width);
      }
      const screenshot = resolve(evidence, 'conversation-' + width + '.png');
      await page.screenshot({ path: screenshot });
      screenshots.push({ width, height, emptyScreenshot, screenshot, layout });

      const settings = permissionTrigger(page);
      assert.match(await settings.getAttribute('title'), /权限/);
      assert.ok(await settings.isVisible(), 'the bound permission is visible in the composer');
      assert.equal(await settings.locator('xpath=ancestor::form').count(), 1);
      const settingsPanel = sessionDetails(page);
      const closeSettings = settingsPanel.getByRole('button', { name: '关闭会话详情', exact: true });
      await settings.press('Enter');
      await page.getByText('权限在创建对话时绑定').waitFor();
      await settings.press('Escape');
      await showSessionDetails(page);
      await settingsPanel.getByText('existing-route · existing-codex-model · low', { exact: true }).waitFor();
      assert.ok(await settingsPanel.getByRole('heading', { name: '会话详情' }).evaluate(el => el === document.activeElement));
      await page.keyboard.press('Tab');
      assert.ok(await settingsPanel.getByRole('button', { name: '刷新设置' }).evaluate(el => el === document.activeElement));
      await page.keyboard.press('Tab');
      assert.ok(await closeSettings.evaluate(el => el === document.activeElement));
      assert.equal(await settingsPanel.locator('details').filter({ has: page.getByText('详细能力', { exact: true }) }).getAttribute('open'), null);

      for (const colorScheme of ['light', 'dark']) {
        await page.emulateMedia({ colorScheme });
        const background = colorScheme === 'dark' ? 'rgb(23, 23, 27)' : 'rgb(254, 254, 255)';
        await page.waitForFunction(color => getComputedStyle(document.querySelector('.workspace-conversation-settings')).backgroundColor === color, background);
        const measured = await measureSettings(page);
        const same = (a, b, name) => assert.ok(Math.abs(a - b) <= 1, name + ' at ' + width);
        const { panel, stage, head, body, title, actions, facts, limits, draft, send: sendBox, log, toggle, contrast } = measured;
        assert.equal(measured.background, background);
        assert.equal(measured.documentWidth, width);
        assert.ok(body.scrollWidth <= body.clientWidth + 1);
        for (const control of [toggle, draft, sendBox]) {
          assert.ok(control.left >= 0 && control.right <= width && control.top >= 0 && control.bottom <= height);
        }
        if (settingsUseDrawer) {
          assert.ok(measured.drawer?.hits && measured.drawer.height === height);
          assert.ok(!toggle.hits && !draft.hits && !sendBox.hits && !log.hits, 'drawer shields background controls');
          for (const side of ['top', 'bottom', 'left', 'right']) same(log[side], layout.log[side], 'drawer preserves transcript geometry');
        } else {
          assert.ok(panel.left >= stage.left && panel.right <= stage.right && panel.top >= stage.top && panel.bottom <= stage.bottom + 1);
          assert.ok(toggle.hits && draft.hits && sendBox.hits && log.hits && log.height >= 120, 'wide settings leave transcript and input usable');
          const noOverlap = (a, b) => a.right <= b.left + 1 || a.left >= b.right - 1 || a.bottom <= b.top + 1 || a.top >= b.bottom - 1;
          assert.ok(noOverlap(panel, draft) && noOverlap(panel, sendBox) && noOverlap(panel, log));
        }
        assert.ok(toggle.width >= 32 && toggle.height >= 32);
        assert.equal(measured.focusWidth, '2px');
        assert.ok(contrast.text >= 4.5 && contrast.secondary >= 4.5 && contrast.activeIcon >= 3 && contrast.closeIcon >= 3 && contrast.focus >= 3);
        same(head.contentLeft, body.contentLeft, 'header and body left inset');
        same(head.contentRight, body.contentRight, 'header and body right inset');
        same(head.contentLeft, title.left, 'title and content left inset');
        // clientWidth excludes the native scrollbar reserved by scrollbar-gutter.
        same(actions.right, body.contentLeft + body.clientWidth - body.paddingLeft - body.paddingRight, 'header actions right inset');
        same(body.paddingLeft, measured.expectedPadding, 'left body padding');
        same(body.paddingRight, measured.expectedPadding, 'right body padding');
        for (const block of [facts, limits]) {
          same(block.left, body.contentLeft, 'full-width block start');
          // On Windows a regular scrollbar can consume part of the usable inner width.
          same(block.right, body.contentLeft + body.clientWidth - body.paddingLeft - body.paddingRight, 'full-width block end');
        }
        const screenshot = resolve(evidence, 'settings-' + colorScheme + '-' + width + '.png');
        await page.screenshot({ path: screenshot });
        settingsAudit.push({ width, height, colorScheme, screenshot, closedLogWidth: layout.log.width, ...measured });
      }
      await page.emulateMedia({ colorScheme: 'light' });
      await page.keyboard.press('Tab');
      const details = settingsPanel.locator('details').filter({ has: page.getByText('详细能力', { exact: true }) });
      assert.ok(await details.locator('summary').evaluate(el => el === document.activeElement));
      await page.keyboard.press('Space');
      assert.notEqual(await details.getAttribute('open'), null);
      await page.keyboard.press('Escape');
      await settingsPanel.waitFor({ state: 'hidden' });
      await waitForSessionFocus(page);
      await showSessionDetails(page);
      await closeSettings.waitFor();
      await closeSettings.press('Enter');
      await settingsPanel.waitFor({ state: 'hidden' });
      await waitForSessionFocus(page);
      if (width > 400) {
        await showSessionDetails(page);
        if (settingsUseDrawer) await page.mouse.click(4, height / 2);
        else await input.click();
        await settingsPanel.waitFor({ state: 'hidden' });
        if (settingsUseDrawer) await waitForSessionFocus(page);
        else assert.ok(await input.evaluate(el => el === document.activeElement), 'click-away focuses the draft');
      }

      if (await history.getAttribute('aria-expanded') === 'true') {
        await history.focus();
        await page.keyboard.press('Space');
        assert.equal(await history.getAttribute('aria-expanded'), 'false');
        assert.equal(await search.isVisible(), false);
      }
      await history.focus();
      await page.keyboard.press('Enter');
      await search.waitFor();
      if (compactHistory) {
        await page.waitForFunction(() => document.activeElement?.getAttribute('aria-label') === '搜索对话');
        if (railWidth) {
          assert.equal(await page.locator('.workspace-conversation-stage').getAttribute('inert'), '', 'history overlay makes the conversation inactive');
        } else {
          assert.equal(await settings.isVisible(), false, 'full-width history hides session-only actions');
        }
        assert.equal(await page.getByRole('heading', { name: '对话历史', exact: true }).count(), 1);
        if (width === 360) await page.screenshot({ path: resolve(evidence, 'history-360.png') });
      }
      await search.fill('检查对话');
      await page.getByRole('button', { name: /^检查对话阅读列/ }).waitFor();
      await search.fill('');
      if (compactHistory) {
        await search.focus();
        await page.keyboard.press('Escape');
        await search.waitFor({ state: 'hidden' });
        await page.waitForFunction(() => document.activeElement?.getAttribute('aria-label') === '对话列表');
        assert.ok(await history.evaluate(button => button === document.activeElement), 'history dismissal must restore keyboard focus');
      }

      await mainNav.focus();
      await page.keyboard.press('Enter');
      const drawer = page.getByRole('dialog', { name: '主导航', exact: true });
      const close = drawer.getByRole('button', { name: '关闭主导航', exact: true });
      await close.waitFor();
      assert.ok(await close.evaluate(button => button === document.activeElement), 'navigation open must transfer keyboard focus');
      assert.equal(await page.locator('main').getAttribute('inert'), '');
      await page.keyboard.press('Shift+Tab');
      assert.ok(await drawer.evaluate(element => element.contains(document.activeElement)), 'navigation must contain reverse tab');
      const drawerScreenshot = resolve(evidence, 'navigation-' + width + '.png');
      await page.screenshot({ path: drawerScreenshot });
      screenshots.at(-1).drawerScreenshot = drawerScreenshot;
      await page.keyboard.press('Escape');
      await drawer.waitFor({ state: 'hidden' });
      assert.ok(await mainNav.evaluate(button => button === document.activeElement), 'navigation dismissal must return keyboard focus');
      assert.equal(await page.locator('main').getAttribute('inert'), null);

      await mainNav.click();
      assert.equal(await drawer.getByRole('navigation', { name: '主导航' }).getByRole('button').count(), 5);
      await drawer.getByRole('button', { name: '项目', exact: true }).click();
      await page.getByRole('heading', { name: '普通页面' }).waitFor();
      if (width <= 610) await mainNav.click();
      await page.getByRole('navigation', { name: '主导航' }).getByRole('button', { name: '对话', exact: true }).click();
      await mainNav.waitFor();
      assert.equal(await mainNav.getAttribute('aria-expanded'), 'false');
      await page.getByRole('textbox', { name: '消息', exact: true }).waitFor();
    } finally {
      await context.close();
    }
  }
  assert.deepEqual(errors, []);
  writeFileSync(resolve(evidence, 'geometry.json'), JSON.stringify({ origin: 'isolated frontend fixture', screenshots, settingsAudit, emptyPickerAudit, feedbackAudit }, null, 2));
  console.log('Conversation shell passed at 1440, 1024, 768, 420, 360 and 320 CSS px; settings geometry, theme contrast and focus passed at each width.');
} finally {
  await browser?.close();
  await server.close();
}
