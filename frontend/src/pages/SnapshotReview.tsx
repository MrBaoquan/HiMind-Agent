import { useEffect, useMemo, useState } from 'react';
import { managedSessions } from '../services/managedSessions';
import { UnifiedDiff } from './ConversationDiff';
import { accumulate, snapshotPatch, type Snapshot } from './snapshotHistory';

export function SnapshotReview({ workspace, session, idle }: { workspace: string; session: string; idle: boolean }) {
  const [history, setHistory] = useState<Snapshot[] | null>();
  const [revision, refresh] = useState(0);
  const [turnId, select] = useState('');
  const [path, pick] = useState('');
  const [confirm, ask] = useState<'file' | 'turn'>();
  const [busy, setBusy] = useState(false);
  const [message, report] = useState('');
  useEffect(() => {
    let live = true;
    setHistory(undefined); ask(undefined);
    void managedSessions.snapshots(workspace, session).then(({ turns }) => {
      if (live) setHistory(turns);
    }, () => { if (live) setHistory(null); });
    return () => { live = false; };
  }, [workspace, session, revision, idle]);
  const turn = history?.find(item => item.turnId === turnId);
  const files = useMemo(() => turn?.files ?? accumulate(history ?? []), [history, turn]);
  const file = files.find(item => item.path === path) ?? files[0];
  const patch = useMemo(() => file && snapshotPatch(file), [file]);
  const eligible = idle && turn?.restoreEligible && !turn.partial && !turn.concurrent;
  const targets = confirm === 'turn' ? files : [file];
  async function restore() {
    if (!eligible || !turn || !confirm || busy) return;
    setBusy(true); report('');
    try {
      await managedSessions.restoreSnapshot(workspace, session, turn.turnId, confirm === 'file' ? file.path : undefined);
      report('已恢复文件。请到“工作区变更”查看现状。');
    } catch {
      report('撤销未完成。请保留备份，核对文件和写入权限。');
    } finally { setBusy(false); ask(undefined); }
  }
  return <section className="snapshot-review" aria-label="会话快照">
    <div><select aria-label="快照范围" disabled={busy} value={turn?.turnId ?? ''} onChange={e => {
      select(e.target.value); pick(''); ask(undefined); report('');
    }}>
      <option value="">会话累计 · {history?.length ?? 0} 个快照</option>
      {history?.map(t => <option key={t.turnId} value={t.turnId}>轮次 {t.turnId} · {t.files.length} 个文件</option>)}
    </select><button type="button" className="btn" disabled={busy} onClick={() => refresh(n => n + 1)}>刷新</button></div>
    <small>仅保留本次运行的快照，可能包含他人或手动修改。</small>
    {(turn ? turn.partial : history?.some(t => t.partial)) && <small>仅覆盖部分文件或轮次，结果不完整。</small>}
    {file ? <>
      <select aria-label="快照文件" disabled={busy} value={file.path} onChange={e => { pick(e.target.value); ask(undefined); report(''); }}>
        {files.map(f => <option key={f.path} value={f.path}>{f.before === null ? '新增' : f.after === null ? '删除' : '修改'} · {f.path}</option>)}
      </select>
      {file.gap && <small>轮次间内容不连续，首尾比较包含来源不明的改动。</small>}
      {eligible && file.before !== null && file.after !== null && (confirm ? <div role="group" aria-label="确认撤销">
        <small>将恢复到该轮开始前，可能撤销同时发生的手动编辑：{targets.map(t => t.path).join('、')}</small>
        <button className="btn" type="button" disabled={busy} onClick={() => ask(undefined)}>取消</button>
        <button className="btn" type="button" disabled={busy} onClick={restore}>确认撤销</button>
      </div> : <div>
        <button className="btn" type="button" onClick={() => ask('file')}>撤销此文件</button>
        {files.length > 1 && files.every(f => f.before !== null && f.after !== null) && <button type="button" className="btn" onClick={() => ask('turn')}>撤销本轮</button>}
      </div>)}
      {message && <small role="status">{message}</small>}
      <pre key={JSON.stringify([turnId, file.path])} className="conversation-workspace-document"><UnifiedDiff value={patch} /></pre>
    </> : <small role="status">{history === undefined ? '读取中…' : history === null ? '无法读取快照。' : turn?.concurrent ? '并行执行，无法分离改动。' : !history.length ? '暂无可用快照。' : '未观察到净变化。'}</small>}
  </section>;
}
