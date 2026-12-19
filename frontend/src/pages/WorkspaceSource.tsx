import { memo, useLayoutEffect, useMemo, useRef, type ReactNode } from 'react';
import type { ConversationResourceTarget } from './managedLocalResults';
import './WorkspaceSource.css';

export type SourcePositions = Map<string, { top: number; left: number }>;

export function WorkspaceBreadcrumb({ path }: { path: string }) {
  const parts = path.split(/[\\/]/);
  const name = parts.pop();
  return <strong className="workspace-breadcrumb" title={path}>
    {parts.length > 0 && <span>{parts.join(' › ')} › </span>}
    <b>{name}</b>
  </strong>;
}

const token = /(\/\/[^\r\n]*|#[^\r\n]*|\/\*[\s\S]*?\*\/)|("(?:\\.|[^"\\\r\n])*"|'(?:\\.|[^'\\\r\n])*'|`(?:\\.|[^`\\\r\n])*`)|\b(\d+(?:\.\d+)?|true|false|null|undefined|None|True|False)\b|\b(?:import|from|export|default|const|let|var|function|return|async|await|if|else|for|while|switch|case|break|continue|try|catch|throw|new|class|extends|interface|type|public|private|static|void|def|in|as|fn|pub|struct|use|func|package)\b/g;

const Highlight = memo(function Highlight({ text, enabled }: { text: string; enabled: boolean }) {
  if (!enabled) return <>{text}</>;
  const nodes: ReactNode[] = [];
  let offset = 0;
  for (const match of text.matchAll(token)) {
    if (nodes.length >= 6000) break;
    const kind = match[1] ? 'comment' : match[2] ? 'string' : match[3] ? 'literal' : 'keyword';
    nodes.push(text.slice(offset, match.index), <span key={match.index} className={`workspace-token-${kind}`}>{match[0]}</span>);
    offset = match.index + match[0].length;
  }
  return <>{nodes}{text.slice(offset)}</>;
});

export function WorkspaceText({ text, path, location, fileKey, positions }: {
  text: string; path: string; location?: ConversationResourceTarget; fileKey: string; positions: SourcePositions;
}) {
  const scroll = useRef<HTMLPreElement>(null);
  const active = useRef<HTMLSpanElement>(null);
  const { starts, numbers } = useMemo(() => {
    const starts = [0];
    for (const match of text.matchAll(/\r\n?|\n/g)) starts.push(match.index + match[0].length);
    return { starts, numbers: starts.map((_, i) => i + 1).join('\n') };
  }, [text]);
  const line = location?.line ?? 0;
  const start = starts[line - 1];
  const end = starts[Math.max(line, location?.endLine ?? line)] ?? text.length;
  const enabled = text.length <= 64000 && /\.(?:[cm]?[jt]sx?|jsonc?|py|rs|go|java|c|cpp|h|cs|sh|ya?ml|toml)$/i.test(path);
  useLayoutEffect(() => {
    const el = scroll.current;
    if (!el) return;
    const saved = positions.get(fileKey);
    if (active.current) {
      el.scrollLeft = 0;
      el.scrollTop += active.current.getBoundingClientRect().top - el.getBoundingClientRect().top - 18;
    } else {
      el.scrollTop = saved?.top ?? 0;
      el.scrollLeft = saved?.left ?? 0;
    }
    return () => { positions.set(fileKey, { top: el.scrollTop, left: el.scrollLeft }); };
  }, [fileKey, positions, location]);
  return <>
    {line !== 0 && start === undefined && <p className="conversation-workspace-notice" role="status">文件没有第 {line} 行。</p>}
    <pre ref={scroll} className="conversation-workspace-document workspace-source" tabIndex={0} aria-label="文件内容">
      <span className="workspace-gutter" aria-hidden="true" data-numbers={numbers} />
      <span>{start === undefined ? <Highlight text={text} enabled={enabled} /> : <>
        <Highlight text={text.slice(0, start)} enabled={enabled} />
        <span ref={active} data-source-line={line} className="conversation-workspace-source-line">
          <Highlight text={text.slice(start, end)} enabled={enabled} />
        </span>
        <Highlight text={text.slice(end)} enabled={enabled} />
      </>}</span>
    </pre>
  </>;
}
