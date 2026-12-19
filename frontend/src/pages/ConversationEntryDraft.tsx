import { useEffect, useId, useState } from 'react';
import { FolderOpen, SquarePen } from 'lucide-react';
import { ENTRY_DRAFT_EVENT, entryDraftKey, readEntryDraft, writeEntryDraft } from './conversationEntryDraftModel';
import './ConversationEntryDraft.css';

export function ConversationEntryDraft({ scope = '', onContinue, busy = false, label = '选择目录继续' }: { scope?: string; onContinue: () => void; busy?: boolean; label?: string }) {
  const [content, setContent] = useState(() => readEntryDraft(scope)), [error, setError] = useState('');
  const help = useId();
  useEffect(() => {
    setContent(readEntryDraft(scope));
    const local = () => setContent(readEntryDraft(scope));
    const remote = (event: StorageEvent) => { if (!event.key || event.key === entryDraftKey(scope)) setContent(readEntryDraft(scope)); };
    window.addEventListener(ENTRY_DRAFT_EVENT, local); window.addEventListener('storage', remote);
    return () => { window.removeEventListener(ENTRY_DRAFT_EVENT, local); window.removeEventListener('storage', remote); };
  }, [scope]);
  return <form className="conversation-entry-draft" aria-label="未关联目录的对话草稿" onSubmit={event => { event.preventDefault(); onContinue(); }}>
    <label className="sr-only" htmlFor={`${help}-input`}>对话草稿</label>
    <textarea id={`${help}-input`} aria-describedby={help} placeholder="先写下想做的事…" rows={3} maxLength={32000} value={content} disabled={busy} onChange={event => {
      setContent(event.target.value);
      try { writeEntryDraft(scope, event.target.value); setError(''); }
      catch { setError('草稿暂未保存到本机，请保留此窗口并重试。'); }
    }} />
    <div className="conversation-entry-draft-footer"><p id={help}><SquarePen size={15} aria-hidden="true" />选择后保留草稿，不会自动发送。</p><button className="btn btn-primary" type="submit" disabled={busy}><FolderOpen size={16} aria-hidden="true" />{busy ? '正在打开…' : label}</button></div>
    {error ? <p className="conversation-entry-draft-error" role="status">{error}</p> : null}
  </form>;
}
