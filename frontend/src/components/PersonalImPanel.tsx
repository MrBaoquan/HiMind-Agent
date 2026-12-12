import { useEffect, useId, useRef, useState } from 'react';
import { QRCodeSVG } from 'qrcode.react';
import { BusyIndicator } from './BusyIndicator';
import { useConfirm } from './ConfirmDialog';
import { ChannelSettingsFields, type ProviderSettingsView } from './ChannelSettingsFields';
import { Pill } from './Common';
import { PersonalImWorkspaceGrants } from './PersonalImWorkspaceGrants';
import {
  personalImApi,
  personalImErrorText,
  type PersonalImControl,
  type PersonalImExecutionProvider,
  type PersonalImInstance,
  type PersonalImStatus,
} from '../services/personalIm';
import './PersonalImPanel.css';

type Attempt = { kind: 'qr' | 'sender'; id: string; display: string };
type DisconnectTarget = Pick<PersonalImInstance, 'instance_id' | 'generation'>;

function canRenderQr(payload: string) {
  // QRCodeSVG at level M supports this bound for UTF-8 byte-mode payloads.
  return Boolean(payload) && new TextEncoder().encode(payload).length <= 2000;
}

function receiveTime(seconds: number) {
  return new Date(seconds * 1000).toLocaleString();
}

const executionProviderHealthMessages = {
  ready: '',
  pin_missing: '此会话缺少可验证的 Provider 安装绑定。请断开微信并重新连接。',
  unavailable: '当前不可用。请恢复此会话绑定的 Provider 后刷新。',
  version_drift: '本机安装版本已变化。请恢复绑定版本；如需更换 Provider，请重新连接微信。',
  unverifiable: '当前无法验证安装身份。请检查 Provider 安装后刷新。',
} as const;

const messages: Record<PersonalImStatus['state'], string> = {
  waiting_for_scan: '请用个人微信扫一扫。',
  scanned: '已扫码，请在手机上确认。',
  staged: '已完成扫码。接下来验证发送者。',
  waiting_for_sender: '等待收到验证口令。',
  sender_verified: '验证完成，可以启用微信问答。',
  expired: '本次验证已过期，请重新开始。',
  reconnect_required: '微信授权已失效，请断开后重新扫码。',
  cancelled: '已取消本次验证。',
  failed: '本次验证未完成，请重新开始。',
};

export function PersonalImPanel() {
  const confirm = useConfirm();
  const [savingControl, setSavingControl] = useState(false);
  const pendingControl = useRef(false);
  const id = useId();
  const [providers, setProviders] = useState<ProviderSettingsView[]>([]);
  const [executionProviders, setExecutionProviders] = useState<PersonalImExecutionProvider[]>([]);
  const [providerSelections, setProviderSelections] = useState<Record<string, string>>({});
  const [executionProvidersLoading, setExecutionProvidersLoading] = useState(true);
  const [executionProvidersError, setExecutionProvidersError] = useState('');
  const [instances, setInstances] = useState<PersonalImInstance[]>([]);
  const [loading, setLoading] = useState(true);
  const [listAvailable, setListAvailable] = useState(false);
  const [beginning, setBeginning] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const [activatingId, setActivatingId] = useState<string | null>(null);
  const [disconnectTarget, setDisconnectTarget] = useState<DisconnectTarget | null>(null);
  const [disconnecting, setDisconnecting] = useState(false);
  const [attempt, setAttempt] = useState<Attempt | null>(null);
  const [state, setState] = useState<PersonalImStatus['state'] | null>(null);
  const [error, setError] = useState('');
  const [pollPaused, setPollPaused] = useState(false);
  const mounted = useRef(false);
  const flow = useRef(0);
  const listRead = useRef(0);
  const active = useRef<Attempt | null>(null);
  const pendingStart = useRef(false);
  const pendingCancel = useRef(false);
  const pendingActivation = useRef(false);
  const pendingDisconnect = useRef(false);
  const disconnectTrigger = useRef<HTMLButtonElement | null>(null);

  async function loadInstances() {
    if (disconnectTarget || pendingDisconnect.current || pendingControl.current) return;
    const request = ++listRead.current;
    setLoading(true);
    setError('');
    try {
      const result = await personalImApi.list();
      if (mounted.current && request === listRead.current) {
        setInstances(result.instances);
        setListAvailable(true);
      }
    } catch (failure) {
      if (mounted.current && request === listRead.current) {
        setListAvailable(false);
        setError(personalImErrorText(failure));
      }
    } finally {
      if (mounted.current && request === listRead.current) setLoading(false);
    }
  }

  async function loadExecutionProviders() {
    setExecutionProvidersLoading(true);
    setExecutionProvidersError('');
    try {
      const result = await personalImApi.executionProviders();
      if (!Array.isArray(result.execution_providers)) throw new Error('PERSONAL_IM_EXECUTION_PROVIDERS_INVALID');
      if (mounted.current) setExecutionProviders(result.execution_providers);
    } catch (failure) {
      if (mounted.current) {
        setExecutionProvidersError(personalImErrorText(
          failure,
          '暂时无法检查本机执行 Provider，请检查安装状态后刷新。',
        ));
      }
    } finally {
      if (mounted.current) setExecutionProvidersLoading(false);
    }
  }

  useEffect(() => {
    mounted.current = true;
    void loadInstances();
    void loadExecutionProviders();
    let ignoreProviders = false;
    void personalImApi.providers().then(({ providers: catalog }) => {
      if (!ignoreProviders) setProviders(catalog);
    }).catch(() => {});
    return () => {
      ignoreProviders = true;
      mounted.current = false;
      flow.current += 1;
      listRead.current += 1;
      const abandoned = active.current;
      active.current = null;
      if (abandoned) void personalImApi.cancel(abandoned.kind, abandoned.id).catch(() => {});
    };
  }, []);

  function updateInstance(updated: PersonalImInstance) {
    listRead.current += 1;
    setLoading(false);
    setListAvailable(true);
    setInstances(previous => [
      ...previous.filter(instance => instance.instance_id !== updated.instance_id), updated,
    ]);
  }

  function applyStatus(status: PersonalImStatus, current: Attempt) {
    if (status.instance) updateInstance(status.instance);
    setState(status.state);
    const waiting = current.kind === 'qr'
      ? status.state === 'waiting_for_scan' || status.state === 'scanned'
      : status.state === 'waiting_for_sender';
    if (!waiting) {
      active.current = null;
      setAttempt(null);
    }
    return waiting;
  }

  useEffect(() => {
    if (!attempt || pollPaused || cancelling) return;
    const current = attempt;
    const revision = flow.current;
    let stopped = false;
    let timer: number;
    const isCurrent = () => !stopped && mounted.current && revision === flow.current && active.current === current;

    async function poll() {
      if (!isCurrent()) return;
      try {
        const status = await personalImApi.poll(current.kind, current.id);
        if (isCurrent() && applyStatus(status, current)) timer = window.setTimeout(poll, 1200);
      } catch (failure) {
        if (!isCurrent()) return;
        setError(personalImErrorText(failure));
        setPollPaused(true);
      }
    }

    timer = window.setTimeout(poll, 600);
    return () => {
      stopped = true;
      window.clearTimeout(timer);
    };
  }, [attempt, pollPaused, cancelling]);

  async function begin(kind: 'qr' | 'sender', instanceId?: string) {
    if (pendingStart.current || pendingActivation.current || active.current
      || disconnectTarget || pendingDisconnect.current || loading || !listAvailable) return;
    pendingStart.current = true;
    const revision = ++flow.current;
    setBeginning(true);
    setError('');
    setState(null);
    setPollPaused(false);
    const isCurrent = () => mounted.current && revision === flow.current;
    try {
      let next: Attempt;
      if (kind === 'qr') {
        const result = await personalImApi.beginQr();
        next = { kind, id: result.attempt_id, display: result.display_payload };
      } else if (instanceId) {
        const result = await personalImApi.beginSender(instanceId);
        next = { kind, id: result.attempt_id, display: result.challenge };
      } else {
        return;
      }
      if (!isCurrent()) {
        void personalImApi.cancel(next.kind, next.id).catch(() => {});
        return;
      }
      active.current = next;
      setAttempt(next);
      if (next.kind === 'qr' && !canRenderQr(next.display)) {
        setError('无法显示微信二维码，请取消后重试。');
        setPollPaused(true);
      } else {
        setState(next.kind === 'qr' ? 'waiting_for_scan' : 'waiting_for_sender');
      }
    } catch (failure) {
      if (isCurrent()) setError(personalImErrorText(failure));
    } finally {
      pendingStart.current = false;
      if (isCurrent()) setBeginning(false);
    }
  }

  async function cancel() {
    const current = active.current;
    if (!current || pendingCancel.current) return;
    pendingCancel.current = true;
    const revision = ++flow.current;
    setCancelling(true);
    setError('');
    const isCurrent = () => mounted.current && revision === flow.current && current === active.current;
    try {
      const status = await personalImApi.cancel(current.kind, current.id);
      if (isCurrent()) applyStatus(status, current);
    } catch (failure) {
      if (isCurrent()) {
        setError(personalImErrorText(failure));
        setPollPaused(true);
      }
    } finally {
      pendingCancel.current = false;
      if (mounted.current && revision === flow.current) setCancelling(false);
    }
  }

  async function activate(instance: PersonalImInstance) {
    if (pendingActivation.current || pendingStart.current || active.current
      || disconnectTarget || pendingDisconnect.current || loading || !listAvailable) return;
    if (!instance.sender_verified || instance.active || instance.reconnect_required) return;
    const selectionKey = `${instance.instance_id}:${instance.generation}`;
    const selectedProviderId = providerSelections[selectionKey];
    if (!selectedProviderId || !executionProviders.some(provider =>
      provider.provider_id === selectedProviderId && provider.available,
    )) return;
    pendingActivation.current = true;
    const revision = ++flow.current;
    setActivatingId(instance.instance_id);
    setState(null);
    setError('');
    const isCurrent = () => mounted.current && revision === flow.current;
    try {
      const result = await personalImApi.activate(instance.instance_id, instance.generation, selectedProviderId);
      if (!isCurrent()) return;
      if (result.state !== 'active'
        || result.instance?.instance_id !== instance.instance_id
        || result.instance.active !== true
        || result.instance.sender_verified !== true
        || result.instance.execution_provider_id !== selectedProviderId
        || !result.instance.managed_session_id) {
        throw new Error('PERSONAL_IM_ACTIVATION_INVALID');
      }
      updateInstance(result.instance);
    } catch (failure) {
      if (isCurrent()) {
        setListAvailable(false);
        setError(personalImErrorText(failure, '暂时无法确认启用结果。请刷新账号后重试。'));
      }
    } finally {
      pendingActivation.current = false;
      if (isCurrent()) setActivatingId(null);
    }
  }

  function cancelDisconnect() {
    if (pendingDisconnect.current) return;
    setDisconnectTarget(null);
    disconnectTrigger.current?.focus();
    disconnectTrigger.current = null;
  }

  async function disconnect() {
    const target = disconnectTarget;
    if (!target || pendingDisconnect.current || pendingActivation.current || pendingStart.current
      || active.current || loading || !listAvailable) return;
    if (!instances.some(instance => instance.instance_id === target.instance_id && instance.generation === target.generation)) {
      setDisconnectTarget(null);
      disconnectTrigger.current = null;
      setListAvailable(false);
      setError(personalImErrorText('PERSONAL_IM_DISCONNECT_STALE'));
      return;
    }
    pendingDisconnect.current = true;
    const revision = ++flow.current;
    listRead.current += 1;
    setDisconnecting(true);
    setError('');
    const isCurrent = () => mounted.current && revision === flow.current;
    try {
      const result = await personalImApi.disconnect(target.instance_id, target.generation);
      if (!isCurrent()) return;
      if (result?.state !== 'disconnected' || result.instance_id !== target.instance_id) {
        throw new Error('PERSONAL_IM_DISCONNECT_INVALID');
      }
      setInstances(previous => previous.filter(instance =>
        instance.instance_id !== target.instance_id || instance.generation !== target.generation,
      ));
      setState(null);
      setPollPaused(false);
    } catch (failure) {
      if (isCurrent()) {
        setListAvailable(false);
        setError(failure === 'PERSONAL_IM_DISCONNECT_STALE'
          ? personalImErrorText(failure)
          : '暂时无法确认断开结果。请刷新账号后重试。');
      }
    } finally {
      pendingDisconnect.current = false;
      disconnectTrigger.current = null;
      if (isCurrent()) {
        setDisconnecting(false);
        setDisconnectTarget(null);
      }
    }
  }

  const canShowQr = attempt?.kind === 'qr' && canRenderQr(attempt.display);
  const canContinuePoll = attempt?.kind === 'sender' || canShowQr;
  const pairingBusy = beginning || Boolean(attempt) || activatingId !== null;
  const busy = pairingBusy || disconnectTarget !== null || disconnecting || savingControl;

  async function setControl(instance: PersonalImInstance, control: PersonalImControl) {
    const key = control === 'respond' ? 'respond_permission' : 'interrupt_permission';
    const current = instance[key];
    if (!current || busy || loading || !listAvailable || pendingControl.current) return;
    const enabled = !current.enabled;
    const label = control === 'respond' ? '回答待办提问' : '停止对话轮次';
    const listVersion = listRead.current;
    pendingControl.current = true;
    setSavingControl(true);
    try {
      if (enabled && !await confirm({
        title: `允许微信${label}？`,
        description: '权限仅授予此账号中已验证的本人发送者，可随时撤销。',
        confirmText: '确认允许',
        danger: false,
      })) return;
      if (!mounted.current || listVersion !== listRead.current) return;
      const result = await personalImApi.setControl(
        instance.instance_id, instance.generation, control, current.revision, enabled,
      );
      if (!mounted.current) return;
      if (result.instance_id !== instance.instance_id || result.generation !== instance.generation
        || result.permission.enabled !== enabled || result.permission.revision !== current.revision + 1) {
        throw new Error('权限状态已变更');
      }
      setInstances(previous => previous.map(row =>
        row.instance_id === instance.instance_id && row.generation === instance.generation
          ? { ...row, [key]: result.permission }
          : row,
      ));
    } catch (failure) {
      if (mounted.current) {
        setListAvailable(false);
        setError(personalImErrorText(failure, '暂时无法更新微信权限，请刷新列表后重试。'));
      }
    } finally {
      pendingControl.current = false;
      if (mounted.current) setSavingControl(false);
    }
  }
  const availableExecutionProviders = executionProviders.filter(provider => provider.available);
  const executionProviderLabel = (providerId: string) => executionProviders.find(provider =>
    provider.provider_id === providerId,
  )?.label ?? providerId;

  return (
    <section className="card settings-section" aria-label="个人微信">
      <div className="card-header">
        <div>
          <h3>个人微信</h3>
          <p>配对、验证发送者并管理个人微信的会话授权。</p>
        </div>
        <button type="button" className="btn btn-primary" disabled={busy || loading || !listAvailable || instances.length > 0} onClick={() => void begin('qr')}>
          {beginning ? <BusyIndicator size={15} /> : null}扫码连接
        </button>
      </div>
      <div className="card-body setting-list">
        {error ? <div className="workflow-inline-error" role="alert">{error}</div> : null}
        {loading ? <div role="status"><BusyIndicator size={14} />正在读取微信账号</div> : null}
        {!loading && listAvailable && instances.length === 0 && !attempt ? <p>尚未连接个人微信。</p> : null}
        {instances.map(instance => {
          const confirming = disconnectTarget?.instance_id === instance.instance_id;
          const selectionKey = `${instance.instance_id}:${instance.generation}`;
          const providerInputId = `${id}-provider-${instance.instance_id}-${instance.generation}`;
          const providerHealth = instance.execution_provider_health
            ?? (instance.execution_provider_id ? 'unverifiable' : 'pin_missing');
          const receive = instance.receive_health;
          const receiveLabel = receive?.retry_at != null
            ? '暂时无法检查微信消息，正在自动重试。'
            : receive?.last_success_at != null
              ? '微信收件检查正常。'
              : '等待首次收件检查。';
          return (
            <div key={instance.instance_id}>
              <div className="setting-row">
                <div>
                  <strong>微信账号</strong>
                  <div>{instance.sender_verified ? '发送者已验证' : '等待验证发送者'}</div>
                  {instance.active && instance.execution_provider_id && providerHealth === 'ready' ? (
                    <div className="personal-im-bound-provider" role="status">
                      本会话执行 Provider：{executionProviderLabel(instance.execution_provider_id)}（已固定）
                    </div>
                  ) : null}
                  {instance.active && instance.execution_provider_id && providerHealth !== 'ready' ? (
                    <div className="personal-im-provider-warning" role="alert">
                      本会话执行 Provider：{executionProviderLabel(instance.execution_provider_id)}（已固定）。
                      {executionProviderHealthMessages[providerHealth]} 不会自动切换到其他 Provider。
                    </div>
                  ) : null}
                  {instance.active && !instance.execution_provider_id ? (
                    <div className="personal-im-provider-warning" role="status">
                      此会话没有可验证的执行 Provider 绑定。断开并重新连接后才能安全继续。
                    </div>
                  ) : null}
                  {instance.active && !instance.reconnect_required && listAvailable ? (
                    <div role="status" aria-label="微信收件状态">
                      <div>{receiveLabel}</div>
                      {receive?.last_success_at != null ? <div>最近成功 {receiveTime(receive.last_success_at)}</div> : null}
                      {receive?.last_failure_at != null ? <div>最近失败 {receiveTime(receive.last_failure_at)}</div> : null}
                    </div>
                  ) : null}
                </div>
                <div className="actions-row">
                  {instance.reconnect_required ? (
                    <span role="status"><Pill kind="warn">需要重新连接</Pill></span>
                  ) : instance.sender_verified && instance.active ? (
                    <span role="status"><Pill kind={providerHealth === 'ready' ? 'success' : 'warn'}>
                      {providerHealth === 'ready' ? '已启用' : '执行 Provider 异常'}
                    </Pill></span>
                  ) : instance.sender_verified ? (
                    <button
                      type="button"
                      className="btn"
                      disabled={busy || loading || !listAvailable || executionProvidersLoading || Boolean(executionProvidersError) || availableExecutionProviders.length === 0 || !providerSelections[`${instance.instance_id}:${instance.generation}`]}
                      onClick={() => void activate(instance)}
                    >
                      {activatingId === instance.instance_id ? <BusyIndicator size={15} /> : null}启用微信问答
                    </button>
                  ) : (
                    <button type="button" className="btn" disabled={busy || loading || !listAvailable} onClick={() => void begin('sender', instance.instance_id)}>验证发送者</button>
                  )}
                  <button
                    type="button"
                    className="btn btn-danger-quiet"
                    aria-expanded={confirming}
                    disabled={pairingBusy || disconnecting || loading || !listAvailable || (busy && !confirming)}
                    onClick={event => {
                      if (confirming) {
                        cancelDisconnect();
                      } else {
                        disconnectTrigger.current = event.currentTarget;
                        setDisconnectTarget({ instance_id: instance.instance_id, generation: instance.generation });
                      }
                    }}
                  >断开微信</button>
                </div>
              </div>
              {instance.sender_verified && !instance.active && !instance.reconnect_required && !confirming ? (
                <div className="personal-im-execution-choice">
                  <label htmlFor={providerInputId}>此微信会话的执行 Provider</label>
                  <select
                    id={providerInputId}
                    value={providerSelections[selectionKey] ?? ''}
                    disabled={busy || executionProvidersLoading || Boolean(executionProvidersError)}
                    onChange={event => {
                      const selectedProviderId = event.currentTarget.value;
                      setProviderSelections(current => ({
                        ...current,
                        [selectionKey]: selectedProviderId,
                      }));
                    }}
                  >
                    <option value="">请选择执行 Provider</option>
                    {executionProviders.map(provider => (
                      <option key={provider.provider_id} value={provider.provider_id} disabled={!provider.available}>
                        {provider.label}{provider.available ? '' : '（当前不可用）'}
                      </option>
                    ))}
                  </select>
                  {executionProvidersLoading ? <p role="status">正在检查本机 Provider…</p> : null}
                  {executionProvidersError ? <p role="alert">{executionProvidersError}</p> : null}
                  {!executionProvidersLoading && !executionProvidersError && availableExecutionProviders.length === 0 ? (
                    <p role="alert">本机没有可用的个人聊天 Provider，无法启用微信问答。</p>
                  ) : null}
                  {!executionProvidersLoading && !executionProvidersError && availableExecutionProviders.length > 0 ? (
                    <p>启用后固定到本会话；已有会话不会随选择变化而切换。</p>
                  ) : null}
                </div>
              ) : null}
              {confirming ? (
                <div role="group" aria-label="断开微信确认">
                  <p>断开后，此账号将停止通过微信收发消息。重新使用需要扫码。</p>
                  <div className="actions-row">
                    <button type="button" className="btn" disabled={disconnecting} onClick={cancelDisconnect}>取消</button>
                    <button type="button" className="btn btn-danger" disabled={disconnecting} onClick={() => void disconnect()}>
                      {disconnecting ? <BusyIndicator size={15} /> : null}确认断开
                    </button>
                  </div>
                </div>
              ) : null}
              {instance.active && instance.sender_verified && !instance.reconnect_required && listAvailable && !loading && !confirming ? (
                <>
                  <div role="group" aria-label="个人微信交互权限" className="actions-row">
                    {instance.respond_permission ? (
                      <button type="button" className="btn" disabled={busy} onClick={() => void setControl(instance, 'respond')}>
                        {instance.respond_permission.enabled ? '撤销微信回答权限' : '允许微信回答待办提问'}
                      </button>
                    ) : null}
                    {instance.interrupt_permission ? (
                      <button type="button" className="btn" disabled={busy} onClick={() => void setControl(instance, 'interrupt')}>
                        {instance.interrupt_permission.enabled ? '撤销微信停止权限' : '允许微信停止对话轮次'}
                      </button>
                    ) : null}
                  </div>
                  <PersonalImWorkspaceGrants instance={instance} canRespond={instance.respond_permission?.enabled === true} />
                </>
              ) : null}
              {(instance.active || instance.reconnect_required) && instance.managed_session_id ? (
                  <button className="btn" onClick={() => { void personalImApi.openWork(instance.active ? { instanceId: instance.instance_id, generation: instance.generation } : { sessionId: instance.managed_session_id! }).catch(failure => { if (mounted.current) setError(personalImErrorText(failure, '无法打开微信工作区，请返回主窗口后重试。')); }); }}>在工作中打开会话</button>
              ) : null}
            </div>
          );
        })}
        {state ? <div role="status">{messages[state]}</div> : null}
        {attempt ? (
          <div>
            {canShowQr ? <QRCodeSVG value={attempt.display} title="个人微信连接二维码" size={192} level="M" marginSize={4} /> : null}
            {attempt.kind === 'sender' ? (
              <div>
                <p>用刚才扫码的微信账号，在微信的机器人会话里发送下方口令。</p>
                <code>{attempt.display}</code>
              </div>
            ) : null}
            <div className="actions-row">
              <button type="button" className="btn" disabled={cancelling} onClick={() => void cancel()}>取消验证</button>
              {pollPaused && canContinuePoll ? (
                <button type="button" className="btn" disabled={cancelling} onClick={() => { setError(''); setPollPaused(false); }}>继续检查</button>
              ) : null}
            </div>
          </div>
        ) : null}
        {providers.map(provider => (
          <ChannelSettingsFields key={provider.provider_id} provider={provider} disabled />
        ))}
        {(error || executionProvidersError || instances.length > 0) && !attempt ? (
          <div><button type="button" className="btn" disabled={busy || loading} onClick={() => { void loadInstances(); void loadExecutionProviders(); }}>刷新账号</button></div>
        ) : null}
      </div>
    </section>
  );
}
