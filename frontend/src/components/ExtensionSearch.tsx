import { createContext, useContext, useMemo, useRef, useState, type ReactNode } from 'react';
import { Search, X } from 'lucide-react';
import { capabilityKindLabels } from '../data/extensionKinds';
import './extension-search.css';

type SearchState = { query: string; setQuery: (query: string) => void };
const ExtensionSearchContext = createContext<SearchState | null>(null);

export function extensionSearchLabel(kind: string) {
  const labels: Record<string, string> = { ...capabilityKindLabels, all: '扩展' };
  const label = labels[kind] || '扩展';
  return `搜索${kind === 'mcp' ? ' ' : ''}${label}`;
}

/** A page owns its keyword so switching capability tabs keeps the same search. */
export function ExtensionSearchProvider({ query, onQueryChange, children }: {
  query: string;
  onQueryChange: (query: string) => void;
  children: ReactNode;
}) {
  const value = useMemo(() => ({ query, setQuery: onQueryChange }), [query, onQueryChange]);
  return <ExtensionSearchContext.Provider value={value}>{children}</ExtensionSearchContext.Provider>;
}

/** Standalone views retain local search; embedded capability tabs use the page scope. */
export function useExtensionSearch() {
  const shared = useContext(ExtensionSearchContext);
  const [query, setQuery] = useState('');
  return { ...(shared || { query, setQuery }), shared: shared !== null };
}

export function matchesExtensionSearch(query: string, ...values: Array<string | undefined | null>) {
  return values.filter(Boolean).join(' ').toLocaleLowerCase().includes(query.trim().toLocaleLowerCase());
}

export function ExtensionSearch({ query, onQueryChange, label, placeholder = '搜索名称、ID 或用途', initialFocus }: {
  query: string;
  onQueryChange: (query: string) => void;
  label: string;
  placeholder?: string;
  initialFocus?: boolean;
}) {
  const inputRef = useRef<HTMLInputElement>(null);
  const clear = () => { onQueryChange(''); inputRef.current?.focus(); };
  return <div className="extension-search-control" role="search" aria-label={label}>
    <Search size={15} aria-hidden="true" />
    <input ref={inputRef} type="search" aria-label={label} placeholder={placeholder} value={query} data-initial-focus={initialFocus || undefined}
      onChange={event => onQueryChange(event.target.value)}
      onKeyDown={event => { if (event.key === 'Escape' && !event.nativeEvent.isComposing && query) { event.preventDefault(); event.stopPropagation(); clear(); } }} />
    <button type="button" className="extension-search-clear" aria-label="清空搜索" title="清空搜索" disabled={!query} onClick={clear}><X size={14} aria-hidden="true" /></button>
  </div>;
}
