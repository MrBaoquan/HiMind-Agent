import { invoke } from './agentApi';

export type AssetResource = { id: string; type: string; path: string; role?: string; runtime?: string; mime?: string };
export type AssetPack = {
  id: string; name: string; version: string; description?: string; license: string;
  resources: AssetResource[]; consumers?: string[]; tags?: string[];
  path: string; source: string; installed: boolean; content_sha256: string;
  conflicted?: boolean; integrity?: string; integrity_error?: string;
};
export type AssetCatalogEntry = {
  id: string; name?: string; version: string; license?: string; status?: string;
  available: boolean; installed: boolean; installed_version?: string; update_available?: boolean;
  source_name?: string; catalog_path: string; sha256?: string;
};
export type AssetPackList = { items: AssetPack[]; total: number; warnings: { path: string; message: string }[] };
export const assetPacks = {
  request: <T,>(operation: string, input: Record<string, unknown> = {}) => invoke<T>('asset_pack_request', { operation, input }),
  pickPackage: () => invoke<string | null>('pick_asset_pack_package'),
};

export function packReference(pack: AssetPack) {
  return { pack_id: pack.id, version: pack.version, content_sha256: pack.content_sha256 };
}
