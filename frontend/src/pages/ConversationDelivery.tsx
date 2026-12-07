import { useEffect, useId, useState } from 'react';
import { ModalSurface } from '../components/ModalSurface';
import { managedSessions } from '../services/managedSessions';
import { managedError } from './managedConversationModel';

export function ConversationDelivery({ session, title, onClose, onSaved }: {
  session: string;
  title: string;
  onClose: () => void;
  onSaved: () => void;
}) {
  const heading = useId();
  const [text, setText] = useState('');
  const [completed, setCompleted] = useState<boolean>();
  const [busy, setBusy] = useState(false);
  const [issue, setIssue] = useState('');
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    let disposed = false;
    setIssue('');
    void managedSessions.taskDelivery(session).then(delivery => {
      if (disposed) return;
      setText(delivery.summary ?? '');
      setCompleted(delivery.completed);
    }).catch(error => { if (!disposed) setIssue(managedError(error).message); });
    return () => { disposed = true; };
  }, [session, attempt]);

  async function save() {
    if (busy || completed === undefined) return;
    setBusy(true);
    setIssue('');
    try {
      const result = await managedSessions.markTaskComplete(session, true, text.trim());
      if (!result.completed) throw new Error('SESSION_ORGANIZATION_BUSY');
      onSaved();
    } catch (error) {
      setIssue(managedError(error).message);
      setBusy(false);
    }
  }

  const label = completed ? '交付记录' : '完成任务';
  return <ModalSurface className="conversation-folder-dialog conversation-delete-dialog conversation-delivery"
    titleId={heading} onClose={() => { if (!busy) onClose(); }} dismissOnBackdrop>
    <form onSubmit={event => { event.preventDefault(); void save(); }}>
      <header className="modal-head"><strong id={heading}>{label}</strong></header>
      <div className="conversation-folder-body">
        <p>{title}</p>
        {completed === undefined ? issue ? <button type="button" className="btn btn-quiet"
          onClick={() => setAttempt(value => value + 1)}>重试</button> : <p role="status">读取交付记录…</p>
          : <label className="conversation-rename-field">交付摘要<textarea rows={5} maxLength={6000}
            value={text} onChange={event => setText(event.target.value)} disabled={busy}
            placeholder="变更、验证和待接续事项" /></label>}
        {issue ? <p role="alert">{issue}</p> : null}
      </div>
      <footer className="modal-actions">
        <button type="button" className="btn btn-quiet" disabled={busy} onClick={onClose}>取消</button>
        <button type="submit" className="btn btn-primary" disabled={busy || completed === undefined}>
          {completed ? '保存' : '标记完成'}
        </button>
      </footer>
    </form>
  </ModalSurface>;
}
