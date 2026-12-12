/** Local display state only. It never contains run inputs, answers or credentials. */
export type WorkflowViewContext = {
  view: 'library' | 'runs'; runId: string; workflowId: string; detailRequested: boolean;
  runWorkflowFilter: string; runStatusFilter: string; libraryQuery: string;
  libraryStatus: 'all' | 'enabled' | 'disabled'; scrollTop: number;
  paneScroll?: Partial<Record<'details' | 'body' | 'list', number>>;
};
export function workflowLibraryContext(): WorkflowViewContext {
  return { view: 'library', runId: '', workflowId: '', detailRequested: false, runWorkflowFilter: 'all', runStatusFilter: 'all', libraryQuery: '', libraryStatus: 'all', scrollTop: 0 };
}
const paneSelectors = { details: '.workflow-detail-panel', body: '.workflow-detail-body', list: '.workflow-run-list' } as const;
export function captureWorkflowViewContext(context: WorkflowViewContext): WorkflowViewContext {
  const root = [...document.querySelectorAll<HTMLElement>('.workflow-page')].find(element => element.getClientRects().length);
  if (!root) return { ...context };
  return { ...context, scrollTop: root.closest<HTMLElement>('.main-content')?.scrollTop || 0,
    paneScroll: Object.fromEntries(Object.entries(paneSelectors).map(([key, selector]) => [key, root.querySelector<HTMLElement>(selector)?.scrollTop || 0])) };
}
export function restoreWorkflowViewScroll(context: WorkflowViewContext) {
  const root = [...document.querySelectorAll<HTMLElement>('.workflow-page')].find(element => element.getClientRects().length);
  if (!root) return;
  const main = root.closest<HTMLElement>('.main-content');
  if (main) main.scrollTop = context.scrollTop;
  for (const [key, selector] of Object.entries(paneSelectors)) {
    const pane = root.querySelector<HTMLElement>(selector);
    if (pane) pane.scrollTop = context.paneScroll?.[key as keyof typeof paneSelectors] || 0;
  }
}
