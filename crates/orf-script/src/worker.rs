// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! One script's Rhai engine on its own thread.
//!
//! The thread owns the engine and the compiled script. It is told about events through a
//! bounded queue (an event for a script that cannot keep up is dropped, never queued without
//! end), runs timers, and exits when the queue's sender is dropped or the script is stopped.
//! Every entry into the script (loading, a handler, a timer) has a deadline that the engine's
//! progress hook enforces; that termination cannot be caught by the script.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use rhai::packages::{Package, StandardPackage};
use rhai::{
    AST, Array, Dynamic, Engine, EvalAltResult, FnPtr, ImmutableString, Map, Position, Scope,
};
use serde_json::Value;
use tokio::sync::oneshot;

use crate::event::{Event, EventKind};
use crate::host::Host;

type Fallible<T> = Result<T, Box<EvalAltResult>>;

/// How many events wait for a script that is busy.
const QUEUE: usize = 256;
/// How many log lines a script keeps for the settings page.
const LOG_LINES: usize = 50;
/// Longest log line kept, in characters.
const LOG_LINE_MAX: usize = 1000;
/// Longest text, path or query an action takes, in bytes.
const ACTION_TEXT_MAX: usize = 8 * 1024;
/// How many timers a script may have at once.
const TIMERS_MAX: usize = 64;
/// How many handlers a script may register with `on`.
const HANDLERS_MAX: usize = 64;
/// How many log lines a script may write per minute; the rest are dropped.
const LOG_PER_MINUTE: u32 = 600;
/// The shortest period of an interval.
const INTERVAL_MIN: Duration = Duration::from_millis(100);
/// The longest delay of a timer.
const TIMER_MAX: Duration = Duration::from_secs(24 * 60 * 60);
/// The call stack a script may use. The thread has twice that.
const STACK: usize = 4 * 1024 * 1024;
/// Most operations one call may run, whatever its time limit.
const OPERATIONS_MAX: u64 = 500_000_000;

/// What the settings allow one script.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Limits {
    pub timeout: Duration,
    pub memory: usize,
    pub actions_per_minute: u32,
}

/// What a script's thread and its manager both see.
#[derive(Default)]
pub(crate) struct Shared {
    /// The [`EventKind::bit`]s the script subscribed to.
    pub subscribed: AtomicU32,
    pub stop: AtomicBool,
    pub handled: AtomicU64,
    pub errors: AtomicU64,
    notes: Mutex<Notes>,
}

#[derive(Default)]
struct Notes {
    error: Option<String>,
    log: VecDeque<String>,
}

impl Shared {
    fn notes(&self) -> std::sync::MutexGuard<'_, Notes> {
        self.notes.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Counts a failed run and keeps what it failed with.
    fn fail(&self, name: &str, what: &str, message: &str) {
        self.errors.fetch_add(1, Ordering::Relaxed);
        tracing::warn!(script = name, %what, %message, "a script failed");
        self.line("error", &format!("{what}: {message}"));
        // The settings page shows the first line; the log keeps the stack.
        let first = message.lines().next().unwrap_or_default();
        self.notes().error = Some(format!("{what}: {}", clip(first)));
    }

    fn line(&self, level: &str, text: &str) {
        let mut notes = self.notes();
        if notes.log.len() == LOG_LINES {
            notes.log.pop_front();
        }
        notes.log.push_back(format!("[{level}] {}", clip(text)));
    }

    /// The latest failure and the log lines, oldest first.
    pub fn notes_snapshot(&self) -> (Option<String>, Vec<String>) {
        let notes = self.notes();
        (notes.error.clone(), notes.log.iter().cloned().collect())
    }
}

fn clip(text: &str) -> String {
    match text.char_indices().nth(LOG_LINE_MAX) {
        Some((end, _)) => format!("{}…", text.get(..end).unwrap_or_default()),
        None => text.to_owned(),
    }
}

/// A running script, from the manager's side. Dropping it stops the script.
pub(crate) struct Worker {
    pub shared: Arc<Shared>,
    queue: SyncSender<Arc<Event>>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        // Interrupts a handler that is running; one that waits sees the queue close.
        self.shared.stop.store(true, Ordering::Relaxed);
    }
}

impl Worker {
    /// Starts the script's thread. The receiver says whether the script loaded.
    pub fn spawn(
        name: &str,
        source: String,
        limits: Limits,
        host: Arc<dyn Host>,
    ) -> (Self, oneshot::Receiver<Result<(), String>>) {
        let shared = Arc::new(Shared::default());
        let (queue, events) = mpsc::sync_channel(QUEUE);
        let (ready, loaded) = oneshot::channel();
        let thread = {
            let (name, shared) = (name.to_owned(), shared.clone());
            std::thread::Builder::new()
                .name(format!("orf-script-{name}"))
                .stack_size(2 * STACK)
                .spawn(move || {
                    let vm = match Vm::load(&name, &source, limits, host, shared) {
                        Ok(vm) => vm,
                        Err(error) => {
                            let _ = ready.send(Err(error));
                            return;
                        }
                    };
                    let _ = ready.send(Ok(()));
                    vm.run(&events);
                })
        };
        if let Err(error) = thread {
            let (ready, loaded) = oneshot::channel();
            let _ = ready.send(Err(format!("cannot start the script's thread: {error}")));
            return (Self { shared, queue }, loaded);
        }
        (Self { shared, queue }, loaded)
    }

    /// Hands the event to the script if it subscribed to it; false when it had to be dropped
    /// because the script is too slow.
    pub fn send(&self, event: &Arc<Event>) -> bool {
        if self.shared.subscribed.load(Ordering::Relaxed) & event.kind.bit() == 0 {
            return true;
        }
        match self.queue.try_send(event.clone()) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) => {
                self.shared.errors.fetch_add(1, Ordering::Relaxed);
                self.shared.notes().error = Some(format!(
                    "{} events were waiting; one for '{}' was dropped",
                    QUEUE,
                    event.kind.name()
                ));
                false
            }
            Err(TrySendError::Disconnected(_)) => true,
        }
    }
}

/// When the running entry into the script must be interrupted.
#[derive(Default)]
struct Deadline {
    at: Cell<Option<Instant>>,
    expired: Cell<bool>,
}

/// How often a script may start actions: a bucket that holds a minute's worth and refills
/// steadily.
struct Bucket {
    capacity: f64,
    tokens: f64,
    refilled: Instant,
}

impl Bucket {
    fn new(per_minute: u32) -> Self {
        let capacity = f64::from(per_minute.max(1));
        Self {
            capacity,
            tokens: capacity,
            refilled: Instant::now(),
        }
    }

    fn take(&mut self) -> bool {
        let now = Instant::now();
        let elapsed = now.duration_since(self.refilled).as_secs_f64();
        self.tokens = (self.tokens + elapsed * self.capacity / 60.0).min(self.capacity);
        self.refilled = now;
        if self.tokens < 1.0 {
            return false;
        }
        self.tokens -= 1.0;
        true
    }
}

struct Timer {
    due: Instant,
    every: Option<Duration>,
    callback: FnPtr,
}

#[derive(Default)]
struct Timers {
    all: BTreeMap<u32, Timer>,
    last: u32,
}

impl Timers {
    fn next_due(&self) -> Option<Instant> {
        self.all.values().map(|timer| timer.due).min()
    }

    /// The callbacks of the timers that are due; an interval is set for its next period, a
    /// timeout is gone.
    fn take_due(&mut self, now: Instant) -> Vec<FnPtr> {
        let due: Vec<u32> = self
            .all
            .iter()
            .filter(|(_, timer)| timer.due <= now)
            .map(|(id, _)| *id)
            .collect();
        let mut callbacks = Vec::with_capacity(due.len());
        for id in due {
            match self.all.get_mut(&id) {
                Some(Timer {
                    every: Some(every),
                    due,
                    callback,
                }) => {
                    *due = now + *every;
                    callbacks.push(callback.clone());
                }
                _ => {
                    if let Some(timer) = self.all.remove(&id) {
                        callbacks.push(timer.callback);
                    }
                }
            }
        }
        callbacks
    }
}

type Handlers = Rc<RefCell<Vec<(EventKind, FnPtr)>>>;

fn error(message: impl Into<String>) -> Box<EvalAltResult> {
    EvalAltResult::ErrorRuntime(Dynamic::from(message.into()), Position::NONE).into()
}

/// The error a call really ended with, under the function-call wrappers.
fn root(mut error: &EvalAltResult) -> &EvalAltResult {
    while let EvalAltResult::ErrorInFunctionCall(_, _, inner, _) = error {
        error = inner;
    }
    error
}

/// A JSON event payload as a script value.
fn to_dynamic(value: &Value) -> Dynamic {
    match value {
        Value::Null => Dynamic::UNIT,
        Value::Bool(flag) => Dynamic::from(*flag),
        Value::Number(number) => number.as_i64().map_or_else(
            || Dynamic::from(number.as_f64().unwrap_or_default()),
            Dynamic::from,
        ),
        Value::String(text) => Dynamic::from(text.clone()),
        Value::Array(items) => Dynamic::from(items.iter().map(to_dynamic).collect::<Array>()),
        Value::Object(fields) => Dynamic::from(
            fields
                .iter()
                .map(|(key, value)| (key.as_str().into(), to_dynamic(value)))
                .collect::<Map>(),
        ),
    }
}

/// What a native function of the script needs.
struct Natives {
    name: String,
    host: Arc<dyn Host>,
    shared: Arc<Shared>,
    bucket: RefCell<Bucket>,
    log_bucket: RefCell<Bucket>,
    timers: Rc<RefCell<Timers>>,
    handlers: Handlers,
}

impl Natives {
    /// Lets one action through, or tells the script why not.
    fn allow(&self, texts: &[&str]) -> Fallible<()> {
        if texts.iter().any(|text| text.len() > ACTION_TEXT_MAX) {
            return Err(error(format!(
                "an action's text is longer than {ACTION_TEXT_MAX} bytes"
            )));
        }
        if !self.bucket.borrow_mut().take() {
            return Err(error(
                "the script started too many actions; wait a moment (actions_per_minute)",
            ));
        }
        Ok(())
    }

    fn log(&self, level: &str, text: &str) {
        if !self.log_bucket.borrow_mut().take() {
            return;
        }
        let text = clip(text);
        let text = text.as_str();
        match level {
            "warn" => tracing::warn!(script = %self.name, "{text}"),
            "error" => tracing::error!(script = %self.name, "{text}"),
            "debug" => tracing::debug!(script = %self.name, "{text}"),
            _ => tracing::info!(script = %self.name, "{text}"),
        }
        self.shared.line(level, text);
    }

    fn timer(&self, ms: i64, callback: FnPtr, repeat: bool) -> Fallible<i64> {
        let mut timers = self.timers.borrow_mut();
        if timers.all.len() >= TIMERS_MAX {
            return Err(error(format!(
                "a script may have {TIMERS_MAX} timers at once"
            )));
        }
        let delay = Duration::from_millis(ms.max(0).unsigned_abs()).min(TIMER_MAX);
        let delay = if repeat {
            delay.max(INTERVAL_MIN)
        } else {
            delay
        };
        timers.last += 1;
        let id = timers.last;
        timers.all.insert(
            id,
            Timer {
                due: Instant::now() + delay,
                every: repeat.then_some(delay),
                callback,
            },
        );
        Ok(i64::from(id))
    }

    /// Registers what scripts call: the actions, `on`, `log` and friends, and the timers.
    fn install(this: &Rc<Self>, engine: &mut Engine) {
        let me = this.clone();
        engine.register_fn(
            "on",
            move |name: ImmutableString, handler: FnPtr| -> Fallible<()> {
                let Some(kind) = EventKind::from_name(&name) else {
                    let names: Vec<&str> = EventKind::ALL.iter().map(|kind| kind.name()).collect();
                    return Err(error(format!(
                        "unknown event '{name}'; the events are {}",
                        names.join(", ")
                    )));
                };
                let mut handlers = me.handlers.borrow_mut();
                if handlers.len() >= HANDLERS_MAX {
                    return Err(error(format!(
                        "a script may have {HANDLERS_MAX} event handlers"
                    )));
                }
                me.shared.subscribed.fetch_or(kind.bit(), Ordering::Relaxed);
                handlers.push((kind, handler));
                Ok(())
            },
        );

        for (function, level) in [("log", "info"), ("warn", "warn"), ("error", "error")] {
            let me = this.clone();
            engine.register_fn(function, move |value: Dynamic| {
                me.log(level, &value.to_string());
            });
        }

        let me = this.clone();
        engine.register_fn("username", move || {
            me.host.username().map_or(Dynamic::UNIT, Dynamic::from)
        });

        let me = this.clone();
        engine.register_fn(
            "send_private_message",
            move |user: ImmutableString, text: ImmutableString| -> Fallible<()> {
                me.allow(&[&user, &text])?;
                me.host.send_private_message(&user, &text).map_err(error)
            },
        );
        let me = this.clone();
        engine.register_fn(
            "say_in_room",
            move |room: ImmutableString, text: ImmutableString| -> Fallible<()> {
                me.allow(&[&room, &text])?;
                me.host.say_in_room(&room, &text).map_err(error)
            },
        );
        let me = this.clone();
        engine.register_fn("search", move |query: ImmutableString| -> Fallible<()> {
            me.allow(&[&query])?;
            me.host.search(&query).map_err(error)
        });
        let me = this.clone();
        engine.register_fn(
            "download",
            move |user: ImmutableString, path: ImmutableString, size: i64| -> Fallible<()> {
                me.allow(&[&user, &path])?;
                // A size that is not a count of bytes is not known.
                me.host
                    .download(&user, &path, u64::try_from(size).unwrap_or(0))
                    .map_err(error)
            },
        );
        let me = this.clone();
        engine.register_fn(
            "download",
            move |user: ImmutableString, path: ImmutableString| -> Fallible<()> {
                me.allow(&[&user, &path])?;
                me.host.download(&user, &path, 0).map_err(error)
            },
        );

        let me = this.clone();
        engine.register_fn("set_timeout", move |ms: i64, callback: FnPtr| {
            me.timer(ms, callback, false)
        });
        let me = this.clone();
        engine.register_fn("set_interval", move |ms: i64, callback: FnPtr| {
            me.timer(ms, callback, true)
        });
        let me = this.clone();
        engine.register_fn("clear_timer", move |id: i64| {
            if let Ok(id) = u32::try_from(id) {
                me.timers.borrow_mut().all.remove(&id);
            }
        });
    }
}

struct Vm {
    engine: Engine,
    ast: AST,
    handlers: Handlers,
    deadline: Rc<Deadline>,
    timers: Rc<RefCell<Timers>>,
    shared: Arc<Shared>,
    name: String,
    timeout: Duration,
    memory_mb: usize,
}

impl Vm {
    /// Makes the engine, compiles the script and runs its top level.
    fn load(
        name: &str,
        source: &str,
        limits: Limits,
        host: Arc<dyn Host>,
        shared: Arc<Shared>,
    ) -> Result<Self, String> {
        let mut engine = Engine::new_raw();
        // Core and standard functions only: no files, no network, no modules.
        engine.register_global_module(StandardPackage::new().as_shared_module());
        engine.disable_symbol("import");
        engine.disable_symbol("eval");
        engine.set_max_call_levels(32);
        engine.set_max_expr_depths(64, 32);
        engine.set_max_operations(OPERATIONS_MAX);
        engine.set_max_string_size((limits.memory / 8).max(1024));
        engine.set_max_array_size((limits.memory / 64).max(64));
        engine.set_max_map_size((limits.memory / 128).max(64));

        let deadline = Rc::new(Deadline::default());
        {
            let deadline = deadline.clone();
            let stop = shared.clone();
            engine.on_progress(move |operations| {
                if stop.stop.load(Ordering::Relaxed) {
                    return Some(Dynamic::UNIT);
                }
                // Looking at the clock is dearer than an operation.
                if operations % 256 == 0 && deadline.at.get().is_some_and(|at| Instant::now() >= at)
                {
                    deadline.expired.set(true);
                    return Some(Dynamic::UNIT);
                }
                None
            });
        }

        let timers = Rc::new(RefCell::new(Timers::default()));
        let handlers = Handlers::default();
        let natives = Natives {
            name: name.to_owned(),
            host,
            shared: shared.clone(),
            bucket: RefCell::new(Bucket::new(limits.actions_per_minute)),
            log_bucket: RefCell::new(Bucket::new(LOG_PER_MINUTE)),
            timers: timers.clone(),
            handlers: handlers.clone(),
        };
        {
            let me = Rc::new(natives);
            let print = me.clone();
            engine.on_print(move |text| print.log("info", text));
            let debug = me.clone();
            engine.on_debug(move |text, _, _| debug.log("debug", text));
            Natives::install(&me, &mut engine);
        }
        let ast = engine.compile(source).map_err(|error| error.to_string())?;
        let vm = Self {
            engine,
            ast,
            handlers,
            deadline,
            timers,
            shared,
            name: name.to_owned(),
            timeout: limits.timeout,
            memory_mb: limits.memory / (1024 * 1024),
        };
        vm.enter(|| {
            let mut scope = Scope::new();
            vm.engine.run_ast_with_scope(&mut scope, &vm.ast)
        })?;
        Ok(vm)
    }

    /// Runs `body` under the deadline.
    fn enter(&self, body: impl FnOnce() -> Fallible<()>) -> Result<(), String> {
        self.deadline.expired.set(false);
        self.deadline.at.set(Some(Instant::now() + self.timeout));
        let result = body();
        self.deadline.at.set(None);
        result.map_err(|failure| {
            if self.shared.stop.load(Ordering::Relaxed) {
                return "the script was stopped".to_owned();
            }
            if self.deadline.expired.get() {
                return format!(
                    "ran longer than {} ms and was interrupted",
                    self.timeout.as_millis()
                );
            }
            match root(&failure) {
                EvalAltResult::ErrorDataTooLarge(what, _) => format!(
                    "over the memory limit ({} MB): {what} too large",
                    self.memory_mb
                ),
                other => other.to_string(),
            }
        })
    }

    fn call(&self, handler: &FnPtr, args: impl rhai::FuncArgs) -> Result<(), String> {
        self.enter(|| {
            handler
                .call::<Dynamic>(&self.engine, &self.ast, args)
                .map(drop)
        })
    }

    fn deliver(&self, event: &Event) {
        let payload = to_dynamic(&event.payload);
        let kind = event.kind.name();
        let handlers: Vec<FnPtr> = self
            .handlers
            .borrow()
            .iter()
            .filter(|(wanted, _)| *wanted == event.kind)
            .map(|(_, handler)| handler.clone())
            .collect();
        for handler in handlers {
            if let Err(message) = self.call(&handler, (payload.clone(),)) {
                self.shared.fail(&self.name, kind, &message);
            }
        }
        self.shared.handled.fetch_add(1, Ordering::Relaxed);
    }

    fn run(&self, events: &Receiver<Arc<Event>>) {
        loop {
            if self.shared.stop.load(Ordering::Relaxed) {
                return;
            }
            let next = self.timers.borrow().next_due();
            let event = match next {
                None => match events.recv() {
                    Ok(event) => Some(event),
                    Err(_) => return,
                },
                Some(due) => {
                    match events.recv_timeout(due.saturating_duration_since(Instant::now())) {
                        Ok(event) => Some(event),
                        Err(RecvTimeoutError::Timeout) => None,
                        Err(RecvTimeoutError::Disconnected) => return,
                    }
                }
            };
            if let Some(event) = event {
                self.deliver(&event);
            }
            let due = self.timers.borrow_mut().take_due(Instant::now());
            for callback in due {
                if self.shared.stop.load(Ordering::Relaxed) {
                    return;
                }
                if let Err(message) = self.call(&callback, ()) {
                    self.shared.fail(&self.name, "timer", &message);
                }
            }
        }
    }
}
