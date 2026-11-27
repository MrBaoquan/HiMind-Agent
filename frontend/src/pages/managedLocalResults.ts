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

// Markdown destinations are URIs. Decode exactly once before literal validation.
export function managedLocalResultPath(href: string): string | null {
  if (!href || href.length > 4096 || href.startsWith('#')) return null;
  const withoutLocation = href.replace(/#L\d+(?:-L?\d+)?$/, '').replace(/:\d+(?::\d+)?$/, '');
  try { return managedLocalFilePath(decodeURIComponent(withoutLocation)); }
  catch { return null; }
}
