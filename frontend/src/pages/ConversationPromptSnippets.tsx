import { Plus, Trash2, X } from 'lucide-react';
import { useId, useState } from 'react';
import { ModalSurface } from '../components/ModalSurface';
import { useNavigationPreference } from '../components/useNavigationPreference';

type Snippet = { id: string; name: string; text: string };
const limit = 24;

function normalizeSnippets(value: unknown): Snippet[] {
  if (!Array.isArray(value)) return [];
  const snippets = new Map<string, Snippet>();
  for (const row of value.slice(0, limit)) {
    if (!row || typeof row.id !== 'string' || typeof row.name !== 'string' || typeof row.text !== 'string') continue;
    const name = row.name.trim().slice(0, 80);
    const text = row.text.trim().slice(0, 8000);
    if (name && text) snippets.set(row.id, { id: row.id, name, text });
  }
  return [...snippets.values()];
}

export function ConversationPromptSnippets({ project, onClose, onInsert }: {
  project: string;
  onClose: () => void;
  onInsert: (text: string) => string | undefined;
}) {
  const title = useId();
  const snippets = useNavigationPreference(`workspace-conversation-snippets.v1:${encodeURIComponent(project)}`, normalizeSnippets);
  const [editor, setEditor] = useState<Snippet>();
  const [issue, setIssue] = useState('');

  function save() {
    if (!editor || !editor.name.trim() || !editor.text.trim()) return;
    snippets.update(current => current.some(row => row.id === editor.id)
      ? current.map(row => row.id === editor.id ? editor : row)
      : [...current, editor]);
    setEditor(undefined);
  }

  return <ModalSurface className="conversation-project-search conversation-snippets"
    titleId={title} onClose={onClose} dismissOnBackdrop>
    <header>
      <h2 id={title}>常用提示</h2>
      <button type="button" className="btn btn-icon" aria-label="关闭常用提示" onClick={onClose}>
        <X size={15} aria-hidden="true" />
      </button>
    </header>
    {editor ? <form onSubmit={event => { event.preventDefault(); save(); }}>
      <label>名称<input autoFocus maxLength={80} required value={editor.name}
        onChange={event => setEditor({ ...editor, name: event.target.value })} /></label>
      <label>提示正文<textarea rows={5} maxLength={8000} required value={editor.text}
        onChange={event => setEditor({ ...editor, text: event.target.value })} /></label>
      <footer>
        <button type="button" className="btn btn-quiet" onClick={() => setEditor(undefined)}>取消</button>
        <button type="submit" className="btn" disabled={!editor.name.trim() || !editor.text.trim()}>保存</button>
      </footer>
    </form> : <>
      <div className="conversation-project-search-results">
        {snippets.value.map(row => <div className="conversation-snippet-row" key={row.id}>
          <button type="button" className="btn" onClick={() => {
            const problem = onInsert(row.text);
            if (problem) setIssue(problem);
            else onClose();
          }}><span title={row.text}>{row.name}</span></button>
          <button type="button" className="btn btn-quiet" onClick={() => setEditor(row)}>编辑</button>
          <button type="button" className="btn btn-icon" aria-label={`移除提示 ${row.name}`}
            onClick={() => snippets.update(current => current.filter(item => item.id !== row.id))}>
            <Trash2 size={15} aria-hidden="true" />
          </button>
        </div>)}
      </div>
      <footer><button type="button" className="btn" disabled={snippets.value.length >= limit}
        onClick={() => setEditor({ id: crypto.randomUUID(), name: '', text: '' })}>
        <Plus size={15} aria-hidden="true" />新建提示
      </button></footer>
    </>}
    {issue || snippets.error ? <p role="alert">{issue || '暂时无法保存常用提示。'}</p> : null}
  </ModalSurface>;
}
