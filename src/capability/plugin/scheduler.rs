//! Bounded admission with per-plugin fairness and host-owned invocation context.
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet, VecDeque},
    error::Error,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Condvar, Mutex, OnceLock,
    },
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Priority {
    Interactive,
    Background,
}
#[derive(Clone, Debug)]
pub(crate) struct Control {
    root: String,
    cancelled: Arc<AtomicBool>,
    deadline: Arc<Mutex<Option<Instant>>>,
    priority: Priority,
}
impl Control {
    pub(crate) fn new(priority: Priority) -> Self {
        Self {
            root: super::next_request_id(),
            cancelled: Arc::new(AtomicBool::new(false)),
            deadline: Arc::new(Mutex::new(None)),
            priority,
        }
    }
    pub(crate) fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }
    fn child(&self) -> Self {
        Self {
            root: self.root.clone(),
            cancelled: self.cancelled.clone(),
            priority: self.priority,
            deadline: Arc::new(Mutex::new(
                *self
                    .deadline
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()),
            )),
        }
    }
    pub(crate) fn check(&self) -> Result<(), String> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err("plugin invocation canceled".into());
        }
        if self
            .deadline
            .lock()
            .map_err(|_| "plugin deadline poisoned")?
            .is_some_and(|at| Instant::now() >= at)
        {
            return Err("plugin invocation deadline exceeded".into());
        }
        Ok(())
    }
}
#[derive(Clone)]
struct Hints {
    id: String,
    control: Control,
}
thread_local! {static HINTS:RefCell<Option<Hints>>=const {RefCell::new(None)};}
pub(crate) struct InvocationScope(Option<Hints>);
impl InvocationScope {
    pub(crate) fn enter(id: &str, priority: Priority, control: Option<Control>) -> Self {
        Self(HINTS.with(|slot| {
            let control = control
                .or_else(|| slot.borrow().as_ref().map(|hint| hint.control.clone()))
                .map(|control| control.child())
                .unwrap_or_else(|| Control::new(priority));
            slot.replace(Some(Hints {
                id: id.into(),
                control,
            }))
        }))
    }
}
impl Drop for InvocationScope {
    fn drop(&mut self) {
        HINTS.with(|slot| slot.replace(self.0.take()));
    }
}
pub(crate) fn check_cancelled() -> Result<(), Box<dyn Error>> {
    current_control().map_or(Ok(()), |control| control.check().map_err(Into::into))
}
pub(crate) fn current_control() -> Option<Control> {
    HINTS.with(|slot| slot.borrow().as_ref().map(|hint| hint.control.clone()))
}
pub(super) fn ensure_scope() -> Option<InvocationScope> {
    if current_control().is_some() {
        None
    } else {
        Some(InvocationScope::enter(
            &super::next_request_id(),
            Priority::Background,
            None,
        ))
    }
}
pub(super) fn remaining(maximum: Duration) -> Result<Duration, Box<dyn Error>> {
    check_cancelled()?;
    let Some(control) = current_control() else {
        return Ok(maximum);
    };
    let deadline = *control
        .deadline
        .lock()
        .map_err(|_| "plugin deadline poisoned")?;
    Ok(deadline.map_or(maximum, |at| {
        at.saturating_duration_since(Instant::now()).min(maximum)
    }))
}
#[derive(Clone)]
struct Waiter {
    ticket: u64,
    plugin: String,
    priority: Priority,
    queued: Instant,
    root: String,
}
struct Active {
    plugin: String,
    suspended: bool,
    root: String,
    priority: Priority,
}
#[derive(Default)]
struct State {
    next: u64,
    active: HashMap<String, Active>,
    queue: VecDeque<Waiter>,
    interactive_streak: u8,
}
pub(crate) struct Scheduler {
    state: Mutex<State>,
    changed: Condvar,
    global: usize,
    per_plugin: usize,
    max_queue: usize,
}
impl Scheduler {
    pub(super) fn new(global: usize) -> Self {
        Self {
            state: Mutex::default(),
            changed: Condvar::new(),
            global,
            per_plugin: 4.min(global).max(1),
            max_queue: 128,
        }
    }
    fn can_run(&self, state: &State, plugin: &str, root: &str, priority: Priority) -> bool {
        let roots: HashSet<_> = state
            .active
            .values()
            .map(|item| item.root.as_str())
            .collect();
        if !roots.contains(root) && roots.len() >= self.global {
            return false;
        }
        // Long observations are background work. Keep one runnable slot for
        // editing/cancel commands even if several views watch jobs at once.
        if priority == Priority::Background
            && self.global > 1
            && state
                .active
                .values()
                .filter(|item| !item.suspended && item.priority == Priority::Background)
                .count()
                >= self.global - 1
        {
            return false;
        }
        if priority == Priority::Background
            && self.per_plugin > 1
            && state
                .active
                .values()
                .filter(|item| {
                    !item.suspended
                        && item.plugin == plugin
                        && item.priority == Priority::Background
                })
                .count()
                >= self.per_plugin - 1
        {
            return false;
        }
        state.active.values().filter(|item| !item.suspended).count() < self.global
            && state
                .active
                .values()
                .filter(|item| !item.suspended && item.plugin == plugin)
                .count()
                < self.per_plugin
    }
    fn chosen(&self, state: &State) -> Option<u64> {
        let eligible = state
            .queue
            .iter()
            .filter(|item| self.can_run(state, &item.plugin, &item.root, item.priority));
        // Aging and a short interactive burst keep background calls progressing.
        let background = eligible
            .clone()
            .find(|item| item.priority == Priority::Background);
        if let Some(item) = background.filter(|item| {
            state.interactive_streak >= 3 || item.queued.elapsed() >= Duration::from_millis(500)
        }) {
            return Some(item.ticket);
        }
        eligible
            .clone()
            .find(|item| item.priority == Priority::Interactive)
            .or_else(|| eligible.into_iter().next())
            .map(|item| item.ticket)
    }
    pub(super) fn acquire(
        self: &Arc<Self>,
        plugin: &str,
        id: String,
        priority: Priority,
        timeout: Duration,
        cancelled: impl Fn() -> bool,
    ) -> Result<Permit, String> {
        self.acquire_with_root(plugin, id.clone(), id, priority, timeout, cancelled)
    }
    fn acquire_with_root(
        self: &Arc<Self>,
        plugin: &str,
        id: String,
        root: String,
        priority: Priority,
        timeout: Duration,
        cancelled: impl Fn() -> bool,
    ) -> Result<Permit, String> {
        let deadline = Instant::now() + timeout;
        let mut state = self.state.lock().map_err(|_| "plugin scheduler poisoned")?;
        if state.queue.len() >= self.max_queue {
            return Err("plugin invocation queue is full".into());
        }
        state.next += 1;
        let ticket = state.next;
        state.queue.push_back(Waiter {
            ticket,
            plugin: plugin.into(),
            priority,
            queued: Instant::now(),
            root: root.clone(),
        });
        loop {
            if cancelled() || Instant::now() >= deadline {
                state.queue.retain(|item| item.ticket != ticket);
                self.changed.notify_all();
                return Err(if cancelled() {
                    "plugin invocation canceled"
                } else {
                    "plugin invocation queue deadline exceeded"
                }
                .into());
            }
            if self.chosen(&state) == Some(ticket) {
                state.queue.retain(|item| item.ticket != ticket);
                if state.active.contains_key(&id) {
                    return Err("duplicate active plugin invocation identity".into());
                }
                state.active.insert(
                    id.clone(),
                    Active {
                        plugin: plugin.into(),
                        suspended: false,
                        root: root.clone(),
                        priority,
                    },
                );
                state.interactive_streak = if priority == Priority::Interactive {
                    state.interactive_streak.saturating_add(1)
                } else {
                    0
                };
                return Ok(Permit {
                    scheduler: Arc::clone(self),
                    id,
                });
            }
            state = self
                .changed
                .wait_timeout(state, Duration::from_millis(20))
                .map_err(|_| "plugin scheduler poisoned")?
                .0;
        }
    }
}
pub(crate) struct Permit {
    scheduler: Arc<Scheduler>,
    id: String,
}
impl Drop for Permit {
    fn drop(&mut self) {
        if let Ok(mut state) = self.scheduler.state.lock() {
            state.active.remove(&self.id);
            self.scheduler.changed.notify_all();
        }
    }
}
static SCHEDULER: OnceLock<Arc<Scheduler>> = OnceLock::new();
static VIEW_REQUESTS: OnceLock<Mutex<HashMap<(String, String), Control>>> = OnceLock::new();
pub(crate) struct ViewRequest {
    owner: String,
    id: String,
    pub control: Control,
}
impl ViewRequest {
    pub(crate) fn register(owner: &str, id: &str) -> Result<Self, String> {
        if id.is_empty()
            || id.len() > 128
            || !id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
        {
            return Err("invalid plugin view request id".into());
        }
        let mut requests = VIEW_REQUESTS
            .get_or_init(Mutex::default)
            .lock()
            .map_err(|_| "plugin request registry poisoned")?;
        if requests.len() >= 256 || requests.contains_key(&(owner.into(), id.into())) {
            return Err("plugin view request capacity or duplicate id".into());
        }
        let control = Control::new(Priority::Interactive);
        requests.insert((owner.into(), id.into()), control.clone());
        Ok(Self {
            owner: owner.into(),
            id: id.into(),
            control,
        })
    }
}
impl Drop for ViewRequest {
    fn drop(&mut self) {
        self.control.cancel();
        if let Ok(mut requests) = VIEW_REQUESTS.get_or_init(Mutex::default).lock() {
            requests.remove(&(self.owner.clone(), self.id.clone()));
        }
    }
}
pub(crate) fn cancel_view_request(owner: &str, id: &str) -> bool {
    VIEW_REQUESTS
        .get_or_init(Mutex::default)
        .lock()
        .ok()
        .and_then(|requests| requests.get(&(owner.into(), id.into())).cloned())
        .is_some_and(|control| {
            control.cancel();
            true
        })
}
fn shared() -> Arc<Scheduler> {
    Arc::clone(SCHEDULER.get_or_init(|| Arc::new(Scheduler::new(*super::MAX_PLUGIN_INVOCATIONS))))
}
pub(super) fn acquire(
    plugin: &str,
    timeout: Duration,
    observation: bool,
) -> Result<Permit, String> {
    let hints = HINTS
        .with(|slot| slot.borrow().clone())
        .unwrap_or_else(|| Hints {
            id: super::next_request_id(),
            control: Control::new(Priority::Background),
        });
    {
        let mut deadline = hints
            .control
            .deadline
            .lock()
            .map_err(|_| "plugin deadline poisoned")?;
        let at = Instant::now() + timeout;
        *deadline = Some(deadline.map_or(at, |existing| existing.min(at)));
    }
    shared().acquire_with_root(
        plugin,
        hints.id,
        hints.control.root.clone(),
        if observation {
            Priority::Background
        } else {
            hints.control.priority
        },
        timeout.min(Duration::from_secs(10)),
        || hints.control.check().is_err(),
    )
}

/// A broker parent waiting synchronously for a child must lend its admission
/// slot. Otherwise eight waiting parents can starve all eight children.
pub(crate) struct Suspension {
    scheduler: Arc<Scheduler>,
    id: String,
    was_suspended: bool,
    control: Option<Control>,
}
pub(crate) fn suspend(id: &str, control: Option<Control>) -> Suspension {
    let scheduler = shared();
    let mut was_suspended = false;
    if let Ok(mut state) = scheduler.state.lock() {
        if let Some(active) = state.active.get_mut(id) {
            if !active.suspended {
                active.suspended = true;
                was_suspended = true;
                scheduler.changed.notify_all();
            }
        }
    }
    Suspension {
        scheduler,
        id: id.into(),
        was_suspended,
        control,
    }
}
impl Drop for Suspension {
    fn drop(&mut self) {
        if !self.was_suspended {
            return;
        }
        let Ok(mut state) = self.scheduler.state.lock() else {
            return;
        };
        loop {
            if self
                .control
                .as_ref()
                .is_some_and(|control| control.check().is_err())
            {
                return;
            }
            let Some(active) = state.active.get(&self.id) else {
                return;
            };
            let plugin = active.plugin.clone();
            let root = active.root.clone();
            if self
                .scheduler
                .can_run(&state, &plugin, &root, active.priority)
            {
                state.active.get_mut(&self.id).unwrap().suspended = false;
                return;
            }
            match self
                .scheduler
                .changed
                .wait_timeout(state, Duration::from_millis(20))
            {
                Ok(next) => state = next.0,
                Err(_) => return,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn plugin_quota_keeps_other_plugins_and_interactive_work_reachable() {
        let scheduler = Arc::new(Scheduler::new(8));
        let mut calls = vec![];
        for index in 0..3 {
            calls.push(
                scheduler
                    .acquire(
                        "busy",
                        index.to_string(),
                        Priority::Background,
                        Duration::from_secs(1),
                        || false,
                    )
                    .unwrap(),
            );
        }
        let other = scheduler
            .acquire(
                "other",
                "interactive".into(),
                Priority::Interactive,
                Duration::from_millis(100),
                || false,
            )
            .unwrap();
        assert!(scheduler
            .acquire(
                "busy",
                "cancelled".into(),
                Priority::Background,
                Duration::from_secs(1),
                || true
            )
            .is_err());
        drop(other);
        drop(calls);
        assert!(scheduler.state.lock().unwrap().active.is_empty());
    }
    #[test]
    fn priority_ages_background_and_queue_timeout_removes_request() {
        let scheduler = Arc::new(Scheduler::new(1));
        let first = scheduler
            .acquire(
                "a",
                "first".into(),
                Priority::Background,
                Duration::from_secs(1),
                || false,
            )
            .unwrap();
        assert!(scheduler
            .acquire(
                "a",
                "timeout".into(),
                Priority::Interactive,
                Duration::from_millis(20),
                || false
            )
            .is_err());
        assert!(scheduler.state.lock().unwrap().queue.is_empty());
        drop(first);
        let mut state = State::default();
        state.queue.push_back(Waiter {
            ticket: 1,
            plugin: "a".into(),
            priority: Priority::Background,
            queued: Instant::now() - Duration::from_secs(1),
            root: "background".into(),
        });
        state.queue.push_back(Waiter {
            ticket: 2,
            plugin: "b".into(),
            priority: Priority::Interactive,
            queued: Instant::now(),
            root: "interactive".into(),
        });
        assert_eq!(scheduler.chosen(&state), Some(1));
    }
    #[test]
    fn nested_parent_lends_its_only_slot_without_child_deadlock() {
        let scheduler = Arc::new(Scheduler::new(1));
        let parent = scheduler
            .acquire(
                "parent",
                "parent".into(),
                Priority::Background,
                Duration::from_secs(1),
                || false,
            )
            .unwrap();
        scheduler
            .state
            .lock()
            .unwrap()
            .active
            .get_mut("parent")
            .unwrap()
            .suspended = true;
        let loan = Suspension {
            scheduler: Arc::clone(&scheduler),
            id: "parent".into(),
            was_suspended: true,
            control: None,
        };
        let child = scheduler
            .acquire_with_root(
                "child",
                "child".into(),
                "parent".into(),
                Priority::Interactive,
                Duration::from_millis(100),
                || false,
            )
            .unwrap();
        drop(child);
        drop(loan);
        assert!(!scheduler.state.lock().unwrap().active["parent"].suspended);
        drop(parent);
    }
    #[test]
    fn cancellation_is_owner_scoped_and_inherited_by_nested_scope() {
        let request = ViewRequest::register("view-a", "request-1").unwrap();
        assert!(!cancel_view_request("view-b", "request-1"));
        let _outer = InvocationScope::enter(
            "outer",
            Priority::Interactive,
            Some(request.control.clone()),
        );
        let _inner = InvocationScope::enter("inner", Priority::Background, None);
        assert!(check_cancelled().is_ok());
        assert!(cancel_view_request("view-a", "request-1"));
        assert!(check_cancelled().is_err());
        drop(request);
        assert!(!cancel_view_request("view-a", "request-1"));
    }
    #[test]
    fn child_budget_does_not_shorten_its_parent_and_roots_stay_bounded() {
        let parent = Control::new(Priority::Interactive);
        let deadline = Instant::now() + Duration::from_secs(20);
        *parent.deadline.lock().unwrap() = Some(deadline);
        let child = parent.child();
        *child.deadline.lock().unwrap() = Some(Instant::now() + Duration::from_millis(10));
        assert_eq!(*parent.deadline.lock().unwrap(), Some(deadline));
        let scheduler = Arc::new(Scheduler::new(1));
        let permit = scheduler
            .acquire_with_root(
                "parent",
                "p".into(),
                "root".into(),
                Priority::Background,
                Duration::from_secs(1),
                || false,
            )
            .unwrap();
        scheduler
            .state
            .lock()
            .unwrap()
            .active
            .get_mut("p")
            .unwrap()
            .suspended = true;
        assert!(scheduler
            .acquire_with_root(
                "other",
                "other".into(),
                "other-root".into(),
                Priority::Interactive,
                Duration::from_millis(10),
                || false
            )
            .is_err());
        assert!(scheduler
            .acquire_with_root(
                "child",
                "c".into(),
                "root".into(),
                Priority::Interactive,
                Duration::from_millis(20),
                || false
            )
            .is_ok());
        drop(permit);
    }
    #[test]
    fn threaded_pressure_obeys_global_and_per_plugin_caps_without_starvation() {
        let scheduler = Arc::new(Scheduler::new(4));
        let active = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let peak = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut threads = Vec::new();
        for index in 0..40 {
            let scheduler = scheduler.clone();
            let active = active.clone();
            let peak = peak.clone();
            threads.push(std::thread::spawn(move || {
                let _permit = scheduler
                    .acquire(
                        if index % 3 == 0 {
                            "interactive"
                        } else {
                            "background"
                        },
                        format!("pressure-{index}"),
                        if index % 3 == 0 {
                            Priority::Interactive
                        } else {
                            Priority::Background
                        },
                        Duration::from_secs(3),
                        || false,
                    )
                    .unwrap();
                let count = active.fetch_add(1, Ordering::AcqRel) + 1;
                peak.fetch_max(count, Ordering::AcqRel);
                std::thread::sleep(Duration::from_millis(3));
                active.fetch_sub(1, Ordering::AcqRel);
            }));
        }
        for task in threads {
            task.join().unwrap();
        }
        assert!(peak.load(Ordering::Acquire) <= 4);
        assert!(scheduler.state.lock().unwrap().queue.is_empty());
    }
}
