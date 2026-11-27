//! Task-owned model catalog fixture for the full assignment and scheduler path.
//! The executable rejects every inference invocation and unknown RPC method.
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

pub(crate) struct Environment {
    pub log: PathBuf,
    saved: Vec<(&'static str, Option<OsString>)>,
}

impl Environment {
    pub(crate) fn new(root: &Path) -> Self {
        static EXECUTABLE: LazyLock<PathBuf> = LazyLock::new(|| {
            let build = std::env::temp_dir()
                .join(format!("codex-catalog-fixture-{}", rand::random::<u64>()));
            std::fs::create_dir_all(&build).unwrap();
            let source = build.join("launcher.rs");
            std::fs::write(&source, LAUNCHER).unwrap();
            let exe = build.join("catalog-codex.exe");
            let output = crate::runtime::process::hidden_command("rustc")
                .arg(source)
                .args(["--edition=2021", "-C", "debuginfo=0", "-o"])
                .arg(&exe)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            exe
        });
        std::fs::create_dir_all(root).unwrap();
        let script = root.join("catalog-fixture.cjs");
        let log = root.join("catalog-rpc.jsonl");
        std::fs::write(&script, SERVER).unwrap();
        let saved = [
            "HIMIND_CODEX_EXECUTABLE",
            "HIMIND_CATALOG_TEST_NODE",
            "HIMIND_CATALOG_TEST_SCRIPT",
            "HIMIND_CATALOG_TEST_LOG",
        ]
        .into_iter()
        .map(|key| (key, std::env::var_os(key)))
        .collect();
        std::env::set_var("HIMIND_CODEX_EXECUTABLE", &*EXECUTABLE);
        std::env::set_var(
            "HIMIND_CATALOG_TEST_NODE",
            crate::runtime::process::resolve_executable("node").unwrap(),
        );
        std::env::set_var("HIMIND_CATALOG_TEST_SCRIPT", script);
        std::env::set_var("HIMIND_CATALOG_TEST_LOG", &log);
        Self { log, saved }
    }

    pub(crate) fn methods(&self) -> Vec<String> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(|line| {
                serde_json::from_str::<serde_json::Value>(line).unwrap()["method"]
                    .as_str()
                    .unwrap()
                    .into()
            })
            .collect()
    }

    pub(crate) fn unavailable(&self, unavailable: bool) {
        let path = self.log.with_file_name("catalog-unavailable");
        if unavailable {
            std::fs::write(path, "fixture failure").unwrap();
        } else if path.exists() {
            std::fs::remove_file(path).unwrap();
        }
    }
}

impl Drop for Environment {
    fn drop(&mut self) {
        for (key, value) in &self.saved {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
}

const LAUNCHER: &str = r#"
use std::{env,fs,io::Write,process::{Command,Stdio}};
fn main() {
 let args=env::args().collect::<Vec<_>>();
 if args.iter().any(|a|a=="--version") {println!("codex-cli 0.167.0-fixture");return;}
 if !args.iter().any(|a|a=="app-server") {
  let mut log=fs::OpenOptions::new().append(true).create(true).open(env::var_os("HIMIND_CATALOG_TEST_LOG").unwrap()).unwrap();
  if args[1..]==["debug", "models", "--bundled"] {
   writeln!(log,"{{\"method\":\"bundled-model-catalog\"}}").unwrap();
   println!("{{\"models\":[{{\"slug\":\"fixture\",\"tool_mode\":\"direct\"}}]}}");
   return;
  }
  if args.len()==3 && args[1]=="exec" && args[2]=="--help" {
   writeln!(log,"{{\"method\":\"exec-help-rejected-by-fixture\"}}").unwrap();
   std::process::exit(61);
  }
  writeln!(log,"{{\"method\":\"unexpected-cli-invocation\"}}").unwrap();
  std::process::exit(64);
 }
 let status=Command::new(env::var_os("HIMIND_CATALOG_TEST_NODE").unwrap())
  .arg(env::var_os("HIMIND_CATALOG_TEST_SCRIPT").unwrap())
  .stdin(Stdio::inherit()).stdout(Stdio::inherit()).stderr(Stdio::inherit()).status().unwrap();
 std::process::exit(status.code().unwrap_or(62));
}
"#;

const SERVER: &str = r#"
const fs=require('fs');
require('readline').createInterface({input:process.stdin}).on('line',line=>{
 const message=JSON.parse(line);
 fs.appendFileSync(process.env.HIMIND_CATALOG_TEST_LOG,JSON.stringify({method:message.method,cwd:process.cwd()})+'\n');
 if(message.method==='initialized')return;
 if(!['initialize','model/list'].includes(message.method))process.exit(63);
 if(message.method==='model/list' && fs.existsSync(require('path').join(__dirname,'catalog-unavailable'))){
  process.stdout.write(JSON.stringify({id:message.id,error:{code:71,message:'Fixture unavailable'}})+'\n');return;
 }
 const result=message.method==='initialize'?{userAgent:'assignment-catalog-fixture'}:
  {data:[{model:'fixture',displayName:'Native fixture',hidden:false,isDefault:true},
   {model:'hidden',displayName:'Hidden fixture',hidden:true,isDefault:false}],nextCursor:null};
 process.stdout.write(JSON.stringify({id:message.id,result})+'\n');
});
"#;
