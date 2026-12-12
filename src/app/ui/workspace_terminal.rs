//! A user-operated, main-window-only terminal. Each shell owns a Windows Job.
use crate::runtime::{owned_tree::OwnedTree, process::canonical_workspace};
use base64::Engine;
use portable_pty::{native_pty_system, CommandBuilder, PtySize};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc, Mutex, OnceLock,
};
use std::time::Duration;

const UNAVAILABLE: &str = "SESSION_TERMINAL_UNAVAILABLE";
const INVALID: &str = "SESSION_TERMINAL_INVALID";
const BUSY: &str = "SESSION_TERMINAL_BUSY";
const RETAIN_BYTES: usize = 256 * 1024;

type Result<T> = std::result::Result<T, &'static str>;

#[derive(Default)]
struct Output {
    first: u64,
    bytes: VecDeque<u8>,
    exit_code: Option<u32>,
}

impl Output {
    fn append(&mut self, bytes: &[u8]) {
        self.bytes.extend(bytes);
        let remove = self.bytes.len().saturating_sub(RETAIN_BYTES);
        self.bytes.drain(..remove);
        self.first += remove as u64;
    }

    fn page(&self, cursor: u64) -> Result<Value> {
        let head = self.first + self.bytes.len() as u64;
        if cursor > head {
            return Err(INVALID);
        }
        let start = cursor.max(self.first);
        let bytes = self
            .bytes
            .iter()
            .skip((start - self.first) as usize)
            .take(32 * 1024)
            .copied()
            .collect::<Vec<_>>();
        let end = start + bytes.len() as u64;
        Ok(json!({
            "cursor": end, "reset": cursor < self.first,
            "data": base64::engine::general_purpose::STANDARD.encode(bytes),
            "exit_code": if end == head { self.exit_code } else { None },
        }))
    }
}

enum Operation {
    Input(String),
    Resize(PtySize),
}

struct Terminal {
    workspace: PathBuf,
    operations: mpsc::SyncSender<Operation>,
    output: Arc<Mutex<Output>>,
    stop: Arc<AtomicBool>,
}

impl Drop for Terminal {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

fn terminals() -> &'static Mutex<HashMap<String, Terminal>> {
    static TERMINALS: OnceLock<Mutex<HashMap<String, Terminal>>> = OnceLock::new();
    TERMINALS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(super) fn workspace_in_use(workspace: &str) -> bool {
    let Ok(workspace) = canonical_workspace(workspace) else {
        return true;
    };
    let Ok(active) = terminals().lock() else {
        return true;
    };
    active.values().any(|terminal| {
        terminal.workspace == workspace
            && !terminal
                .output
                .lock()
                .is_ok_and(|output| output.exit_code.is_some())
    })
}

pub(super) fn stop_all() {
    if let Ok(mut terminals) = terminals().lock() {
        terminals.clear();
    }
}

fn size(rows: u16, cols: u16) -> Result<PtySize> {
    if !(1..=250).contains(&rows) || !(2..=400).contains(&cols) {
        return Err(INVALID);
    }
    Ok(PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    })
}

fn shell() -> Result<CommandBuilder> {
    let binary = PathBuf::from(std::env::var_os("SystemRoot").ok_or(UNAVAILABLE)?)
        .join("System32")
        .join("cmd.exe");
    if !binary.is_absolute() || !binary.is_file() {
        return Err(UNAVAILABLE);
    }
    let mut command = CommandBuilder::new(binary);
    // No AutoRun before the shell is assigned to its process tree.
    command.arg("/d");
    command.env_clear();
    for key in [
        "SystemRoot",
        "SystemDrive",
        "PATH",
        "PATHEXT",
        "USERPROFILE",
        "HOMEDRIVE",
        "HOMEPATH",
        "TEMP",
        "TMP",
        "APPDATA",
        "LOCALAPPDATA",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramData",
        "ComSpec",
        "USERNAME",
        "COMPUTERNAME",
        "USERDOMAIN",
        "NUMBER_OF_PROCESSORS",
        "PROCESSOR_ARCHITECTURE",
    ] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    Ok(command)
}

fn spawn(workspace: &str, dimensions: PtySize) -> Result<Terminal> {
    let workspace = canonical_workspace(workspace).map_err(|_| UNAVAILABLE)?;
    let mut command = shell()?;
    command.cwd(&workspace);
    let output = Arc::new(Mutex::new(Output::default()));
    let buffer = Arc::clone(&output);
    let stop = Arc::new(AtomicBool::new(false));
    let stop_task = Arc::clone(&stop);
    let (operations, receive) = mpsc::sync_channel(32);
    let (ready, started) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let _ = run(command, dimensions, receive, buffer, stop_task, ready);
    });
    started
        .recv_timeout(Duration::from_secs(8))
        .map_err(|_| UNAVAILABLE)?;
    Ok(Terminal {
        workspace,
        operations,
        output,
        stop,
    })
}

fn run(
    command: CommandBuilder,
    dimensions: PtySize,
    operations: mpsc::Receiver<Operation>,
    output: Arc<Mutex<Output>>,
    stop: Arc<AtomicBool>,
    ready: mpsc::SyncSender<()>,
) -> Result<()> {
    let pair = native_pty_system()
        .openpty(dimensions)
        .map_err(|_| UNAVAILABLE)?;
    let mut reader = pair.master.try_clone_reader().map_err(|_| UNAVAILABLE)?;
    let mut writer = pair.master.take_writer().map_err(|_| UNAVAILABLE)?;
    let stream = Arc::clone(&output);
    let read = std::thread::spawn(move || {
        let mut bytes = [0; 8192];
        loop {
            let Ok(count) = reader.read(&mut bytes) else {
                break;
            };
            if count == 0 {
                break;
            }
            if let Ok(mut output) = stream.lock() {
                output.append(&bytes[..count]);
            }
        }
    });
    let mut child = pair.slave.spawn_command(command).map_err(|_| UNAVAILABLE)?;
    let job = child
        .as_raw_handle()
        .and_then(|handle| OwnedTree::attach_terminal(handle).ok());
    let Some(job) = job else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(UNAVAILABLE);
    };
    drop(pair.slave);
    let (write, input) = mpsc::sync_channel::<String>(32);
    let write_thread = std::thread::spawn(move || {
        for data in input {
            if writer
                .write_all(data.as_bytes())
                .and_then(|_| writer.flush())
                .is_err()
            {
                break;
            }
        }
    });
    let mut code = 1;
    if ready.send(()).is_ok() {
        let mut pending_input = None;
        loop {
            if stop.load(Ordering::Acquire) {
                break;
            }
            match child.try_wait() {
                Ok(Some(status)) => {
                    code = status.exit_code();
                    break;
                }
                Ok(None) => {}
                Err(_) => break,
            }
            if let Some(data) = pending_input.take() {
                match write.try_send(data) {
                    Ok(()) => {}
                    Err(mpsc::TrySendError::Full(data)) => {
                        pending_input = Some(data);
                        std::thread::sleep(Duration::from_millis(10));
                        continue;
                    }
                    Err(mpsc::TrySendError::Disconnected(_)) => break,
                }
            }
            match operations.recv_timeout(Duration::from_millis(25)) {
                Ok(Operation::Input(data)) => pending_input = Some(data),
                Ok(Operation::Resize(dimensions)) => {
                    let _ = pair.master.resize(dimensions);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    }
    drop(job);
    let _ = child.wait();
    drop(write);
    drop(pair.master);
    let _ = write_thread.join();
    let _ = read.join();
    if let Ok(mut output) = output.lock() {
        output.exit_code = Some(code);
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TerminalRequest {
    terminal_id: String,
    workspace_root: Option<String>,
    rows: Option<u16>,
    cols: Option<u16>,
    cursor: Option<u64>,
    data: Option<String>,
}

pub(super) fn invoke(operation: &str, request: TerminalRequest) -> Result<Value> {
    if request.terminal_id.len() != 32
        || !request
            .terminal_id
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(INVALID);
    }
    let mut terminals = terminals().lock().map_err(|_| UNAVAILABLE)?;
    if operation == "terminal.open" {
        if terminals.contains_key(&request.terminal_id) {
            return Ok(json!({ "opened": true }));
        }
        if terminals.len() >= 8 {
            return Err(BUSY);
        }
        let workspace = super::managed_sessions::registered_workspace(
            request.workspace_root.as_deref().ok_or(INVALID)?,
        )
        .map_err(|_| "SESSION_WORKSPACE_REQUIRED")?;
        crate::session_service::workspace_browser::root(&workspace)?;
        let dimensions = size(request.rows.ok_or(INVALID)?, request.cols.ok_or(INVALID)?)?;
        terminals.insert(request.terminal_id, spawn(&workspace, dimensions)?);
        return Ok(json!({ "opened": true }));
    }
    if operation == "terminal.close" {
        terminals.remove(&request.terminal_id);
        return Ok(json!({ "closed": true }));
    }
    let terminal = terminals.get(&request.terminal_id).ok_or(UNAVAILABLE)?;
    if operation == "terminal.poll" {
        return terminal
            .output
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .page(request.cursor.ok_or(INVALID)?);
    }
    let message = match operation {
        "terminal.resize" => Operation::Resize(size(
            request.rows.ok_or(INVALID)?,
            request.cols.ok_or(INVALID)?,
        )?),
        "terminal.write" => Operation::Input(
            request
                .data
                .filter(|data| !data.is_empty() && data.len() <= 16 * 1024)
                .ok_or(INVALID)?,
        ),
        _ => return Err(INVALID),
    };
    terminal
        .operations
        .try_send(message)
        .map_err(|error| match error {
            mpsc::TrySendError::Full(_) => BUSY,
            mpsc::TrySendError::Disconnected(_) => UNAVAILABLE,
        })?;
    Ok(json!({ "accepted": true }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn starts_a_real_terminal_in_the_bound_directory_and_reads_exit_output() {
        let workspace =
            std::env::temp_dir().join(format!("ui-terminal-{:016x}", rand::random::<u64>()));
        std::fs::create_dir(&workspace).unwrap();
        let directory = std::fs::canonicalize(&workspace).unwrap();
        let terminal = spawn(workspace.to_str().unwrap(), size(25, 90).unwrap()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(12);
        let mut cursor_answered = false;
        let mut input_sent = false;
        loop {
            let output = terminal.output.lock().unwrap();
            let bytes = output.bytes.iter().copied().collect::<Vec<_>>();
            let text = String::from_utf8_lossy(&bytes);
            if let Some(exit) = output.exit_code {
                assert_eq!(exit, 7);
                assert!(text.contains("HIMIND_TERMINAL_READBACK"));
                assert!(text.contains(directory.file_name().unwrap().to_str().unwrap()));
                break;
            }
            assert!(
                Instant::now() < deadline,
                "terminal did not exit; output {text:?}"
            );
            drop(output);
            if !cursor_answered && text.contains("\x1b[6n") {
                terminal
                    .operations
                    .send(Operation::Input("\x1b[1;1R".into()))
                    .unwrap();
                cursor_answered = true;
            }
            if !input_sent && text.contains("Microsoft Windows") {
                terminal
                    .operations
                    .send(Operation::Input(
                        "cd\recho HIMIND_TERMINAL_READBACK\rexit 7\r".into(),
                    ))
                    .unwrap();
                input_sent = true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        std::fs::remove_dir(workspace).unwrap();
    }

    #[test]
    fn terminal_cursor_pages_reports_loss_and_defers_exit_until_last_chunk() {
        let mut output = Output::default();
        output.append(&vec![b'a'; RETAIN_BYTES + 11]);
        output.exit_code = Some(7);
        let page = output.page(0).unwrap();
        assert_eq!(page["reset"], true);
        assert_eq!(page["cursor"], 11 + 32 * 1024);
        assert!(page["exit_code"].is_null());
        let last = output.page((RETAIN_BYTES + 10) as u64).unwrap();
        assert_eq!(last["exit_code"], 7);
        assert!(output.page(u64::MAX).is_err());
    }
}
