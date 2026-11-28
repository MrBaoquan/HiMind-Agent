import { ExtensionSearch, useExtensionSearch, matchesExtensionSearch } from './ExtensionSearch';
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Box, Download, RefreshCw, Upload } from 'lucide-react';
import { EmptyState } from './Common';
import { useConfirm } from './ConfirmDialog';
import { assetPacks, packReference, type AssetPack, type AssetCatalogEntry, type AssetPackList } from '../services/assetPacks';
import { formatError } from '../types';
import './asset-packs.css';

type Props = { mode: 'market' | 'installed' | 'development'; workspaceRoot?: string; onCount?: (count: number) => void };
const normalize = (path: string) => path.replace(/^\\\\\?\\/, '').replace(/\\/g, '/').replace(/\/$/, '').toLowerCase();
const authoringRoot = (pack: AssetPack) => pack.path.replace(/[\\/](asset-packs|style-packs)[\\/].*$/i, '');
const toolName = (id: string) => ({ 'com.himind.video-cover': '视频封面', 'com.himind.media-workbench': '自媒体创作台' }[id] || id);

function PackPreview({ pack }: { pack: AssetPack }) {
  const [src, setSrc] = useState('');
  const [error, setError] = useState('');
  useEffect(() => {
    let disposed = false;
    setSrc(''); setError('');
    const resource = pack.resources.find(item => item.role === 'preview' || item.id === 'preview');
    if (!resource) { setError('暂无预览'); return; }
    void assetPacks.request<{ base64: string }>('read', { ...packReference(pack), resource_id: resource.id }).then(result => {
      if (!disposed) setSrc(`data:${resource.mime?.startsWith('image/') ? resource.mime : 'image/png'};base64,${result.base64}`);
    }).catch(reason => { if (!disposed) setError(formatError(reason, '预览读取失败')); });
    return () => { disposed = true; };
  }, [pack]);
  return <div className="asset-pack-preview">{src ? <img src={src} alt={`${pack.name}预览`} /> : <span role="status">{error || '正在读取预览'}</span>}</div>;
}

export function AssetPackPanel({ mode, workspaceRoot, onCount }: Props) {
  const confirm = useConfirm();
  const [packs, setPacks] = useState<AssetPack[]>([]);
  const [catalog, setCatalog] = useState<AssetCatalogEntry[]>([]);
  const [warnings, setWarnings] = useState<string[]>([]);
  const { query, setQuery, shared } = useExtensionSearch();
  const [selected, setSelected] = useState('');
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState('');
  const [error, setError] = useState('');
  const [result, setResult] = useState('');
  const generation = useRef(0);
  const countCallback = useRef(onCount); countCallback.current = onCount;
  const refresh = useCallback(async () => {
    const current = ++generation.current;
    setLoading(true); setError('');
    try {
      const [list, market] = await Promise.all([
        assetPacks.request<AssetPackList>('list', { ...(workspaceRoot ? { workspace_root: workspaceRoot } : {}), ...(mode === 'development' ? { source: 'workspace' } : {}), ...(mode === 'installed' ? { installed_only: true } : {}) }),
        mode === 'market' ? assetPacks.request<{ assets: AssetCatalogEntry[]; warnings: { message: string }[] }>('catalog.list') : Promise.resolve({ assets: [], warnings: [] }),
      ]);
      if (current !== generation.current) return;
      const items = mode === 'development' ? list.items.filter(pack => pack.source === 'workspace' && normalize(pack.path).startsWith(`${normalize(workspaceRoot || '')}/`)) : list.items;
      setPacks(items); setCatalog(market.assets);
      setWarnings([...list.warnings, ...market.warnings].map(item => item.message));
      countCallback.current?.(new Set([...items, ...market.assets].map(pack => `${pack.id}@${pack.version}`)).size);
    } catch (reason) { if (current === generation.current) setError(formatError(reason, '素材包读取失败')); }
    finally { if (current === generation.current) setLoading(false); }
  }, [mode, workspaceRoot]);
  useEffect(() => { void refresh(); return () => { generation.current++; }; }, [refresh]);
  const visible = useMemo(() => packs.filter(pack => matchesExtensionSearch(query, pack.name, pack.id, pack.tags?.join(' '), pack.description)), [packs, query]);
  const pack = visible.find(item => `${item.id}@${item.version}` === selected) || visible[0];
  const remote = catalog.filter(item => !packs.some(local => local.id === item.id && local.version === item.version) && matchesExtensionSearch(query, item.name, item.id));
  const act = async (label: string, action: () => Promise<string>) => {
    if (busy) return;
    setBusy(label); setError(''); setResult('');
    try { const message = await action(); setResult(message); await refresh(); }
    catch (reason) { setError(formatError(reason, `${label}失败`)); }
    finally { setBusy(''); }
  };
  const packagePack = async (item: AssetPack) => assetPacks.request<{ package_path: string }>('package', {
    ...packReference(item), workspace_root: workspaceRoot || authoringRoot(item), output: `dist/asset-packages/${item.id}-${item.version}-${Date.now()}.hmpack`,
  });
  return <section className={`asset-pack-panel asset-pack-${mode}`} aria-label="素材包">
    <div className="asset-pack-toolbar">
      {!shared ? <ExtensionSearch query={query} onQueryChange={setQuery} label="搜索素材包" /> : null}
      <button type="button" className="btn" disabled={Boolean(busy) || loading} onClick={() => void refresh()}><RefreshCw size={14} />刷新</button>
      {mode !== 'development' ? <button type="button" className="btn" disabled={Boolean(busy)} onClick={() => void act('导入素材包', async () => {
        const path = await assetPacks.pickPackage(); if (!path) return '';
        await assetPacks.request('install', { package_path: path }); return '素材包已导入';
      })}><Upload size={14} />导入素材包</button> : null}
    </div>
    {error ? <div className="blocker" role="alert"><span>{error}</span><button type="button" className="btn" disabled={Boolean(busy)} onClick={() => void refresh()}>重试</button></div> : null}
    {result ? <p className="asset-pack-result" role="status">{result}</p> : null}
    {warnings.length ? <details className="asset-pack-warnings"><summary>{warnings.length} 项来源需要检查</summary>{warnings.map((warning, i) => <p key={i}>{warning}</p>)}</details> : null}
    {loading ? <p role="status">正在读取素材包</p> : <div className="asset-pack-layout">
      <div className="asset-pack-list" aria-label="素材包列表">
        {visible.map(item => <button type="button" key={`${item.id}@${item.version}`} className={`asset-pack-item${item === pack ? ' selected' : ''}`} aria-pressed={item === pack} onClick={() => setSelected(`${item.id}@${item.version}`)}>
          <Box size={18} /><span><strong>{item.name}</strong><small>v{item.version} · {item.installed ? '已安装' : '工作区素材'}</small></span>{item.conflicted || item.integrity === 'invalid' ? <em>需检查</em> : null}
        </button>)}
        {remote.map(item => <article className="asset-pack-catalog-item" key={`${item.catalog_path}:${item.id}@${item.version}`}><strong>{item.name || item.id}</strong><small>v{item.version} · {item.status === 'published' ? '已发布' : '待发布'} · {item.source_name}</small>
          {item.installed_version ? <small>已安装 v{item.installed_version}{item.update_available ? ' · 有新版本' : ''}</small> : null}
          <button type="button" className="btn" disabled={Boolean(busy) || !item.available} onClick={() => void act('安装素材包', async () => { await assetPacks.request('catalog.install', { pack_id: item.id, version: item.version, package_sha256: item.sha256 }); return '素材包已安装'; })}>{item.available ? '安装此版本' : '尚未开放下载'}</button>
        </article>)}
        {!visible.length && !remote.length ? <EmptyState icon={Box} title={query ? '没有匹配的素材包' : mode === 'installed' ? '还没有安装素材包' : '这里还没有素材包'} text={query ? '换个关键词再试。' : mode === 'development' ? '将素材包放入当前工作区的 asset-packs 目录后刷新。' : '导入 .hmpack 文件后，即可在支持的工具中使用。'} /> : null}
      </div>
      {pack ? <div className="asset-pack-detail" key={`${pack.id}@${pack.version}`}>
        <header><h3>{pack.name}</h3><p>{pack.description}</p></header>
        <PackPreview pack={pack} />
        <dl><dt>版本</dt><dd>{pack.version} · {pack.installed ? '已安装' : '工作区'}</dd><dt>适用工具</dt><dd>{pack.consumers?.length ? pack.consumers.map(toolName).join('、') : '按资源类型由工具选用'}</dd><dt>许可证</dt><dd>{pack.license}</dd><dt>资源</dt><dd>{pack.resources.map(resource => resource.runtime || resource.role || resource.type).filter((value, i, all) => all.indexOf(value) === i).join('、')}</dd><dt>来源</dt><dd>{pack.path}</dd><dt>内容摘要</dt><dd className="asset-pack-digest">{pack.content_sha256}</dd></dl>
        {pack.conflicted ? <p className="blocker">同一版本存在不同内容，请核对来源后再使用。</p> : null}
        {pack.integrity_error ? <p className="blocker">完整性校验失败：{pack.integrity_error}</p> : null}
        <div className="asset-pack-actions">
          {mode === 'development' ? <>
            <button type="button" className="btn" disabled={Boolean(busy)} onClick={() => void act('校验素材包', async () => { await assetPacks.request('validate', { ...packReference(pack), workspace_root: workspaceRoot }); return '清单、预览和资源校验通过'; })}>校验</button>
            <button type="button" className="btn" disabled={Boolean(busy)} onClick={() => void act('验证候选', async () => { const candidate = await packagePack(pack); await assetPacks.request('candidate.test', { ...packReference(pack), package_path: candidate.package_path }); return '候选制品校验通过，可交由适用工具验证效果'; })}>验证候选</button>
            <button type="button" className="btn btn-primary" disabled={Boolean(busy)} onClick={() => void act('打包素材包', async () => `制品已生成：${(await packagePack(pack)).package_path}`)}>打包</button>
          </> : !pack.installed ? <button type="button" className="btn btn-primary" disabled={Boolean(busy) || pack.conflicted || pack.integrity === 'invalid'} onClick={() => void act('安装素材包', async () => { const built = await packagePack(pack); await assetPacks.request('install', { package_path: built.package_path }); return '素材包已安装'; })}><Download size={14} />安装此版本</button> : <button type="button" className="btn btn-danger" disabled={Boolean(busy)} onClick={() => void act('卸载素材包', async () => {
            if (!await confirm({ title: `卸载 ${pack.name} v${pack.version}？`, description: '项目将无法解析此版本素材，已生成文件会保留。', confirmText: '卸载此版本' })) return '';
            await assetPacks.request('uninstall', packReference(pack)); return '此版本已卸载';
          })}>卸载此版本</button>}
        </div>
        {busy ? <p role="status">{busy}中…</p> : null}
      </div> : null}
    </div>}
  </section>;
}
