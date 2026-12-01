import { invoke } from '@tauri-apps/api/core';
import { useEffect, useId, useRef, useState } from 'react';
import { BusyIndicator } from './BusyIndicator';

type WorkspaceInstance = { instance_id: string; generation: number };
type Access = 'read_only' | 'candidate_only';
type Duration = 3600 | 86400;
type Choice = { project_id: string; workspace_id: string; label: string };
type Grant = {
  grant_id: string;
  revision: number;
  workspace_label: string;
  access: Access;
  expires_at: number;
};
type Catalog = { choices: Choice[]; grants: Grant[]; allowed_operations: Access[] };
type Preview = {
  preview_id: string;
  workspace_label: string;
  canonical_root: string;
  access: Access;
  expires_at: number;
};
type Action =
  | { operation: 'list' }
  | { operation: 'preview'; project_id: string; workspace_id: string; access: Access; duration_seconds: Duration }
  | { operation: 'confirm'; preview_id: string }
  | { operation: 'revoke'; grant_id: string; revision: number };
type Review = { kind: 'preview'; value: Preview } | { kind: 'revoke'; value: Grant };

const accessLabels: Record<Access, string> = {
  read_only: '只读工作区',
  candidate_only: '仅写入候选副本',
};
const dateFormat = new Intl.DateTimeFormat('zh-CN', { dateStyle: 'medium', timeStyle: 'short' });

const call = <T,>(instance: WorkspaceInstance, action: Action) =>
  invoke<T>('plugin:personal-im|workspace', { action: { ...action, ...instance } });
const choiceKey = (choice: Choice) => JSON.stringify([choice.project_id, choice.workspace_id]);
const isExpiry = (seconds: number) => Number.isSafeInteger(seconds) && seconds > 0 && seconds <= 8.64e12;
const future = (seconds: number) => isExpiry(seconds) && seconds > Date.now() / 1000;
const isAccess = (value: Access) => value === 'read_only' || value === 'candidate_only';
const isChoice = (choice: Choice) => Boolean(choice)
  && typeof choice.project_id === 'string' && choice.project_id.length > 0
  && typeof choice.workspace_id === 'string' && choice.workspace_id.length > 0
  && typeof choice.label === 'string' && choice.label.length > 0;
const isGrant = (grant: Grant) => Boolean(grant?.grant_id && grant.workspace_label)
  && Number.isSafeInteger(grant.revision) && grant.revision > 0
  && isAccess(grant.access) && isExpiry(grant.expires_at);
const isReadOnlyGrant = (grant: Grant) => grant.access === 'read_only'
  && typeof grant.grant_id === 'string'
  && /^workspace-grant-[0-9a-f]{32}/.exec(grant.grant_id)?.[0] === grant.grant_id;

function formatExpiry(seconds: number) {
  return dateFormat.format(seconds * 1000);
}

const commandLabels = {
  index: '索引命令',
  check: '目录检查命令',
  develop: '开发命令',
} as const;

function WorkspaceCommand({ grant, locked, action }: {
  grant: Grant;
  locked: boolean;
  action: keyof typeof commandLabels;
}) {
  const inputId = useId();
  const input = useRef<HTMLInputElement>(null);
  const [active, setActive] = useState(() => future(grant.expires_at));
  const [feedback, setFeedback] = useState('');
  const label = commandLabels[action];
  const command = '/' + action + ' ' + grant.grant_id + (action === 'develop' ? ' ' : '');

  useEffect(() => {
    let timer = 0;
    const expire = () => {
      const remaining = grant.expires_at * 1000 - Date.now();
      if (remaining <= 0) setActive(false);
      else timer = window.setTimeout(expire, Math.min(remaining, 2_147_483_647));
    };
    expire();
    return () => window.clearTimeout(timer);
  }, [grant.expires_at]);

  async function copy() {
    if (!future(grant.expires_at)) {
      setActive(false);
      return;
    }
    try {
      await navigator.clipboard.writeText(command);
      setFeedback(action === 'develop' ? '已复制开发命令，请在微信补上任务要求后发送。' : '已复制' + label + '。');
    } catch {
      const field = input.current;
      if (!field) return;
      field.focus();
      field.select();
      setFeedback('无法访问剪贴板，请手动复制选中的命令。');
    }
  }

  if (!active) return null;
  return (
    <div>
      <label htmlFor={inputId}>微信{label}</label>
      <div className="actions-row">
        <input
          ref={input}
          id={inputId}
          type="text"
          value={command}
          readOnly
          style={{ flex: '1 1 16rem', minWidth: 0 }}
          aria-label={grant.workspace_label + '的微信' + label}
        />
        <button
          type="button"
          className="btn"
          disabled={locked}
          aria-label={grant.workspace_label + '的复制' + label}
          onClick={() => void copy()}
        >复制{label}</button>
      </div>
      <div role="status">{feedback}</div>
    </div>
  );
}

type WorkspaceGrantProps = { instance: WorkspaceInstance; canRespond: boolean };

export function PersonalImWorkspaceGrants({ instance, canRespond }: WorkspaceGrantProps) {
  const { instance_id, generation } = instance;
  return <WorkspaceGrantDisclosure key={JSON.stringify([instance_id, generation])} instance={{ instance_id, generation }} canRespond={canRespond} />;
}

function WorkspaceGrantDisclosure({ instance, canRespond }: WorkspaceGrantProps) {
  const [open, setOpen] = useState(false);
  return (
    <details onToggle={event => setOpen(event.currentTarget.open)}>
      <summary>管理工作区授权</summary>
      {open ? <WorkspaceGrantControls instance={instance} canRespond={canRespond} /> : null}
    </details>
  );
}

function WorkspaceGrantControls({ instance, canRespond }: WorkspaceGrantProps) {
  const headingId = useId();
  const [catalog, setCatalog] = useState<Catalog | null>(null);
  const [workspaceKey, setWorkspaceKey] = useState('');
  const [access, setAccess] = useState<Access | ''>('');
  const [duration, setDuration] = useState<Duration>(3600);
  const [review, setReview] = useState<Review | null>(null);
  const [busy, setBusy] = useState<Action['operation'] | null>(null);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const current = useRef<symbol | null>(null);
  const heading = useRef<HTMLHeadingElement | null>(null);
  const reviewGroup = useRef<HTMLDivElement | null>(null);
  const reviewTrigger = useRef<HTMLButtonElement | null>(null);
  const { instance_id, generation } = instance;

  function start(operation: Action['operation']) {
    if (current.current !== null) return null;
    const request = Symbol(operation);
    current.current = request;
    setBusy(operation);
    setError('');
    setNotice('');
    return {
      valid: () => current.current === request,
      finish: () => {
        if (current.current !== request) return;
        current.current = null;
        setBusy(null);
      },
    };
  }

  async function readCatalog(scope: WorkspaceInstance, valid: () => boolean) {
    const next = await call<Catalog>(scope, { operation: 'list' });
    if (!Array.isArray(next?.choices) || !next.choices.every(isChoice)
      || !Array.isArray(next.grants) || !next.grants.every(isGrant)
      || !Array.isArray(next.allowed_operations)) {
      throw new Error('PERSONAL_IM_WORKSPACE_CATALOG_INVALID');
    }
    if (!valid()) return;
    setCatalog(next);
    setWorkspaceKey(previous => next.choices.some(choice => choiceKey(choice) === previous) ? previous : '');
    setAccess(previous => previous && next.allowed_operations.includes(previous) ? previous : '');
  }

  async function reload(scope: WorkspaceInstance) {
    const run = start('list');
    if (!run) return;
    setReview(null);
    try {
      await readCatalog(scope, run.valid);
    } catch {
      if (run.valid()) {
        setCatalog(null);
        setError('暂时无法读取工作区授权。');
      }
    } finally {
      run.finish();
    }
  }

  useEffect(() => {
    void reload({ instance_id, generation });
    return () => { current.current = null; };
  }, [instance_id, generation]);

  useEffect(() => {
    if (review) reviewGroup.current?.focus();
  }, [review]);

  const choice = catalog?.choices.find(item => choiceKey(item) === workspaceKey);
  const allowed = (catalog?.allowed_operations ?? []).filter(isAccess);
  const locked = busy !== null || review !== null;

  async function preview(trigger: HTMLButtonElement) {
    if (locked || !choice || !access || !allowed.includes(access)) return;
    const run = start('preview');
    if (!run) return;
    try {
      const value = await call<Preview>(instance, {
        operation: 'preview',
        project_id: choice.project_id,
        workspace_id: choice.workspace_id,
        access,
        duration_seconds: duration,
      });
      if (!run.valid()) return;
      if (!value?.preview_id || !value.workspace_label || !value.canonical_root || value.access !== access || !future(value.expires_at)) {
        throw new Error('PERSONAL_IM_WORKSPACE_PREVIEW_INVALID');
      }
      reviewTrigger.current = trigger;
      setReview({ kind: 'preview', value });
    } catch {
      if (run.valid()) {
        setCatalog(null);
        setError('暂时无法预览授权。请刷新后再试。');
      }
    } finally {
      run.finish();
    }
  }

  function cancelReview() {
    if (current.current !== null) return;
    setReview(null);
    const trigger = reviewTrigger.current;
    window.requestAnimationFrame(() => { if (trigger?.isConnected) trigger.focus(); });
  }

  function focusHeading() {
    window.requestAnimationFrame(() => heading.current?.focus());
  }

  async function submitReview() {
    if (!review || !catalog) return;
    if (review.kind === 'preview' && !future(review.value.expires_at)) {
      setReview(null);
      setError('预览已过期，请重新预览。');
      focusHeading();
      return;
    }
    const operation = review.kind === 'preview' ? 'confirm' : 'revoke';
    const run = start(operation);
    if (!run) return;
    let acknowledged = false;
    try {
      if (review.kind === 'preview') {
        const { preview_id, workspace_label, access: approvedAccess, expires_at } = review.value;
        const grant = await call<Grant>(instance, { operation: 'confirm', preview_id });
        if (!run.valid()) return;
        if (!isGrant(grant)
          || grant.workspace_label !== workspace_label || grant.access !== approvedAccess || grant.expires_at !== expires_at) {
          throw new Error('PERSONAL_IM_WORKSPACE_CONFIRM_INVALID');
        }
      } else {
        const { grant_id, revision } = review.value;
        if (!catalog.grants.some(grant => grant.grant_id === grant_id && grant.revision === revision)) {
          throw new Error('PERSONAL_IM_WORKSPACE_GRANT_STALE');
        }
        const result = await call<{ revoked: boolean }>(instance, { operation: 'revoke', grant_id, revision });
        if (result?.revoked !== true) throw new Error('PERSONAL_IM_WORKSPACE_REVOKE_INVALID');
      }
      if (!run.valid()) return;
      acknowledged = true;
      setReview(null);
      setNotice(operation === 'confirm' ? '工作区已授权。' : '授权已撤销。');
      await readCatalog(instance, run.valid);
    } catch (failure) {
      if (run.valid()) {
        setReview(null);
        if (operation === 'confirm' && failure === 'PERSONAL_IM_WORKSPACE_PREVIEW_STALE') {
          setError('预览已失效，请重新预览。');
        } else {
          setCatalog(null);
          setError(acknowledged ? '暂时无法刷新授权列表。' : '请刷新授权列表，核对操作结果。');
        }
      }
    } finally {
      const stillMounted = run.valid();
      run.finish();
      if (stillMounted) focusHeading();
    }
  }

  return (
    <section className="setting-list" aria-labelledby={headingId} aria-busy={busy !== null}>
      <div className="setting-row">
        <h4 id={headingId} ref={heading} tabIndex={-1}>工作区授权</h4>
        <button type="button" className="btn" disabled={locked} onClick={() => void reload(instance)}>刷新授权</button>
      </div>
      {busy === 'list' ? <div role="status"><BusyIndicator size={14} />正在读取授权</div> : null}
      {notice ? <p role="status">{notice}</p> : null}
      {error ? <p className="workflow-inline-error" role="alert">{error}</p> : null}
      {catalog ? (
        <>
          {catalog.grants.length === 0 ? <p>尚未授权工作区。</p> : null}
          {catalog.grants.map(grant => (
            <div key={grant.grant_id}>
              <div className="setting-row">
                <div>
                  <strong>{grant.workspace_label}</strong>
                  <div>{accessLabels[grant.access]} · 到期 {formatExpiry(grant.expires_at)}</div>
                </div>
                <button
                  type="button"
                  className="btn btn-danger-quiet"
                  aria-label={`撤销 ${grant.workspace_label} 的授权`}
                  disabled={locked}
                  onClick={event => {
                    reviewTrigger.current = event.currentTarget;
                    setReview({ kind: 'revoke', value: grant });
                    setNotice('');
                    setError('');
                  }}
                >撤销授权</button>
              </div>
              {isReadOnlyGrant(grant) ? (
                <>
                  <WorkspaceCommand key={'index:' + grant.revision + ':' + grant.expires_at} action="index" grant={grant} locked={locked} />
                  {canRespond ? (
                    <WorkspaceCommand key={'check:' + grant.revision + ':' + grant.expires_at} action="check" grant={grant} locked={locked} />
                  ) : null}
                </>
              ) : null}
              {grant.access === 'candidate_only' ? (
                <WorkspaceCommand key={grant.revision + ':' + grant.expires_at} action="develop" grant={grant} locked={locked} />
              ) : null}
            </div>
          ))}
          {catalog.choices.length === 0 ? <p>没有可授权的本机工作区。</p>
            : allowed.length === 0 ? <p>当前没有可用的授权范围。</p>
              : (
                <div>
                  <div className="setting-row">
                    <label htmlFor={headingId + '-workspace'}>工作区</label>
                    <select id={headingId + '-workspace'} value={workspaceKey} disabled={locked} onChange={event => setWorkspaceKey(event.currentTarget.value)}>
                      <option value="">选择工作区</option>
                      {catalog.choices.map(item => <option key={choiceKey(item)} value={choiceKey(item)}>{item.label}</option>)}
                    </select>
                  </div>
                  <div className="setting-row">
                    <label htmlFor={headingId + '-access'}>权限范围</label>
                    <select id={headingId + '-access'} value={access} disabled={locked} onChange={event => setAccess(allowed.find(value => value === event.currentTarget.value) ?? '')}>
                      <option value="">选择权限</option>
                      {allowed.map(value => <option key={value} value={value}>{accessLabels[value]}</option>)}
                    </select>
                  </div>
                  <div className="setting-row">
                    <label htmlFor={headingId + '-duration'}>有效期</label>
                    <select id={headingId + '-duration'} value={duration} disabled={locked} onChange={event => setDuration(event.currentTarget.value === '86400' ? 86400 : 3600)}>
                      <option value={3600}>1 小时</option>
                      <option value={86400}>24 小时</option>
                    </select>
                  </div>
                  <div className="actions-row">
                    <button type="button" className="btn" disabled={locked || !choice || !access} onClick={event => void preview(event.currentTarget)}>
                      {busy === 'preview' ? <BusyIndicator size={14} /> : null}预览授权
                    </button>
                  </div>
                </div>
              )}
        </>
      ) : null}
      {review ? (
        <div ref={reviewGroup} role="group" tabIndex={-1} aria-label={review.kind === 'preview' ? '授权预览' : '撤销授权确认'}>
          {review.kind === 'preview' ? (
            <dl>
              <dt>工作区</dt><dd>{review.value.workspace_label}</dd>
              <dt>实际目录</dt><dd style={{ overflowWrap: 'anywhere' }}>{review.value.canonical_root}</dd>
              <dt>权限范围</dt><dd>{accessLabels[review.value.access]}</dd>
              <dt>到期时间</dt><dd>{formatExpiry(review.value.expires_at)}</dd>
            </dl>
          ) : <p>撤销后，{review.value.workspace_label} 的新操作将不再获准。</p>}
          <div className="actions-row">
            <button type="button" className="btn" disabled={busy !== null} onClick={cancelReview}>取消</button>
            <button type="button" className={review.kind === 'preview' ? 'btn btn-primary' : 'btn btn-danger'} disabled={busy !== null} onClick={() => void submitReview()}>
              {busy === 'confirm' || busy === 'revoke' ? <BusyIndicator size={14} /> : null}
              {review.kind === 'preview' ? '确认授权' : '确认撤销'}
            </button>
          </div>
        </div>
      ) : null}
    </section>
  );
}
