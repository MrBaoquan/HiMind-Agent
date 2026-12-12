import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { agentApi } from '../services/agentApi';
import { assetPacks, type AssetPackList } from '../services/assetPacks';
import { assetMetadata, projectCapabilities, ruleMetadata, type AssetMetadata, type CapabilityInputs, type CapabilityType, type RuleMetadata } from './model';

export function useCapabilityCatalog({ enabled, input, ownerIssues, ownerLoading, refreshOwners }: { enabled: boolean; input: Omit<CapabilityInputs, 'rules' | 'assets'>; ownerIssues: Partial<Record<CapabilityType, string>>; ownerLoading: boolean; refreshOwners: () => Promise<unknown> }) {
  const [rules, setRules] = useState<RuleMetadata[] | null>(null), [assets, setAssets] = useState<AssetMetadata[] | null>(null);
  const [ruleError, setRuleError] = useState(''), [assetError, setAssetError] = useState(''), [assetWarnings, setAssetWarnings] = useState(0), [loading, setLoading] = useState(false);
  const pending = useRef<Promise<void> | null>(null);
  const refreshRef = useRef(refreshOwners); refreshRef.current = refreshOwners;
  const readExtras = useCallback(() => {
    if (pending.current) return pending.current;
    setLoading(true);
    const request = Promise.allSettled([agentApi.instructionPackDrafts(), assetPacks.request<AssetPackList>('list', { installed_only: true })]).then(([ruleResult, assetResult]) => {
      try { if (ruleResult.status !== 'fulfilled' || !Array.isArray(ruleResult.value)) throw new Error(); setRules(ruleResult.value.map(ruleMetadata)); setRuleError(''); }
      catch { setRuleError('项目规则读取失败，保留上次元数据。'); }
      try { if (assetResult.status !== 'fulfilled' || !Array.isArray(assetResult.value.items)) throw new Error(); setAssets(assetResult.value.items.map(assetMetadata)); setAssetWarnings(assetResult.value.warnings?.length || 0); setAssetError(''); }
      catch { setAssetError('素材目录读取失败，保留上次元数据。'); }
    }).finally(() => { pending.current = null; setLoading(false); });
    pending.current = request; return request;
  }, []);
  useEffect(() => { if (enabled) void readExtras(); }, [enabled, readExtras]);
  const issues = [...Object.values(ownerIssues), ruleError, assetError, assetWarnings ? `${assetWarnings} 份素材记录需到来源管理核对。` : ''].filter((value): value is string => Boolean(value));
  const stale = new Set<CapabilityType>([...Object.keys(ownerIssues).filter(key => ownerIssues[key as CapabilityType]) as CapabilityType[], ...(ruleError ? ['instruction' as const] : []), ...(assetError ? ['asset_pack' as const] : [])]);
  const staleKey = [...stale].sort().join('|');
  const items = useMemo(() => projectCapabilities({ ...input, rules: rules || [], assets: assets || [] }, stale), [input, rules, assets, staleKey]);
  return { items, issues, ruleCount: rules?.length, assetCount: assets?.filter(item => item.installed).length, loading: loading || ownerLoading || Boolean(enabled && (!rules && !ruleError || !assets && !assetError)), refresh: () => Promise.all([readExtras(), refreshRef.current()]) };
}
