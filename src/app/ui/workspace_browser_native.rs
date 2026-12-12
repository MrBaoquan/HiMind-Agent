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
    Navigate { url: String, bounds: Bounds },
    Show { bounds: Bounds },
    Hide,
    Close,
    State,
    Back,
    Forward,
    Reload,
    Focus,
    Zoom { percent: u16 },
    Find { text: String, backwards: bool },
    Capture,
    Element { url: String, x: f64, y: f64 },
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

fn create(window: &tauri::WebviewWindow, bounds: Rect) -> Result<WebView, String> {
    let directory = crate::store::paths::agent_home().join("workbench-webview");
    std::fs::create_dir_all(&directory).map_err(|_| "WORKBENCH_BROWSER_PROFILE")?;
    let mut context = WebContext::new(Some(directory));
    // This child has no Tauri manager, initialization scripts, custom schemes or IPC handler.
    let view = WebViewBuilder::new_with_web_context(&mut context)
        .with_bounds(bounds)
        .with_visible(false)
        .with_devtools(false)
        .with_navigation_handler(|url| parse_address(&url).is_ok())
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
            .SetIsWebMessageEnabled(false)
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
    if let BrowserAction::Navigate { url, bounds } = action {
        let target = parse_address(&url)?;
        let bounds = bounds.rect(window)?;
        let needs_view = WORKBENCH.with(|tabs| {
            let tabs = tabs.borrow();
            if tabs.len() >= 12 && !tabs.contains_key(key) {
                return Err("WORKBENCH_BROWSER_TAB_LIMIT".to_owned());
            }
            Ok(!tabs.contains_key(key))
        })?;
        if needs_view {
            let view = create(window, bounds)?;
            WORKBENCH.with(|tabs| tabs.borrow_mut().insert(key.to_owned(), view));
        }
        return WORKBENCH.with(|tabs| {
            let tabs = tabs.borrow();
            let view = tabs.get(key).ok_or("WORKBENCH_BROWSER_CLOSED")?;
            view.load_url(target.as_str())
                .map_err(|_| "WORKBENCH_BROWSER_NAVIGATION")?;
            show(key, view, bounds, &tabs)?;
            state(view)
        });
    }
    WORKBENCH.with(|tabs| {
        let mut tabs = tabs.borrow_mut();
        if matches!(action, BrowserAction::Close) {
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
            BrowserAction::Reload => view.reload().map_err(|_| "WORKBENCH_BROWSER_NAVIGATION")?,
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
            BrowserAction::Close
            | BrowserAction::Navigate { .. }
            | BrowserAction::Capture
            | BrowserAction::Element { .. } => unreachable!(),
        }
        state(view)
    })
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

fn inspect_element(tab: &str, url: String, x: f64, y: f64, reply: BrowserReply) {
    WORKBENCH.with(|tabs| {
        let tabs = tabs.borrow();
        let Some(view) = tabs.get(tab) else {
            let _ = reply.send(Err("WORKBENCH_BROWSER_CLOSED".into()));
            return;
        };
        if !(0.0..=1.0).contains(&x) || !(0.0..=1.0).contains(&y)
            || view.url().as_deref().ok() != Some(url.as_str())
        {
            let _ = reply.send(Err("WORKBENCH_BROWSER_CAPTURE_STALE".into()));
            return;
        }
        let script = format!(r#"(() => {{
            const node = document.elementFromPoint(innerWidth * {x}, innerHeight * {y});
            if (!node) return null;
            const box = node.getBoundingClientRect();
            return {{
                tag: node.localName.slice(0, 40),
                role: (node.getAttribute('role') || '').slice(0, 80),
                label: (node.getAttribute('aria-label') || node.textContent || '').trim().slice(0, 300),
                box: [box.left / innerWidth, box.top / innerHeight, box.width / innerWidth, box.height / innerHeight]
            }};
        }})()"#);
        let reply = std::sync::Mutex::new(Some(reply));
        let _ = view.evaluate_script_with_callback(&script, move |raw| {
            let value = serde_json::from_str::<Value>(&raw).map_err(|_| "WORKBENCH_BROWSER_ELEMENT".into());
            if let Some(reply) = reply.lock().ok().and_then(|mut pending| pending.take()) {
                let _ = reply.send(value);
            }
        });
    });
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
    let (reply, receiver) = tokio::sync::oneshot::channel();
    let caller = window.clone();
    window
        .run_on_main_thread(move || {
            if !reply.is_closed() {
                match action {
                    BrowserAction::Capture => capture(&key, reply),
                    BrowserAction::Element { url, x, y } => inspect_element(&key, url, x, y, reply),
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
