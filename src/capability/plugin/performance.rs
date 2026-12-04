//! Opt-in local profiling. Never records payloads, paths, credentials or broker tokens.
use serde_json::{json, Map, Value};
use std::{
    cell::Cell,
    fs::OpenOptions,
    io::{self, Write},
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
    time::Instant,
};

const TRACE_ENV: &str = "HIMIND_PLUGIN_PERF_TRACE";
static SEQUENCE: AtomicU64 = AtomicU64::new(1);
static WRITER: Mutex<()> = Mutex::new(());
thread_local! { static PARENT: Cell<Option<u64>> = const { Cell::new(None) }; }

pub(crate) struct Trace(Option<Measurement>);
struct Measurement {
    output: std::path::PathBuf,
    id: u64,
    parent: Option<u64>,
    scope: &'static str,
    plugin: String,
    capability: String,
    start: Instant,
    checkpoint: Instant,
    phases: Map<String, Value>,
    values: Map<String, Value>,
    outcome: &'static str,
}
impl Trace {
    pub(crate) fn disabled() -> Self {
        Self(None)
    }

    pub(crate) fn new(scope: &'static str, plugin: &str, capability: &str) -> Self {
        let Some(output) = std::env::var_os(TRACE_ENV)
            .map(std::path::PathBuf::from)
            .filter(|path| path.is_absolute())
        else {
            return Self(None);
        };
        let id = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let parent = PARENT.with(|current| current.replace(Some(id)));
        let start = Instant::now();
        Self(Some(Measurement {
            output,
            id,
            parent,
            scope,
            plugin: plugin.into(),
            capability: capability.into(),
            start,
            checkpoint: start,
            phases: Map::new(),
            values: Map::new(),
            outcome: "failed",
        }))
    }
    pub(crate) fn mark(&mut self, phase: &str) {
        if let Some(inner) = &mut self.0 {
            let now = Instant::now();
            inner.phases.insert(
                phase.into(),
                json!(now.duration_since(inner.checkpoint).as_micros()),
            );
            inner.checkpoint = now;
        }
    }
    pub(crate) fn value(&mut self, key: &str, value: impl Into<Value>) {
        if let Some(inner) = &mut self.0 {
            inner.values.insert(key.into(), value.into());
        }
    }
    pub(crate) fn outcome(&mut self, outcome: &'static str) {
        if let Some(inner) = &mut self.0 {
            inner.outcome = outcome;
        }
    }
}
impl Drop for Trace {
    fn drop(&mut self) {
        let Some(inner) = self.0.take() else { return };
        PARENT.with(|current| current.set(inner.parent));
        let record = json!({"version":1,"scope":inner.scope,"trace_id":inner.id,"parent_id":inner.parent,"host_pid":std::process::id(),"plugin":inner.plugin,"capability":inner.capability,"outcome":inner.outcome,"elapsed_us":inner.start.elapsed().as_micros(),"phases_us":inner.phases,"values":inner.values});
        // Profiling failures must not change a capability result.
        let Ok(_guard) = WRITER.lock() else { return };
        if let Ok(mut file) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(inner.output)
        {
            // One append prevents companion processes interleaving JSON fragments.
            let line = format!("{record}\n");
            let _ = file.write_all(line.as_bytes());
        }
    }
}

pub(super) struct CountedWriter<W> {
    inner: W,
    pub bytes: u64,
}
impl<W> CountedWriter<W> {
    pub fn new(inner: W) -> Self {
        Self { inner, bytes: 0 }
    }
}
impl<W: Write> Write for CountedWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(bytes)?;
        self.bytes += written as u64;
        Ok(written)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn counted_writer_reports_transmitted_bytes() {
        let mut writer = CountedWriter::new(Vec::new());
        writeln!(writer, "{{\"jsonrpc\":\"2.0\"}}").unwrap();
        assert_eq!(writer.bytes, 18);
        assert_eq!(writer.inner.len(), 18);
    }
    #[test]
    fn profiling_preserves_parent_and_omits_payloads() {
        let _guard = crate::store::paths::test_env_lock();
        let path =
            std::env::temp_dir().join(format!("plugin-trace-{}.jsonl", rand::random::<u64>()));
        let previous = std::env::var_os(TRACE_ENV);
        std::env::set_var(TRACE_ENV, &path);
        {
            let mut parent = Trace::new("plugin.invocation", "com.test", "test.read");
            {
                let mut child = Trace::new("plugin.process", "com.test", "test.read");
                child.mark("spawn");
                child.value("request_bytes", 80);
                child.outcome("ok");
            }
            parent.outcome("ok");
        }
        match previous {
            Some(value) => std::env::set_var(TRACE_ENV, value),
            None => std::env::remove_var(TRACE_ENV),
        };
        let rows = std::fs::read_to_string(&path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["parent_id"], rows[1]["trace_id"]);
        assert_eq!(rows[0]["outcome"], "ok");
        assert_eq!(rows[0]["values"]["request_bytes"], 80);
        assert!(rows[0].get("params").is_none());
        let _ = std::fs::remove_file(path);
    }
    #[test]
    #[ignore = "explicit local performance experiment; requires a built real studio checkout and isolated output directory"]
    fn plugin_runtime_performance_baseline() {
        use super::super::{invoke_plugin_capability, register_development_plugin, scan_plugins};
        let _guard = crate::store::paths::test_env_lock();
        let studio =
            std::env::var("HIMIND_PLUGIN_BENCH_STUDIO").expect("explicit studio source required");
        let output = std::env::var("HIMIND_PLUGIN_BENCH_OUTPUT").expect("isolated output required");
        let directory = std::path::PathBuf::from(output);
        std::fs::create_dir_all(&directory).unwrap();
        let home = directory.join("agent-home");
        std::fs::create_dir_all(&home).unwrap();
        let variables = [
            ("HIMIND_AGENT_HOME", home.as_os_str().to_owned()),
            (
                "HIMIND_PLUGIN_PERF_TRACE",
                directory.join("trace.jsonl").into_os_string(),
            ),
        ];
        let previous = variables
            .iter()
            .map(|(key, _)| (*key, std::env::var_os(key)))
            .collect::<Vec<_>>();
        for (key, value) in &variables {
            std::env::set_var(key, value);
        }
        struct Restore(Vec<(&'static str, Option<std::ffi::OsString>)>);
        impl Drop for Restore {
            fn drop(&mut self) {
                for (key, value) in &self.0 {
                    match value {
                        Some(value) => std::env::set_var(key, value),
                        None => std::env::remove_var(key),
                    }
                }
            }
        }
        let _restore = Restore(previous);
        register_development_plugin(std::path::Path::new(&studio)).unwrap();
        let manifest: Value = serde_json::from_slice(
            &std::fs::read(std::path::Path::new(&studio).join("plugin.json")).unwrap(),
        )
        .unwrap();
        let registry = home.join("plugins");
        for index in 0..24 {
            let path = registry
                .join(format!("com.bench.registry{index}"))
                .join("current");
            std::fs::create_dir_all(&path).unwrap();
            let mut item = manifest.clone();
            item["id"] = json!(format!("com.bench.registry{index}"));
            item["capability_namespace"] = json!(format!("bench{index}"));
            item["capabilities"] = json!([]);
            item["contributes"] = json!({});
            item["entry"] = json!("plugin.exe");
            std::fs::write(path.join("plugin.json"), serde_json::to_vec(&item).unwrap()).unwrap();
            std::fs::write(
                path.join("plugin.exe"),
                b"not executed in registry benchmark",
            )
            .unwrap();
        }
        let mut rows = vec![];
        let mut measure = |scenario: &str, action: &mut dyn FnMut() -> Result<Value, String>| {
            for iteration in 0..33 {
                let start = Instant::now();
                let result = action();
                if iteration >= 3 {
                    rows.push(json!({"scenario":scenario,"iteration":iteration-3,"elapsed_us":start.elapsed().as_micros(),"ok":result.is_ok(),"result_bytes":result.as_ref().ok().and_then(|value|serde_json::to_vec(value).ok()).map(|bytes|bytes.len()),"error":result.err()}));
                }
            }
        };
        measure("registry-uncached-same-input", &mut || {
            super::super::scan_plugins_uncached().map(|items|json!({"count":items.len(),"studio_enabled":items.iter().any(|item|item.id=="com.himind.media-workbench"&&item.enabled)})).map_err(|error|error.to_string())
        });
        measure("registry-24-plus-studio", &mut || {
            scan_plugins().map(|items|json!({"count":items.len(),"studio_enabled":items.iter().any(|item|item.id=="com.himind.media-workbench"&&item.enabled)})).map_err(|e|e.to_string())
        });
        measure("studio-style-list-direct", &mut || {
            invoke_plugin_capability("media.workbench.style.list", json!({}), None, &[])
                .map_err(|e| e.to_string())
        });
        let gateway = crate::capability::service::CapabilityGateway::new(
            crate::Options::from_env(),
            std::sync::Arc::new(Mutex::new(crate::store::types::LocalWorkerStatus::default())),
        );
        let context = crate::capability::types::InvocationContext::new(
            crate::capability::types::InvocationSource::Tauri,
            "plugin-view:com.himind.media-workbench",
        )
        .without_agent_core_run();
        measure("studio-style-list-gateway", &mut || {
            gateway
                .invoke(&context, "media.workbench.style.list", json!({}))
                .map_err(|e| e.to_string())
        });
        use sha2::{Digest, Sha256};
        let source = std::path::Path::new(&studio);
        let identity = json!({"test_binary_sha256":format!("{:x}",Sha256::digest(std::fs::read(std::env::current_exe().unwrap()).unwrap())),"plugin_manifest_sha256":format!("{:x}",Sha256::digest(std::fs::read(source.join("plugin.json")).unwrap())),"plugin_binary_sha256":format!("{:x}",Sha256::digest(std::fs::read(source.join("bin/media-workbench.exe")).unwrap())),"resident":std::env::var("HIMIND_PLUGIN_RESIDENT").unwrap_or_default()});
        let report = json!({"kind":"real Rust registry and capability gateway plus real Go studio process; no UI or production claim","input_identity":identity,"samples_per_scenario":30,"warmup_per_scenario":3,"registry_fixture_plugins":24,"host_pid":std::process::id(),"rows":rows});
        std::fs::write(
            directory.join("result.json"),
            serde_json::to_vec_pretty(&report).unwrap(),
        )
        .unwrap();
        assert!(
            report["rows"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row["ok"] == true),
            "see performance result errors"
        );
        println!("performance evidence {}", directory.display());
    }

    #[test]
    #[ignore = "explicit real studio cancellation experiment; requires local built checkout"]
    fn real_studio_task_callback_cancels_waiting_plugin() {
        use super::super::register_development_plugin;
        let _guard = crate::store::paths::test_env_lock();
        let studio =
            std::env::var("HIMIND_PLUGIN_BENCH_STUDIO").expect("explicit studio source required");
        let root =
            std::env::temp_dir().join(format!("plugin-task-cancel-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&root).unwrap();
        let previous = std::env::var_os("HIMIND_AGENT_HOME");
        std::env::set_var("HIMIND_AGENT_HOME", root.join("agent-home"));
        struct Restore(Option<std::ffi::OsString>);
        impl Drop for Restore {
            fn drop(&mut self) {
                match self.0.take() {
                    Some(value) => std::env::set_var("HIMIND_AGENT_HOME", value),
                    None => std::env::remove_var("HIMIND_AGENT_HOME"),
                }
            }
        }
        let _restore = Restore(previous);
        register_development_plugin(std::path::Path::new(&studio)).unwrap();
        let jobs = root.join(".himind-media/jobs");
        std::fs::create_dir_all(&jobs).unwrap();
        std::fs::write(
            jobs.join("render-callback.json"),
            serde_json::to_vec(
                &json!({"job_id":"render-callback","stage":"render","status":"rendering"}),
            )
            .unwrap(),
        )
        .unwrap();
        let started = Instant::now();
        let mut execution = crate::capability::execution::CapabilityExecutionContext::new(
            "cancel-task",
            "media.workbench.render.watch",
            root.to_string_lossy(),
            || {
                if started.elapsed() > std::time::Duration::from_millis(100) {
                    Err("task callback stopped".into())
                } else {
                    Ok(())
                }
            },
            |_, _| Ok(()),
        );
        let gateway = crate::capability::service::CapabilityGateway::new(
            crate::Options::from_env(),
            std::sync::Arc::new(std::sync::Mutex::new(
                crate::store::types::LocalWorkerStatus::default(),
            )),
        );
        let context = crate::capability::types::InvocationContext::new(
            crate::capability::types::InvocationSource::Tauri,
            "local-callback-test",
        )
        .without_agent_core_run();
        let error=gateway.invoke_with_execution_context(&context,"media.workbench.render.watch",json!({"workspace_root":root.to_string_lossy(),"job_id":"render-callback","wait_seconds":15}),&mut execution).unwrap_err();
        assert!(
            error.to_string().contains("task callback stopped"),
            "{error}"
        );
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "cancellation took {:?}",
            started.elapsed()
        );
        println!(
            "real studio long watch cancelled by task callback after {:?}",
            started.elapsed()
        );
    }
}
