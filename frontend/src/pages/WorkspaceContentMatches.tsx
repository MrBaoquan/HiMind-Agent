import { useEffect, useState } from 'react';
import { managedSessions } from '../services/managedSessions';
import './WorkspaceContentMatches.css';

type SearchResult = Awaited<ReturnType<typeof managedSessions.searchContent>>;

function Snippet({ text, query }: { text: string; query: string }) {
  const start = text.toLowerCase().indexOf(query.toLowerCase());
  if (start < 0) return <code>{text}</code>;
  const end = start + query.length;
  return <code>{start > 16 ? '…' : ''}{text.slice(Math.max(0, start - 16), start)}<mark>{text.slice(start, end)}</mark>{text.slice(end)}</code>;
}

export function ContentMatches({ workspace, query, reload, onOpen }: {
  workspace: string; query: string; reload: number; onOpen: (path: string, line: number) => void;
}) {
  const [result, setResult] = useState<SearchResult | null>();
  useEffect(() => {
    let current = true;
    const timer = window.setTimeout(() => {
      void managedSessions.searchContent(workspace, query).then(
        value => { if (current) setResult(value); },
        () => { if (current) setResult(null); },
      );
    }, 350);
    return () => { current = false; window.clearTimeout(timer); };
  }, [workspace, query, reload]);
  if (!result) return <p className="conversation-workspace-notice" role="status">
    {result === null ? '搜索失败，请刷新重试。' : '正在搜索文件内容…'}
  </p>;
  return <>
    <p className="conversation-workspace-notice" role="status">
      已扫描 {result.scanned_files} 个文件 · {result.matches.length ? `${result.matches.length} 处匹配` : '未找到匹配内容。'}
      {result.truncated && ' 搜索范围或结果已截断。'}
    </p>
    <ul className="workspace-content-matches" aria-label="全文搜索结果">
      {result.matches.map(({ path, line, column, preview }) => <li key={`${path}:${line}:${column}`} >
        <button className="btn" type="button" title={`${path}:${line}:${column}\n${preview}`} onClick={() => onOpen(path, line)}>
          <span>{path}</span><small>第 {line} 行</small>
          <Snippet text={preview} query={query} />
        </button>
      </li>)}
    </ul>
  </>;
}
