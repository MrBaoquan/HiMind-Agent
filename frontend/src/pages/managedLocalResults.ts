// These are presentation filters. The host verifies existence and scope.
// Native tool paths are literal file names: percent signs and #L12 are data.
export function managedLocalFilePath(value: string): string | null {
  if (!value || value.length > 4096) return null;
  const path = value.replace(/\\/g, '/');
  if (!path || path.trim() !== path || /[\u0000-\u001f\u007f]/.test(path)
    || path.startsWith('//') || path.includes('?')
    || path.split('/').includes('..')) return null;
  const rest = /^[A-Za-z]:\//.test(path) ? path.slice(2) : path;
  if (rest.includes(':')) return null;
  return path;
}

export type ConversationResourceTarget = { path: string; line?: number; endLine?: number; column?: number };

// Markdown destinations encode literal characters before adding the location.
export function managedLocalResult(href: string): ConversationResourceTarget | null {
  if (!href || href.length > 4096 || href.startsWith('#')) return null;
  const hash = href.match(/#L(\d+)(?:-L?(\d+))?$/);
  let pathUri = hash ? href.slice(0, hash.index) : href;
  const position = pathUri.match(/:(\d+)(?::(\d+))?$/);
  if (position) pathUri = pathUri.slice(0, position.index);
  if (pathUri.includes('#')) return null;
  if (/^file:\/\//i.test(pathUri)) {
    if (!/^file:\/\/\/(?!\/)/i.test(pathUri)) return null;
    pathUri = pathUri.slice(7).replace(/^\/(?=[A-Za-z]:\/)/, '');
  }
  try {
    const path = managedLocalFilePath(decodeURIComponent(pathUri));
    if (!path) return null;
    const line = Number(hash?.[1] ?? position?.[1]);
    const endLine = Number(hash?.[2]);
    const column = Number(position?.[2]);
    return {
      path,
      ...(Number.isSafeInteger(line) && line > 0 ? { line } : {}),
      ...(Number.isSafeInteger(endLine) && endLine >= line ? { endLine } : {}),
      ...(Number.isSafeInteger(column) && column > 0 ? { column } : {}),
    };
  } catch { return null; }
}

export function managedLocalResultPath(href: string): string | null {
  return managedLocalResult(href)?.path ?? null;
}
