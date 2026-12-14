//! Single document, two containers. All native mutations run off the event loop.
use crate::capability::plugin::{PluginRegistryItem, PluginViewContribution, PluginViewMode};
use crate::channels::stream::supervisor::desktop_inbox::{self, Destination, Location};
use crate::store::local_runs::desktop_im_inbox::UnreadSummary;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock},
};
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, Webview};

#[derive(Clone, Serialize)]
pub(crate) struct ViewState {
    plugin_id: String,
    view_id: String,
    instance_id: String,
    presentation: PluginViewMode,
    visible: bool,
    dirty: bool,
    closed: bool,
    supported: Vec<PluginViewMode>,
}
#[derive(Clone)]
struct Instance {
    state: ViewState,
    bounds: Option<Bounds>,
}
static INSTANCES: OnceLock<Mutex<HashMap<String, Instance>>> = OnceLock::new();
static OPERATION: Mutex<()> = Mutex::new(());
static INBOX_LOCATIONS: OnceLock<Mutex<HashMap<String, Location>>> = OnceLock::new();
fn inbox_locations() -> &'static Mutex<HashMap<String, Location>> {
    INBOX_LOCATIONS.get_or_init(Mutex::default)
}
fn instances() -> &'static Mutex<HashMap<String, Instance>> {
    INSTANCES.get_or_init(Mutex::default)
}
pub(crate) fn is_managed(label: &str) -> bool {
    instances().lock().unwrap().values().any(|item| {
        super::ui::plugin_view_window_label(&item.state.plugin_id, &item.state.view_id) == label
    })
}
pub(crate) fn guard_exit() -> Result<(), String> {
    let dirty = instances()
        .lock()
        .unwrap()
        .values()
        .any(|item| item.state.dirty);
    if dirty {
        Err("插件中有未保存的更改，请先保存或取消编辑".into())
    } else {
        Ok(())
    }
}
pub(crate) fn guard_plugin_change(plugin_id: &str) -> Result<(), String> {
    if instances()
        .lock()
        .unwrap()
        .values()
        .any(|item| item.state.plugin_id == plugin_id && item.state.dirty)
    {
        Err("插件中有未保存的更改，请先保存或取消编辑".into())
    } else {
        Ok(())
    }
}
pub(crate) fn retire_plugin(app: AppHandle, plugin_id: String) {
    std::thread::spawn(move || {
        let _operation = OPERATION.lock().unwrap();
        let retired: Vec<_> = instances()
            .lock()
            .unwrap()
            .values()
            .filter(|item| item.state.plugin_id == plugin_id && !item.state.dirty)
            .cloned()
            .collect();
        for mut item in retired {
            let label =
                super::ui::plugin_view_window_label(&item.state.plugin_id, &item.state.view_id);
            if let Some(view) = app.get_webview(&label) {
                let _ = view.close();
            }
            for container in [&label, &format!("host-{label}")] {
                if let Some(window) = app.get_window(container) {
                    let _ = window.destroy();
                }
            }
            instances().lock().unwrap().remove(&item.state.instance_id);
            item.state.closed = true;
            item.state.visible = false;
            notify(&app, &item);
        }
    });
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Bounds {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}
impl Bounds {
    fn rect(&self, window: &tauri::Window) -> Result<tauri::Rect, String> {
        let size = window.inner_size().map_err(|e| e.to_string())?;
        if self.width == 0 || self.height == 0 || self.x >= size.width || self.y >= size.height {
            return Err("PLUGIN_VIEW_BOUNDS".into());
        }
        Ok(tauri::Rect {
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
pub(crate) enum HostRequest {
    Open {
        plugin_id: String,
        view_id: String,
        #[serde(default)]
        initial_presentation: Option<PluginViewMode>,
    },
    State {
        instance_id: String,
    },
    Place {
        instance_id: String,
        bounds: Option<Bounds>,
    },
    Detach {
        instance_id: String,
    },
    Attach {
        instance_id: String,
    },
    Focus {
        instance_id: String,
    },
    Reload {
        instance_id: String,
    },
    Close {
        instance_id: String,
    },
}
#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum SelfRequest {
    State {},
    Detach {},
    Attach {},
    Dirty { dirty: bool },
    Close {},
}

/// Container identity never confers main-page privileges on a child document.
fn trusted_main(view: &Webview) -> bool {
    view.url()
        .is_ok_and(|url| trusted_main_identity(view.label(), &url))
}
pub(crate) fn trusted_shell(view: &Webview) -> bool {
    view.label() == "main"
        && view
            .url()
            .is_ok_and(|url| trusted_main_identity("main", &url))
}

/// The approval popup may inspect and decide requests, but cannot change policy.
pub(crate) fn trusted_approval_view(view: &Webview) -> bool {
    trusted_shell(view)
        || view
            .url()
            .is_ok_and(|url| trusted_approval_identity(view.label(), &url))
}

fn trusted_approval_identity(label: &str, url: &url::Url) -> bool {
    label == "approval-popup"
        && url.path() == "/approval-popup.html"
        && trusted_main_identity("main", url)
}
fn trusted_main_identity(label: &str, url: &url::Url) -> bool {
    label == "main" && {
        (url.scheme() == "tauri" && url.host_str() == Some("localhost"))
            || (matches!(url.scheme(), "http" | "https")
                && url.host_str() == Some("tauri.localhost"))
    }
}

pub(crate) fn identity(
    view: &Webview,
) -> Result<(PluginRegistryItem, PluginViewContribution), String> {
    let url = view.url().map_err(|_| "PLUGIN_VIEW_IDENTITY")?;
    identity_from_document(view.label(), &url)
}

pub(crate) fn identity_from_document(
    label: &str,
    url: &url::Url,
) -> Result<(PluginRegistryItem, PluginViewContribution), String> {
    let mut path = url.path_segments().ok_or("PLUGIN_VIEW_IDENTITY")?;
    let plugin_id = path.next().ok_or("PLUGIN_VIEW_IDENTITY")?;
    let view_id = path.next().ok_or("PLUGIN_VIEW_IDENTITY")?;
    // Reject foreign documents before filesystem discovery, then clone only the
    // indexed owner. The snapshot still validates live manifest/permission state.
    if !super::plugin_view_shell::matches_view(label, url, plugin_id, view_id) {
        return Err("PLUGIN_VIEW_IDENTITY".into());
    }
    let snapshot = crate::capability::plugin::registry_snapshot().map_err(|e| e.to_string())?;
    let plugin = snapshot
        .plugin(plugin_id)
        .filter(|plugin| plugin.enabled)
        .ok_or("PLUGIN_VIEW_IDENTITY")?;
    let definition = plugin
        .views
        .iter()
        .find(|view| view.id == view_id)
        .ok_or("PLUGIN_VIEW_IDENTITY")?;
    Ok((plugin.clone(), definition.clone()))
}

fn notify(app: &AppHandle, item: &Instance) {
    if let Some(view) = app.get_webview(&super::ui::plugin_view_window_label(
        &item.state.plugin_id,
        &item.state.view_id,
    )) {
        let state = serde_json::to_string(&item.state).unwrap();
        let _ = view.eval(format!("window.__himindHostUpdate?.({state})"));
    }
    // Never broadcast the host state to other plugin documents.
    let _ = app.emit_to(
        tauri::EventTarget::webview("main"),
        "plugin-view-host-changed",
        &item.state,
    );
}
fn put(app: &AppHandle, item: Instance) -> ViewState {
    let state = item.state.clone();
    notify(app, &item);
    instances()
        .lock()
        .unwrap()
        .insert(state.instance_id.clone(), item);
    state
}
fn get(id: &str) -> Result<Instance, String> {
    instances()
        .lock()
        .unwrap()
        .get(id)
        .cloned()
        .ok_or_else(|| "PLUGIN_VIEW_UNAVAILABLE".into())
}
fn webview(app: &AppHandle, item: &Instance) -> Result<Webview, String> {
    let view = app
        .get_webview(&super::ui::plugin_view_window_label(
            &item.state.plugin_id,
            &item.state.view_id,
        ))
        .ok_or("PLUGIN_VIEW_UNAVAILABLE")?;
    if let Err(error) = identity(&view) {
        let _ = view.hide();
        if view.window().label() != "main" {
            let _ = view.window().hide();
        }
        return Err(error);
    }
    Ok(view)
}

// Creation returns before WebView2 has committed its first navigation. Only
// this host-owned initialization may wait through about:blank; IPC identity
// checks continue to reject it, and all later operations revalidate identity.
fn wait_initial_document(app: &AppHandle, plugin_id: &str, view_id: &str) -> Result<(), String> {
    let label = super::ui::plugin_view_window_label(plugin_id, view_id);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let view = app.get_webview(&label).ok_or("PLUGIN_VIEW_UNAVAILABLE")?;
        let current_url = view.url();
        if let Ok(ref url) = current_url {
            if super::plugin_view_shell::matches_view(&label, &url, plugin_id, view_id) {
                identity(&view).map_err(|_| "PLUGIN_VIEW_INITIALIZATION_IDENTITY")?;
                return Ok(());
            }
            if url.as_str() != "about:blank" {
                return Err(format!(
                    "PLUGIN_VIEW_INITIALIZATION_ORIGIN: {}",
                    url.origin().ascii_serialization()
                ));
            }
        }
        if std::time::Instant::now() >= deadline {
            return Err(format!(
                "PLUGIN_VIEW_INITIALIZATION_TIMEOUT: {current_url:?}"
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

fn migrate(
    app: &AppHandle,
    item: &mut Instance,
    target: PluginViewMode,
    focus: bool,
) -> Result<(), String> {
    if !item.state.supported.contains(&target) {
        return Err("PLUGIN_VIEW_PRESENTATION_UNSUPPORTED".into());
    }
    let view = webview(app, item)?;
    let main = app.get_window("main").ok_or("PLUGIN_VIEW_UNAVAILABLE")?;
    let detached = app
        .get_window(view.label())
        .ok_or("PLUGIN_VIEW_UNAVAILABLE")?;
    let embedded = if target == PluginViewMode::Embedded {
        Some(embedded_container(app, &view, &main)?)
    } else {
        app.get_window(&embedded_label(&view))
    };
    let destination = if target == PluginViewMode::Embedded {
        embedded.as_ref().ok_or("PLUGIN_VIEW_UNAVAILABLE")?
    } else {
        &detached
    };
    let source = view.window();
    let old_bounds = view.bounds().map_err(|e| e.to_string())?;
    let old_visible = item.state.visible;
    let old_mode = item.state.presentation;
    let result = (|| -> Result<(), String> {
        if target != old_mode {
            view.hide().map_err(|e| e.to_string())?;
            view.set_auto_resize(false).map_err(|e| e.to_string())?;
            view.reparent(destination).map_err(|e| e.to_string())?;
            verify_parent(&view, destination)?;
        }
        if target == PluginViewMode::Embedded {
            // Main must measure before revealing; no full-window flash.
            detached.hide().map_err(|e| e.to_string())?;
            destination.hide().map_err(|e| e.to_string())?;
            view.hide().map_err(|e| e.to_string())?;
        } else {
            if let Some(container) = &embedded {
                container.hide().map_err(|e| e.to_string())?;
            }
            let size = detached.inner_size().map_err(|e| e.to_string())?;
            view.set_bounds(tauri::Rect {
                position: PhysicalPosition::new(0, 0).into(),
                size: size.into(),
            })
            .map_err(|e| e.to_string())?;
            view.set_auto_resize(true).map_err(|e| e.to_string())?;
            detached.show().map_err(|e| e.to_string())?;
            view.show().map_err(|e| e.to_string())?;
        }
        Ok(())
    })();
    if let Err(error) = result {
        let rollback = (|| -> Result<(), String> {
            if source.label() != destination.label() {
                view.reparent(&source).map_err(|e| e.to_string())?;
                verify_parent(&view, &source)?;
                let _ = destination.hide();
            }
            view.set_bounds(old_bounds).map_err(|e| e.to_string())?;
            view.set_auto_resize(old_mode == PluginViewMode::Detached)
                .map_err(|e| e.to_string())?;
            if old_visible {
                source.show().map_err(|e| e.to_string())?;
                view.show().map_err(|e| e.to_string())?;
            } else {
                view.hide().map_err(|e| e.to_string())?;
                source.hide().map_err(|e| e.to_string())?;
            }
            Ok(())
        })();
        return Err(if rollback.is_ok() {
            error
        } else {
            format!("PLUGIN_VIEW_RECOVERY_REQUIRED: {error}")
        });
    }
    item.state.presentation = target;
    item.state.visible = target == PluginViewMode::Detached;
    if focus {
        let container = if target == PluginViewMode::Embedded {
            &main
        } else {
            &detached
        };
        let _ = container.unminimize();
        let _ = container.show();
        let _ = container.set_focus();
        if item.state.visible {
            let _ = view.set_focus();
        }
    }
    Ok(())
}

fn embedded_label(view: &Webview) -> String {
    format!("host-{}", view.label())
}
#[cfg(windows)]
fn raise_embedded(window: &tauri::Window) -> Result<(), String> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SetWindowPos, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    };
    let hwnd = window.hwnd().map_err(|e| e.to_string())?;
    // Native siblings have their own Z order; CSS cannot raise this container.
    if unsafe {
        SetWindowPos(
            hwnd.0 as _,
            std::ptr::null_mut(),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error().to_string());
    }
    Ok(())
}
#[cfg(not(windows))]
fn raise_embedded(_: &tauri::Window) -> Result<(), String> {
    Ok(())
}
#[cfg(windows)]
fn embedded_container(
    app: &AppHandle,
    view: &Webview,
    main: &tauri::Window,
) -> Result<tauri::Window, String> {
    let label = embedded_label(view);
    if let Some(window) = app.get_window(&label) {
        return Ok(window);
    }
    // Keep main's Tauri WebviewWindow contract: the plugin lives in its own
    // native child HWND. Adding a sibling directly to main breaks every existing
    // WebviewWindow command argument and get_webview_window("main") consumer.
    tauri::WindowBuilder::new(app, &label)
        .title("Plugin surface")
        .decorations(false)
        .visible(false)
        .skip_taskbar(true)
        .inner_size(1.0, 1.0)
        .parent_raw(main.hwnd().map_err(|e| e.to_string())?)
        .build()
        .map_err(|e| e.to_string())
}
#[cfg(not(windows))]
fn embedded_container(
    _: &AppHandle,
    _: &Webview,
    _: &tauri::Window,
) -> Result<tauri::Window, String> {
    Err("PLUGIN_VIEW_PRESENTATION_UNSUPPORTED".into())
}

#[cfg(windows)]
fn verify_parent(view: &Webview, target: &tauri::Window) -> Result<(), String> {
    let expected = target.hwnd().map_err(|e| e.to_string())?.0 as isize;
    let (tx, rx) = std::sync::mpsc::channel();
    view.with_webview(move |native| {
        let mut parent = Default::default();
        let result = unsafe { native.controller().ParentWindow(&mut parent) };
        // Wry owns an intermediate child HWND and reparents that HWND.
        let actual =
            unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetParent(parent.0 as _) }
                as isize;
        let _ = tx.send(result.is_ok() && actual == expected);
    })
    .map_err(|e| e.to_string())?;
    match rx.recv_timeout(std::time::Duration::from_secs(5)) {
        Ok(true) => Ok(()),
        _ => Err("PLUGIN_VIEW_PARENT".into()),
    }
}
#[cfg(not(windows))]
fn verify_parent(view: &Webview, target: &tauri::Window) -> Result<(), String> {
    if view.window().label() == target.label() {
        Ok(())
    } else {
        Err("PLUGIN_VIEW_PARENT".into())
    }
}

fn open(
    app: &AppHandle,
    plugin_id: &str,
    view_id: &str,
    intent: Option<PluginViewMode>,
    initial_presentation: Option<PluginViewMode>,
) -> Result<ViewState, String> {
    let (plugin, definition, _) = crate::capability::plugin::plugin_view_entry(plugin_id, view_id)
        .map_err(|e| e.to_string())?
        .ok_or("PLUGIN_VIEW_UNAVAILABLE")?;
    let existing = instances()
        .lock()
        .unwrap()
        .values()
        .find(|item| item.state.plugin_id == plugin_id && item.state.view_id == view_id)
        .cloned();
    if let Some(mut item) = existing {
        let view = webview(app, &item)?;
        if let Some(mode) = intent {
            migrate(app, &mut item, mode, true)?;
        } else if item.state.presentation == PluginViewMode::Detached {
            migrate(app, &mut item, PluginViewMode::Detached, true)?;
        } else {
            let _ = view.eval("void 0");
        }
        return Ok(put(app, item));
    }
    super::ui::create_plugin_view(app, plugin_id, view_id)
        .map_err(|error| format!("PLUGIN_VIEW_CREATE: {error}"))?;
    if let Err(error) = wait_initial_document(app, plugin_id, view_id) {
        // An asynchronous native creation error can leave only Tauri's table
        // entry behind. Retire that failed attempt so a later open may recover.
        if let Some(window) =
            app.get_window(&super::ui::plugin_view_window_label(plugin_id, view_id))
        {
            let _ = window.destroy();
        }
        return Err(error);
    }
    let label = super::ui::plugin_view_window_label(plugin_id, view_id);
    let mut item = Instance {
        state: ViewState {
            plugin_id: plugin.id,
            view_id: definition.id,
            instance_id: format!("view-{:032x}", rand::random::<u128>()),
            presentation: PluginViewMode::Detached,
            visible: true,
            dirty: false,
            closed: false,
            supported: if cfg!(windows) && definition.presentation.is_some() {
                vec![PluginViewMode::Embedded, PluginViewMode::Detached]
            } else {
                vec![PluginViewMode::Detached]
            },
        },
        bounds: None,
    };
    if let Some(options) = definition.presentation {
        let mode = intent.or(initial_presentation).unwrap_or(options.default);
        let mode = if item.state.supported.contains(&mode) {
            mode
        } else {
            PluginViewMode::Detached
        };
        migrate(app, &mut item, mode, mode == PluginViewMode::Detached)?;
    }
    Ok(put(app, item))
}

pub(crate) fn open_standalone(
    app: &AppHandle,
    plugin_id: &str,
    view_id: &str,
) -> Result<(), String> {
    let _operation = OPERATION.try_lock().map_err(|_| "PLUGIN_VIEW_BUSY")?;
    open(
        app,
        plugin_id,
        view_id,
        Some(PluginViewMode::Detached),
        None,
    )
    .map(|_| ())
}

fn run(app: &AppHandle, request: HostRequest) -> Result<ViewState, String> {
    let _operation = OPERATION.try_lock().map_err(|_| "PLUGIN_VIEW_BUSY")?;
    let id = match &request {
        HostRequest::Open {
            plugin_id,
            view_id,
            initial_presentation,
        } => return open(app, plugin_id, view_id, None, *initial_presentation),
        HostRequest::State { instance_id }
        | HostRequest::Place { instance_id, .. }
        | HostRequest::Detach { instance_id }
        | HostRequest::Attach { instance_id }
        | HostRequest::Focus { instance_id }
        | HostRequest::Reload { instance_id }
        | HostRequest::Close { instance_id } => instance_id,
    };
    let mut item = get(id)?;
    let view = webview(app, &item)?;
    let activate = matches!(request, HostRequest::Attach { .. });
    match request {
        HostRequest::Detach { .. } => migrate(app, &mut item, PluginViewMode::Detached, true)?,
        HostRequest::Attach { .. } => migrate(app, &mut item, PluginViewMode::Embedded, true)?,
        HostRequest::Place { bounds, .. } => {
            if item.state.presentation == PluginViewMode::Embedded {
                if let Some(bounds) = bounds {
                    let main = app.get_window("main").ok_or("PLUGIN_VIEW_UNAVAILABLE")?;
                    let rect = bounds.rect(&main)?;
                    let container = view.window();
                    container
                        .set_position(rect.position)
                        .map_err(|e| e.to_string())?;
                    container.set_size(rect.size).map_err(|e| e.to_string())?;
                    view.set_bounds(tauri::Rect {
                        position: PhysicalPosition::new(0, 0).into(),
                        size: rect.size,
                    })
                    .map_err(|e| e.to_string())?;
                    container.show().map_err(|e| e.to_string())?;
                    raise_embedded(&container)?;
                    view.show().map_err(|e| e.to_string())?;
                    item.bounds = Some(bounds);
                    item.state.visible = true;
                } else {
                    view.hide().map_err(|e| e.to_string())?;
                    let _ = view.window().hide();
                    item.state.visible = false;
                }
            }
        }
        HostRequest::Focus { .. } => {
            let _ = view.window().unminimize();
            let _ = view.window().show();
            let _ = view.window().set_focus();
            if item.state.visible {
                let _ = view.set_focus();
            }
        }
        HostRequest::Reload { .. } => {
            if item.state.dirty {
                return Err("PLUGIN_VIEW_DIRTY".into());
            }
            view.reload().map_err(|e| e.to_string())?;
        }
        HostRequest::Close { .. } => {
            if item.state.dirty {
                return Err("PLUGIN_VIEW_DIRTY".into());
            }
            view.close().map_err(|e| e.to_string())?;
            if let Some(window) = app.get_window(&embedded_label(&view)) {
                let _ = window.destroy();
            }
            if let Some(window) = app.get_window(view.label()) {
                let _ = window.destroy();
            }
            instances().lock().unwrap().remove(&item.state.instance_id);
            item.state.visible = false;
            item.state.closed = true;
            notify(app, &item);
            return Ok(item.state);
        }
        _ => {}
    }
    let state = put(app, item);
    if activate {
        let _ = app.emit_to(
            tauri::EventTarget::webview("main"),
            "plugin-view-host-activate",
            &state,
        );
    }
    Ok(state)
}

#[tauri::command]
pub(crate) async fn plugin_view_host(
    view: Webview,
    app: AppHandle,
    request: HostRequest,
) -> Result<ViewState, String> {
    if !trusted_main(&view) {
        return Err("PLUGIN_VIEW_IDENTITY".into());
    }
    tauri::async_runtime::spawn_blocking(move || run(&app, request))
        .await
        .map_err(|e| e.to_string())?
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum InboxRequest {
    Unread,
    Messages {
        before: Option<i64>,
    },
    Outcomes,
    Open {
        request_id: String,
        destination: Destination,
    },
}

#[tauri::command]
pub(crate) async fn desktop_im_inbox(
    view: Webview,
    app: AppHandle,
    request: InboxRequest,
) -> Result<serde_json::Value, String> {
    if !trusted_main(&view) {
        return Err("PLUGIN_VIEW_IDENTITY".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let encode = |error: Box<dyn std::error::Error>| error.to_string();
        match request {
            InboxRequest::Unread => {
                let summary: UnreadSummary = desktop_inbox::unread().map_err(encode)?;
                serde_json::to_value(summary).map_err(|error| error.to_string())
            }
            InboxRequest::Messages { before } => {
                let page = desktop_inbox::page(before).map_err(encode)?;
                serde_json::to_value(page).map_err(|error| error.to_string())
            }
            InboxRequest::Outcomes => {
                let outcomes = desktop_inbox::outcomes().map_err(encode)?;
                serde_json::to_value(outcomes).map_err(|error| error.to_string())
            }
            InboxRequest::Open {
                request_id,
                destination,
            } => {
                let (owner, view_id, location) =
                    desktop_inbox::locate(&request_id, destination).map_err(encode)?;
                let _operation = OPERATION.try_lock().map_err(|_| "PLUGIN_VIEW_BUSY")?;
                let state = open(&app, &owner, &view_id, None, None)?;
                let label = super::ui::plugin_view_window_label(&owner, &view_id);
                let document = webview(&app, &get(&state.instance_id)?)?;
                // The view explicitly claims the location, including on a cold open.
                // The eval is a wake-up and carries no account, message or draft data.
                if !document.url().is_ok_and(|url| {
                    super::plugin_view_shell::matches_view(&label, &url, &owner, &view_id)
                }) {
                    return Err("PLUGIN_VIEW_IDENTITY".into());
                }
                inbox_locations().lock().unwrap().insert(label, location);
                document
                    .eval("window.dispatchEvent(new Event('himind:inbox-location'))")
                    .map_err(|error| error.to_string())?;
                if state.presentation == PluginViewMode::Embedded {
                    let _ = app.emit_to(
                        tauri::EventTarget::webview("main"),
                        "plugin-view-host-activate",
                        &state,
                    );
                }
                Ok(serde_json::Value::Null)
            }
        }
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn take_desktop_im_location(view: Webview) -> Result<Option<Location>, String> {
    let label = view.label().to_owned();
    let url = view.url().map_err(|_| "PLUGIN_VIEW_IDENTITY")?;
    tauri::async_runtime::spawn_blocking(move || {
        let (owner, contribution) = identity_from_document(&label, &url)?;
        let Some(location) = inbox_locations().lock().unwrap().remove(&label) else {
            return Ok(None);
        };
        let (expected_owner, expected_view, location) =
            desktop_inbox::locate(&location.request_id, location.destination)
                .map_err(|error| error.to_string())?;
        if owner.id != expected_owner || contribution.id != expected_view {
            return Err("PLUGIN_VIEW_IDENTITY".into());
        }
        Ok(Some(location))
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn plugin_view_self(
    view: Webview,
    app: AppHandle,
    request: SelfRequest,
) -> Result<ViewState, String> {
    let (plugin, definition) = identity(&view)?;
    let item = instances()
        .lock()
        .unwrap()
        .values()
        .find(|item| item.state.plugin_id == plugin.id && item.state.view_id == definition.id)
        .cloned()
        .ok_or("PLUGIN_VIEW_UNAVAILABLE")?;
    let id = item.state.instance_id;
    tauri::async_runtime::spawn_blocking(move || match request {
        SelfRequest::Dirty { dirty } => {
            let _operation = OPERATION.lock().unwrap();
            let mut item = get(&id)?;
            item.state.dirty = dirty;
            Ok(put(&app, item))
        }
        SelfRequest::State {} => run(&app, HostRequest::State { instance_id: id }),
        SelfRequest::Detach {} => run(&app, HostRequest::Detach { instance_id: id }),
        SelfRequest::Attach {} => run(&app, HostRequest::Attach { instance_id: id }),
        SelfRequest::Close {} => run(&app, HostRequest::Close { instance_id: id }),
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Closing the detached container parks the same document in main, without focus.
pub(crate) fn close_container(app: AppHandle, label: String) -> bool {
    let item = instances()
        .lock()
        .unwrap()
        .values()
        .find(|item| {
            super::ui::plugin_view_window_label(&item.state.plugin_id, &item.state.view_id) == label
        })
        .cloned();
    let Some(mut item) = item else { return false };
    std::thread::spawn(move || {
        let _operation = OPERATION.lock().unwrap();
        if item.state.supported.contains(&PluginViewMode::Embedded) {
            if migrate(&app, &mut item, PluginViewMode::Embedded, false).is_ok() {
                put(&app, item);
            }
        } else if !item.state.dirty {
            if let Some(view) = app.get_webview(&label) {
                let _ = view.close();
            }
            if let Some(window) = app.get_window(&label) {
                let _ = window.destroy();
            }
            instances().lock().unwrap().remove(&item.state.instance_id);
            item.state.closed = true;
            item.state.visible = false;
            notify(&app, &item);
        }
    });
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn indexed_document_identity_revalidates_view_disable_and_live_manifest() {
        let _guard = crate::store::paths::test_env_lock();
        let root = std::env::temp_dir().join(format!("indexed-view-{}", rand::random::<u64>()));
        let directory = root.join("plugins/com.test.indexed/current");
        std::fs::create_dir_all(directory.join("ui")).unwrap();
        let previous = std::env::var_os("HIMIND_AGENT_HOME");
        struct Restore(Option<std::ffi::OsString>);
        impl Drop for Restore {
            fn drop(&mut self) {
                if let Some(value) = self.0.take() {
                    std::env::set_var("HIMIND_AGENT_HOME", value);
                } else {
                    std::env::remove_var("HIMIND_AGENT_HOME");
                }
            }
        }
        let _restore = Restore(previous);
        std::env::set_var("HIMIND_AGENT_HOME", &root);
        let path = directory.join("plugin.json");
        let mut manifest = serde_json::json!({"id":"com.test.indexed","name":"indexed","version":"1.0.0","entry":"plugin.exe","runtime":"process-jsonrpc-stdio","storage":"managed-v1","permissions":[],"capabilities":[],"contributes":{"views":[{"id":"main","title":"view","entry":"ui/index.html"}]}});
        std::fs::write(&path, serde_json::to_vec(&manifest).unwrap()).unwrap();
        std::fs::write(directory.join("plugin.exe"), b"not executed").unwrap();
        std::fs::write(directory.join("ui/index.html"), b"fixture").unwrap();
        let url = url::Url::parse("http://plugin-ui.localhost/com.test.indexed/main/ui/index.html")
            .unwrap();
        let label = super::super::ui::plugin_view_window_label("com.test.indexed", "main");
        assert!(identity_from_document(&label, &url).is_ok());
        assert!(identity_from_document("main", &url).is_err());
        assert!(identity_from_document(
            &label,
            &url::Url::parse("https://foreign.test/com.test.indexed/main/ui/index.html").unwrap()
        )
        .is_err());
        std::fs::write(directory.parent().unwrap().join("disabled"), b"").unwrap();
        assert!(identity_from_document(&label, &url).is_err());
        std::fs::remove_file(directory.parent().unwrap().join("disabled")).unwrap();
        manifest["contributes"]["views"][0]["id"] = serde_json::json!("other");
        std::fs::write(&path, serde_json::to_vec(&manifest).unwrap()).unwrap();
        assert!(identity_from_document(&label, &url).is_err());
        let _ = std::fs::remove_dir_all(root);
    }
    #[test]
    fn host_protocol_rejects_arbitrary_targets_and_invalid_bounds() {
        assert!(serde_json::from_value::<HostRequest>(serde_json::json!({"action":"open","plugin_id":"p","view_id":"v","url":"https://evil.test"})).is_err());
        assert!(serde_json::from_value::<HostRequest>(serde_json::json!({"action":"place","instance_id":"x","bounds":{"x":-1,"y":0,"width":2,"height":3}})).is_err());
        assert!(serde_json::from_value::<SelfRequest>(
            serde_json::json!({"action":"attach","instance_id":"other"})
        )
        .is_err());
        assert!(serde_json::from_value::<SelfRequest>(
            serde_json::json!({"action":"dirty","dirty":true})
        )
        .is_ok());
    }
    #[test]
    fn open_accepts_only_supported_initial_presentation_values() {
        let mut request = serde_json::json!({"action":"open","plugin_id":"p","view_id":"v"});
        assert!(matches!(
            serde_json::from_value::<HostRequest>(request.clone()).unwrap(),
            HostRequest::Open {
                initial_presentation: None,
                ..
            }
        ));
        request["initial_presentation"] = serde_json::json!("embedded");
        assert!(matches!(
            serde_json::from_value::<HostRequest>(request.clone()).unwrap(),
            HostRequest::Open {
                initial_presentation: Some(PluginViewMode::Embedded),
                ..
            }
        ));
        request["initial_presentation"] = serde_json::json!("floating");
        assert!(serde_json::from_value::<HostRequest>(request).is_err());
    }
    #[test]
    fn main_container_does_not_grant_plugin_the_main_identity() {
        let main = url::Url::parse("http://tauri.localhost/index.html").unwrap();
        let plugin =
            url::Url::parse("http://plugin-ui.localhost/com.test/main/ui/index.html").unwrap();
        assert!(trusted_main_identity("main", &main));
        assert!(!trusted_main_identity("plugin-view-com.test-main", &main));
        assert!(!trusted_main_identity("main", &plugin));
        assert!(!trusted_main_identity(
            "main",
            &url::Url::parse("https://example.com/").unwrap()
        ));
    }

    #[test]
    fn approval_popup_requires_the_host_document_and_label() {
        let popup = url::Url::parse("http://tauri.localhost/approval-popup.html").unwrap();
        assert!(trusted_approval_identity("approval-popup", &popup));
        assert!(!trusted_approval_identity(
            "plugin-view-com.test-main",
            &popup
        ));
        for url in [
            "http://plugin-ui.localhost/approval-popup.html",
            "https://evil.test/approval-popup.html",
            "http://tauri.localhost/index.html",
        ] {
            assert!(!trusted_approval_identity(
                "approval-popup",
                &url::Url::parse(url).unwrap()
            ));
        }
    }
    #[test]
    fn plugin_view_presentation_is_optional_and_finite() {
        let legacy = serde_json::json!({"id":"x","title":"x","entry":"ui/index.html"});
        assert!(
            serde_json::from_value::<PluginViewContribution>(legacy.clone())
                .unwrap()
                .presentation
                .is_none()
        );
        let mut adapted = legacy;
        for mode in ["embedded", "detached"] {
            adapted["presentation"] = serde_json::json!({"default":mode});
            assert!(serde_json::from_value::<PluginViewContribution>(adapted.clone()).is_ok());
        }
        adapted["presentation"] = serde_json::json!({"default":"floating"});
        assert!(serde_json::from_value::<PluginViewContribution>(adapted).is_err());
    }
}
