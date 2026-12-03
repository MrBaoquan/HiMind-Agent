import { MessageSquare, Pencil, X } from 'lucide-react';
import { useState } from 'react';
import { diffCommentLocation, formatReviewMessage, maxDiffCommentLength, type DiffComment, type WebComment } from './conversationReviewComments';

export function ConversationDiffDraft({ comments, pages, message, disabled, onUpdate, onUpdatePages, onLocate, onLocatePage }: {
  comments: DiffComment[];
  pages: WebComment[];
  message: string;
  disabled: boolean;
  onUpdate: (items: DiffComment[]) => void;
  onUpdatePages: (items: WebComment[]) => void;
  onLocate: (comment: DiffComment) => void;
  onLocatePage: (comment: WebComment) => void;
}) {
  const [editing, setEditing] = useState<{ id: string; text: string }>();
  if (!comments.length && !pages.length) return null;
  const items = [
    ...comments.map(item => ({ id: item.id, label: item.path, location: diffCommentLocation(item), text: item.comment,
      locate: () => onLocate(item), remove: () => onUpdate(comments.filter(comment => comment.id !== item.id)),
      update: (text: string) => onUpdate(comments.map(comment => comment.id === item.id ? { ...comment, comment: text } : comment)) })),
    ...pages.map(item => ({ id: item.id, label: new URL(item.url).host, location: item.selection ? '网页选区' : item.element ? '网页元素' : item.region ? '网页区域' : '网页可视区',
      text: item.text, locate: () => onLocatePage(item), remove: () => onUpdatePages(pages.filter(comment => comment.id !== item.id)),
      update: (text: string) => onUpdatePages(pages.map(comment => comment.id === item.id ? { ...comment, text } : comment)) })),
  ];
  return <div className="conversation-diff-draft" role="group" aria-label="对话草稿批注">
    {items.map(item => <div className="conversation-diff-draft-card" key={item.id}>
      <MessageSquare size={14} aria-hidden="true" />
      <button type="button" className="conversation-diff-draft-location" title={item.location}
        onClick={item.locate} aria-label={`定位批注 ${item.label} ${item.location}`}>
        <strong>{item.label}</strong><span>{item.location}</span>
      </button>
      <button type="button" className="btn btn-icon" aria-label="编辑批注" title="编辑批注" disabled={disabled}
        onClick={() => setEditing({ id: item.id, text: item.text })}><Pencil size={13} aria-hidden="true" /></button>
      <button type="button" className="btn btn-icon" aria-label="移除批注" title="移除批注" disabled={disabled}
        onClick={() => { item.remove(); setEditing(undefined); }}><X size={13} aria-hidden="true" /></button>
      {editing?.id === item.id ? <div className="conversation-diff-draft-edit">
        <textarea autoFocus aria-label="编辑批注内容" rows={2} value={editing.text} maxLength={maxDiffCommentLength}
          onChange={event => setEditing({ id: item.id, text: event.target.value })} />
        <div className="conversation-diff-comment-actions">
          <button type="button" className="btn" onClick={() => setEditing(undefined)}>取消</button>
          <button type="button" className="btn btn-primary" disabled={disabled || !editing.text.trim()} onClick={() => {
            item.update(editing.text.trim());
            setEditing(undefined);
          }}>保存批注</button>
        </div>
      </div> : <p>{item.text}</p>}
    </div>)}
    <details className="conversation-diff-draft-preview">
      <summary>预览将发送的文字</summary>
      <pre tabIndex={0}>{formatReviewMessage(message, comments, pages)}</pre>
    </details>
  </div>;
}
