import { useEffect, useId, useLayoutEffect, useRef, useState, type KeyboardEvent } from 'react';
import { Blocks, X } from 'lucide-react';
import { ExtensionSearch, matchesExtensionSearch } from '../components/ExtensionSearch';
import { ModalSurface } from '../components/ModalSurface';
import { agentApi, type WorkflowCenterItem } from '../services/agentApi';
import { managedSessions, type ConversationCapability, type ConversationCapabilityReceipt, type ManagedSkill, type SkillCatalogScope } from '../services/managedSessions';
import './ConversationCapabilities.css';

export type ConversationWorkflowSelection = { id: string; digest: string; workspace: string };

type Props = {
  scope: SkillCatalogScope;
  onSkill: (scope: SkillCatalogScope, skill: ManagedSkill, stillCurrent: () => boolean) => Promise<boolean>;
  onWorkflow?: (workflow: ConversationWorkflowSelection) => void;
};

export function ConversationCapabilities({ scope, onSkill, onWorkflow }: Props) {
  const [open, setOpen] = useState(false);
  return <>
    <button type="button" className="btn btn-icon conversation-composer-model-trigger" aria-label="使用能力" title="使用能力"
      aria-haspopup="dialog" onClick={() => setOpen(true)}><Blocks size={15} aria-hidden="true" /></button>
    {open ? <CapabilityPicker scope={scope} onSkill={onSkill} onWorkflow={onWorkflow} close={() => setOpen(false)} /> : null}
  </>;
}

function CapabilityPicker({ scope, onSkill, onWorkflow, close }: Props & { close: () => void }) {
  const title = useId();
  const [kind, setKind] = useState<'skills' | 'plugins' | 'workflows'>('skills');
  const [query, setQuery] = useState('');
  const [skills, setSkills] = useState<ManagedSkill[]>();
  const [capabilities, setCapabilities] = useState<ConversationCapability[]>();
  const [workflows, setWorkflows] = useState<WorkflowCenterItem[]>();
  const [selection, setSelection] = useState<ConversationCapability>();
  const [input, setInput] = useState('{}');
  const [issue, setIssue] = useState('');
  const [catalogError, setCatalogError] = useState('');
  const [retry, setRetry] = useState(0);
  const [receipt, setReceipt] = useState<ConversationCapabilityReceipt>();
  const [openedEntry, setOpenedEntry] = useState<unknown>();
  const [pending, setPending] = useState(false);
  const active = useRef(false);
  const lock = useRef(false);
  const results = useRef<HTMLDivElement>(null);
  const body = useRef<HTMLDivElement>(null);
  const picker = useRef<HTMLDivElement>(null);
  const focusOnReturn = useRef(false);
  const command = useRef<{ request_id: string; input: string } | undefined>(undefined);
  const readCommand = useRef<{ key: string; request_id: string } | undefined>(undefined);
  const loading = !selection && (kind === 'skills' ? !skills : kind === 'plugins' ? !capabilities : !workflows);

  useEffect(() => {
    active.current = true;
    return () => { active.current = false; };
  }, []);

  useEffect(() => {
    let current = true;
    setCatalogError('');
    if (kind === 'skills' && !skills) {
      void managedSessions.skills(scope).then(result => { if (current) setSkills(result); }, () => {
        if (current) setCatalogError('无法读取技能。');
      });
    } else if (kind === 'plugins' && !capabilities) {
      void managedSessions.capabilities(scope).then(result => { if (current) setCapabilities(result); }, () => {
        if (current) setCatalogError('无法读取插件能力。');
      });
    } else if (kind === 'workflows' && !workflows) {
      void agentApi.workflowCenter().then(result => {
        if (current) setWorkflows(result.workflows.filter(item => item.enabled));
      }, () => {
        if (current) setCatalogError('无法读取工作流。');
      });
    }
    return () => { current = false; };
  }, [kind, retry]);

  useLayoutEffect(() => {
    if (selection) body.current?.querySelector('textarea')?.focus({ preventScroll: true });
    else if (focusOnReturn.current) {
      picker.current?.querySelector('input')?.focus({ preventScroll: true });
      focusOnReturn.current = false;
    }
  }, [selection]);

  const matches = (...values: string[]) => matchesExtensionSearch(query, ...values);
  const visibleSkills = (skills ?? []).filter(item => matches(item.name, item.display_name, item.description));
  const visibleCapabilities = (capabilities ?? []).filter(item => matches(item.id, item.name, item.description));
  const visibleWorkflows = (workflows ?? []).filter(item => matches(item.package.id, item.package.name, item.package.description));

  function select(item?: ConversationCapability) {
    focusOnReturn.current = !item;
    setSelection(item);
    setInput('{}');
    setReceipt(undefined);
    setOpenedEntry(undefined);
    setIssue('');
    command.current = undefined;
    readCommand.current = undefined;
  }

  function moveResult(event: KeyboardEvent<HTMLElement>) {
    if (event.nativeEvent.isComposing || event.altKey || event.ctrlKey || event.metaKey) return;
    const buttons = Array.from(results.current?.querySelectorAll<HTMLButtonElement>('button:not(:disabled)') ?? []);
    const inSearch = event.target instanceof HTMLInputElement;
    const index = buttons.findIndex(button => button === event.target);
    if (!buttons.length || (!inSearch && index < 0)) return;
    if (event.key === 'Enter' && inSearch) {
      event.preventDefault();
      buttons[0].click();
    } else if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
      event.preventDefault();
      if (event.key === 'ArrowUp' && index === 0) {
        event.currentTarget.querySelector('input')?.focus();
        return;
      }
      const next = event.key === 'ArrowDown' ? Math.min(index + 1, buttons.length - 1) : index < 0 ? buttons.length - 1 : index - 1;
      buttons[next].focus();
    }
  }

  async function execute() {
    if (!selection?.allowed || lock.current) return;
    let args: Record<string, unknown>;
    try {
      args = JSON.parse(input);
      if (!args || typeof args !== 'object' || Array.isArray(args)) throw new Error();
    } catch {
      setIssue('请输入一个 JSON 对象。');
      return;
    }
    lock.current = true;
    setPending(true);
    setIssue('');
    command.current ??= { request_id: crypto.randomUUID(), input };
    try {
      const result = await managedSessions.invokeCapability(scope, selection, command.current.request_id, args);
      if (active.current) setReceipt(result);
    } catch (error) {
      if (active.current) setIssue(String(error));
    } finally {
      lock.current = false;
      if (active.current) setPending(false);
    }
  }

  async function openLogEntry(date: string, entryId: string, logRoot?: string) {
    const read = capabilities?.find(item => item.id === 'work-log.entry.read' && item.source === receipt?.source);
    if (!read?.allowed || lock.current) return;
    lock.current = true;
    setPending(true);
    setIssue('');
    const key = JSON.stringify([date, entryId, logRoot]);
    if (readCommand.current?.key !== key) readCommand.current = { key, request_id: crypto.randomUUID() };
    try {
      const result = await managedSessions.invokeCapability(scope, read, readCommand.current.request_id, {
        date, ...(logRoot ? { log_root: logRoot } : {}),
      });
      const entry = objectEntries(result.result).find(item => item.entry_id === entryId);
      if (!entry) throw new Error('日志库未返回这条记录。');
      if (active.current) setOpenedEntry(entry);
    } catch (error) {
      if (active.current) setIssue(String(error));
    } finally {
      lock.current = false;
      if (active.current) setPending(false);
    }
  }

  const workLogResult = receipt?.capability_id === 'work-log.entry.upsert' && receipt.source === 'plugin:com.himind.work-log';
  const entries = workLogResult ? objectEntries(receipt.result) : [];
  return <ModalSurface className="conversation-capabilities" titleId={title} onClose={() => { if (!lock.current) close(); }}>
    <header><h2 id={title}>使用能力</h2><button type="button" className="btn btn-icon" aria-label="关闭" title="关闭" disabled={pending} onClick={close}><X size={16} aria-hidden="true" /></button></header>
    {selection ? <div className="conversation-capability-detail" ref={body}>
      <button type="button" className="btn btn-quiet" disabled={pending} onClick={() => select()}>返回插件能力</button>
      <h3>{selection.name || selection.id}</h3>
      <p>{selection.source} · v{selection.version} · {selection.risk === 'read_only' ? '读取' : '更改'}{selection.approval_required ? ' · 需要宿主审批' : ''}</p>
      {receipt ? <>
        <p role="status">宿主已执行 · {receipt.capability_id}</p>
        {receipt.result_truncated ? <p>已保存执行回执。详细结果超过回执保存上限。</p> : null}
        {entries.map(entry => typeof entry.entry_id === 'string' && typeof entry.date === 'string' ? <button
          key={entry.entry_id} type="button" className="btn" disabled={pending}
          onClick={() => {
            const args = JSON.parse(command.current?.input ?? '{}');
            void openLogEntry(String(entry.date), String(entry.entry_id), typeof args.log_root === 'string' ? args.log_root : undefined);
          }}>打开日志 · {String(entry.title ?? entry.entry_id)}</button> : null)}
        {openedEntry !== undefined ? <pre aria-label="实际日志条目">{JSON.stringify(openedEntry, null, 2)}</pre> : <pre aria-label="工具运行结果">{JSON.stringify(receipt.result, null, 2)}</pre>}
      </> : <>
        <label>调用参数（JSON）<textarea data-initial-focus value={input} rows={7} spellCheck={false} disabled={pending}
          onChange={event => { setInput(event.target.value); command.current = undefined; setIssue(''); }} /></label>
        {Boolean(selection.schema) ? <details><summary>查看参数要求</summary><pre>{JSON.stringify(selection.schema, null, 2)}</pre></details> : null}
        <button type="button" className="btn btn-primary" disabled={pending || !selection.allowed} onClick={() => void execute()}>
          {pending ? '等候宿主结果…' : command.current ? '核对执行结果' : '提交给宿主执行'}
        </button>
      </>}
      {issue ? <p role="alert">{issue}</p> : null}
    </div> : <div className="conversation-capability-browser" ref={picker} onKeyDown={moveResult}>
      <ExtensionSearch query={query} onQueryChange={setQuery} label="搜索能力" placeholder="搜索名称、ID 或用途" initialFocus />
      <div className="segmented-control" role="group" aria-label="能力类型">
        <button type="button" aria-pressed={kind === 'skills'} disabled={pending} onClick={() => setKind('skills')}>技能</button>
        <button type="button" aria-pressed={kind === 'plugins'} disabled={pending} onClick={() => setKind('plugins')}>插件能力</button>
        {onWorkflow ? <button type="button" aria-pressed={kind === 'workflows'} disabled={pending} onClick={() => setKind('workflows')}>工作流</button> : null}
      </div>
      <div className="conversation-capability-results" ref={results} aria-label="能力结果">
        {kind === 'skills' ? visibleSkills.map(skill => <button type="button" key={skill.id} disabled={pending || Boolean(skill.blocked_reason)} onClick={async () => {
          if (lock.current) return;
          lock.current = true;
          setPending(true);
          try {
            if (await onSkill(scope, skill, () => active.current)) close();
            else if (active.current) setIssue('技能已变化或不可用。');
          } finally {
            lock.current = false;
            if (active.current) setPending(false);
          }
        }}><strong title={skill.display_name}>{skill.display_name}</strong><small title={skill.blocked_reason ?? skill.description}>{[skill.source ?? skill.scope, skill.version && `v${skill.version}`,
          skill.delivery === 'guidance' ? '本轮指导' : 'Codex 原生', skill.blocked_reason ?? skill.description].filter(Boolean).join(' · ')}</small></button>)
          : kind === 'plugins' ? visibleCapabilities.map(item => <button type="button" key={item.id} disabled={!item.allowed} onClick={() => select(item)}>
            <strong title={item.name || item.id}>{item.name || item.id}</strong><small title={item.allowed ? item.description : undefined}>{[item.source, `v${item.version}`, item.allowed ? item.description : '当前访问模式不可执行'].join(' · ')}</small>
          </button>) : visibleWorkflows.map(item => <button type="button" key={item.package.id} onClick={() => { close(); onWorkflow?.({ id: item.package.id, digest: item.package_digest, workspace: scope.workspace_root }); }}>
            <strong title={item.package.name}>{item.package.name}</strong><small>{item.source} · v{item.package.version} · 审阅启动参数</small>
          </button>)}
        {catalogError ? <div className="conversation-capability-notice"><p role="alert">{catalogError}</p><button type="button" className="btn" onClick={() => setRetry(value => value + 1)}>重试</button></div>
          : loading ? <p role="status">正在读取…</p> : (kind === 'skills' ? !visibleSkills.length : kind === 'plugins' ? !visibleCapabilities.length : !visibleWorkflows.length)
          && !issue ? <p role="status">没有匹配的能力</p> : null}
        {issue ? <p role="alert">{issue}</p> : null}
      </div>
    </div>}
  </ModalSurface>;
}

function objectEntries(result: unknown): Record<string, unknown>[] {
  if (!result || typeof result !== 'object') return [];
  const entries = (result as { entries?: unknown }).entries;
  return Array.isArray(entries) ? entries.filter(item => item && typeof item === 'object') : [];
}
