import assert from 'node:assert/strict';
import { mkdirSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { chromium } from 'playwright';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const evidence = process.env.DESKTOP_INTERACTION_EVIDENCE || resolve(root, '../.himind/long-tasks/himind-ui-alignment/evidence/desktop-interaction');
mkdirSync(evidence, { recursive: true });
const server = await createServer({
  root,
  cacheDir: resolve(evidence, 'vite-cache'),
  configFile: false,
  plugins: [react(), {
    name: 'desktop-interaction-fixture',
    configureServer(vite) {
      vite.middlewares.use('/__conversation', async (_request, response) => {
        response.setHeader('Content-Type', 'text/html');
        response.end(await vite.transformIndexHtml('/__conversation', '<!doctype html><html lang="zh"><head><link rel="icon" href="data:," /></head><body><div id="root"></div><script type="module" src="/scripts/fixtures/workspace-conversation.tsx"></script></body></html>'));
      });
    },
  }],
  server: { host: '127.0.0.1', port: 0, hmr: false },
});
await server.listen();
const browser = await chromium.launch({ headless: true, ...(process.env.CHROMIUM_EXECUTABLE ? { executablePath: process.env.CHROMIUM_EXECUTABLE } : {}) });
try {
  const page = await browser.newPage();
  await page.goto(`http://127.0.0.1:${server.httpServer.address().port}/__conversation?shell-entry&workspace-preview&side-chat`);
  await page.getByText('构建检查已更新。', { exact: false }).first().waitFor();
  await page.evaluate(() => {
    const toolbar = document.createElement('div');
    toolbar.id='desktop-controls';
    toolbar.style.cssText='position:fixed;top:0;left:0;background:white;z-index:99999';
    toolbar.innerHTML='<span tabindex="0" id="chrome">导航标签测试文字</span><pre id="reader" tabindex="0">可复制内容测试</pre><input id="editor" value="可编辑内容"><img id="image" src="data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw==">';
    document.body.append(toolbar);
  });
  const chrome=page.locator('#chrome');
  const box=await chrome.boundingBox();
  await page.mouse.move(box.x+3,box.y+box.height/2); await page.mouse.down();
  await page.mouse.move(box.x+box.width-3,box.y+box.height/2,{steps:12}); await page.mouse.up();
  assert.equal(await page.evaluate(()=>getSelection().toString()),'');
  await chrome.focus(); await page.keyboard.press('Control+a');
  assert.equal(await page.evaluate(()=>getSelection().toString()),'');
  await page.locator('#reader').focus(); await page.keyboard.press('Control+a');
  assert.equal(await page.evaluate(()=>getSelection().toString()),'可复制内容测试');
  await page.locator('#editor').focus(); await page.keyboard.press('Control+a');
  assert.equal(await page.locator('#editor').evaluate(e=>e.value.slice(e.selectionStart,e.selectionEnd)),'可编辑内容');
  const menu=await page.evaluate(()=>{
    const a=new MouseEvent('contextmenu',{bubbles:true,cancelable:true});document.querySelector('#chrome').dispatchEvent(a);
    const b=new MouseEvent('contextmenu',{bubbles:true,cancelable:true});document.querySelector('#editor').dispatchEvent(b);
    return [a.defaultPrevented,b.defaultPrevented,getComputedStyle(document.querySelector('#image')).webkitUserDrag];
  });
  assert.deepEqual(menu,[true,false,'none']);
  assert.equal(await page.locator('.managed-markdown').first().evaluate(e=>getComputedStyle(e).userSelect),'text');
  console.log('PASS chrome drag, scoped Ctrl+A, editable selection, context menus, image dragging, real markdown');
} finally { await browser.close(); await server.close(); }
