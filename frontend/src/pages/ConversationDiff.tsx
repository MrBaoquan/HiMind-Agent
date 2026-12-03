import { MessageSquarePlus } from 'lucide-react';
import { Fragment, useEffect, useMemo, useRef, useState } from 'react';
import { diffCommentLocation, maxDiffCommentLength, maxDiffCommentLines, maxDiffSnippetLength, sameDiffSource,
  type DiffCommentAnchor, type DiffCommentControls } from './conversationReviewComments';

type Line = { text: string; old?: number; new?: number; tone?: string; hunk: number };

function diffLines(value: string): Line[] {
  let before = 0;
  let after = 0;
  let oldRemaining = 0;
  let newRemaining = 0;
  let currentHunk = -1;
  return value.split('\n').map((text, index) => {
    const hunk = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/.exec(text);
    const prefix = text[0];
    const row: Line = { text, hunk: currentHunk };
    if (hunk) {
      before = Number(hunk[1]);
      after = Number(hunk[3]);
      oldRemaining = Number(hunk[2] ?? 1);
      newRemaining = Number(hunk[4] ?? 1);
      currentHunk = index;
    } else if (currentHunk >= 0 && [' ', '+', '-'].includes(prefix)) {
      if (prefix !== '+' && oldRemaining > 0) { row.old = before++; oldRemaining--; }
      if (prefix !== '-' && newRemaining > 0) { row.new = after++; newRemaining--; }
    } else if (prefix !== '\\') {
      currentHunk = -1;
    }
    row.tone = prefix === '+' && (!text.startsWith('+++') || row.new !== undefined) ? 'managed-diff-added'
      : prefix === '-' && (!text.startsWith('---') || row.old !== undefined) ? 'managed-diff-removed' : undefined;
    return row;
  });
}

type SelectedLine = { row: number; side: DiffCommentAnchor['side'] };

export function UnifiedDiff({ value, comments }: { value: string; comments?: DiffCommentControls }) {
  const lines = useMemo(() => diffLines(value), [value]);
  const [selection, setSelection] = useState<{ first: SelectedLine; last: SelectedLine }>();
  const [text, setText] = useState('');
  const [jumpMessage, setJumpMessage] = useState('');
  const editor = useRef<HTMLTextAreaElement>(null);
  const root = useRef<HTMLElement>(null);
  const activeButton = useRef<HTMLButtonElement>(null);
  const selected = selection && comments ? makeAnchor(selection.first, selection.last, comments) : undefined;

  function makeAnchor(first: SelectedLine, last: SelectedLine, target: DiffCommentControls): DiffCommentAnchor | undefined {
    const side = first.side;
    const low = Math.min(first.row, last.row);
    const high = Math.max(first.row, last.row);
    const start = lines[low]?.[side];
    const end = lines[high]?.[side];
    if (last.side !== side || start === undefined || end === undefined || end - start >= maxDiffCommentLines
      || lines[low].hunk !== lines[high].hunk) return undefined;
    const snippet = lines.slice(low, high + 1).filter(row => row[side] !== undefined).map(row => row.text.slice(1)).join('\n');
    if (snippet.length > maxDiffSnippetLength) return undefined;
    return { path: target.path, source: target.source, side, start, end, snippet };
  }

  useEffect(() => { if (selected) editor.current?.focus({ preventScroll: true }); }, [selection]);
  const jump = comments?.jump?.path === comments?.path && comments?.jump && sameDiffSource(comments.jump.source, comments.source)
    ? comments.jump : undefined;
  useEffect(() => {
    setJumpMessage('');
    if (!jump || !comments) return;
    const first = lines.findIndex(line => line[jump.side] === jump.start);
    const last = lines.findIndex(line => line[jump.side] === jump.end);
    if (first < 0 || last < 0 || makeAnchor({ row: first, side: jump.side }, { row: last, side: jump.side }, comments)?.snippet !== jump.snippet) {
      setJumpMessage('原批注位置已变化，草稿仍保留原始片段。');
      return;
    }
    const target = root.current?.querySelector<HTMLElement>(`[data-diff-row="${first}"] [data-diff-side="${jump.side}"]`);
    target?.scrollIntoView({ block: 'center' });
    target?.focus({ preventScroll: true });
  }, [jump, value]);

  function cancel() {
    setSelection(undefined);
    setText('');
    activeButton.current?.focus({ preventScroll: true });
  }

  function lineButton(index: number, side: DiffCommentAnchor['side'], number?: number) {
    if (!comments || number === undefined) return <span aria-hidden="true" className="managed-diff-line-number">{number}</span>;
    return <button type="button" className="managed-diff-line-number managed-diff-gutter"
      data-diff-side={side} aria-label={`批注${side === 'old' ? '修改前' : '修改后'}第 ${number} 行`}
      aria-pressed={Boolean(selected?.side === side && number >= selected.start && number <= selected.end)}
      title="添加批注，按住 Shift 选择行范围"
      onClick={event => {
        const point = { row: index, side };
        const first = event.shiftKey && selection ? selection.first : point;
        if (!makeAnchor(first, point, comments)) {
          setJumpMessage('请选择同一侧、同一段差异中的连续行。');
          return;
        }
        setJumpMessage('');
        activeButton.current = event.currentTarget;
        setSelection({ first, last: point });
      }}>{number}<MessageSquarePlus size={11} aria-hidden="true" /></button>;
  }

  return <code className="managed-unified-diff" ref={root}>
    {lines.map((line, index) => <Fragment key={index}>
      <span className="managed-diff-line" data-diff-row={index} data-tone={line.tone}>
        {lineButton(index, 'old', line.old)}{lineButton(index, 'new', line.new)}
        <span className={line.tone}>{line.text}</span>{index < lines.length - 1 ? '\n' : ''}
      </span>
      {selected && selection && index === Math.max(selection.first.row, selection.last.row) ? <span
        className="conversation-diff-comment" role="group" aria-label="Diff 批注"
        onKeyDown={event => {
          if (event.key !== 'Escape' || event.nativeEvent.isComposing || event.keyCode === 229) return;
          event.preventDefault();
          event.stopPropagation();
          cancel();
        }}>
        <strong>{diffCommentLocation(selected)}</strong>
        <textarea ref={editor} aria-label="批注内容" rows={2} value={text} maxLength={maxDiffCommentLength}
          onChange={event => setText(event.target.value)} />
        <span className="conversation-diff-comment-actions">
          <button type="button" className="btn" onClick={cancel}>取消</button>
          <button type="button" className="btn btn-primary" disabled={!text.trim()} onClick={() => {
            if (comments?.onAdd(selected, text.trim())) cancel();
          }}>加入对话草稿</button>
        </span>
      </span> : null}
    </Fragment>)}
    {jumpMessage ? <span className="conversation-diff-jump-status" role="status">{jumpMessage}</span> : null}
  </code>;
}
