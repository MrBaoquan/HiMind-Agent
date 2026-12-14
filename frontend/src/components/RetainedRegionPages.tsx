import { cloneElement, isValidElement, useRef, type ReactElement, type ReactNode } from 'react';
import type { PageKey } from '../types';

type RetainedPage = 'workflows' | 'schedules';

/** Keep active editing workspaces mounted while the user visits another main page. */
export function RetainedRegionPages({ currentPage, children }: { currentPage: PageKey; children: ReactNode }) {
  const cached = useRef<Partial<Record<RetainedPage, ReactElement<{ active?: boolean }>>>>({});
  const retained = currentPage === 'workflows' || currentPage === 'schedules';
  if (retained && isValidElement<{ active?: boolean }>(children)) cached.current[currentPage] = children;
  return <>
    {Object.entries(cached.current).map(([key, element]) => {
      const active = currentPage === key;
      return <div key={key} className="retained-region-host" hidden={!active}>{cloneElement(element!, { active })}</div>;
    })}
    {!retained && !['builtin-ai','plugin-apps'].includes(currentPage) ? children : null}
  </>;
}
