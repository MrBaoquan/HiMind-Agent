use serde::Deserialize;
use serde_json::{json, Value};
use std::{cell::RefCell, collections::HashMap, time::Duration};
use url::Url;
use webview2_com::{CallDevToolsProtocolMethodCompletedHandler, CoTaskMemPWSTR};
use wry::{
    dpi::{PhysicalPosition, PhysicalSize},
    NewWindowResponse, Rect, WebContext, WebView, WebViewBuilder, WebViewExtWindows,
};

thread_local! {
    static WORKBENCH: RefCell<HashMap<String, WebView>> = RefCell::default();
    static SHARED: RefCell<HashMap<String, BrowserGrant>> = RefCell::default();
    static PREVIEW_ORIGINS: RefCell<HashMap<String, url::Origin>> = RefCell::default();
    static PREVIEW_DIAGNOSTICS: RefCell<HashMap<String, Vec<Value>>> = RefCell::default();
}

#[derive(Clone)]
struct BrowserGrant {
    tab: String,
    origin: url::Origin,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Bounds {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

impl Bounds {
    fn rect(&self, window: &tauri::WebviewWindow) -> Result<Rect, String> {
        let size = window
            .inner_size()
            .map_err(|_| "WORKBENCH_BROWSER_BOUNDS")?;
        if self.width == 0 || self.height == 0 || self.x >= size.width || self.y >= size.height {
            return Err("WORKBENCH_BROWSER_BOUNDS".into());
        }
        Ok(Rect {
            position: PhysicalPosition::new(self.x as i32, self.y as i32).into(),
            size: PhysicalSize::new(
                self.width.min(size.width - self.x),
                self.height.min(size.height - self.y),
            )
            .into(),
        })
    }
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum BrowserAction {
    Navigate {
        url: String,
        bounds: Bounds,
        #[serde(default)]
        managed_preview: bool,
    },
    Show {
        bounds: Bounds,
    },
    Hide,
    Close,
    State,
    Back,
    Forward,
    Reload {
        #[serde(default)]
        managed_preview: bool,
    },
    Focus,
    Zoom {
        percent: u16,
    },
    Find {
        text: String,
        backwards: bool,
    },
    Capture,
    Selection {
        url: String,
    },
    Element {
        url: String,
        x: f64,
        y: f64,
    },
    Position {
        url: String,
    },
    Diagnostics,
    Scroll {
        url: String,
        x: f64,
        y: f64,
    },
    Share {
        session_id: String,
    },
    TakeOver {
        session_id: String,
    },
}

type BrowserReply = tokio::sync::oneshot::Sender<Result<Value, String>>;

fn parse_address(value: &str) -> Result<Url, String> {
    if value.len() <= 2048 {
        if let Ok(url) = Url::parse(value) {
            if matches!(url.scheme(), "http" | "https")
                && url.host_str().is_some_and(|host| {
                    !host
                        .trim_end_matches('.')
                        .to_ascii_lowercase()
                        .ends_with(".localhost")
                })
                && url.username().is_empty()
                && url.password().is_none()
            {
                return Ok(url);
            }
        }
    }
    Err("WORKBENCH_BROWSER_ADDRESS".into())
}

fn unix_millis() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

fn create(
    window: &tauri::WebviewWindow,
    key: &str,
    bounds: Rect,
    managed_preview: bool,
) -> Result<WebView, String> {
    let directory = crate::store::paths::agent_home().join("workbench-webview");
    std::fs::create_dir_all(&directory).map_err(|_| "WORKBENCH_BROWSER_PROFILE")?;
    let mut context = WebContext::new(Some(directory));
    // This child has no Tauri manager, custom schemes, or general host API. Its
    // sole IPC handler stores bounded console diagnostics for a locked preview.
    let tab = key.to_owned();
    let navigation_tab = tab.clone();
    let builder = WebViewBuilder::new_with_web_context(&mut context)
        .with_bounds(bounds)
        .with_visible(false)
        .with_devtools(false)
        .with_navigation_handler(move |address| {
            let Ok(url) = parse_address(&address) else {
                return false;
            };
            let shared_allowed = SHARED.with(|shared| {
                shared
                    .borrow()
                    .values()
                    .all(|grant| grant.tab != navigation_tab || grant.origin == url.origin())
            });
            let preview_allowed = PREVIEW_ORIGINS.with(|origins| {
                origins
                    .borrow()
                    .get(&navigation_tab)
                    .map_or(true, |origin| *origin == url.origin())
            });
            shared_allowed && preview_allowed
        });
    let builder = if managed_preview {
        builder.with_initialization_script(r#"(()=>{
          const send=(kind,message)=>{try{window.ipc?.postMessage(JSON.stringify({channel:'himind-preview-diagnostic',kind,message:String(message??'').slice(0,600)}))}catch{}};
          const original=console.error.bind(console);
          console.error=(...args)=>{send('console.error',args.map(value=>typeof value==='string'?value:(value?.message||String(value))).join(' '));original(...args)};
          addEventListener('error',event=>send('page.error',event.message||'Uncaught page error'));
          addEventListener('unhandledrejection',event=>send('promise.rejection',event.reason?.message||event.reason||'Unhandled promise rejection'));
        })();"#)
        .with_ipc_handler(move |request| {
            if request.body().len() > 4096 { return; }
            let Ok(message) = serde_json::from_str::<Value>(request.body()) else { return; };
            if message.get("channel").and_then(Value::as_str) != Some("himind-preview-diagnostic") { return; }
            let Some(kind) = message.get("kind").and_then(Value::as_str).filter(|value| matches!(*value, "console.error" | "page.error" | "promise.rejection")) else { return; };
            let Some(detail) = message.get("message").and_then(Value::as_str) else { return; };
            PREVIEW_ORIGINS.with(|origins| {
                if !origins.borrow().contains_key(&tab) { return; }
                PREVIEW_DIAGNOSTICS.with(|items| {
                    let mut diagnostics = items.borrow_mut();
                    let entries = diagnostics.entry(tab.clone()).or_default();
                    if entries.len() >= 30 { entries.remove(0); }
                    entries.push(json!({"kind":kind,"message":detail.chars().take(600).collect::<String>()}));
                });
            });
        })
    } else {
        builder
    };
    let view = builder
        .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
        .with_download_started_handler(|_, _| false)
        .build_as_child(window)
        .map_err(|error| format!("WORKBENCH_BROWSER_CREATE: {error}"))?;
    // Apply restrictions before loading the first document supplied by the user.
    unsafe {
        let settings = view
            .webview()
            .Settings()
            .map_err(|_| "WORKBENCH_BROWSER_ISOLATION")?;
        settings
            .SetAreHostObjectsAllowed(false)
            .map_err(|_| "WORKBENCH_BROWSER_ISOLATION")?;
        settings
            .SetIsWebMessageEnabled(managed_preview)
            .map_err(|_| "WORKBENCH_BROWSER_ISOLATION")?;
        settings
            .SetAreDevToolsEnabled(false)
            .map_err(|_| "WORKBENCH_BROWSER_ISOLATION")?;
    }
    Ok(view)
}

fn state(view: &WebView) -> Result<Value, String> {
    let mut back = Default::default();
    let mut forward = Default::default();
    let native = view.webview();
    unsafe {
        native
            .CanGoBack(&mut back)
            .map_err(|_| "WORKBENCH_BROWSER_NAVIGATION")?;
        native
            .CanGoForward(&mut forward)
            .map_err(|_| "WORKBENCH_BROWSER_NAVIGATION")?;
    }
    let url = view.url().ok().and_then(|url| parse_address(&url).ok());
    Ok(
        json!({"url":url.map(|url|url.to_string()),"can_back":back.as_bool(),"can_forward":forward.as_bool()}),
    )
}

fn tab_state(key: &str, view: &WebView) -> Result<Value, String> {
    let mut value = state(view)?;
    value["shared"] =
        json!(SHARED.with(|shared| shared.borrow().values().any(|grant| grant.tab == key)));
    Ok(value)
}

fn show(
    key: &str,
    view: &WebView,
    bounds: Rect,
    tabs: &HashMap<String, WebView>,
) -> Result<(), String> {
    for (id, other) in tabs {
        if id != key {
            other
                .set_visible(false)
                .map_err(|_| "WORKBENCH_BROWSER_VISIBILITY")?;
        }
    }
    view.set_bounds(bounds)
        .map_err(|_| "WORKBENCH_BROWSER_BOUNDS")?;
    view.set_visible(true)
        .map_err(|_| "WORKBENCH_BROWSER_VISIBILITY".into())
}

fn operate(
    window: &tauri::WebviewWindow,
    key: &str,
    action: BrowserAction,
) -> Result<Value, String> {
    if let BrowserAction::Navigate {
        url,
        bounds,
        managed_preview,
    } = action
    {
        let target = parse_address(&url)?;
        if managed_preview
            && !matches!(target.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
        {
            return Err("WORKBENCH_BROWSER_PREVIEW_ORIGIN".into());
        }
        let current_origin = PREVIEW_ORIGINS.with(|origins| origins.borrow().get(key).cloned());
        let exists = WORKBENCH.with(|tabs| tabs.borrow().contains_key(key));
        if exists
            && (current_origin.is_some() != managed_preview
                || current_origin.is_some_and(|origin| origin != target.origin()))
        {
            return Err("WORKBENCH_BROWSER_PREVIEW_ORIGIN".into());
        }
        revoke_tab(key);
        if managed_preview {
            PREVIEW_ORIGINS.with(|origins| {
                origins.borrow_mut().insert(key.to_owned(), target.origin());
            });
            PREVIEW_DIAGNOSTICS.with(|items| {
                items.borrow_mut().remove(key);
            });
        }
        let bounds = bounds.rect(window)?;
        let needs_view = WORKBENCH.with(|tabs| {
            let tabs = tabs.borrow();
            if tabs.len() >= 12 && !tabs.contains_key(key) {
                return Err("WORKBENCH_BROWSER_TAB_LIMIT".to_owned());
            }
            Ok(!tabs.contains_key(key))
        })?;
        if needs_view {
            let view = create(window, key, bounds, managed_preview)?;
            WORKBENCH.with(|tabs| tabs.borrow_mut().insert(key.to_owned(), view));
        }
        return WORKBENCH.with(|tabs| {
            let tabs = tabs.borrow();
            let view = tabs.get(key).ok_or("WORKBENCH_BROWSER_CLOSED")?;
            view.load_url(target.as_str())
                .map_err(|_| "WORKBENCH_BROWSER_NAVIGATION")?;
            show(key, view, bounds, &tabs)?;
            tab_state(key, view)
        });
    }
    WORKBENCH.with(|tabs| {
        let mut tabs = tabs.borrow_mut();
        if matches!(action, BrowserAction::Close) {
            revoke_tab(key);
            PREVIEW_ORIGINS.with(|origins| {
                origins.borrow_mut().remove(key);
            });
            PREVIEW_DIAGNOSTICS.with(|items| {
                items.borrow_mut().remove(key);
            });
            tabs.remove(key);
            return Ok(Value::Null);
        }
        let Some(view) = tabs.get(key) else {
            return Ok(Value::Null);
        };
        match action {
            BrowserAction::Show { bounds } => show(key, view, bounds.rect(window)?, &tabs)?,
            BrowserAction::Hide => view
                .set_visible(false)
                .map_err(|_| "WORKBENCH_BROWSER_VISIBILITY")?,
            BrowserAction::Focus => view.focus().map_err(|_| "WORKBENCH_BROWSER_VISIBILITY")?,
            BrowserAction::Back => {
                unsafe { view.webview().GoBack() }.map_err(|_| "WORKBENCH_BROWSER_NAVIGATION")?
            }
            BrowserAction::Forward => {
                unsafe { view.webview().GoForward() }.map_err(|_| "WORKBENCH_BROWSER_NAVIGATION")?
            }
            BrowserAction::Reload { managed_preview } => {
                if managed_preview {
                    let current = view.url().map_err(|_| "WORKBENCH_BROWSER_NAVIGATION")?;
                    let mut target = parse_address(&current)?;
                    if !PREVIEW_ORIGINS.with(|origins| {
                        origins
                            .borrow()
                            .get(key)
                            .is_some_and(|origin| *origin == target.origin())
                    }) {
                        return Err("WORKBENCH_BROWSER_PREVIEW_ORIGIN".into());
                    }
                    let pairs: Vec<_> = target
                        .query_pairs()
                        .into_owned()
                        .filter(|(key, _)| key != "__himind_preview_refresh")
                        .collect();
                    target
                        .query_pairs_mut()
                        .clear()
                        .extend_pairs(pairs)
                        .append_pair("__himind_preview_refresh", &unix_millis().to_string());
                    view.load_url(target.as_str())
                        .map_err(|_| "WORKBENCH_BROWSER_NAVIGATION")?;
                } else {
                    view.reload().map_err(|_| "WORKBENCH_BROWSER_NAVIGATION")?;
                }
            }
            BrowserAction::Zoom { percent } if (25..=300).contains(&percent) => {
                unsafe { view.controller().SetZoomFactor(f64::from(percent) / 100.0) }
                    .map_err(|_| "WORKBENCH_BROWSER_ZOOM")?
            }
            BrowserAction::Zoom { .. } => return Err("WORKBENCH_BROWSER_ZOOM".into()),
            BrowserAction::Find { text, backwards } => {
                if text.is_empty() || text.len() > 512 {
                    return Err("WORKBENCH_BROWSER_FIND".into());
                }
                let terms = serde_json::to_string(&text).map_err(|_| "WORKBENCH_BROWSER_FIND")?;
                // Keep page search available on versions of WebView2 that predate ICoreWebView2Find.
                let script = format!("window.find({terms}, false, {backwards}, true)");
                view.evaluate_script(&script)
                    .map_err(|_| "WORKBENCH_BROWSER_FIND")?;
            }
            BrowserAction::State => {}
            BrowserAction::Diagnostics => {
                return Ok(json!(PREVIEW_DIAGNOSTICS
                    .with(|items| items.borrow_mut().remove(key).unwrap_or_default())));
            }
            BrowserAction::Close
            | BrowserAction::Navigate { .. }
            | BrowserAction::Capture
            | BrowserAction::Selection { .. }
            | BrowserAction::Element { .. }
            | BrowserAction::Position { .. }
            | BrowserAction::Scroll { .. }
            | BrowserAction::Share { .. }
            | BrowserAction::TakeOver { .. } => unreachable!(),
        }
        tab_state(key, view)
    })
}

fn revoke_tab(tab: &str) {
    SHARED.with(|shared| shared.borrow_mut().retain(|_, grant| grant.tab != tab));
    PREVIEW_ORIGINS.with(|origins| {
        origins.borrow_mut().remove(tab);
    });
    PREVIEW_DIAGNOSTICS.with(|items| {
        items.borrow_mut().remove(tab);
    });
}

fn share(tab: &str, session: &str) -> Result<Value, String> {
    if PREVIEW_ORIGINS.with(|origins| origins.borrow().contains_key(tab)) {
        return Err("WORKBENCH_BROWSER_MANAGED_PREVIEW".into());
    }
    let origin = WORKBENCH
        .with(|tabs| {
            tabs.borrow()
                .get(tab)
                .and_then(|view| view.url().ok())
                .and_then(|url| parse_address(&url).ok())
                .map(|url| url.origin())
        })
        .ok_or("WORKBENCH_BROWSER_CLOSED")?;
    revoke_tab(tab);
    SHARED.with(|shared| {
        shared.borrow_mut().insert(
            session.into(),
            BrowserGrant {
                tab: tab.into(),
                origin,
            },
        )
    });
    Ok(json!({"shared":true}))
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum AgentAction {
    View,
    Selection,
    Navigate {
        url: String,
    },
    Click {
        target: u16,
        page: String,
        label: String,
    },
    Type {
        target: u16,
        page: String,
        label: String,
        text: String,
    },
}

const CONTROLS_SCRIPT: &str = r#"Array.from(document.querySelectorAll('button, a[href], input, textarea, [role=button]')).filter(node => {
    if (node.matches('input[type=password], input[type=file], [disabled], [hidden]')) return false;
    const box = node.getBoundingClientRect();
    return box.width > 0 && box.height > 0 && box.top < innerHeight && box.bottom > 0 && box.left < innerWidth && box.right > 0;
}).slice(0, 80)"#;

const CONTROL_LABEL: &str = "node => (node.getAttribute('aria-label')||node.getAttribute('placeholder')||node.textContent||'').trim().slice(0,120)";

fn target_script(target: u16, page: &str, label: &str, apply: &str) -> String {
    let page = serde_json::to_string(page).unwrap_or_default();
    let label = serde_json::to_string(label).unwrap_or_default();
    format!(
        r#"(() => {{
        if (String(performance.timeOrigin) !== {page}) return {{performed:false,reason:'page_changed'}};
        const item=({CONTROLS_SCRIPT})[{target}-1];
        if (!item || ({CONTROL_LABEL})(item) !== {label}) return {{performed:false,reason:'control_changed'}};
        {apply}
    }})()"#
    )
}

fn agent_action(session: &str, action: AgentAction, reply: BrowserReply) {
    let grant = SHARED.with(|shared| shared.borrow().get(session).cloned());
    let Some(grant) = grant else {
        let _ = reply.send(Err("WORKBENCH_BROWSER_NOT_SHARED".into()));
        return;
    };
    let address = WORKBENCH
        .with(|tabs| {
            tabs.borrow()
                .get(&grant.tab)
                .and_then(|view| view.url().ok())
        })
        .and_then(|url| parse_address(&url).ok())
        .filter(|url| url.origin() == grant.origin);
    let Some(address) = address else {
        let _ = reply.send(Err("WORKBENCH_BROWSER_ORIGIN_CHANGED".into()));
        return;
    };
    let script = match action {
        AgentAction::Navigate { url } => {
            let result = parse_address(&url).and_then(|target| {
                if target.origin() != grant.origin {
                    return Err("WORKBENCH_BROWSER_ORIGIN_CHANGED".into());
                }
                WORKBENCH.with(|tabs| {
                    tabs.borrow()
                        .get(&grant.tab)
                        .ok_or("WORKBENCH_BROWSER_CLOSED")?
                        .load_url(target.as_str())
                        .map_err(|_| "WORKBENCH_BROWSER_NAVIGATION")
                })?;
                Ok(json!({"requested_url": target.to_string()}))
            });
            let _ = reply.send(result);
            return;
        }
        AgentAction::View => format!(
            r#"(() => ({{url:location.href,page:String(performance.timeOrigin),title:document.title.slice(0,180),
            controls:({CONTROLS_SCRIPT}).map((node,i)=>({{target:i+1,tag:node.localName,
                label:({CONTROL_LABEL})(node)}}))}}))()"#
        ),
        AgentAction::Selection => {
            "String(window.getSelection()?.toString() || '').trim().slice(0, 4000)".to_owned()
        }
        AgentAction::Click {
            target,
            page,
            label,
        } => target_script(
            target,
            &page,
            &label,
            "item.click(); return {performed:true};",
        ),
        AgentAction::Type {
            target,
            page,
            label,
            text,
        } if text.len() <= 4096 => {
            let input = serde_json::to_string(&text).unwrap_or_default();
            target_script(
                target,
                &page,
                &label,
                &format!(
                    r#"
                if (!item?.matches('textarea:not([readonly]),input:not([readonly]):is([type=text],[type=search],[type=email],[type=tel],[type=url],:not([type]))')) return {{performed:false}};
                const prototype=item.localName==='textarea'?HTMLTextAreaElement.prototype:HTMLInputElement.prototype;
                Object.getOwnPropertyDescriptor(prototype,'value').set.call(item,{input});
                item.dispatchEvent(new Event('input',{{bubbles:true}}));
                item.dispatchEvent(new Event('change',{{bubbles:true}}));
                return {{performed:true}};
            "#
                ),
            )
        }
        AgentAction::Type { .. } => {
            let _ = reply.send(Err("WORKBENCH_BROWSER_INPUT".into()));
            return;
        }
    };
    evaluate_on_page(&grant.tab, address.as_str(), &script, reply);
}

fn capture(tab: &str, reply: BrowserReply) {
    WORKBENCH.with(|tabs| {
        let tabs = tabs.borrow();
        let Some(view) = tabs.get(tab) else {
            let _ = reply.send(Err("WORKBENCH_BROWSER_CLOSED".into()));
            return;
        };
        let Some(url) = view.url().ok().and_then(|value| parse_address(&value).ok()) else {
            let _ = reply.send(Err("WORKBENCH_BROWSER_CAPTURE".into()));
            return;
        };
        let method: CoTaskMemPWSTR = "Page.captureScreenshot".into();
        let args: CoTaskMemPWSTR =
            r#"{"format":"png","captureBeyondViewport":false,"fromSurface":true}"#.into();
        let handler =
            CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |status, raw| {
                let result = (|| {
                    status.map_err(|_| "WORKBENCH_BROWSER_CAPTURE")?;
                    if raw.len() > 11 * 1024 * 1024 {
                        return Err("WORKBENCH_BROWSER_CAPTURE_SIZE");
                    }
                    let parsed: Value =
                        serde_json::from_str(&raw).map_err(|_| "WORKBENCH_BROWSER_CAPTURE")?;
                    let data = parsed["data"]
                        .as_str()
                        .filter(|data| !data.is_empty())
                        .ok_or("WORKBENCH_BROWSER_CAPTURE")?;
                    Ok(json!({"png":data,"url":url.to_string()}))
                })()
                .map_err(str::to_owned);
                let _ = reply.send(result);
                Ok(())
            }));
        let _ = unsafe {
            view.webview().CallDevToolsProtocolMethod(
                *method.as_ref().as_pcwstr(),
                *args.as_ref().as_pcwstr(),
                &handler,
            )
        };
    });
}

fn evaluate_on_page(tab: &str, url: &str, script: &str, reply: BrowserReply) {
    WORKBENCH.with(|tabs| {
        let tabs = tabs.borrow();
        let Some(view) = tabs.get(tab) else {
            let _ = reply.send(Err("WORKBENCH_BROWSER_CLOSED".into()));
            return;
        };
        if view.url().as_deref().ok() != Some(url) || parse_address(url).is_err() {
            let _ = reply.send(Err("WORKBENCH_BROWSER_CAPTURE_STALE".into()));
            return;
        }
        let reply = std::sync::Mutex::new(Some(reply));
        let _ = view.evaluate_script_with_callback(script, move |raw| {
            let result = serde_json::from_str::<Value>(&raw)
                .map_err(|_| "WORKBENCH_BROWSER_PAGE_RESULT".into());
            if let Some(reply) = reply.lock().ok().and_then(|mut pending| pending.take()) {
                let _ = reply.send(result);
            }
        });
    });
}

fn inspect_element(tab: &str, url: &str, x: f64, y: f64, reply: BrowserReply) {
    if !(0.0..=1.0).contains(&x) || !(0.0..=1.0).contains(&y) {
        let _ = reply.send(Err("WORKBENCH_BROWSER_ELEMENT".into()));
        return;
    }
    let script = format!(
        r#"(() => {{
            const node = document.elementFromPoint(innerWidth * {x}, innerHeight * {y});
            if (!node) return null;
            const box = node.getBoundingClientRect();
            return {{
                tag: node.localName.slice(0, 40),
                role: (node.getAttribute('role') || '').slice(0, 80),
                label: (node.getAttribute('aria-label') || node.textContent || '').trim().slice(0, 300),
                box: [box.left / innerWidth, box.top / innerHeight, box.width / innerWidth, box.height / innerHeight]
            }};
        }})()"#
    );
    evaluate_on_page(tab, url, &script, reply);
}

fn restore_position(tab: &str, url: &str, x: f64, y: f64, reply: BrowserReply) {
    if !(-1e8..=1e8).contains(&x) || !(-1e8..=1e8).contains(&y) {
        let _ = reply.send(Err("WORKBENCH_BROWSER_POSITION".into()));
        return;
    }
    let script = format!(
        r#"(() => {{
        if (document.readyState === 'loading') return false;
        window.scrollTo({{left: {x}, top: {y}, behavior: 'instant'}});
        return Math.abs(window.scrollX - {x}) < 2 && Math.abs(window.scrollY - {y}) < 2;
    }})()"#
    );
    evaluate_on_page(tab, url, &script, reply);
}

pub(crate) async fn invoke(window: tauri::WebviewWindow, input: Value) -> Result<Value, String> {
    if window.label() != "main" {
        return Err("WORKBENCH_BROWSER_FORBIDDEN".into());
    }
    let mut input = input;
    let key = input
        .as_object_mut()
        .and_then(|fields| fields.remove("tab"))
        .and_then(|tab| tab.as_str().map(str::to_owned))
        .ok_or("WORKBENCH_BROWSER_TAB")?;
    if key.len() < 8
        || key.len() > 80
        || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err("WORKBENCH_BROWSER_TAB".into());
    }
    let action = serde_json::from_value(input).map_err(|_| "WORKBENCH_BROWSER_REQUEST")?;
    if let BrowserAction::Share { ref session_id } = action {
        let session = session_id.clone();
        let owner = window.clone();
        tokio::task::spawn_blocking(move || {
            let ledger = crate::store::local_runs::LocalRunLedger::open_default()
                .map_err(|_| "WORKBENCH_BROWSER_SCOPE")?;
            let reference = ledger
                .get_public_session_binding(&session)
                .map_err(|_| "WORKBENCH_BROWSER_SCOPE")?
                .filter(|reference| reference.runtime_provider == crate::runtime::PROVIDER_CODEX)
                .ok_or("WORKBENCH_BROWSER_SCOPE")?;
            if ledger.session_is_deleted(&session).unwrap_or(true)
                || ledger.is_plugin_proposal_session(&session).unwrap_or(true)
                || reference.workspace_ref.is_none()
            {
                return Err("WORKBENCH_BROWSER_SCOPE".to_string());
            }
            crate::session_service::runtime::workbench_control::start_desktop(std::sync::Arc::new(
                move |input| {
                    #[derive(Deserialize)]
                    #[serde(deny_unknown_fields)]
                    struct Call {
                        session_id: String,
                        turn_id: String,
                        arguments: AgentAction,
                    }
                    let request: Call =
                        serde_json::from_value(input).map_err(|_| "WORKBENCH_BROWSER_REQUEST")?;
                    let ledger = crate::store::local_runs::LocalRunLedger::open_default()
                        .map_err(|_| "WORKBENCH_BROWSER_SCOPE")?;
                    if ledger
                        .session_turn_state(&request.session_id)
                        .map_err(|_| "WORKBENCH_BROWSER_SCOPE")?["active_turn"]
                        != request.turn_id
                        || request.turn_id.is_empty()
                    {
                        return Err("WORKBENCH_BROWSER_TURN".into());
                    }
                    let (reply, response) = tokio::sync::oneshot::channel();
                    owner
                        .run_on_main_thread(move || {
                            if !reply.is_closed() {
                                agent_action(&request.session_id, request.arguments, reply);
                            }
                        })
                        .map_err(|_| "WORKBENCH_BROWSER_UNAVAILABLE")?;
                    // This callback is invoked on the loopback worker, never on the UI thread.
                    tauri::async_runtime::block_on(async {
                        tokio::time::timeout(Duration::from_secs(5), response)
                            .await
                            .map_err(|_| "WORKBENCH_BROWSER_TIMEOUT")?
                            .map_err(|_| "WORKBENCH_BROWSER_UNAVAILABLE")?
                    })
                },
            ))
        })
        .await
        .map_err(|_| "WORKBENCH_BROWSER_SCOPE")??;
    }
    let (reply, receiver) = tokio::sync::oneshot::channel();
    let caller = window.clone();
    window
        .run_on_main_thread(move || {
            if !reply.is_closed() {
                match action {
                    BrowserAction::Capture => capture(&key, reply),
                    BrowserAction::Selection { url } => evaluate_on_page(
                        &key,
                        &url,
                        "String(window.getSelection()?.toString() || '').trim().slice(0, 4000)",
                        reply,
                    ),
                    BrowserAction::Element { url, x, y } => {
                        inspect_element(&key, &url, x, y, reply)
                    }
                    BrowserAction::Position { url } => evaluate_on_page(
                        &key,
                        &url,
                        "({x: window.scrollX, y: window.scrollY})",
                        reply,
                    ),
                    BrowserAction::Scroll { url, x, y } => {
                        restore_position(&key, &url, x, y, reply)
                    }
                    BrowserAction::Share { session_id } => {
                        let _ = reply.send(share(&key, &session_id));
                    }
                    BrowserAction::TakeOver { session_id } => {
                        SHARED.with(|shared| {
                            shared
                                .borrow_mut()
                                .retain(|session, grant| session != &session_id || grant.tab != key)
                        });
                        let _ = WORKBENCH.with(|tabs| tabs.borrow().get(&key).map(WebView::focus));
                        let _ = reply.send(Ok(json!({"shared":false})));
                    }
                    action => {
                        let _ = reply.send(operate(&caller, &key, action));
                    }
                }
            }
        })
        .map_err(|_| "WORKBENCH_BROWSER_UNAVAILABLE")?;
    tokio::time::timeout(Duration::from_secs(15), receiver)
        .await
        .map_err(|_| "WORKBENCH_BROWSER_TIMEOUT")?
        .map_err(|_| "WORKBENCH_BROWSER_UNAVAILABLE")?
}

pub(super) fn close_all() {
    SHARED.with(|shared| shared.borrow_mut().clear());
    PREVIEW_ORIGINS.with(|origins| origins.borrow_mut().clear());
    PREVIEW_DIAGNOSTICS.with(|items| items.borrow_mut().clear());
    WORKBENCH.with(|tabs| tabs.borrow_mut().clear());
}

#[cfg(test)]
mod tests {
    use super::parse_address;

    #[test]
    fn workbench_address_excludes_host_schemes_and_embedded_credentials() {
        assert!(parse_address("http://127.0.0.1:3000/path").is_ok());
        assert!(parse_address("https://example.org/path").is_ok());
        for target in [
            "file:///C:/file.txt",
            "data:text/html,test",
            "tauri://localhost",
            "http://tauri.localhost/",
            "http://ipc.localhost./",
            "javascript:void(0)",
            "https://user:pass@example.org",
            "https://user@example.org",
        ] {
            assert!(parse_address(target).is_err());
        }
    }
}
