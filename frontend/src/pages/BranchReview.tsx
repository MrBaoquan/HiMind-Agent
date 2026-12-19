import { useEffect, useState } from 'react';
import { managedSessions } from '../services/managedSessions';
import { UnifiedDiff } from './ConversationDiff';
import './BranchReview.css';

type Comparison = Awaited<ReturnType<typeof managedSessions.branchDiff>>;

function useComparison(workspace: string, base: string, path?: string) {
  const [result, setResult] = useState<Comparison | null>();
  useEffect(() => {
    let active = true;
    void managedSessions.branchDiff(workspace, base, path).then(
      value => { if (active) setResult(value); },
      () => { if (active) setResult(null); },
    );
    return () => { active = false; };
  }, [workspace, base, path]);
  return result;
}

function BranchPatch({ workspace, base, path, mergeBase }: {
  workspace: string; base: string; path: string; mergeBase: string;
}) {
  const result = useComparison(workspace, base, path);
  if (!result) return <p role="status">{result === null ? '无法读取文件差异，请重新比较。' : '正在读取差异…'}</p>;
  if (result.merge_base !== mergeBase) return <p role="status">共同祖先已变化，请重新比较。</p>;
  return <>
    {result.truncated && <p role="status">比较结果超出预览上限，已截断。</p>}
    {result.patch ? <pre className="conversation-workspace-document" tabIndex={0} aria-label={`${path} 的分支差异`}>
      <UnifiedDiff value={result.patch} />
    </pre> : <p role="status">该文件没有可显示的差异。</p>}
  </>;
}

function BranchFiles({ workspace, base }: { workspace: string; base: string }) {
  const summary = useComparison(workspace, base);
  const [selected, setSelected] = useState('');
  if (!summary) return <p role="status">{summary === null ? '无法比较，请确认基准分支在本地存在且与 HEAD 有共同祖先。' : '正在比较分支…'}</p>;
  const path = selected || summary.files[0]?.path;
  return <>
    <p title={summary.merge_base}>{summary.base} 与 HEAD 的共同祖先 {summary.merge_base.slice(0, 8)} → HEAD · 仅已提交变更</p>
    {summary.truncated && <p role="status">变更列表已截断，仅显示部分文件。</p>}
    {path ? <>
      <label>变更文件 ({summary.files.length})
        <select value={path} title={path} onChange={event => setSelected(event.target.value)}>
          {summary.files.map(file => <option key={file.path} value={file.path}>{file.status} · {file.path}</option>)}
        </select>
      </label>
      <BranchPatch key={path} workspace={workspace} base={base} mergeBase={summary.merge_base} path={path} />
    </> : <p role="status">{summary.truncated ? '没有可预览的文件。' : '自共同祖先以来没有文件变更。'}</p>}
  </>;
}

export function BranchReview({ workspace }: { workspace: string }) {
  const [input, setInput] = useState('main');
  const [request, setRequest] = useState({ base: 'main', revision: 0 });
  return <section className="branch-review" aria-label="分支比较">
    <form onSubmit={event => {
      event.preventDefault();
      if (input.trim()) setRequest(previous => ({ base: input.trim(), revision: previous.revision + 1 }));
    }}>
      <label>基准分支<input value={input} required spellCheck={false} onChange={event => setInput(event.target.value)} /></label>
      <button className="btn" type="submit" disabled={!input.trim()}>比较</button>
    </form>
    <BranchFiles key={JSON.stringify([workspace, request.revision])} workspace={workspace} base={request.base} />
  </section>;
}
