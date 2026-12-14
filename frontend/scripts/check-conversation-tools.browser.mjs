
import assert from 'node:assert/strict';
import { writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { chromium } from 'playwright';
import { createRuntime } from './remediation/service-ui-runtime.mjs';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const runtime = createRuntime('conversation-tools', { shortTemporary: true });
const server = await createServer({ root, configFile: false, cacheDir: runtime.cache, plugins: [react()],
  server: { host: '127.0.0.1', port: 0, hmr: false } });
await server.listen();
const browser = await chromium.launch({ channel: 'msedge' });
const checks = [];
try {
  for (const [width, colorScheme] of [1440, 1024, 768, 420, 360, 320].flatMap(width => ['light', 'dark'].map(theme => [width, theme]))) {
    const page = await browser.newPage({ viewport:{ width, height:820 }, colorScheme, reducedMotion:'reduce' });
    const errors = [];
    page.on('pageerror', error => errors.push(error.message));
    const url = 'http://127.0.0.1:' + server.httpServer.address().port
      + '/scripts/fixtures/conversation-entry.html?shell-entry&workspace-preview&conversation-tools';
    await page.goto(url, { waitUntil:'domcontentloaded', timeout:120000 });
    const trigger = page.getByRole('button', { name:'会话操作', exact:true });
    const inspector = page.getByRole('region', { name:'技能与工具详情' });
    assert.equal(await inspector.isVisible(),false);
    await trigger.click();
    await page.getByRole('menuitem', { name:'工具与工作区', exact:true }).click();
    await page.getByRole('menuitem', { name:'技能与工具', exact:true }).click();
    assert.equal(await inspector.getByRole('searchbox', { name:'搜索技能与工具', exact:true }).evaluate(el => el === document.activeElement),true);
    await inspector.getByText('Codex 已发现').waitFor();
    await inspector.getByText('工作区 · v1.2.0 · HiMind').waitFor();
    await inspector.getByRole('button', { name:'项目工具' }).click();
    const check = inspector.getByRole('button', { name:'检查连接' });
    await check.click();
    await inspector.getByText('连接失败').waitFor();
    await inspector.getByText('1 项待处理', { exact:true }).waitFor();
    await check.click();
    await inspector.getByText('已连接', { exact:true }).waitFor();
    await inspector.getByText('1 项待处理', { exact:true }).waitFor({ state:'hidden' });
    const panel = await inspector.boundingBox();
    assert.ok(panel.x >= 0 && panel.x + panel.width <= width);
    await page.screenshot({ path:resolve(runtime.directory,`tools-${width}-${colorScheme}.png`) });
    await check.focus();
    await page.keyboard.press('Escape');
    await inspector.waitFor({ state:'hidden' });
    assert.equal(await trigger.evaluate(el => el === document.activeElement),true);
    assert.deepEqual(errors,[]);
    checks.push({ width, colorScheme, discovered:true, dependency:true, failed:true, recovered:true, panel });
    await page.close();
  }
  writeFileSync(resolve(runtime.directory,'result.json'),JSON.stringify(checks,null,2));
  console.log(JSON.stringify({ checks:checks.length,evidence:runtime.directory }));
} finally {
  await browser.close();
  await server.close();
}

