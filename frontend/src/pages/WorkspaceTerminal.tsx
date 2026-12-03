import { FitAddon } from '@xterm/addon-fit';
import { Terminal } from '@xterm/xterm';
import '@xterm/xterm/css/xterm.css';
import { Play, Square } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import { managedSessions } from '../services/managedSessions';

export default function WorkspaceTerminal({ workspace, terminalId, onStart, onStop }: {
  workspace: string;
  terminalId?: string;
  onStart: (id: string) => void;
  onStop: () => void;
}) {
  const box = useRef<HTMLDivElement>(null);
  const [starting, setStarting] = useState(false);
  const [issue, setIssue] = useState('');
  const [exitCode, setExitCode] = useState<number>();
  const mounted = useRef(false);
  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);

  useEffect(() => {
    if (!terminalId || !box.current) return;
    const node = box.current;
    const terminal = new Terminal({
      fontFamily: 'Consolas, "Courier New", monospace', fontSize: 12, scrollback: 2000,
      cursorBlink: true, theme: { background: '#24232b', foreground: '#f1eef6', cursor: '#e0d5ff' },
    });
    const fit = new FitAddon();
    terminal.loadAddon(fit);
    terminal.open(node);
    terminal.textarea?.setAttribute('aria-label', '本地终端输入');
    let current = true;
    let stopped = false;
    let cursor = 0;
    let timer: number | undefined;
    let sizeKey = '';
    const resize = () => {
      if (stopped || !node.clientWidth || !node.clientHeight) return;
      fit.fit();
      const rows = Math.min(250, Math.max(1, terminal.rows));
      const cols = Math.min(400, Math.max(2, terminal.cols));
      const key = rows + 'x' + cols;
      if (key === sizeKey) return;
      sizeKey = key;
      void managedSessions.terminalResize(terminalId, rows, cols).catch(() => { sizeKey = ''; });
    };
    const observer = new ResizeObserver(resize);
    observer.observe(node);
    let writes = Promise.resolve();
    const subscription = terminal.onData(data => {
      writes = writes.then(async () => {
        if (!current || stopped) return;
        for (const chunk of data.match(/[\s\S]{1,4096}/gu) ?? []) {
          await managedSessions.terminalWrite(terminalId, chunk);
        }
      }).catch(() => { if (current) setIssue('终端暂时无法接收输入。'); });
    });
    const poll = async () => {
      try {
        const page = await managedSessions.terminalPoll(terminalId, cursor);
        if (!current) return;
        cursor = page.cursor;
        if (page.reset) {
          terminal.reset();
          terminal.writeln('较早的终端输出已省略。');
        }
        if (page.data) {
          const bytes = Uint8Array.from(atob(page.data), char => char.charCodeAt(0));
          await new Promise<void>(resolve => terminal.write(bytes, resolve));
        }
        if (!current) return;
        if (page.exit_code !== null) {
          stopped = true;
          terminal.options.disableStdin = true;
          setExitCode(page.exit_code);
        } else timer = window.setTimeout(poll, 150);
      } catch {
        if (current) {
          setIssue('终端连接已关闭。');
          stopped = true;
          terminal.options.disableStdin = true;
          setExitCode(-1);
        }
      }
    };
    resize();
    terminal.focus();
    void poll();
    return () => {
      current = false;
      clearTimeout(timer);
      observer.disconnect();
      subscription.dispose();
      terminal.dispose();
    };
  }, [terminalId]);

  async function start() {
    if (starting) return;
    setIssue('');
    setStarting(true);
    setExitCode(undefined);
    const id = crypto.randomUUID().replace(/-/g, '');
    try {
      if (terminalId) await managedSessions.terminalClose(terminalId);
      await managedSessions.terminalOpen(id, workspace, 24, 80);
      if (mounted.current) onStart(id);
      else await managedSessions.terminalClose(id);
    } catch {
      if (mounted.current) setIssue('无法启动终端，请检查工作区后重试。');
    } finally {
      if (mounted.current) setStarting(false);
    }
  }
  async function stop() {
    if (!terminalId) return;
    try {
      await managedSessions.terminalClose(terminalId);
      if (mounted.current) onStop();
    } catch {
      if (mounted.current) setIssue('无法关闭终端，请重试。');
    }
  }
  const running = terminalId && exitCode === undefined;
  return <div className="conversation-workspace-terminal-pane">
    <div className="conversation-result-toolbar conversation-workspace-resource-toolbar">
      <strong title={workspace}>{workspace}</strong>
      {running ? <button type="button" className="btn btn-icon" aria-label="停止终端" title="停止终端" onClick={() => void stop()}>
        <Square size={13} aria-hidden="true" />
      </button> : <button type="button" className="btn btn-icon" aria-label="启动本地终端" title="启动本地终端" disabled={starting} onClick={() => void start()}>
        <Play size={14} aria-hidden="true" />
      </button>}
    </div>
    {!terminalId ? <div className="conversation-workspace-empty">
      <button type="button" className="btn" onClick={() => void start()} disabled={starting}>
        <Play size={13} aria-hidden="true" />{starting ? '正在启动终端…' : '启动终端'}
      </button>
    </div> : <div className="conversation-workspace-terminal" ref={box} />}
    {exitCode !== undefined && exitCode >= 0 ? <p className="conversation-workspace-notice" role="status">终端已退出（{exitCode}）</p> : null}
    {issue ? <p className="conversation-workspace-notice" role="status">{issue}</p> : null}
  </div>;
}
