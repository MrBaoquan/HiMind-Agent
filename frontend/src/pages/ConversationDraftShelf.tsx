import { useId, useState } from 'react';
import { Archive, X } from 'lucide-react';
import { ModalSurface } from '../components/ModalSurface';
import type { ManagedFileReference, ManagedSkillReference } from '../services/managedSessions';
import { parseDraftFiles, parseDraftSkills } from './managedConversationUiState';
import { parseDiffComments, parseWebComments, type DiffComment, type WebComment } from './conversationReviewComments';
import { ProjectMessageSearch } from './ProjectMessageSearch';
import { messageReferenceToken, messageReferences } from './conversationMessageReferences';

type Contents = {
  text: string; files: ManagedFileReference[]; skills: ManagedSkillReference[];
  comments: DiffComment[]; pages: WebComment[];
};
type Stored = Contents & { id: string; time: number };
type Props = {
  project: string; scope: string; blocked: boolean; attachments: boolean;
  current: Contents; apply: (data: Contents) => boolean; canQuote: boolean;
};
function load(key: string): Stored[] {
  const list: Stored[] = JSON.parse(localStorage.getItem(key) ?? '[]');
  return list.map(item => {
    const files = parseDraftFiles(item.files) ?? [], skills = parseDraftSkills(item.skills) ?? [];
    const comments = parseDiffComments(item.comments) ?? [], pages = parseWebComments(item.pages) ?? [];
    if (!item.id || typeof item.text !== 'string' || item.text.length > 32000 || files.length !== item.files.length
      || skills.length !== item.skills.length || pages.length !== item.pages.length || comments.length !== item.comments.length)
      throw new Error('invalid draft');
    return { ...item, files, skills, comments, pages };
  });
}
function references(data: Contents) {
  return data.files.length + data.skills.length + data.comments.length + data.pages.length;
}
export function ConversationDraftShelf({ scope, project, current, blocked, attachments, apply, canQuote }: Props) {
  const key = 'himind.stash.v1.' + scope;
  const [items, setItems] = useState<Stored[]>([]);
  const [view, setView] = useState<'shelf' | 'quote'>();
  const [issue, setIssue] = useState('');
  const heading = useId();
  const occupied = Boolean(current.text || references(current));
  const close = () => { setView(undefined); setIssue(''); };
  function remove(id: string) {
    try {
      const next = load(key).filter(row => row.id !== id);
      if (next.length) localStorage.setItem(key, JSON.stringify(next));
      else localStorage.removeItem(key);
      setItems(next);
    } catch { setIssue('暂时无法删除，请检查本机存储。'); }
  }
  function stash() {
    if (!occupied || blocked || attachments) return;
    try {
      const list = load(key);
      if (list.length >= 12) { setIssue('已有 12 份暂存，请先清理。'); return; }
      const next = [{ ...current, id: crypto.randomUUID(), time: Date.now() }, ...list];
      localStorage.setItem(key, JSON.stringify(next));
      const saved = load(key);
      setItems(saved);
      if (saved[0].id !== next[0].id || !apply({ text: '', files: [], skills: [], pages: [], comments: [] })) {
        setIssue('已暂存，请核对原草稿。'); return;
      }
      close();
    } catch { setIssue('暂存失败，原草稿已保留。请检查本机存储。'); }
  }
  return <>
    <button type="button" className="btn btn-icon conversation-shelf-button" aria-label="草稿与引用" title="暂存草稿或引用其他会话 · Ctrl+S"
      onClick={() => {
        setView('shelf');
        try { setItems(load(key)); } catch { setIssue('暂存记录无法读取，现有草稿仍可编辑。'); }
      }}><Archive size={15} aria-hidden="true" /></button>
    {view === 'shelf' && <ModalSurface className="conversation-folder-dialog conversation-assignment" titleId={heading} onClose={close} dismissOnBackdrop>
      <header className="modal-head"><strong id={heading}>草稿与引用</strong>
        <button type="button" className="btn btn-icon" aria-label="关闭草稿" onClick={close}><X size={16} /></button></header>
      <div className="conversation-folder-body">
        <p>本机暂存按目录、会话和执行器分开。取回前请先清空输入框。</p>
        {attachments && <p>图片和临时文件授权不能暂存，请先单独处理。</p>}
        <button type="button" className="btn btn-primary" data-initial-focus disabled={!occupied || blocked || attachments} onClick={stash}>暂存并清空输入框</button>
        {canQuote && <button type="button" className="btn" disabled={blocked} onClick={() => setView('quote')}>引用其他会话消息</button>}
        {issue && <p role="alert">{issue}</p>}
        {items.map(item => <details key={item.id} className="conversation-saved-item">
          <summary>{new Date(item.time).toLocaleString()} · {item.text.slice(0, 42)} · {references(item)} 项引用</summary>
          <p>{item.text}</p>
          <small>{[...item.files.map(file => file.path), ...item.skills.map(skill => skill.name),
            ...item.comments.map(comment => comment.path), ...item.pages.map(page => page.url)].join('、')}</small>
          <div><button type="button" className="btn" disabled={blocked || occupied || attachments} onClick={() => {
            if (!apply(item)) { setIssue('取回失败，暂存记录已保留。'); return; }
            remove(item.id); close();
          }}>取回草稿</button>
          <button type="button" className="btn btn-quiet" onClick={() => remove(item.id)}>删除暂存</button></div>
        </details>)}
      </div>
    </ModalSurface>}
    {view === 'quote' && <ProjectMessageSearch project={project} allAvailable={false} quote onClose={close}
      onOpen={match => {
        setView('shelf');
        const token = messageReferenceToken(match);
        if (blocked || match.project_id && match.project_id !== project || !messageReferences(token).length) {
          setIssue('无法确认消息来源，请重新选择。'); return;
        }
        if (current.text.includes(token)) { setIssue('已引用此消息。'); return; }
        const text = [current.text, token + '\n> 摘录 · ' + match.snippet.replace(/\s+/g, ' ').slice(0, 1200)].filter(Boolean).join('\n\n');
        if (text.length > 32000 || !apply({ ...current, text })) { setIssue('无法写入，请检查草稿长度与本机存储。'); return; }
        close();
      }} />}
  </>;
}
