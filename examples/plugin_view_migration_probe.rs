//! Isolated native migration probe. Does not load Agent data or invoke plugins.
use serde_json::{json, Value};
use std::{sync::mpsc, time::Duration};
use tauri::{
    Manager, PhysicalPosition, PhysicalSize, WebviewUrl, WebviewWindowBuilder, WindowBuilder,
};

fn evaluate(view: &tauri::Webview, script: &str) -> Result<Value, String> {
    let (tx, rx) = mpsc::channel();
    view.eval_with_callback(script, move |value| {
        let _ = tx.send(value);
    })
    .map_err(|e| e.to_string())?;
    let raw = rx
        .recv_timeout(Duration::from_secs(15))
        .map_err(|e| e.to_string())?;
    serde_json::from_str(&raw).map_err(|e| format!("{e}: {raw}"))
}

fn main() {
    let output = std::env::var("HIMIND_PLUGIN_PROBE_OUTPUT").expect("probe output required");
    let data_root =
        std::env::var("HIMIND_PLUGIN_PROBE_DATA").expect("isolated data directory required");
    let timeout_output = output.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(120));
        if !std::path::Path::new(&timeout_output).exists() {
            let _ = std::fs::write(timeout_output, "{\"result\":\"TIMEOUT\"}");
            std::process::exit(2);
        }
    });
    tauri::Builder::default()
        .register_uri_scheme_protocol("probe", |_, _| tauri::http::Response::builder().header("Content-Type", "text/html").body(b"<!doctype html><html><body style='margin:0'><textarea id='draft'></textarea><div style='height:1800px'>Migration probe</div><dialog id='dialog'>Probe modal</dialog><script>window.identity=crypto.randomUUID();window.ticks=0;setInterval(()=>ticks++,50);document.querySelector('textarea').value='unsaved draft';scrollTo(0,180);</script></body></html>".to_vec()).unwrap())
        .setup(move |app| {
            let main = WebviewWindowBuilder::new(app, "probe-main", WebviewUrl::CustomProtocol("probe://localhost/main".parse().unwrap()))
                .title("HiMind plugin migration probe").inner_size(800.0,600.0).visible(false).data_directory(std::path::PathBuf::from(&data_root)).build()?;
            let detached = WebviewWindowBuilder::new(app,"probe-plugin",WebviewUrl::CustomProtocol("probe://localhost/plugin".parse().unwrap())).title("HiMind plugin migration target").inner_size(640.0,480.0).visible(false).data_directory(std::path::PathBuf::from(&data_root)).build()?;
            let embedded = WindowBuilder::new(app,"probe-embedded").title("HiMind plugin embedded surface").inner_size(600.0,400.0).visible(false).decorations(false).skip_taskbar(true).parent_raw(main.hwnd()?).build()?;
            let view = app.get_webview("probe-plugin").unwrap();
            let detached = app.get_window(detached.label()).unwrap();
            let handle=app.handle().clone();
            std::thread::spawn(move || {
                let started=std::time::Instant::now();
                let result=(|| -> Result<Value,String> {
                    let mut initial=Value::Null;
                    for _ in 0..30 {
                        initial=evaluate(&view,"({identity:window.identity,draft:document.querySelector('#draft')?.value,scroll:scrollY,ticks:window.ticks})")?;
                        if initial["identity"].is_string(){break;}std::thread::sleep(Duration::from_millis(100));
                    }
                    if !initial["identity"].is_string(){return Err("document did not initialize".into());}
                    let mut steps=vec![];
                    for cycle in 0..20 {
                        view.set_auto_resize(false).map_err(|e|e.to_string())?;
                        view.reparent(&detached).map_err(|e|e.to_string())?;
                        view.set_bounds(tauri::Rect{position:PhysicalPosition::new(0,48).into(),size:PhysicalSize::new(640,432).into()}).map_err(|e|e.to_string())?;
                        view.show().map_err(|e|e.to_string())?;
                        let state=evaluate(&view,"({identity,draft:document.querySelector('#draft').value,scroll:scrollY,ticks})")?;
                        if state["identity"]!=initial["identity"] || state["draft"]!=initial["draft"] {return Err("document state changed on detach".into());}
                        if view.window().label()!="probe-plugin" {return Err("wrong detached owner".into());}
                        view.reparent(&embedded).map_err(|e|e.to_string())?;
                        embedded.set_position(PhysicalPosition::new(80,80)).map_err(|e|e.to_string())?;
                        embedded.set_size(PhysicalSize::new(600,400)).map_err(|e|e.to_string())?;
                        let embedded_hwnd=embedded.hwnd().map_err(|e|e.to_string())?.0 as _;
                        let main_hwnd=main.hwnd().map_err(|e|e.to_string())?.0 as _;
                        unsafe {
                            use windows_sys::Win32::UI::WindowsAndMessaging::*;
                            if GetParent(embedded_hwnd)!=main_hwnd {return Err("embedded container is not a main child".into());}
                            if SetWindowPos(embedded_hwnd,std::ptr::null_mut(),0,0,0,0,SWP_NOMOVE|SWP_NOSIZE|SWP_NOACTIVATE)==0 || GetTopWindow(main_hwnd)!=embedded_hwnd {return Err("embedded container Z order is wrong".into());}
                        }
                        view.set_bounds(tauri::Rect{position:PhysicalPosition::new(0,0).into(),size:PhysicalSize::new(600,400).into()}).map_err(|e|e.to_string())?;
                        let restored=evaluate(&view,"({identity,draft:document.querySelector('#draft').value,scroll:scrollY,ticks})")?;
                        if restored["identity"]!=initial["identity"] || restored["draft"]!=initial["draft"] {return Err("document state changed on attach".into());}
                        if state["scroll"]!=initial["scroll"] || restored["scroll"]!=initial["scroll"] {return Err("scroll changed during migration".into());}
                        if restored["ticks"].as_u64().unwrap_or(0)<state["ticks"].as_u64().unwrap_or(0) {return Err("document timer reset".into());}
                        if view.window().label()!="probe-embedded" {return Err("wrong embedded owner".into());}
                        if handle.get_webview_window("probe-main").is_none(){return Err("main window contract broken".into());}
                        let expected=embedded.hwnd().map_err(|e|e.to_string())?.0 as isize;
                        let(tx,rx)=mpsc::channel();
                        view.with_webview(move |native|{let mut parent=Default::default();let ok=unsafe{native.controller().ParentWindow(&mut parent)}.is_ok();let actual=unsafe{windows_sys::Win32::UI::WindowsAndMessaging::GetParent(parent.0 as _)} as isize;let _=tx.send(ok&&actual==expected);}).map_err(|e|e.to_string())?;
                        if !rx.recv_timeout(Duration::from_secs(5)).map_err(|e|e.to_string())?{return Err("native parent differs".into());}
                        view.hide().map_err(|e|e.to_string())?;view.show().map_err(|e|e.to_string())?;
                        steps.push(json!({"cycle":cycle,"detached":state,"embedded":restored}));
                    }
                    let modal=evaluate(&view,"(()=>{document.querySelector('#dialog').showModal();let open=document.querySelector('#dialog').matches(':modal');document.querySelector('#dialog').close();return open})()")?;
                    if modal!=true {return Err("plugin modal unavailable".into());}
                    Ok(json!({"result":"PASS","cycles":20,"steps":steps,"modal":modal,"initial":initial,"limits":["Hidden isolated windows; no OS focus or multi-monitor acceptance","No production Agent, capability or plugin business call"]}))
                })();
                let mut report=result.unwrap_or_else(|error|json!({"result":"FAILED","error":error}));report["elapsed_ms"]=json!(started.elapsed().as_millis());
                let success=report["result"]=="PASS";
                std::fs::write(&output,serde_json::to_vec_pretty(&report).unwrap()).expect("write probe evidence");
                handle.exit(if success {0}else{1});
            });
            Ok(())
        })
        .run(tauri::generate_context!()).expect("probe runtime");
}
