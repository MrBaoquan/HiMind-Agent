import { ChevronDown, ChevronUp } from 'lucide-react';
import { useLayoutEffect, useRef, useState } from 'react';
import type { WorkspaceGitDiff, WorkspaceGitEntry } from '../services/managedSessions';
import './GitReviewControls.css';

export function groupReviewFiles(entries: readonly WorkspaceGitEntry[]) {
  const groups = new Map<string, WorkspaceGitEntry[]>();
  for (const entry of entries) {
    const directory = entry.path.substring(0, entry.path.lastIndexOf('/'));
    const files = groups.get(directory);
    if (files) files.push(entry);
    else groups.set(directory, [entry]);
  }
  return Array.from(groups);
}

type Preview = WorkspaceGitDiff | { text: string };

export function useReviewedFiles(workspace: string, reload: number) {
  const [markers, setMarkers] = useState(new Map<string, Preview>());
  useLayoutEffect(() => setMarkers(new Map()), [workspace, reload]);
  function mark(path: string, value?: Preview) {
    setMarkers(previous => {
      const next = new Map(previous);
      if (value) next.set(path, value);
      else next.delete(path);
      return next;
    });
  }
  return { markers, mark };
}

function matches(previous: Preview, value?: Preview) {
  if (!value) return false;
  if ('text' in previous) return 'text' in value && previous.text === value.text;
  return 'staged' in value && previous.staged === value.staged && previous.unstaged === value.unstaged
    && previous.truncated === value.truncated;
}

export function GitReviewControls({ review, path, value }: {
  review: ReturnType<typeof useReviewedFiles>;
  path: string;
  value?: Preview;
}) {
  const bar = useRef<HTMLDivElement>(null);
  const [count, setCount] = useState(0);
  const [current, setCurrent] = useState(0);
  const previous = review.markers.get(path);
  const checked = !!previous && matches(previous, value);
  useLayoutEffect(() => {
    if (previous && !checked) review.mark(path);
  }, [previous, checked, review, path]);

  function headers() {
    return bar.current?.parentElement?.querySelectorAll<HTMLElement>('[data-diff-hunk]');
  }
  useLayoutEffect(() => {
    setCount(headers()?.length ?? 0);
    setCurrent(0);
  }, [value]);
  function jump(index: number) {
    const rows = headers();
    if (!rows?.[index]) return;
    rows[current]?.removeAttribute('data-current');
    rows[index].dataset.current = 'true';
    rows[index].scrollIntoView({ block: 'center', inline: 'nearest' });
    setCurrent(index);
  }
  return <div className="git-review-controls" ref={bar}>
    <label title="仅本次审阅有效，刷新后清除"><input type="checkbox" checked={checked}
      disabled={!value || ('truncated' in value && (value.truncated || (!value.staged && !value.unstaged)))}
      onChange={event => review.mark(path, event.target.checked ? value : undefined)} />已审阅</label>
    {count > 0 && <>
      <span role="status">变更块 {current + 1} / {count}</span>
      <button type="button" className="btn btn-icon" aria-label="上一个变更块" title="上一个变更块"
        disabled={!current} onClick={() => jump(current - 1)}><ChevronUp size={14} /></button>
      <button type="button" className="btn btn-icon" aria-label="下一个变更块" title="下一个变更块"
        disabled={current + 1 >= count} onClick={() => jump(current + 1)}><ChevronDown size={14} /></button>
    </>}
  </div>;
}
