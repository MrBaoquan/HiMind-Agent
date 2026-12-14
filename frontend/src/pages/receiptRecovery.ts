// A completed check stops the watcher. Hidden windows spend no retry budget.
export function watchReceipts(delays: readonly number[], check: (attempt: number) => Promise<boolean | void>,
  page = document, host = window) {
  let timer: number | undefined;
  let attempt = 0;
  let running = false;
  let stopped = false;
  function schedule() {
    if (!stopped && !page.hidden && attempt < delays.length) timer = host.setTimeout(run, delays[attempt]);
  }
  async function run() {
    if (stopped || running || page.hidden) return;
    running = true;
    try {
      if (await check(++attempt)) stop();
    } finally {
      running = false;
      schedule();
    }
  }
  function wake() {
    host.clearTimeout(timer);
    if (running || page.hidden) return;
    if (attempt >= delays.length) attempt = 0;
    void run();
  }
  function stop() {
    stopped = true;
    host.clearTimeout(timer);
    page.removeEventListener('visibilitychange', wake);
    host.removeEventListener('online', wake);
  }
  page.addEventListener('visibilitychange', wake);
  host.addEventListener('online', wake);
  schedule();
  return stop;
}
// Never advance past a foreign page or spin through eight identical pages per poll.
export function validCatchupPage(session: string, previous: string | undefined, page: {
  cursor: string; has_more: boolean; events: readonly { session_id: string }[];
}) {
  const prefix = session + ':';
  const sequence = (cursor: string) => cursor.startsWith(prefix) && /^\d+$/.test(cursor.slice(prefix.length))
    ? Number(cursor.slice(prefix.length)) : NaN;
  const before = previous === undefined ? 0 : sequence(previous);
  const after = sequence(page.cursor);
  return Number.isSafeInteger(after) && (page.has_more ? after > before : after >= before)
    && page.events.every(row => row.session_id === session);
}
