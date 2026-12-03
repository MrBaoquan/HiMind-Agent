import { useEffect, useId, useState } from 'react';
import { ArrowLeft, ChevronRight, GitBranch, GitFork, X } from 'lucide-react';
import { ModalSurface } from '../components/ModalSurface';
import { managedSessions, type ManagedWorkspaceInventory, type ManagedWorkspaceObservation, type ManagedWorkspaceReview, type ManagedWorkspaceStatus } from '../services/managedSessions';
import { conversationWorkStatus, type ConversationWorkSnapshot } from '../work/conversationActions';
import type { ConversationSelection } from './ConversationProjectList';
import { useConversationDirectory } from './useConversationDirectory';
import { conversationPathKey } from './conversationWorkspaceTarget';
import './ConversationGitWorkspaces.css';

const inventoryCache = new Map<string, { expires: number; read: Promise<ManagedWorkspaceInventory> }>();

function readInventory(project: string, revision: string) {
  const key = JSON.stringify([project, revision]);
  const existing = inventoryCache.get(key);
  if (existing && existing.expires > Date.now()) return existing.read;
  const read = managedSessions.gitWorkspaces(project);
  if (inventoryCache.size >= 24) inventoryCache.delete(inventoryCache.keys().next().value!);
  inventoryCache.set(key, { expires: Date.now() + 30_000, read });
  void read.catch(() => { if (inventoryCache.get(key)?.read === read) inventoryCache.delete(key); });
  return read;
}

function position(path: string | undefined, rows: ManagedWorkspaceObservation[]) {
  const workspace = conversationPathKey(path);
  return rows.filter(row => {
    const base = conversationPathKey(row.path);
    return workspace === base || workspace.startsWith(base + '/');
  }).sort((left, right) => right.path.length - left.path.length)[0];
}

function activity(row: ManagedWorkspaceObservation, snapshot?: ConversationWorkSnapshot | null, project?: string) {
  const statuses = snapshot?.states.filter(item => (!item.session.project_id || item.session.project_id === project)
    && conversationPathKey(item.session.workspace_ref) === conversationPathKey(row.path))
    .map(conversationWorkStatus);
  return statuses?.find(status => status.lifecycle === 'waiting' || status.lifecycle === 'running')
    ?? statuses?.find(status => status.lifecycle === 'queued' || status.lifecycle === 'unknown');
}

export function ConversationGitWorkspaceButton({ project, revision = '', label, workspace, active = true, snapshot, onSelect }: {
  project: string; revision?: string; label: string; workspace?: string; active?: boolean;
  snapshot?: ConversationWorkSnapshot | null; onSelect: (selection: ConversationSelection) => void;
}) {
  const [inventory, setInventory] = useState<{ project: string; revision: string; value: ManagedWorkspaceInventory }>();
  const [opened, setOpened] = useState(false);
  useEffect(() => {
    if (!active || !project) return;
    let canceled = false;
    function load() {
      void readInventory(project, revision).then(value => {
        if (!canceled) setInventory({ project, revision, value });
      }).catch(() => { /* An unavailable Git inventory has no navigation action. */ });
    }
    load();
    window.addEventListener('focus', load);
    return () => { canceled = true; window.removeEventListener('focus', load); };
  }, [active, project, revision]);
  const data = inventory?.project === project && inventory.revision === revision ? inventory.value : undefined;
  const rows = data?.workspaces ?? [];
  const current = position(workspace, rows);
  if (!active || !rows.length || (workspace !== undefined && !current)) return null;
  const activeStatus = current && activity(current, snapshot, project);
  const title = workspace === undefined ? '工作区 · ' + label
    : ['当前工作区', current?.branch, current?.target_branch && '目标 ' + current.target_branch, activeStatus?.statusLabel].filter(Boolean).join(' · ');
  return <>
    <button className={workspace === undefined ? 'conversation-project-icon conversation-git-trigger' : 'btn btn-icon conversation-git-trigger'}
      type="button" aria-label={workspace === undefined ? title + '（' + rows.length + '）' : title} title={title}
      aria-haspopup="dialog" aria-expanded={opened} onClick={() => setOpened(true)}>
      <GitFork size={15} aria-hidden="true" />
      {workspace === undefined ? <span>{rows.length}{data?.incomplete ? '+' : ''}</span> : null}
      {activeStatus ? <span className="conversation-git-activity" aria-hidden="true" /> : null}
    </button>
    {opened ? <WorkspaceInventory key={project} project={project} title={label} revision={revision} initial={data!} current={current}
      snapshot={snapshot} onClose={() => setOpened(false)} onSelect={selection => { setOpened(false); onSelect(selection); }} /> : null}
  </>;
}

function WorkspaceInventory({ project, title, revision, initial, current, snapshot, onClose, onSelect }: {
  project: string; title: string; revision: string; initial: ManagedWorkspaceInventory; current?: ManagedWorkspaceObservation;
  snapshot?: ConversationWorkSnapshot | null; onClose: () => void; onSelect: (selection: ConversationSelection) => void;
}) {
  const id = useId();
  const [selected, setSelected] = useState(current?.path);
  const [inventory, setInventory] = useState(initial);
  const row = inventory.workspaces.find(item => item.path === selected);
  const [refresh, setRefresh] = useState(0);
  const [error, setError] = useState(false);
  useEffect(() => {
    let canceled = false;
    void managedSessions.gitWorkspaces(project).then(value => {
      if (canceled) return;
      inventoryCache.set(JSON.stringify([project, revision]), { expires: Date.now() + 30_000, read: Promise.resolve(value) });
      setInventory(value);
      setError(false);
    }).catch(() => { if (!canceled) setError(true); });
    return () => { canceled = true; };
  }, [project, revision, refresh]);
  const heading = row ? row.main ? '主工作区' : '独立工作区' : '工作区';
  return <ModalSurface className="conversation-git-drawer" titleId={id} onClose={onClose} dismissOnBackdrop>
    <header>
      {row ? <button className="btn btn-icon" type="button" aria-label="返回工作区列表" title="返回工作区列表" onClick={() => setSelected(undefined)}><ArrowLeft size={16} aria-hidden="true" /></button> : null}
      <h2 id={id}>{heading}<small>{title}</small></h2>
      <button className="btn btn-icon" type="button" data-initial-focus aria-label="关闭工作区" title="关闭工作区" onClick={onClose}><X size={16} aria-hidden="true" /></button>
    </header>
    <div className="conversation-git-content">
      {error || inventory.incomplete ? <p role="status">部分工作区暂未读取。 <button className="btn btn-quiet" onClick={() => setRefresh(value => value + 1)}>重新读取</button></p> : null}
      {row ? <WorkspaceDetails key={row.path + refresh} project={project} row={row} snapshot={snapshot} onSelect={onSelect} />
        : inventory.workspaces.length ? <ul className="conversation-git-rows">{inventory.workspaces.map(item => {
          const status = activity(item, snapshot, project);
          return <li key={item.path}><button type="button" aria-current={current?.path === item.path ? 'location' : undefined} onClick={() => setSelected(item.path)}>
            {item.main ? <GitBranch size={16} aria-hidden="true" /> : <GitFork size={16} aria-hidden="true" />}
            <span><strong>{item.main ? '主工作区' : item.branch || item.path.split('/').pop()}</strong><small>{item.main && item.branch ? item.branch : item.path}</small></span>
            {status ? <small>{status.statusLabel}</small> : null}<ChevronRight size={14} aria-hidden="true" />
          </button></li>;
        })}</ul> : <p>当前项目没有可读取的 Git 工作区。</p>}
    </div>
  </ModalSurface>;
}

function WorkspaceDetails({ project, row, snapshot, onSelect }: {
  project: string; row: ManagedWorkspaceObservation; snapshot?: ConversationWorkSnapshot | null; onSelect: (selection: ConversationSelection) => void;
}) {
  const [observation, setObservation] = useState<ManagedWorkspaceStatus | null>();
  const [retryStatus, setRetryStatus] = useState(0);
  useEffect(() => {
    let canceled = false;
    void managedSessions.gitWorkspaceStatus(project, row.path).then(value => {
      if (!canceled) setObservation(value);
    }).catch(() => { if (!canceled) setObservation(null); });
    return () => { canceled = true; };
  }, [project, row.path, retryStatus]);
  const { catalog, loading, failed, retry, more } = useConversationDirectory({ enabled: true, revision: 0, projectId: project, workspace: row.path, archived: null, limit: 12 });
  const activeStatus = activity(row, snapshot, project);
  return <>
    <dl className="conversation-git-details">
      <dt>路径</dt><dd>{row.path}</dd>
      <dt>分支</dt><dd>{row.branch || '游离 HEAD'}</dd>
      {!row.main ? <><dt>合入目标</dt><dd title={row.target_path ?? undefined}>{row.target_branch ? row.target_branch + ' · 主工作区' : '待确定'}</dd></> : null}
      {row.external || row.locked ? <><dt>目录</dt><dd>{[row.external && '外部工作区', row.locked && 'Git 已锁定'].filter(Boolean).join(' · ')}</dd></> : null}
      {activeStatus ? <><dt>对话状态</dt><dd>{activeStatus.statusLabel}</dd></> : null}
      <dt>Git 状态</dt><dd>{observation === undefined ? '正在读取…' : observation === null ? <>暂未读取 <button type="button" className="btn btn-quiet" onClick={() => { setObservation(undefined); setRetryStatus(value => value + 1); }}>重试</button></>
        : [observation.ahead ? '领先 ' + observation.ahead : '', observation.behind ? '落后 ' + observation.behind : '',
          observation.has_local_changes ? '有未提交改动' : '无普通文件改动', observation.has_submodules ? '含子模块' : '',
          observation.has_submodules === null ? '子模块待核对' : ''].filter(Boolean).join(' · ')}</dd>
    </dl>
    {!row.main && row.target_branch ? <WorkspaceIntegration project={project} row={row} /> : null}
    <section className="conversation-git-sessions">
      <h3>关联对话{catalog ? '（' + catalog.total + '）' : ''}</h3>
      {loading && !catalog ? <p role="status">正在读取对话…</p> : null}
      {failed ? <button type="button" className="btn" onClick={retry}>重试读取对话</button> : null}
      {catalog && !catalog.sessions.length && !failed ? <p>暂无关联对话。</p> : null}
      <ul className="conversation-git-rows">{catalog?.sessions.map(session => {
        const summary = catalog.summaries[session.session_id];
        return <li key={session.session_id}><button type="button" onClick={() => onSelect({ session, summary, fromProject: true })}>
          <span>{summary?.title || '新对话'}</span>{summary?.archived ? <small>已归档</small> : null}<ChevronRight size={14} aria-hidden="true" />
        </button></li>;
      })}</ul>
      {catalog?.next_cursor ? <button type="button" className="btn" onClick={more} disabled={loading}>加载更多</button> : null}
    </section>
  </>;
}

function WorkspaceIntegration({ project, row }: { project: string; row: ManagedWorkspaceObservation }) {
  const [review, setReview] = useState<ManagedWorkspaceReview>();
  const [method, setMethod] = useState<'squash' | 'merge'>('squash');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const integration = review?.integration;
  const sameSource = integration?.source_head === review?.source_head;
  const integrated = integration?.state === 'integrated' && sameSource;
  const pending = integration && integration.state !== 'integrated';
  async function act(action: 'review' | 'integrate' | 'resume') {
    setBusy(true);
    setError('');
    try {
      if (action === 'review') setReview(await managedSessions.reviewGitWorkspace(project, row.path));
      else if (review) {
        const next = action === 'integrate'
          ? await managedSessions.integrateGitWorkspace(project, row.path, review.source_head, review.target_head, method)
          : await managedSessions.resumeGitWorkspace(project, row.path);
        setReview({ ...review, integration: next });
      }
    } catch (reason) {
      const code = String(reason);
      setError(code.includes('REVIEW_CHANGED') || code.includes('TARGET_CHANGED') ? '来源或目标分支已变化，请重新审阅。'
        : code.includes('OCCUPIED') ? '工作区仍被占用，待当前操作结束后再继续。'
        : code.includes('RESOLUTION_NOT_STAGED') || code.includes('CONFLICT_REMAINS') ? '请先在冲突目录处理并暂存冲突文件。'
        : code.includes('SUBMODULE_FLOW_REQUIRED') ? '此仓库含子模块，请先处理子仓库。'
        : code.includes('TARGET_PENDING') ? '该目标已有待处理的合入。'
        : 'Git 操作未完成。' + (code.includes('PROJECT_GIT_') ? ' ' + code.split('PROJECT_GIT_').slice(-1)[0] : ''));
    } finally { setBusy(false); }
  }
  return <section className="conversation-git-integration" aria-label="合入审阅">
    <button type="button" className="btn" disabled={busy} onClick={() => void act('review')}>{review ? '重新审阅差异' : '审阅合入差异'}</button>
    {error ? <p role="alert">{error}</p> : null}
    {review ? <>
      <p>{row.branch || '游离 HEAD'} → {review.target_branch}</p>
      {review.source_dirty ? <p>来源有未提交改动。提交这批改动后可继续合入。</p> : null}
      {review.target_dirty ? <p>目标有本地改动。Git 会保留这些改动，重叠时等待同步。</p> : null}
      {integrated ? <p role="status">已合入 · {integration?.prepared?.slice(0, 12)}</p> : null}
      {integration?.state === 'integrated' && !sameSource ? <p>此前快照已合入，当前还有新增提交。</p> : null}
      {integration?.state === 'conflict' ? <><p role="status">合入有冲突。请在以下目录解决并暂存冲突。</p><code>{integration.checkout}</code></> : null}
      {integration?.state === 'pending_sync' ? <p role="status">合入提交已生成，主工作区待同步。</p> : null}
      {integration?.state === 'preparing' || integration?.state === 'needs_commit' ? <p role="status">合入准备中。继续后将核对已有处理结果。</p> : null}
      <pre tabIndex={0} aria-label="Git 差异">{review.diff || '没有文件差异。'}</pre>
      {review.truncated ? <p>差异过长，当前显示前 192 KiB。</p> : null}
      {pending ? <button type="button" className="btn btn-primary" disabled={busy} onClick={() => void act('resume')}>
        {integration.state === 'pending_sync' ? '同步主工作区' : '继续合入'}
      </button> : !integrated && !review.source_dirty && !review.truncated ? <div className="conversation-git-merge-actions">
        <label>方式 <select value={method} onChange={event => setMethod(event.target.value === 'merge' ? 'merge' : 'squash')}>
          <option value="squash">Squash · 归为一次提交</option>
          <option value="merge">Merge · 保留提交记录</option>
        </select></label>
        <button type="button" className="btn btn-primary" disabled={busy} onClick={() => void act('integrate')}>合入 → {review.target_branch}</button>
      </div> : null}
    </> : null}
  </section>;
}

