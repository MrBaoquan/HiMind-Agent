import { useId, useRef, useState } from 'react';
import { ModalSurface } from '../components/ModalSurface';
import { managedProviderNames, managedSessions, type ManagedProvider, type ManagedEvent, type ManagedSession, type ManagedFirstSubmission } from '../services/managedSessions';
import { conversationPathKey } from './conversationWorkspaceTarget';
import { messageReferenceToken } from './conversationMessageReferences';
import { conversationWorkStatus, type ConversationWorkState } from '../work/conversationActions';

type Assignment = {
  id: string; source: string; sequence: number; provider: ManagedProvider;
  child?: string; rejected?: boolean; task: string;
};
type Props = {
  session: ManagedSession; target?: ManagedEvent; reply?: ManagedEvent;
  close: () => void; providers: ManagedProvider[]; instance?: string;
  work: ReadonlyMap<string, ConversationWorkState>;
  open: (id: string) => void; refresh: () => void; bring: (id: string, text: string) => void;
};
function readLinks(key: string): Assignment[] {
  const rows: Assignment[] = JSON.parse(localStorage.getItem(key) ?? '[]');
  if (!Array.isArray(rows)) throw new Error('bad links');
  return rows.filter(item => item && typeof item.source === 'string' && typeof item.id === 'string'
    && typeof item.task === 'string' && Object.prototype.hasOwnProperty.call(managedProviderNames, item.provider));
}

export function ConversationDelegation({ session, target, reply, close, providers, instance, work, open, refresh, bring }: Props) {
  const { session_id: source, project_id: project, workspace_ref: path } = session;
  const key = 'himind.review-links.v1.' + JSON.stringify([project, conversationPathKey(path)]);
  const [links, setLinks] = useState(() => { try { return readLinks(key); } catch { return []; } });
  const [issue, setIssue] = useState('');
  const [checking, setChecking] = useState(false);
  const lock = useRef(false);
  const heading = useId();
  const parent = links.find(item => item.child === source);
  const children = links.filter(item => item.source === source);
  const [chosen, setChosen] = useState<ManagedProvider>();
  const provider = chosen && providers.includes(chosen) ? chosen : providers[0];
  const [task, setTask] = useState('请只读复核结论，列出证据、遗漏和待验证事项。');
  const [excerpt, setExcerpt] = useState<{ sequence: number; value: string }>();
  function dismiss() { setExcerpt(undefined); setIssue(''); close(); }
  const snippet = target && (excerpt?.sequence === target.sequence ? excerpt.value : target.event.payload.content ?? '');
  function persist(record: Assignment) {
    const next = [record, ...readLinks(key).filter(item => item.id !== record.id)];
    localStorage.setItem(key, JSON.stringify(next));
    setLinks(next);
  }
  async function dispatch(prior?: Assignment) {
    if (lock.current || !project || !path || (!prior && (!target || !provider || target.session_id !== source))) return;
    lock.current = true; setChecking(true); setIssue('');
    const item = prior ?? { id: crypto.randomUUID(), source, sequence: target!.sequence, provider, task: task.trim().slice(0, 80) };
    try {
      let receipt: ManagedFirstSubmission;
      if (prior) receipt = await managedSessions.firstSubmission(item.id, true);
      else {
        if (readLinks(key).some(row => row.source === source && !row.child && !row.rejected)) {
          setIssue('请先核对上一次委派的发送状态。'); return;
        }
        const content = task.trim() + '\n\n来源 ' + messageReferenceToken(target!) + '\n' +
          (snippet || '').split('\n').map(line => '> ' + line).join('\n');
        if (content.length > 32000) { setIssue('请缩短摘录后再发送。'); return; }
        persist(item);
        dismiss();
        receipt = await managedSessions.sendFirst({
          project_id: project, workspace_root: path, request_id: item.id, runtime_provider: item.provider,
          execution_access: 'read_only', content,
          ...(item.provider === 'acp.opencode' ? { runtime_instance_id: instance } : {}),
        });
      }
      const { creation, submission } = receipt;
      if (receipt.request_id !== item.id) throw new Error('receipt');
      if (receipt.state === 'rejected') {
        persist({ ...item, rejected: true });
        setIssue('委派未送达，可重新选择执行器。'); refresh(); return;
      }
      const child = creation?.session;
      if (receipt.state !== 'accepted' || !child || creation.request_id !== item.id || !submission
        || child.project_id !== project || child.runtime_provider !== item.provider || child.session_id === source
        || conversationPathKey(child.workspace_ref) !== conversationPathKey(path)
        || submission.session.session_id !== child.session_id || submission.delivery_state !== 'queued'
        || submission.inbox_item?.request_id !== submission.request_id || submission.request_id === item.id) {
        setIssue('委派结果待核对，请勿重复发送。'); return;
      }
      persist({ ...item, child: child.session_id });
      refresh();
    } catch { setIssue('暂时无法确认委派，请检查本机存储或核对原请求。'); }
    finally { lock.current = false; setChecking(false); }
  }
  return <>
    {target && <ModalSurface className="conversation-folder-dialog conversation-assignment" titleId={heading} onClose={dismiss}>
      <header className="modal-head"><strong id={heading}>委派独立复核</strong></header>
      <div className="conversation-folder-body">
        <p>新建独立只读会话 · {path}</p>
        <p>发送任务、来源链接和摘录。新执行器可读工作区。</p>
        <p>复核可单独停止。结果由你带回原会话草稿。</p>
        <label>接手的执行器<select aria-label="复核执行器" value={provider ?? ''} onChange={e => setChosen(e.target.value as ManagedProvider)}>
          {providers.map(id => <option value={id} key={id}>{managedProviderNames[id]}</option>)}
        </select></label>
        {!provider && <p role="status">暂无支持只读的其他执行器。</p>}
        <label>委派任务<textarea data-initial-focus rows={3} maxLength={4000} value={task} onChange={e => setTask(e.target.value)} /></label>
        <label>来源回复 #{target.sequence} · 可删减<textarea rows={6} value={snippet} onChange={e => setExcerpt({ sequence: target.sequence, value: e.target.value })} /></label>
        {issue && <p role="status">{issue}</p>}
      </div>
      <footer className="modal-actions"><button type="button" className="btn" onClick={dismiss}>取消</button>
        <button type="button" className="btn btn-primary" disabled={checking || !task.trim() || !provider}
          onClick={() => void dispatch()}>只读委派并发送</button></footer>
    </ModalSurface>}
    {parent && <div className="conversation-return-summary">
      <button type="button" className="btn btn-quiet" onClick={() => open(parent.source)}>返回来源会话 · #{parent.sequence}</button>
      {reply?.event.payload.content && <button type="button" className="btn" onClick={() => bring(parent.source,
        '独立复核 · ' + managedProviderNames[parent.provider] + ' ' + messageReferenceToken(reply) + '\n' +
        reply.event.payload.content!.split('\n').map(line => '> ' + line).join('\n'))}>带回来源草稿</button>}
    </div>}
    {children.length > 0 && <details className="conversation-linked-reviews" open={children.some(row => !row.child && !row.rejected)}>
      <summary>委派记录 · {children.length}</summary>
      {children.map(item => {
        const state = item.child && work.get(item.child);
        return <div key={item.id}>
          <span title={item.task}>#{item.sequence} · {managedProviderNames[item.provider]}</span>
          {item.child ? <button type="button" className="btn btn-quiet" onClick={() => open(item.child!)}>
            {state ? conversationWorkStatus(state).statusLabel + ' · ' : ''}查看复核</button>
            : item.rejected ? <span>未送达</span> : <button type="button" className="btn" disabled={checking}
              onClick={() => void dispatch(item)}>核对委派状态</button>}
        </div>;
      })}
    </details>}
    {issue && !target && <div className="conversation-return-summary" role="status">{issue}</div>}
  </>;
}
