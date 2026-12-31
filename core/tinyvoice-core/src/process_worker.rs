//! Process-isolated desktop worker host and stdio server loop.
//!
//! When the idle deadline expires, the host shuts down the child worker process so the OS
//! reclaims 100% of native model and allocator pages. No worker process runs while idle.
//!
//! Lock discipline: `shared.0` is never held across pipe writes, `child.wait()`, or `thread::join()`.
use crate::catalog::Catalog;
use crate::idle::IdlePolicy;
use crate::ipc::{self, Frame, LanguageModelSpec, PROTOCOL_VERSION, WorkerRequest, WorkerResponse};
use crate::mixed;
use crate::recognition;
use crate::worker::{CoreWorker, ModelSpec, WorkerConfig, WorkerError, WorkerEvent};
use std::collections::{HashMap, VecDeque};
use std::error::Error;
use std::io::{self, BufReader, BufWriter};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const EVENT_QUEUE_CAPACITY: usize = 128;

#[derive(Clone, Debug)]
pub struct ProcessWorkerConfig {
    pub executable: PathBuf,
    pub args: Vec<String>,
    pub idle_timeout: Option<Duration>,
    pub threads: usize,
}

impl ProcessWorkerConfig {
    pub fn with_executable(executable: PathBuf, args: Vec<String>) -> Self {
        Self {
            executable,
            args,
            idle_timeout: Some(Duration::from_secs(60)),
            threads: 4,
        }
    }
}

struct ChildHandle {
    child: Child,
    stdin: Arc<Mutex<Option<BufWriter<ChildStdin>>>>,
    reader: Option<JoinHandle<()>>,
    pid: u32,
}

struct SharedState {
    child: Option<ChildHandle>,
    idle: IdlePolicy,
    active_generation: Option<u64>,
    idle_generation: Option<u64>,
    next_sequence: u64,
    stopping: bool,
    canceled_generation: u64,
    next_generation: u64,
    events: VecDeque<WorkerEvent>,
    event_seq: u64,
    shutdown: bool,
    child_epoch: u64,
}

pub struct ProcessWorker {
    config: ProcessWorkerConfig,
    shared: Arc<(Mutex<SharedState>, Condvar)>,
    idle_thread: Option<JoinHandle<()>>,
}

impl ProcessWorker {
    pub fn new(config: ProcessWorkerConfig) -> Self {
        let shared = Arc::new((
            Mutex::new(SharedState {
                child: None,
                idle: IdlePolicy::new(config.idle_timeout),
                active_generation: None,
                idle_generation: None,
                next_sequence: 0,
                stopping: false,
                canceled_generation: 0,
                next_generation: 0,
                events: VecDeque::with_capacity(EVENT_QUEUE_CAPACITY),
                event_seq: 0,
                shutdown: false,
                child_epoch: 0,
            }),
            Condvar::new(),
        ));
        let timer_shared = Arc::clone(&shared);
        let idle_thread = thread::Builder::new()
            .name("tinyvoice-idle".into())
            .spawn(move || run_idle_monitor(timer_shared))
            .ok();
        Self {
            config,
            shared,
            idle_thread,
        }
    }

    pub fn start_installed(
        &self,
        models_dir: PathBuf,
        pack_id: &str,
        lang: &str,
    ) -> Result<u64, WorkerError> {
        self.start_mixed_installed(models_dir, pack_id, lang, &[])
    }

    pub fn start_mixed_installed(
        &self,
        models_dir: PathBuf,
        pack_id: &str,
        lang: &str,
        extra_models: &[LanguageModelSpec],
    ) -> Result<u64, WorkerError> {
        let (lock, cvar) = &*self.shared;
        let (stdin, generation) = {
            let mut state = lock.lock().map_err(|_| WorkerError::Closed)?;
            if state.shutdown {
                return Err(WorkerError::Closed);
            }
            if state.active_generation.is_some() {
                return Err(WorkerError::Busy);
            }
            let exited_handle = take_if_exited_locked(&mut state);
            if exited_handle.is_some() {
                let expired = state.active_generation.take();
                if let Some(gen_id) = expired {
                    end_idle_locked(&mut state);
                    state.stopping = false;
                    push_event_locked(
                        &mut state,
                        WorkerEvent::Error {
                            generation: gen_id,
                            message: "worker process exited unexpectedly".into(),
                        },
                    );
                }
                let _ = state.idle.mark_unloaded();
                drop(state);
                if let Some(handle) = exited_handle {
                    reap_detached(handle, false);
                }
                state = lock.lock().map_err(|_| WorkerError::Closed)?;
            }
            if state.shutdown {
                return Err(WorkerError::Closed);
            }
            if state.active_generation.is_some() {
                return Err(WorkerError::Busy);
            }
            let needs_spawn = state.child.is_none();
            if needs_spawn {
                drop(state);
                let spawned = spawn_child(&self.config, &self.shared)?;
                state = lock.lock().map_err(|_| WorkerError::Closed)?;
                if state.shutdown || state.active_generation.is_some() {
                    drop(state);
                    shutdown_detached(spawned.0);
                    return Err(WorkerError::Busy);
                }
                state.child_epoch = state.child_epoch.wrapping_add(1);
                let epoch = state.child_epoch;
                let (mut handle, stdout_reader) = spawned;
                let reader_shared = Arc::clone(&self.shared);
                let reader_thread = thread::Builder::new()
                    .name("tinyvoice-ipc-rx".into())
                    .spawn(move || run_reader(stdout_reader, reader_shared, epoch))
                    .map_err(|error| {
                        let _ = handle.child.kill();
                        let _ = handle.child.wait();
                        WorkerError::Unavailable(format!("spawn IPC reader: {error}"))
                    })?;
                handle.reader = Some(reader_thread);
                state.child = Some(handle);
                let _ = state.idle.mark_loaded(Instant::now());
            }
            // Starting a new session supersedes any stale Unloaded notice from a prior crash/exit.
            state
                .events
                .retain(|event| !matches!(event, WorkerEvent::Unloaded));
            state.next_generation = state.next_generation.wrapping_add(1);
            let generation = state.next_generation;
            state.active_generation = Some(generation);
            state.next_sequence = 0;
            state.stopping = false;
            let now = Instant::now();
            if !state.idle.is_loaded() {
                let _ = state.idle.mark_loaded(now);
            }
            state.idle_generation = state.idle.start().ok();
            let stdin = Arc::clone(&state.child.as_ref().expect("child present").stdin);
            cvar.notify_all();
            (stdin, generation)
        };

        let request = WorkerRequest::Start {
            generation,
            models_dir,
            pack_id: pack_id.to_owned(),
            lang: lang.to_owned(),
            extra_models: extra_models.to_vec(),
        };
        if let Err(error) = write_control_to(&stdin, &request) {
            let detached = {
                let mut state = lock.lock().map_err(|_| WorkerError::Closed)?;
                clear_active_locked(&mut state, generation);
                push_event_locked(
                    &mut state,
                    WorkerEvent::Error {
                        generation,
                        message: format!("worker start IPC failed: {error}"),
                    },
                );
                let _ = state.idle.mark_unloaded();
                state.child_epoch = state.child_epoch.wrapping_add(1);
                cvar.notify_all();
                state.child.take()
            };
            if let Some(handle) = detached {
                reap_detached(handle, true);
            }
            return Err(WorkerError::Unavailable(error));
        }
        Ok(generation)
    }

    pub fn feed(&self, generation: u64, pcm: &[f32]) -> Result<(), WorkerError> {
        recognition::check_chunk(pcm).map_err(|_| WorkerError::InvalidAudio)?;
        let (lock, cvar) = &*self.shared;
        let (stdin, sequence) = {
            let mut state = lock.lock().map_err(|_| WorkerError::Closed)?;
            if state.active_generation != Some(generation) || state.stopping {
                return Err(WorkerError::StaleSession);
            }
            let sequence = state.next_sequence + 1;
            let Some(stdin) = state.child.as_ref().map(|child| Arc::clone(&child.stdin)) else {
                return Err(WorkerError::Closed);
            };
            state.next_sequence = sequence;
            (stdin, sequence)
        };
        if let Err(error) = write_audio_to(&stdin, generation, sequence, pcm) {
            let detached = {
                let mut state = lock.lock().map_err(|_| WorkerError::Closed)?;
                if state.active_generation == Some(generation) {
                    clear_active_locked(&mut state, generation);
                    push_event_locked(
                        &mut state,
                        WorkerEvent::Error {
                            generation,
                            message: format!("worker IPC write failed: {error}"),
                        },
                    );
                }
                let _ = state.idle.mark_unloaded();
                state.child_epoch = state.child_epoch.wrapping_add(1);
                cvar.notify_all();
                state.child.take()
            };
            if let Some(handle) = detached {
                reap_detached(handle, true);
            }
            return Err(WorkerError::Closed);
        }
        Ok(())
    }

    pub fn stop(&self, generation: u64) -> Result<(), WorkerError> {
        let (lock, _) = &*self.shared;
        let (stdin, last_sequence) = {
            let mut state = lock.lock().map_err(|_| WorkerError::Closed)?;
            if state.active_generation != Some(generation) || state.stopping {
                return Err(WorkerError::StaleSession);
            }
            let Some(stdin) = state.child.as_ref().map(|child| Arc::clone(&child.stdin)) else {
                return Err(WorkerError::Closed);
            };
            state.stopping = true;
            (stdin, state.next_sequence)
        };
        write_control_to(
            &stdin,
            &WorkerRequest::Stop {
                generation,
                last_sequence,
            },
        )
        .map_err(|_| WorkerError::Closed)
    }

    pub fn cancel(&self, generation: u64) -> Result<(), WorkerError> {
        let (lock, _) = &*self.shared;
        let stdin = {
            let mut state = lock.lock().map_err(|_| WorkerError::Closed)?;
            if state.active_generation != Some(generation) {
                return Err(WorkerError::StaleSession);
            }
            state.stopping = true;
            state.canceled_generation = generation;
            state.child.as_ref().map(|child| Arc::clone(&child.stdin))
        };
        if let Some(stdin) = stdin {
            let _ = write_control_to(&stdin, &WorkerRequest::Cancel { generation });
        }
        Ok(())
    }

    /// Force-terminates a stuck worker process immediately, clearing any active session with an error
    /// (never a final transcript).
    pub fn force_terminate(&self, reason: &str) {
        let (lock, cvar) = &*self.shared;
        let detached = {
            let Ok(mut state) = lock.lock() else { return };
            if let Some(generation) = state.active_generation.take() {
                end_idle_locked(&mut state);
                state.stopping = false;
                push_event_locked(
                    &mut state,
                    WorkerEvent::Error {
                        generation,
                        message: reason.into(),
                    },
                );
            }
            state.child_epoch = state.child_epoch.wrapping_add(1);
            let detached = state.child.take();
            if detached.is_some() {
                let _ = state.idle.mark_unloaded();
            }
            cvar.notify_all();
            detached
        };
        if let Some(handle) = detached {
            reap_detached(handle, true);
            if let Ok(mut state) = lock.lock() {
                push_event_locked(&mut state, WorkerEvent::Unloaded);
                cvar.notify_all();
            }
        }
    }

    pub fn unload_now(&self) -> Result<(), WorkerError> {
        let (lock, cvar) = &*self.shared;
        let detached = {
            let mut state = lock.lock().map_err(|_| WorkerError::Closed)?;
            if state.active_generation.is_some() {
                return Err(WorkerError::Busy);
            }
            state.child_epoch = state.child_epoch.wrapping_add(1);
            let detached = state.child.take();
            if detached.is_some() {
                let _ = state.idle.mark_unloaded();
            }
            detached
        };
        if let Some(handle) = detached {
            shutdown_detached(handle);
            if let Ok(mut state) = lock.lock() {
                push_event_locked(&mut state, WorkerEvent::Unloaded);
                cvar.notify_all();
            }
        }
        Ok(())
    }

    pub fn set_idle_timeout(&self, timeout: Option<Duration>) {
        let (lock, cvar) = &*self.shared;
        if let Ok(mut state) = lock.lock() {
            state.idle.set_timeout(timeout, Instant::now());
            cvar.notify_all();
        }
    }

    pub fn worker_pid(&self) -> Option<u32> {
        let (lock, _) = &*self.shared;
        let mut state = lock.lock().ok()?;
        let exited = state
            .child
            .as_mut()
            .is_some_and(|handle| matches!(handle.child.try_wait(), Ok(Some(_)) | Err(_)));
        if exited {
            return None;
        }
        state.child.as_ref().map(|child| child.pid)
    }

    pub fn is_process_alive(&self) -> bool {
        self.worker_pid().is_some()
    }

    pub fn try_event(&self) -> Option<WorkerEvent> {
        let (lock, _) = &*self.shared;
        lock.lock().ok()?.events.pop_front()
    }

    pub fn recv_event_timeout(&self, timeout: Duration) -> Option<WorkerEvent> {
        let (lock, cvar) = &*self.shared;
        let mut state = lock.lock().ok()?;
        if let Some(event) = state.events.pop_front() {
            return Some(event);
        }
        let seen = state.event_seq;
        let (mut state, _) = cvar
            .wait_timeout_while(state, timeout, |s| s.event_seq == seen)
            .ok()?;
        state.events.pop_front()
    }
}

impl Drop for ProcessWorker {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.shared;
        let detached = if let Ok(mut state) = lock.lock() {
            state.shutdown = true;
            state.child_epoch = state.child_epoch.wrapping_add(1);
            cvar.notify_all();
            state.child.take()
        } else {
            None
        };
        if let Some(handle) = detached {
            shutdown_detached(handle);
        }
        if let Some(thread) = self.idle_thread.take() {
            let _ = thread.join();
        }
    }
}

fn spawn_child(
    config: &ProcessWorkerConfig,
    _shared: &Arc<(Mutex<SharedState>, Condvar)>,
) -> Result<(ChildHandle, BufReader<std::process::ChildStdout>), WorkerError> {
    let mut command = Command::new(&config.executable);
    command
        .args(&config.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = command
        .spawn()
        .map_err(|error| WorkerError::Unavailable(format!("spawn worker: {error}")))?;
    let pid = child.id();
    let mut stdin = BufWriter::new(
        child
            .stdin
            .take()
            .ok_or_else(|| WorkerError::Unavailable("missing worker stdin".into()))?,
    );
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| WorkerError::Unavailable("missing worker stdout".into()))?;
    let mut reader = BufReader::new(stdout);
    match ipc::read_frame(&mut reader) {
        Ok(Some(Frame::Control(bytes))) => {
            let ready: WorkerResponse = ipc::decode_control(&bytes)
                .map_err(|error| WorkerError::Unavailable(error.to_string()))?;
            match ready {
                WorkerResponse::Ready {
                    protocol_version,
                    api_version,
                } if protocol_version == PROTOCOL_VERSION && api_version == tinyasr::version() => {}
                other => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(WorkerError::Unavailable(format!(
                        "incompatible worker handshake: {other:?}"
                    )));
                }
            }
        }
        other => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(WorkerError::Unavailable(format!(
                "worker handshake failed: {other:?}"
            )));
        }
    }
    if let Err(error) = ipc::write_control(
        &mut stdin,
        &WorkerRequest::Configure {
            threads: config.threads.max(1),
        },
    ) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(WorkerError::Unavailable(format!(
            "worker configure failed: {error}"
        )));
    }
    Ok((
        ChildHandle {
            child,
            stdin: Arc::new(Mutex::new(Some(stdin))),
            reader: None,
            pid,
        },
        reader,
    ))
}

fn write_control_to(
    stdin: &Mutex<Option<BufWriter<ChildStdin>>>,
    message: &WorkerRequest,
) -> Result<(), String> {
    let mut guard = stdin.lock().map_err(|_| "stdin lock poisoned".to_owned())?;
    let writer = guard.as_mut().ok_or_else(|| "worker stdin closed".to_owned())?;
    ipc::write_control(writer, message).map_err(|e| e.to_string())
}

fn write_audio_to(
    stdin: &Mutex<Option<BufWriter<ChildStdin>>>,
    generation: u64,
    sequence: u64,
    pcm: &[f32],
) -> Result<(), String> {
    let mut guard = stdin.lock().map_err(|_| "stdin lock poisoned".to_owned())?;
    let writer = guard.as_mut().ok_or_else(|| "worker stdin closed".to_owned())?;
    ipc::write_audio(writer, generation, sequence, pcm).map_err(|e| e.to_string())
}

fn take_if_exited_locked(state: &mut SharedState) -> Option<ChildHandle> {
    let exited = state
        .child
        .as_mut()
        .is_some_and(|handle| matches!(handle.child.try_wait(), Ok(Some(_)) | Err(_)));
    if exited {
        state.child_epoch = state.child_epoch.wrapping_add(1);
        state.child.take()
    } else {
        None
    }
}

fn run_idle_monitor(shared: Arc<(Mutex<SharedState>, Condvar)>) {
    let (lock, cvar) = &*shared;
    loop {
        let detached = {
            let mut state = match lock.lock() {
                Ok(state) => state,
                Err(_) => return,
            };
            if state.shutdown {
                return;
            }
            if state.child.is_some() && state.idle.unload_due(Instant::now()) {
                state.child_epoch = state.child_epoch.wrapping_add(1);
                let _ = state.idle.mark_unloaded();
                state.child.take()
            } else {
                let wait = if state.child.is_some() && state.active_generation.is_none() {
                    Duration::from_millis(50)
                } else {
                    Duration::from_secs(1)
                };
                let _ = cvar.wait_timeout(state, wait);
                continue;
            }
        };
        if let Some(handle) = detached {
            shutdown_detached(handle);
            if let Ok(mut state) = lock.lock() {
                push_event_locked(&mut state, WorkerEvent::Unloaded);
                cvar.notify_all();
            }
        }
    }
}

fn run_reader(
    mut reader: BufReader<std::process::ChildStdout>,
    shared: Arc<(Mutex<SharedState>, Condvar)>,
    epoch: u64,
) {
    let (lock, cvar) = &*shared;
    loop {
        let frame = match ipc::read_frame(&mut reader) {
            Ok(Some(frame)) => frame,
            Ok(None) => {
                handle_unexpected_exit(lock, cvar, epoch, "worker process exited unexpectedly");
                return;
            }
            Err(error) => {
                handle_unexpected_exit(lock, cvar, epoch, &format!("worker IPC error: {error}"));
                return;
            }
        };
        let Frame::Control(bytes) = frame else {
            handle_unexpected_exit(lock, cvar, epoch, "unexpected audio frame from worker");
            return;
        };
        let Ok(response) = ipc::decode_control::<WorkerResponse>(&bytes) else {
            handle_unexpected_exit(lock, cvar, epoch, "malformed worker response");
            return;
        };
        let Ok(mut state) = lock.lock() else { return };
        if state.child_epoch != epoch {
            return;
        }
        match response {
            WorkerResponse::Loading { generation } => {
                if state.active_generation == Some(generation)
                    && state.canceled_generation != generation
                {
                    push_event_locked(&mut state, WorkerEvent::Loading { generation });
                }
            }
            WorkerResponse::Listening { generation } => {
                if state.active_generation == Some(generation)
                    && state.canceled_generation != generation
                {
                    push_event_locked(&mut state, WorkerEvent::Listening { generation });
                }
            }
            WorkerResponse::Text {
                generation,
                kind,
                committed,
                tentative,
            } => {
                if state.active_generation == Some(generation)
                    && state.canceled_generation != generation
                {
                    push_event_locked(
                        &mut state,
                        WorkerEvent::Text {
                            generation,
                            kind,
                            committed,
                            tentative,
                        },
                    );
                }
            }
            WorkerResponse::Final { generation, text } => {
                if state.active_generation == Some(generation) {
                    let was_canceled = state.canceled_generation == generation;
                    clear_active_locked(&mut state, generation);
                    if was_canceled {
                        push_event_locked(&mut state, WorkerEvent::Canceled { generation });
                    } else {
                        push_event_locked(&mut state, WorkerEvent::Final { generation, text });
                    }
                }
            }
            WorkerResponse::Canceled { generation } => {
                if state.active_generation == Some(generation) {
                    clear_active_locked(&mut state, generation);
                    push_event_locked(&mut state, WorkerEvent::Canceled { generation });
                }
            }
            WorkerResponse::Error {
                generation,
                message,
            } => {
                if state.active_generation == Some(generation) {
                    clear_active_locked(&mut state, generation);
                    push_event_locked(&mut state, WorkerEvent::Error { generation, message });
                }
            }
            WorkerResponse::Unloaded => {
                if state.active_generation.is_none() {
                    let _ = state.idle.mark_unloaded();
                    push_event_locked(&mut state, WorkerEvent::Unloaded);
                }
            }
            WorkerResponse::Ready { .. } | WorkerResponse::Pong { .. } => {}
        }
        cvar.notify_all();
    }
}

fn handle_unexpected_exit(
    lock: &Mutex<SharedState>,
    cvar: &Condvar,
    epoch: u64,
    message: &str,
) {
    let detached = {
        let Ok(mut state) = lock.lock() else { return };
        if state.child_epoch != epoch {
            return;
        }
        state.child_epoch = state.child_epoch.wrapping_add(1);
        let mut detached = state.child.take();
        if let Some(handle) = detached.as_mut() {
            // Never join ourselves from the reader thread.
            handle.reader = None;
        }
        if let Some(generation) = state.active_generation.take() {
            end_idle_locked(&mut state);
            state.stopping = false;
            if state.canceled_generation == generation {
                push_event_locked(&mut state, WorkerEvent::Canceled { generation });
            } else {
                push_event_locked(
                    &mut state,
                    WorkerEvent::Error {
                        generation,
                        message: message.into(),
                    },
                );
            }
        }
        if !state.shutdown && state.idle.is_loaded() {
            let _ = state.idle.mark_unloaded();
            push_event_locked(&mut state, WorkerEvent::Unloaded);
        }
        cvar.notify_all();
        detached
    };
    if let Some(mut handle) = detached {
        if let Ok(mut guard) = handle.stdin.lock() {
            guard.take();
        }
        let _ = handle.child.kill();
        let _ = handle.child.wait();
    }
}

fn end_idle_locked(state: &mut SharedState) {
    if let Some(idle_gen) = state.idle_generation.take() {
        state.idle.end(idle_gen, Instant::now());
    }
}

fn clear_active_locked(state: &mut SharedState, generation: u64) {
    if state.active_generation == Some(generation) {
        state.active_generation = None;
        state.stopping = false;
        end_idle_locked(state);
    }
}

fn shutdown_detached(mut handle: ChildHandle) {
    let _ = write_control_to(&handle.stdin, &WorkerRequest::Shutdown);
    if let Ok(mut guard) = handle.stdin.lock() {
        guard.take();
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match handle.child.try_wait() {
            Ok(Some(_)) | Err(_) => break,
            Ok(None) if Instant::now() >= deadline => {
                let _ = handle.child.kill();
                let _ = handle.child.wait();
                break;
            }
            Ok(None) => thread::sleep(Duration::from_millis(10)),
        }
    }
    if let Some(reader) = handle.reader.take() {
        let _ = reader.join();
    }
}

fn reap_detached(mut handle: ChildHandle, kill: bool) {
    if let Ok(mut guard) = handle.stdin.lock() {
        guard.take();
    }
    if kill {
        let _ = handle.child.kill();
    }
    let _ = handle.child.wait();
    if let Some(reader) = handle.reader.take() {
        let _ = reader.join();
    }
}

fn push_event_locked(state: &mut SharedState, event: WorkerEvent) {
    if let WorkerEvent::Text {
        generation,
        kind: recognition::UpdateKind::Partial,
        ..
    } = &event
    {
        if let Some(WorkerEvent::Text {
            generation: previous,
            kind: recognition::UpdateKind::Partial,
            ..
        }) = state.events.back()
            && previous == generation
        {
            state.events.pop_back();
        }
        if state.events.len() == EVENT_QUEUE_CAPACITY {
            return;
        }
    } else if state.events.len() == EVENT_QUEUE_CAPACITY {
        if let Some(index) = state.events.iter().position(|queued| {
            matches!(
                queued,
                WorkerEvent::Text {
                    kind: recognition::UpdateKind::Partial,
                    ..
                }
            )
        }) {
            state.events.remove(index);
        } else {
            state.events.pop_front();
        }
    }
    state.events.push_back(event);
    state.event_seq = state.event_seq.wrapping_add(1);
}

/// Runs the isolated desktop worker process loop over stdin/stdout using bounded binary+JSON frames.
pub fn run_stdio_worker(catalog: &Catalog) -> Result<(), Box<dyn Error>> {
    let stdout = Arc::new(Mutex::new(BufWriter::new(io::stdout())));
    {
        let mut out = stdout.lock().map_err(|_| "stdout lock poisoned")?;
        ipc::write_control(
            &mut *out,
            &WorkerResponse::Ready {
                protocol_version: PROTOCOL_VERSION,
                api_version: tinyasr::version(),
            },
        )?;
    }
    let mut reader = BufReader::new(io::stdin());
    let mut threads = 4usize;
    let mut worker: Option<Arc<CoreWorker>> = None;
    let mut forwarder: Option<JoinHandle<()>> = None;
    let stop_forward = Arc::new(AtomicBool::new(false));
    let active_map = Arc::new(Mutex::new(HashMap::<u64, u64>::new()));
    let mut highest_generation = 0u64;
    let mut loaded = false;

    while let Some(frame) = ipc::read_frame(&mut reader)? {
        match frame {
            Frame::Control(bytes) => {
                let request: WorkerRequest = ipc::decode_control(&bytes)?;
                match request {
                    WorkerRequest::Configure {
                        threads: requested_threads,
                    } => {
                        threads = requested_threads.clamp(1, 16);
                    }
                    WorkerRequest::Ping { id } => {
                        let active_generation = active_map
                            .lock()
                            .ok()
                            .and_then(|map| map.values().next().copied());
                        send_response(
                            &stdout,
                            &WorkerResponse::Pong {
                                id,
                                loaded,
                                active_generation,
                            },
                        )?;
                    }
                    WorkerRequest::Start {
                        generation,
                        models_dir,
                        pack_id,
                        lang,
                        extra_models,
                    } => {
                        if generation == 0 || generation <= highest_generation {
                            send_response(
                                &stdout,
                                &WorkerResponse::Error {
                                    generation,
                                    message: "stale worker generation".into(),
                                },
                            )?;
                            continue;
                        }
                        highest_generation = generation;
                        if worker.is_none() {
                            let created = Arc::new(CoreWorker::new(WorkerConfig {
                                idle_timeout: None,
                                threads,
                                low_cpu: false,
                                pin_big_cores: false,
                            })?);
                            let fwd_worker = Arc::clone(&created);
                            let fwd_stdout = Arc::clone(&stdout);
                            let fwd_stop = Arc::clone(&stop_forward);
                            let fwd_map = Arc::clone(&active_map);
                            forwarder = Some(
                                thread::Builder::new()
                                    .name("tinyvoice-ipc-tx".into())
                                    .spawn(move || {
                                        while !fwd_stop.load(Ordering::Acquire) {
                                            let Some(event) = fwd_worker
                                                .recv_event_timeout(Duration::from_millis(50))
                                            else {
                                                continue;
                                            };
                                            let response = match event {
                                                WorkerEvent::Loading { generation } => {
                                                    lookup_host(&fwd_map, generation).map(
                                                        |host_gen| WorkerResponse::Loading {
                                                            generation: host_gen,
                                                        },
                                                    )
                                                }
                                                WorkerEvent::Listening { generation } => {
                                                    lookup_host(&fwd_map, generation).map(
                                                        |host_gen| WorkerResponse::Listening {
                                                            generation: host_gen,
                                                        },
                                                    )
                                                }
                                                WorkerEvent::Text {
                                                    generation,
                                                    kind,
                                                    committed,
                                                    tentative,
                                                } => lookup_host(&fwd_map, generation).map(
                                                    |host_gen| WorkerResponse::Text {
                                                        generation: host_gen,
                                                        kind,
                                                        committed,
                                                        tentative,
                                                    },
                                                ),
                                                WorkerEvent::Final { generation, text } => {
                                                    take_host(&fwd_map, generation).map(
                                                        |host_gen| WorkerResponse::Final {
                                                            generation: host_gen,
                                                            text,
                                                        },
                                                    )
                                                }
                                                WorkerEvent::Canceled { generation } => {
                                                    take_host(&fwd_map, generation).map(
                                                        |host_gen| WorkerResponse::Canceled {
                                                            generation: host_gen,
                                                        },
                                                    )
                                                }
                                                WorkerEvent::Error {
                                                    generation,
                                                    message,
                                                } => take_host(&fwd_map, generation).map(
                                                    |host_gen| WorkerResponse::Error {
                                                        generation: host_gen,
                                                        message,
                                                    },
                                                ),
                                                WorkerEvent::Unloaded => {
                                                    Some(WorkerResponse::Unloaded)
                                                }
                                            };
                                            if let Some(response) = response
                                                && send_response(&fwd_stdout, &response).is_err()
                                            {
                                                break;
                                            }
                                        }
                                    })?,
                            );
                            worker = Some(created);
                        }
                        let core = worker.as_ref().expect("created above");
                        // Hold the generation map lock across `start` so an already-loaded model
                        // cannot emit and forward `Listening` before its host generation is mapped.
                        let mut host_map = match active_map.lock() {
                            Ok(map) => map,
                            Err(_) => return Err("active map poisoned".into()),
                        };
                        let start_result = if extra_models.is_empty() {
                            match catalog.verified_language_paths(&pack_id, &lang, &models_dir) {
                                Ok((model, vad)) => core.start(model, vad, lang),
                                Err(message) => {
                                    send_response(
                                        &stdout,
                                        &WorkerResponse::Error {
                                            generation,
                                            message,
                                        },
                                    )?;
                                    continue;
                                }
                            }
                        } else {
                            let mut specs = Vec::with_capacity(1 + extra_models.len());
                            let mut verify_err: Option<String> = None;
                            match catalog.verified_language_paths(&pack_id, &lang, &models_dir) {
                                Ok((model, vad)) => specs.push(ModelSpec { model, vad, lang }),
                                Err(message) => verify_err = Some(message),
                            }
                            if verify_err.is_none() {
                                for extra in extra_models {
                                    match catalog.verified_language_paths(
                                        &extra.pack_id,
                                        &extra.lang,
                                        &models_dir,
                                    ) {
                                        Ok((model, vad)) => specs.push(ModelSpec {
                                            model,
                                            vad,
                                            lang: extra.lang,
                                        }),
                                        Err(message) => {
                                            verify_err = Some(message);
                                            break;
                                        }
                                    }
                                }
                            }
                            if let Some(message) = verify_err {
                                send_response(
                                    &stdout,
                                    &WorkerResponse::Error {
                                        generation,
                                        message,
                                    },
                                )?;
                                continue;
                            }
                            let unique = mixed::dedup_by_lang(specs, |spec| &spec.lang);
                            if unique.len() == 1 {
                                let only = &unique[0];
                                core.start(only.model.clone(), only.vad.clone(), only.lang.clone())
                            } else {
                                let lid_path =
                                    match catalog.verified_asset_path("tiny-lid", &models_dir) {
                                        Ok(path) => path,
                                        Err(message) => {
                                            send_response(
                                                &stdout,
                                                &WorkerResponse::Error {
                                                    generation,
                                                    message,
                                                },
                                            )?;
                                            continue;
                                        }
                                    };
                                core.start_mixed(unique, lid_path)
                            }
                        };
                        match start_result {
                            Ok(worker_gen) => {
                                loaded = true;
                                host_map.insert(worker_gen, generation);
                            }
                            Err(error) => {
                                drop(host_map);
                                send_response(
                                    &stdout,
                                    &WorkerResponse::Error {
                                        generation,
                                        message: format!("{error:?}"),
                                    },
                                )?;
                            }
                        }
                    }
                    WorkerRequest::Stop { generation, .. } => {
                        if let Some((core, worker_gen)) =
                            worker.as_ref().zip(find_worker(&active_map, generation))
                        {
                            let _ = core.stop(worker_gen);
                        }
                    }
                    WorkerRequest::Cancel { generation } => {
                        if let Some((core, worker_gen)) =
                            worker.as_ref().zip(find_worker(&active_map, generation))
                        {
                            let _ = core.cancel(worker_gen);
                        }
                    }
                    WorkerRequest::Unload => {
                        if let Some(core) = worker.as_ref() {
                            if core.unload_if_idle().is_ok() {
                                loaded = false;
                            }
                        } else {
                            send_response(&stdout, &WorkerResponse::Unloaded)?;
                        }
                    }
                    WorkerRequest::Shutdown => break,
                }
            }
            Frame::Audio {
                generation,
                sequence: _,
                pcm,
            } => {
                if let Some((core, worker_gen)) =
                    worker.as_ref().zip(find_worker(&active_map, generation))
                    && let Err(error) = core.feed(worker_gen, pcm)
                {
                    let _ = core.cancel(worker_gen);
                    if error == WorkerError::QueueFull {
                        let _ = take_host(&active_map, worker_gen);
                        send_response(
                            &stdout,
                            &WorkerResponse::Error {
                                generation,
                                message: "audio queue full".into(),
                            },
                        )?;
                    }
                }
            }
        }
    }

    stop_forward.store(true, Ordering::Release);
    drop(worker);
    if let Some(thread) = forwarder.take() {
        let _ = thread.join();
    }
    Ok(())
}

fn lookup_host(map: &Mutex<HashMap<u64, u64>>, worker_gen: u64) -> Option<u64> {
    map.lock().ok()?.get(&worker_gen).copied()
}

fn take_host(map: &Mutex<HashMap<u64, u64>>, worker_gen: u64) -> Option<u64> {
    map.lock().ok()?.remove(&worker_gen)
}

fn find_worker(map: &Mutex<HashMap<u64, u64>>, host_gen: u64) -> Option<u64> {
    map.lock().ok()?.iter().find_map(|(worker_gen, mapped)| {
        if *mapped == host_gen {
            Some(*worker_gen)
        } else {
            None
        }
    })
}

fn send_response(
    stdout: &Mutex<BufWriter<io::Stdout>>,
    response: &WorkerResponse,
) -> Result<(), Box<dyn Error>> {
    let mut out = stdout.lock().map_err(|_| "stdout lock poisoned")?;
    ipc::write_control(&mut *out, response)?;
    Ok(())
}
