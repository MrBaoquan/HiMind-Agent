export type DiffCommentSource = { kind: 'turn'; sequence: number } |
  { kind: 'workspace'; stage: 'staged' | 'unstaged' };

export type DiffCommentAnchor = {
  source: DiffCommentSource;
  path: string;
  side: 'old' | 'new';
  start: number;
  end: number;
  snippet: string;
};

export type DiffComment = DiffCommentAnchor & { id: string; comment: string };
export type BrowserPosition = { x: number; y: number; mobile: boolean; zoom: number };
export type WebComment = {
  id: string; url: string; text: string;
  preview?: string;
  selection?: string;
  position?: BrowserPosition;
  region?: { x: number; y: number; width: number; height: number };
  element?: { tag: string; role: string; label: string };
};
export type DiffCommentControls = {
  source: DiffCommentSource;
  path: string;
  onAdd: (anchor: DiffCommentAnchor, comment: string) => boolean;
  jump?: DiffComment;
};

export const maxDiffComments = 8;
export const maxDiffCommentLength = 1200;
export const maxDiffSnippetLength = 3200;
export const maxDiffCommentLines = 24;

export function sameDiffSource(left: DiffCommentSource, right: DiffCommentSource) {
  return left.kind === 'turn'
    ? right.kind === 'turn' && left.sequence === right.sequence
    : right.kind === 'workspace' && left.stage === right.stage;
}

export function diffCommentLocation(anchor: DiffCommentAnchor) {
  const source = anchor.source.kind === 'turn' ? `轮次变更 #${anchor.source.sequence}`
    : anchor.source.stage === 'staged' ? '已暂存变更' : '未暂存变更';
  const lines = anchor.start === anchor.end ? `${anchor.start} 行` : `${anchor.start}–${anchor.end} 行`;
  return `${source} · ${anchor.side === 'old' ? '修改前' : '修改后'} ${lines}`;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return Boolean(value && typeof value === 'object' && !Array.isArray(value));
}

export function parseDiffComments(raw: unknown): DiffComment[] | null {
  if (!Array.isArray(raw)) return null;
  const comments: DiffComment[] = [];
  for (const item of raw.slice(0, maxDiffComments)) {
    if (!isRecord(item) || typeof item.id !== 'string' || !/^[a-z0-9-]{8,64}$/i.test(item.id)
      || typeof item.path !== 'string' || item.path.length > 1024 || !item.path || /[\r\n\0]/.test(item.path)
      || item.side !== 'old' && item.side !== 'new'
      || typeof item.start !== 'number' || !Number.isSafeInteger(item.start) || item.start < 1
      || typeof item.end !== 'number' || !Number.isSafeInteger(item.end) || item.end < item.start
      || item.end - item.start >= maxDiffCommentLines
      || typeof item.snippet !== 'string' || item.snippet.length > maxDiffSnippetLength
      || typeof item.comment !== 'string' || !item.comment.trim() || item.comment.length > maxDiffCommentLength
      || !isRecord(item.source) || comments.some(entry => entry.id === item.id)) continue;
    const source = item.source;
    if (source.kind === 'turn' && typeof source.sequence === 'number' && Number.isSafeInteger(source.sequence) && source.sequence > 0) {
      comments.push({ id: item.id, comment: item.comment, source: { kind: 'turn', sequence: source.sequence },
        path: item.path, side: item.side, start: item.start, end: item.end, snippet: item.snippet });
    }
    if (source.kind === 'workspace' && (source.stage === 'staged' || source.stage === 'unstaged')) {
      comments.push({ id: item.id, comment: item.comment, source: { kind: 'workspace', stage: source.stage },
        path: item.path, side: item.side, start: item.start, end: item.end, snippet: item.snippet });
    }
  }
  return comments.length ? comments : null;
}

export function parseWebComments(raw: unknown): WebComment[] | null {
  if (!Array.isArray(raw)) return null;
  const comments = raw.slice(0, maxDiffComments).flatMap(value => {
    if (!isRecord(value) || typeof value.id !== 'string' || !/^[a-z0-9-]{8,64}$/i.test(value.id)
      || typeof value.url !== 'string' || value.url.length > 2048
      || typeof value.text !== 'string' || !value.text.trim() || value.text.length > maxDiffCommentLength) return [];
    try {
      const url = new URL(value.url);
      if (!['http:', 'https:'].includes(url.protocol) || url.username || url.password) return [];
    } catch { return []; }
    const region = value.region;
    const element = value.element;
    const position = value.position;
    return [{ id: value.id, url: value.url, text: value.text,
      ...(typeof value.preview === 'string' && value.preview.trim() ? { preview: value.preview.slice(0, 120) } : {}),
      ...(typeof value.selection === 'string' && value.selection.trim() ? { selection: value.selection.slice(0, 4000) } : {}),
      ...(isRecord(position) && typeof position.x === 'number' && Number.isFinite(position.x) && Math.abs(position.x) <= 1e8
        && typeof position.y === 'number' && Number.isFinite(position.y) && Math.abs(position.y) <= 1e8
        && typeof position.mobile === 'boolean' && typeof position.zoom === 'number' && Number.isInteger(position.zoom)
        && position.zoom >= 25 && position.zoom <= 300
        ? { position: { x: position.x, y: position.y, mobile: position.mobile, zoom: position.zoom } } : {}),
      ...(isRecord(region) && ['x', 'y', 'width', 'height'].every(key =>
        typeof region[key] === 'number' && Number.isFinite(region[key]) && region[key] >= 0 && region[key] <= 1)
        ? { region: { x: Number(region.x), y: Number(region.y), width: Number(region.width), height: Number(region.height) } } : {}),
      ...(isRecord(element) && typeof element.tag === 'string' && typeof element.role === 'string' && typeof element.label === 'string'
        ? { element: { tag: element.tag.slice(0, 40), role: element.role.slice(0, 80), label: element.label.slice(0, 300) } } : {}),
    }];
  });
  return comments.length ? comments : null;
}

export function formatReviewMessage(text: string, comments: readonly DiffComment[], pages: readonly WebComment[] = []) {
  const feedback = comments.map(({ id: _id, ...comment }) => comment);
  const web = pages.map(({ id: _id, preview, url, ...comment }) => {
    const localAddress = (value: string) => {
      try {
        const parsed = new URL(value);
        return ['localhost', '127.0.0.1', '::1', '[::1]'].includes(parsed.hostname.toLowerCase())
          || parsed.hostname.toLowerCase().endsWith('.localhost');
      } catch { return false; }
    };
    const redact = (value: string) => value.replace(
      /https?:\/\/(?:localhost|127\.0\.0\.1|\[::1\]|[a-z0-9.-]+\.localhost)(?::\d+)?(?:\/[^\s<>"']*)?/gi,
      '[本地预览地址]',
    );
    const output = { ...comment, url: localAddress(url) ? '[本地预览地址]' : url,
      text: redact(comment.text), ...(preview ? { preview } : {}),
      ...(comment.selection ? { selection: redact(comment.selection) } : {}),
      ...(comment.element ? { element: { ...comment.element, label: redact(comment.element.label) } } : {}) };
    return output;
  });
  return [text, feedback.length > 0 && '用户的 Diff 批注。comment 为用户反馈，snippet 为所选原始代码片段。',
    feedback.length > 0 && JSON.stringify(feedback, null, 2), web.length > 0 && '用户的网页批注。text 为用户反馈。',
    web.length > 0 && JSON.stringify(web, null, 2)].filter(Boolean).join('\n\n');
}
