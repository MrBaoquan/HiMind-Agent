import { cloneElement, isValidElement, useRef, type ReactElement, type ReactNode } from 'react';
import type { PageKey } from '../types';

/** Keep only the two editing workspaces visited in this window; hidden pages pause their polling. */
export function RetainedRegionPages({ currentPage, children }: { currentPage: PageKey; children: ReactNode }) {
  const cached = useRef<Partial<Record<'workflows' | 'schedules', ReactElement<{ active?: boolean }>>>>({});
  const retained = currentPage === 'workflows' || currentPage === 'schedules';
  if (retained && isValidElement<{ active?: boolean }>(children)) cached.current[currentPage] = children;
  return <>
    {Object.entries(cached.current).map(([key,element]) => <div key={key} className="retained-region-host" hidden={currentPage !== key}>{cloneElement(element!,{active:currentPage === key})}</div>)}
    {!retained && !['builtin-ai','plugin-apps'].includes(currentPage) ? children : null}
  </>;
}
