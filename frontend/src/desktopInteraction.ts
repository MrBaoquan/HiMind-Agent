// Keep WebView shortcuts local to the control or reading surface in use.
export function isSelectAll(event: KeyboardEvent) {
  return !event.defaultPrevented && !event.isComposing && !event.altKey && !event.shiftKey
    && (event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'a';
}

const native = 'input,textarea,select,[contenteditable]:not([contenteditable="false"]),.xterm,.monaco-editor,.cm-editor,[data-native-interaction]';
const reading = 'pre,.managed-markdown,.managed-message-text,.help-markdown,.log-list,[role="alert"],[data-selectable],code';

export function installDesktopInteraction(doc: Document) {
  function onKey(event: KeyboardEvent) {
    const target = event.target;
    if (!isSelectAll(event) || !(target instanceof Element) || target.closest(native)) return;
    event.preventDefault();
    const selection = doc.getSelection();
    if (!selection) return;
    const anchor = selection.anchorNode;
    const element = anchor instanceof Element ? anchor : anchor?.parentElement;
    const scope = element && target.contains(element) ? element.closest(reading) : target.closest(reading);
    if (!scope || scope.closest(native) || getComputedStyle(scope).userSelect === 'none') return;
    selection.selectAllChildren(scope);
  }
  function onMenu(event: MouseEvent) {
    const target = event.target;
    if (event.defaultPrevented || !(target instanceof Element) || target.closest(native)) return;
    if (!target.closest('a[href],img') && getComputedStyle(target).userSelect !== 'text') event.preventDefault();
  }
  doc.addEventListener('keydown', onKey);
  doc.addEventListener('contextmenu', onMenu);
  return () => {
    doc.removeEventListener('keydown', onKey);
    doc.removeEventListener('contextmenu', onMenu);
  };
}
