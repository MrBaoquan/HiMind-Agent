// Runs at document start, before any plugin bundle. Each navigation gets a new
// lifecycle closure; a completion in a destroyed document cannot ready its reload.
if (window.top !== window || window.HiMindView) return;
let phase = 'loading';
let explicit = false;
let message = '正在打开' + metadata.title + '…';
let failure = '';
let host, shadow, viewport, mounted = false, leaving = false, savedFocus;
let modalStack = [];
const locked = new Map();
const media = matchMedia('(prefers-color-scheme: dark)');
const motion = matchMedia('(prefers-reduced-motion: reduce)');
const invoke = (action) => {
  const bridge = window.__TAURI_INTERNALS__?.invoke;
  if (!bridge) return Promise.reject(new Error('窗口桥接暂不可用'));
  return bridge('plugin_view_window_action', {action});
};
const api = Object.freeze({
  version: 1,
  begin(text) { if (phase === 'ready') return; explicit = true; if (text) message = String(text).slice(0, 160); paint(); },
  update(text) { if (phase === 'ready' || phase === 'failed') return; message = String(text || '').slice(0, 160); paint(); },
  ready() {
    if (phase === 'ready' || phase === 'failed' || leaving) return;
    leaving = true;
    // Let the plugin commit and paint its resolved route before revealing it.
    requestAnimationFrame(() => requestAnimationFrame(() => {
      if (phase === 'failed') { leaving = false; return; }
      phase = 'ready'; paint();
    }));
  },
  fail(error) {
    if (phase === 'ready') return;
    failure = typeof error === 'string' ? error : error?.message || '界面资源未能加载，请重试。';
    failure = failure.slice(0, 400); phase = 'failed'; paint();
  },
  get state() { return phase; },
});
Object.defineProperty(window, 'HiMindView', {value: api, configurable: false, writable: false});

function lockBody() {
  if (!document.body) return;
  for (const child of document.body.children) {
    if (!locked.has(child)) locked.set(child, child.inert);
    child.inert = true;
  }
  document.body.setAttribute('aria-busy', 'true');
}
function unlockBody() {
  for (const [element, inert] of locked) element.inert = inert;
  locked.clear();
  document.body?.removeAttribute('aria-busy');
}
function theme() {
  if (!host) return;
  const root = document.documentElement, body = document.body;
  const explicitTheme = body?.dataset.theme || root.dataset.theme || root.dataset.appearance;
  let dark = explicitTheme === 'dark' || (explicitTheme !== 'light' && (root.classList.contains('dark') || body?.classList.contains('dark')));
  if (!['dark','light'].includes(explicitTheme) && !dark) {
    const color = body ? getComputedStyle(body).backgroundColor : '';
    const parts = color.match(/[\d.]+/g)?.map(Number);
    dark = parts?.length >= 3 && (parts.length < 4 || parts[3] > .5)
      ? (.2126 * parts[0] + .7152 * parts[1] + .0722 * parts[2]) < 115 : media.matches;
  }
  host.dataset.theme = dark ? 'dark' : 'light';
  if (viewport && body) {
    const overflow = getComputedStyle(body).overflowY;
    viewport.style.overflowY = ['hidden', 'clip'].includes(overflow) ? 'hidden' : 'auto';
  }
}
function mountViewport() {
  if (viewport || !document.body) return;
  // Keep the body's fixed-position containing block outside the scrolling
  // content. A transformed scrolling body makes existing dialogs scroll away.
  viewport = document.createElement('himind-plugin-viewport');
  viewport.id = 'himind-plugin-viewport';
  while (document.body.firstChild) viewport.appendChild(document.body.firstChild);
  document.body.appendChild(viewport);
  theme();
}
function syncModalChrome(records = []) {
  if (!host || !document.documentElement) return;
  // A modal dialog makes every non-descendant inert, regardless of z-index.
  // Keep the chrome inside the active modal and promote it above its backdrop.
  // A manual popover has no light-dismiss behavior and preserves native dialogs.
  if (typeof host.showPopover !== 'function') return;
  modalStack = modalStack.filter(dialog => dialog.isConnected && dialog.matches(':modal'));
  for (const record of records) {
    const dialog = record.target;
    if (record.attributeName === 'open' && dialog.matches('dialog:modal')) {
      modalStack = modalStack.filter(item => item !== dialog);
      modalStack.push(dialog);
    }
  }
  for (const dialog of document.querySelectorAll('dialog:modal')) {
    if (!modalStack.includes(dialog)) modalStack.push(dialog);
  }
  const modal = modalStack.at(-1);
  if (modal && host.parentElement !== modal) {
    if (host.matches(':popover-open')) host.hidePopover();
    modal.appendChild(host);
    host.popover = 'manual';
    host.showPopover();
  } else if (!modal && host.hasAttribute('popover')) {
    if (host.matches(':popover-open')) host.hidePopover();
    host.removeAttribute('popover');
    document.documentElement.appendChild(host);
  }
}
function renderWindow(state) {
  if (!shadow) return;
  const button = shadow.querySelector('[data-window=maximize]');
  button.setAttribute('aria-label', state.maximized ? '还原窗口' : '最大化');
  button.title = state.maximized ? '还原窗口' : '最大化';
  button.querySelector('.glyph').className = 'glyph ' + (state.maximized ? 'restore' : 'maximize');
  host.dataset.active = String(state.focused ?? document.hasFocus());
}
function commandError(error) {
  const panel = shadow?.querySelector('.command-error');
  if (!panel) return;
  panel.textContent = '窗口操作未完成：' + (error?.message || String(error)); panel.hidden = false;
  setTimeout(() => { panel.hidden = true; }, 6000);
}
async function action(name) {
  try { renderWindow(await invoke(name)); } catch (error) { commandError(error); }
}
function paint() {
  if (!mounted) return;
  const panel = shadow.querySelector('.startup');
  if (phase === 'ready') {
    clearTimeout(slowTimer); clearTimeout(detailTimer);
    panel.classList.add('leaving');
    setTimeout(() => {
      panel.hidden = true; unlockBody();
      if (shadow.activeElement && panel.contains(shadow.activeElement)) {
        if (savedFocus?.isConnected && !savedFocus.inert) savedFocus.focus();
        else shadow.querySelector('[data-window=minimize]').focus();
      }
    }, motion.matches ? 0 : 150);
    return;
  }
  lockBody();
  panel.classList.toggle('failed', phase === 'failed');
  shadow.querySelector('.status-copy').textContent = phase === 'failed' ? metadata.title + '暂时无法打开' : phase === 'slow' ? '仍在加载，请稍候…' : message;
  const note = shadow.querySelector('.note');
  note.hidden = phase === 'loading';
  note.textContent = phase === 'failed' ? failure : '可以继续等待，或重新加载当前界面。';
  const actions = shadow.querySelector('.actions');
  actions.hidden = phase === 'loading';
  shadow.querySelector('[data-recovery=wait]').hidden = phase !== 'slow';
}
function mount() {
  if (mounted || !document.documentElement) return;
  mounted = true;
  host = document.createElement('himind-plugin-shell');
  host.id = 'himind-plugin-shell';
  host.style.cssText = 'position:fixed!important;inset:0!important;width:auto!important;height:auto!important;margin:0!important;padding:0!important;border:0!important;overflow:visible!important;background:transparent!important;z-index:2147483647!important;pointer-events:none!important;';
  shadow = host.attachShadow({mode: 'open'});
  const style = document.createElement('style');
  style.textContent = stylesheet + '\n.titlebar,.startup,.command-error{pointer-events:auto}';
  shadow.appendChild(style);
  const content = document.createElement('div');
  content.innerHTML = '<header class="titlebar" aria-label="插件窗口标题栏"><div class="identity"><img class="small-icon" alt=""><span class="window-title"></span><span class="separator" aria-hidden="true"></span><span class="brand">HiMind Agent</span></div><div class="drag-space" aria-hidden="true"></div><div class="controls" role="group" aria-label="窗口控制"><button type="button" class="caption" data-window="minimize" aria-label="最小化" title="最小化"><span class="glyph minus" aria-hidden="true"></span></button><button type="button" class="caption" data-window="maximize" aria-label="最大化" title="最大化"><span class="glyph maximize" aria-hidden="true"></span></button><button type="button" class="caption close" data-window="close" aria-label="关闭窗口" title="关闭窗口"><span class="glyph cross" aria-hidden="true"></span></button></div></header><section class="startup" aria-label="正在打开插件"><div class="composition"><div class="plugin"><img class="plugin-icon" alt=""><div class="plugin-copy"><h1></h1><p class="description"></p></div></div><div class="status"><div class="flow" aria-hidden="true"><span class="baseline"></span><span class="breath"></span><span class="traveller"><span class="aura"></span><span class="core"></span></span><span class="echo"></span></div><p class="status-copy" role="status" aria-live="polite"></p><p class="note" hidden></p><div class="actions" hidden><button type="button" class="action" data-recovery="wait">继续等待</button><button type="button" class="action primary" data-recovery="retry">重试</button><button type="button" class="action" data-window="close">关闭窗口</button></div></div></div><div class="signature"><img alt=""><span>HiMind Agent</span></div></section><div class="command-error" role="alert" hidden></div>';
  shadow.appendChild(content);
  shadow.querySelector('.window-title').textContent = metadata.title;
  shadow.querySelector('.window-title').title = metadata.title;
  shadow.querySelector('h1').textContent = metadata.title;
  shadow.querySelector('.description').textContent = metadata.description;
  shadow.querySelectorAll('.small-icon,.plugin-icon').forEach(image => { image.src = metadata.icon; });
  shadow.querySelector('.signature img').src = metadata.brand;
  const layout = document.createElement('style');
  layout.id = 'himind-plugin-viewport-style';
  layout.textContent = 'html{--himind-titlebar-height:48px;--himind-viewport-height:calc(100dvh - 48px);overflow:hidden!important}body{position:absolute!important;inset:48px 0 0!important;box-sizing:border-box!important;height:var(--himind-viewport-height)!important;min-height:0!important;margin:0!important;transform:translateZ(0)}body>himind-plugin-viewport{box-sizing:border-box;display:inherit;flex:1;flex-flow:inherit;justify-content:inherit;align-items:inherit;align-content:inherit;grid-template-columns:inherit;grid-template-rows:inherit;gap:inherit;width:100%;height:100%;min-width:0;min-height:0;overflow:auto}';
  document.documentElement.append(layout, host);
  savedFocus = document.activeElement;
  shadow.addEventListener('click', event => {
    const button = event.target.closest('button');
    if (!button) return;
    if (button.dataset.window) void action(button.dataset.window === 'maximize' ? 'toggle_maximize' : button.dataset.window);
    if (button.dataset.recovery === 'retry') location.reload();
    if (button.dataset.recovery === 'wait') { phase = 'loading'; scheduleSlow(); paint(); }
  });
  const titlebar = shadow.querySelector('.titlebar');
  titlebar.addEventListener('mousedown', event => {
    if (event.button !== 0 || ![1, 2].includes(event.detail) || event.target.closest('button')) return;
    event.preventDefault();
    event.stopImmediatePropagation();
    // Native drag loop reports consecutive clicks on Windows. The second press
    // toggles maximization, while the first enters the native move/resize path.
    void action(event.detail === 2 ? 'toggle_maximize' : 'drag');
  });
  theme(); paint(); void action('state');
}
const detailTimer = setTimeout(() => { if (phase === 'loading' && !explicit) { message = '正在准备界面…'; paint(); } }, 3000);
let slowTimer;
function scheduleSlow() {
  clearTimeout(slowTimer);
  slowTimer = setTimeout(() => { if (phase === 'loading') { phase = 'slow'; paint(); } }, 15000);
}
scheduleSlow();
new MutationObserver(records => { mount(); syncModalChrome(records); if (phase !== 'ready') lockBody(); }).observe(document, {childList: true, subtree: true, attributes: true, attributeFilter: ['open']});
const themeObserver = new MutationObserver(theme);
function observeTheme() {
  if (document.documentElement) themeObserver.observe(document.documentElement, {attributes: true, attributeFilter: ['class','data-theme','data-appearance','style']});
  if (document.body) themeObserver.observe(document.body, {attributes: true, attributeFilter: ['class','data-theme','style']});
}
mount();
document.addEventListener('DOMContentLoaded', () => { mount(); mountViewport(); observeTheme(); theme(); }, {once: true});
if (document.readyState !== 'loading') { mountViewport(); observeTheme(); }
window.addEventListener('load', () => { theme(); if (!explicit && ['loading', 'slow'].includes(phase)) api.ready(); }, {once: true});
window.addEventListener('error', event => {
  if (phase === 'ready') return;
  const target = event.target;
  if (target?.tagName === 'SCRIPT' || (target?.tagName === 'LINK' && target.rel === 'stylesheet')) api.fail('界面资源未能加载，请重试。');
  else if (event instanceof ErrorEvent) api.fail(event.error || event.message);
}, true);
// Explicit views report fatal boot failures themselves. Noncritical background
// work can reject while the first screen is being prepared and must not mask it.
window.addEventListener('unhandledrejection', event => { if (!explicit && phase !== 'ready') api.fail(event.reason); });
window.addEventListener('focus', () => { if (host) host.dataset.active = 'true'; });
window.addEventListener('blur', () => { if (host) host.dataset.active = 'false'; });
let resizeFrame;
window.addEventListener('resize', () => {
  cancelAnimationFrame(resizeFrame);
  resizeFrame = requestAnimationFrame(() => { if (mounted) void action('state'); });
});
media.addEventListener('change', theme);
