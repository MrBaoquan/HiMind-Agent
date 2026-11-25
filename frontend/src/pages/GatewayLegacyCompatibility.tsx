import { useEffect, useRef, useState } from 'react';
import { useConfirm } from '../components/ConfirmDialog';
import { BusyIndicator } from '../components/BusyIndicator';
import { agentApi, type GatewayLegacyCompatibilityStatus } from '../services/agentApi';

export function GatewayLegacyCompatibility({ status, disabled, onRefresh }: {
  status?: GatewayLegacyCompatibilityStatus;
  disabled: boolean;
  onRefresh: () => void;
}) {
  const confirm = useConfirm();
  const [current, setCurrent] = useState(status);
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const pending = useRef(false);
  useEffect(() => { setCurrent(status); }, [status]);
  const known = current?.available === true && Boolean(current.policy_revision) && Boolean(current.bindings_revision) && Array.isArray(current.clients);

  async function refresh() {
    if (pending.current || disabled) return;
    pending.current = true; setBusy('refresh'); setError(''); setNotice('');
    try { setCurrent((await agentApi.inferenceGatewayStatus()).legacy_compatibility); onRefresh(); }
    catch { setCurrent(undefined); setError('安全设置读取失败，请重试。'); }
    finally { pending.current = false; setBusy(null); }
  }

  async function change(target: string, enabled: boolean, displayName: string, routeScope: string | null) {
    if (pending.current || disabled || !known || !current?.policy_revision || !current.bindings_revision) return;
    // Capture both revisions before confirmation. A refreshed view must not
    // silently authorize a route different from the one the user confirmed.
    const input = { target, enabled, expected_policy_revision: current.policy_revision, expected_bindings_revision: current.bindings_revision, expected_route_scope: enabled ? routeScope : null };
    pending.current = true; setBusy(target); setError(''); setNotice('');
    try {
      if (enabled && !await confirm({ title: `为 ${displayName} 启用免令牌兼容？`,
        description: '本机进程仅凭模型名即可调用，网关无法确认进程身份。', confirmText: '启用免令牌兼容' })) return;
      const updated = await agentApi.setGatewayLegacyCompatibility(input);
      setCurrent(updated.legacy_compatibility); setNotice('安全设置已更新，请以当前状态为准。'); onRefresh();
    } catch (failure) {
      setError(typeof failure === 'string' ? failure : failure instanceof Error ? failure.message : '安全设置更新失败，请刷新后重试。');
      try { setCurrent((await agentApi.inferenceGatewayStatus()).legacy_compatibility); }
      catch { setCurrent(undefined); }
    } finally { pending.current = false; setBusy(null); }
  }

  return <section className="ai-gateway-compatibility" aria-label="旧客户端免令牌兼容">
    <div className="ai-gateway-compatibility-heading"><strong>旧客户端免令牌兼容</strong><button type="button" className="btn ai-service-tool-btn" disabled={disabled || busy !== null} onClick={() => void refresh()}>刷新状态</button></div>
    <p className="muted">默认关闭。仅限无浏览器标记的本机请求；模型目录须令牌。</p>
    <p className="muted">令牌或路由变更后须重新授权。</p>
    {error ? <p className="warning-text" role="alert">{error}</p> : null}
    {notice ? <p role="status">{notice}</p> : null}
    {!known ? <p className="warning-text" role="status">兼容状态未知，已暂停更改。{current?.error || '请刷新安全设置。'}</p>
      : current!.clients!.length === 0 ? <p className="muted">没有可设置兼容的网关绑定。</p>
      : <ul className="ai-gateway-compatibility-list">{current!.clients!.map((client) => <li key={client.target}>
        <div><strong>{client.display_name}</strong><span className={client.enabled ? 'warning-text' : 'muted'}>{client.enabled ? '已启用免令牌兼容' : client.granted ? '授权已失效' : '关闭'}</span><small>{client.models.length ? client.models.join('、') : '暂无可用网关路由'}</small></div>
        <button type="button" className="btn ai-service-tool-btn" disabled={disabled || busy !== null || (!client.granted && (!client.can_enable || !client.route_scope))} aria-busy={busy === client.target} aria-label={`${client.display_name}：${client.granted ? '关闭' : '启用'}免令牌兼容`} onClick={() => void change(client.target, !client.granted, client.display_name, client.route_scope)}>{busy === client.target ? <BusyIndicator size={11} /> : null}{client.granted ? '关闭兼容' : '启用兼容'}</button>
      </li>)}</ul>}
  </section>;
}
