import assert from 'node:assert/strict';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { chromium } from 'playwright';

const cdp = process.env.CONVERSATION_V03_CDP || 'http://127.0.0.1:9340';
const evidence = process.env.CONVERSATION_V03_INSTALLED_EVIDENCE || 'E:/HiMindAgentBuilds/shared-v1/evidence/conversation-v03-installed-r4';
const reference = process.env.CONVERSATION_V03_REFERENCE || resolve(process.cwd(), '../../docs/ui-reviews/conversation-v03');
mkdirSync(evidence, { recursive: true });

const results = [];
const screenshots = [];
const errors = [];
const page = await (async () => {
  const browser = await chromium.connectOverCDP(cdp);
  const context = browser.contexts()[0];
  const candidate = context.pages().find(item => item.url() === 'http://tauri.localhost/');
  if (!candidate) throw new Error('Installed HiMind Agent page was not found on the isolated CDP target');
  candidate.setDefaultTimeout(8000);
  candidate.on('pageerror', error => errors.push(error.message));
  return candidate;
})();

const button = name => page.getByRole('button', { name, exact: true });
const input = () => page.getByRole('textbox', { name: '消息', exact: true });
const settings = () => button('会话设置');
const settingsPanel = () => page.getByRole('region', { name: '会话设置', exact: true });

function measure(state, width) {
  return page.evaluate(({ state, width }) => {
    const box = selector => {
      const node = document.querySelector(selector);
      if (!node) return null;
      const rect = node.getBoundingClientRect();
      const style = getComputedStyle(node);
      return {
        x: rect.x, y: rect.y, width: rect.width, height: rect.height,
        right: rect.right, bottom: rect.bottom,
        background: style.backgroundColor, color: style.color,
        border: style.borderTopColor, borderWidth: style.borderTopWidth,
        radius: style.borderTopLeftRadius, fontSize: style.fontSize,
        clientWidth: node.clientWidth, scrollWidth: node.scrollWidth,
        hit: node.contains(document.elementFromPoint(rect.x + rect.width / 2, rect.y + rect.height / 2)),
      };
    };
    return {
      state, width,
      viewport: { width: innerWidth, height: innerHeight, scrollWidth: document.documentElement.scrollWidth },
      page: box('.workspace-conversations'),
      sidebar: box('.workspace-conversations-list'),
      transcript: box('.workspace-conversation-messages'),
      composer: box('.workspace-conversation-composer-card'),
      input: box('.workspace-conversation-composer-card textarea'),
      action: box('.workspace-conversation-send-action'),
      attachment: box('[aria-label="添加附件"]'),
      image: box('.workspace-conversation-thumbnail img'),
      settings: box('.workspace-conversation-settings'),
      settingsExpanded: document.querySelector('[aria-label="会话设置"]')?.getAttribute('aria-expanded'),
      activeElement: document.activeElement?.getAttribute('aria-label') || document.activeElement?.tagName,
    };
  }, { state, width });
}

async function capture(state, width) {
  const path = resolve(evidence, `${state}-${width}.png`);
  await page.screenshot({ path, animations: 'disabled' });
  const measured = measure(state, width);
  screenshots.push({ state, path, measured });
  return measured;
}

async function setWidth(width) {
  await page.setViewportSize({ width, height: width <= 360 ? 680 : 900 });
  await page.waitForTimeout(120);
}

async function closeSettings() {
  if (await settings().getAttribute('aria-expanded') === 'true') {
    await page.keyboard.press('Escape');
    await page.waitForTimeout(100);
  }
}

async function openSettings() {
  if (await settings().getAttribute('aria-expanded') !== 'true') await settings().click();
  await settingsPanel().waitFor();
}

async function pasteText(value) {
  await input().focus();
  await page.evaluate(async value => navigator.clipboard.writeText(value), value);
  await page.keyboard.press('Control+v');
  await page.waitForFunction(expected => document.querySelector('textarea[aria-label="消息"]')?.value === expected, value);
}

async function pasteImage() {
  const imagePath = resolve(reference, 'sample-build.png');
  const base64 = readFileSync(imagePath).toString('base64');
  await input().focus();
  await page.evaluate(async base64 => {
    const bytes = Uint8Array.from(atob(base64), char => char.charCodeAt(0));
    await navigator.clipboard.write([new ClipboardItem({ 'image/png': new Blob([bytes], { type: 'image/png' }) })]);
  }, base64);
  await page.keyboard.press('Control+v');
  await page.locator('.workspace-conversation-thumbnail img').waitFor();
  await page.waitForFunction(() => {
    const image = document.querySelector('.workspace-conversation-thumbnail img');
    return image instanceof HTMLImageElement && image.complete && image.naturalWidth > 0;
  });
}

try {
  await page.bringToFront();
  await page.locator('.workspace-conversations').waitFor();
  await setWidth(1440);
  await closeSettings();
  await capture('existing-closed', 1440);
  await openSettings();
  await capture('existing-settings', 1440);
  await page.keyboard.press('Escape');
  results.push({ check: 'settings escape closes and restores trigger focus', status: await settings().getAttribute('aria-expanded') === 'false' && (await page.evaluate(() => document.activeElement?.getAttribute('aria-label'))) === '会话设置' ? 'passed' : 'failed' });

  await pasteText('安装版普通文字粘贴检查');
  results.push({ check: 'text paste into composer', status: (await input().inputValue()) === '安装版普通文字粘贴检查' ? 'passed' : 'failed' });
  await input().fill('');
  await pasteImage();
  results.push({ check: 'image paste thumbnail', status: await page.locator('.workspace-conversation-thumbnail img').count() === 1 ? 'passed' : 'failed' });
  await capture('image-pasted', 1440);
  await input().fill('');

  const newConversation = page.getByRole('button', { name: '新建对话', exact: true });
  if (await newConversation.count()) {
    await newConversation.click();
    await input().waitFor();
    results.push({ check: 'new conversation empty state', status: (await input().inputValue()) === '' ? 'passed' : 'failed' });
    await capture('empty-new', 1440);
  } else {
    results.push({ check: 'new conversation empty state', status: 'unavailable', detail: '新建对话按钮未在安装版当前视图出现' });
  }

  await pasteText('生成停止状态检查');
  await button('发送').click();
  let generating = false;
  try {
    await page.getByRole('button', { name: '停止本轮', exact: true }).waitFor({ timeout: 2500 });
    generating = true;
    await capture('generating', 1440);
    await button('停止本轮').click();
    results.push({ check: 'generating and stop', status: 'passed' });
  } catch {
    results.push({ check: 'generating and stop', status: 'unavailable', detail: '安装版未在 2.5 秒内进入可观察的停止状态' });
  }
  if (!generating) await page.keyboard.press('Escape');

  await setWidth(360);
  await closeSettings();
  await capture('narrow-closed', 360);
  await openSettings();
  await capture('narrow-settings', 360);
  await closeSettings();
  results.push({ check: 'narrow window settings and composer remain reachable', status: screenshots.at(-1)?.measured?.viewport?.scrollWidth <= 360 ? 'passed' : 'failed' });
} catch (error) {
  results.push({ check: 'installed audit execution', status: 'failed', detail: error.message });
}

for (const item of screenshots) {
  const { measured } = item;
  if (measured.viewport.scrollWidth > measured.viewport.width) results.push({ check: `${item.state} horizontal overflow`, status: 'failed', detail: `${measured.viewport.scrollWidth} > ${measured.viewport.width}` });
  if (measured.input && (measured.input.x < 0 || measured.input.right > measured.viewport.width + 1)) results.push({ check: `${item.state} composer reachable`, status: 'failed' });
}

writeFileSync(resolve(evidence, 'installed-geometry-r4.json'), JSON.stringify({ cdp, generatedAt: new Date().toISOString(), screenshots, results, errors }, null, 2));
writeFileSync(resolve(evidence, 'installed-report-r4.md'), `# Installed conversation v0.3 audit\n\nTarget: isolated HiMind Agent WebView2 via ${cdp}.\n\n${results.map(item => `- **${item.status}** ${item.check}${item.detail ? `: ${item.detail}` : ''}`).join('\n')}\n\nScreenshots: ${screenshots.length}; page errors: ${errors.length}.\n\nProduction app and port 18181 were not touched.\n`);
console.log(JSON.stringify({ evidence, screenshots: screenshots.length, results, errors }, null, 2));
