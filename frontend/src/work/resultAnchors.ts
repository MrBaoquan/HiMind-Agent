export function artifactAnchorState(artifacts: { artifact_id: string; sha256: string }[], id = '', sha256 = '') {
  if (!id) return { found: false, notice: '' };
  const artifact = artifacts.find(item => item.artifact_id === id);
  if (!artifact) return { found: false, notice: '此输出文件已不在当前运行记录中，保留来源信息供核对。' };
  if (sha256 && artifact.sha256 !== sha256) return { found: false, notice: '此输出文件的版本已变化，当前记录与请求版本不一致。' };
  return { found: true, notice: '' };
}
/** Only expand and focus metadata already rendered by the original owner. */
export function focusResultAnchor(element: HTMLElement | null) {
  if (!element) return;
  let parent = element.parentElement;
  while (parent) { if (parent instanceof HTMLDetailsElement) parent.open = true; parent = parent.parentElement; }
  element.tabIndex = -1;
  element.focus({ preventScroll: true });
  element.scrollIntoView({ block: 'nearest' });
}
