// src-tauri/src/engine/runner.rs
// Job queue, concurrency limiter, process group runner, and Tauri commands.

use crate::engine::registry::Registry;
use crate::engine::types::{
    ErrorCode, JobError, JobResult, JobState, ParseState, Plan, Progress, Resource, Stream,
    Update,
};
use serde::Serialize;
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, State};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot, Mutex, RwLock, Semaphore};
use uuid::Uuid;

pub const JOB_UPDATE_EVENT: &str = "job://update";
const PROGRESS_THROTTLE: Duration = Duration::from_millis(100);

/// Snapshot returned by `job_list` for the UI.
#[derive(Debug, Clone, Serialize)]
pub struct JobSummary {
    pub job_id: String,
    pub module: String,
    pub action: String,
    pub state: JobState,
    pub percent: Option<f64>,
    pub message: String,
}

struct JobEntry {
    summary: JobSummary,
    cancel_tx: Option<oneshot::Sender<()>>,
}

enum StreamLine {
    Stdout(String),
    Stderr(String),
}

/// Ensures reserved output paths are released on every exit path, even on panic.
struct ReservedOutputs {
    paths: Vec<PathBuf>,
    reserved: Arc<RwLock<HashSet<PathBuf>>>,
    armed: bool,
}

impl ReservedOutputs {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for ReservedOutputs {
    fn drop(&mut self) {
        if !self.armed || self.paths.is_empty() {
            return;
        }
        let paths = std::mem::take(&mut self.paths);
        let reserved = self.reserved.clone();
        if let Ok(mut guard) = reserved.try_write() {
            for p in paths {
                guard.remove(&p);
            }
        } else {
            tokio::spawn(async move {
                let mut guard = reserved.write().await;
                for p in paths {
                    guard.remove(&p);
                }
            });
        }
    }
}

/// Shared runner state registered with Tauri via `.manage(...)`.
pub struct Runner {
    registry: Arc<Registry>,
    global_slots: Arc<Semaphore>, // Max 2 jobs at once
    gpu_slot: Arc<Semaphore>,     // Max 1 GPU job at once
    jobs: Arc<RwLock<HashMap<String, Arc<Mutex<JobEntry>>>>>,
    reserved_outputs: Arc<RwLock<HashSet<PathBuf>>>,
}

impl Runner {
    /// Creates a new runner with the handout's concurrency caps.
    pub fn new(registry: Registry) -> Self {
        Self {
            registry: Arc::new(registry),
            global_slots: Arc::new(Semaphore::new(2)),
            gpu_slot: Arc::new(Semaphore::new(1)),
            jobs: Arc::new(RwLock::new(HashMap::new())),
            reserved_outputs: Arc::new(RwLock::new(HashSet::new())),
        }
    }

    /// Helper for wiring `Runner` into `tauri::Builder::manage(...)`.
    pub fn with_default_modules() -> Self {
        let mut reg = Registry::new();
        reg.register(Box::new(crate::modules::pandoc::Pandoc));
        reg.register(Box::new(crate::modules::ffmpeg::Ffmpeg));
        reg.register(Box::new(crate::modules::exiftool::ExifTool));
        Self::new(reg)
    }

    /// Validates, reserves output paths, emits queued, and spawns the job task.
    pub async fn submit(
        &self,
        app: &AppHandle,
        module_id: String,
        action: String,
        params: Value,
    ) -> String {
        let job_id = Uuid::new_v4().to_string();
        let (cancel_tx, cancel_rx) = oneshot::channel();

        let entry = Arc::new(Mutex::new(JobEntry {
            summary: JobSummary {
                job_id: job_id.clone(),
                module: module_id.clone(),
                action: action.clone(),
                state: JobState::Queued,
                percent: None,
                message: "Queued".to_string(),
            },
            cancel_tx: Some(cancel_tx),
        }));
        self.jobs.write().await.insert(job_id.clone(), entry.clone());

        let mut merged_params = match params {
            Value::Object(map) => map,
            _ => Map::new(),
        };
        merged_params.insert("action".to_string(), Value::String(action));
        let params_value = Value::Object(merged_params);

        let module = match self.registry.get(&module_id) {
            Some(m) => m,
            None => {
                let err = JobError::new(ErrorCode::BadInput, format!("unknown module: {module_id}"));
                emit_update(app, &entry, failed_update(&job_id, err)).await;
                return job_id;
            }
        };

        let plan = match module.plan(&params_value) {
            Ok(p) => p,
            Err(err) => {
                emit_update(app, &entry, failed_update(&job_id, err)).await;
                return job_id;
            }
        };

        // Reserve output paths and newly created directories at submit time.
        let mut reserve_keys = plan.outputs.clone();
        reserve_keys.extend(plan.created_dirs.iter().cloned());
        {
            let mut guard = self.reserved_outputs.write().await;
            if let Some(conflict) = reserve_keys.iter().find(|p| guard.contains(*p)) {
                let err = JobError::new(
                    ErrorCode::OutputExists,
                    format!("output already reserved by active job: {}", conflict.display()),
                );
                emit_update(app, &entry, failed_update(&job_id, err)).await;
                return job_id;
            }
            for path in reserve_keys {
                guard.insert(path);
            }
        }

        emit_update(
            app,
            &entry,
            Update {
                job_id: job_id.clone(),
                state: JobState::Queued,
                percent: None,
                message: "Queued".to_string(),
                eta_s: None,
                argv: None,
                result: None,
                error: None,
            },
        )
        .await;

        let registry = self.registry.clone();
        let global_slots = self.global_slots.clone();
        let gpu_slot = self.gpu_slot.clone();
        let reserved_outputs = self.reserved_outputs.clone();
        let app_handle = app.clone();

        let task_job_id = job_id.clone();
        tokio::spawn(async move {
            run_job(
                app_handle,
                registry,
                module_id,
                task_job_id,
                plan,
                entry,
                global_slots,
                gpu_slot,
                reserved_outputs,
                cancel_rx,
            )
            .await;
        });

        job_id
    }

    /// Requests cancellation for a queued or running job.
    pub async fn cancel(&self, job_id: &str) -> bool {
        let entry = {
            let guard = self.jobs.read().await;
            guard.get(job_id).cloned()
        };
        let Some(entry) = entry else {
            return false;
        };
        let mut guard = entry.lock().await;
        if let Some(tx) = guard.cancel_tx.take() {
            let _ = tx.send(());
            return true;
        }
        false
    }

    /// Returns a snapshot of all known jobs.
    pub async fn list(&self) -> Vec<JobSummary> {
        let entries: Vec<Arc<Mutex<JobEntry>>> = {
            let guard = self.jobs.read().await;
            guard.values().cloned().collect()
        };
        let mut out = Vec::with_capacity(entries.len());
        for entry in entries {
            out.push(entry.lock().await.summary.clone());
        }
        out
    }
}

fn reserve_keys_for_plan(plan: &Plan) -> Vec<PathBuf> {
    let mut keys = plan.outputs.clone();
    keys.extend(plan.created_dirs.iter().cloned());
    keys
}

async fn run_job(
    app: AppHandle,
    registry: Arc<Registry>,
    module_id: String,
    job_id: String,
    plan: Plan,
    entry: Arc<Mutex<JobEntry>>,
    global_slots: Arc<Semaphore>,
    gpu_slot: Arc<Semaphore>,
    reserved_outputs: Arc<RwLock<HashSet<PathBuf>>>,
    mut cancel_rx: oneshot::Receiver<()>,
) {
    let mut guard_outputs = ReservedOutputs {
        paths: reserve_keys_for_plan(&plan),
        reserved: reserved_outputs.clone(),
        armed: true,
    };

    let resource = match registry.get(&module_id) {
        Some(m) => m.resource(),
        None => {
            emit_update(
                &app,
                &entry,
                failed_update(&job_id, JobError::new(ErrorCode::BadInput, "module missing")),
            )
            .await;
            release_outputs(&reserved_outputs, &guard_outputs.paths).await;
            guard_outputs.disarm();
            return;
        }
    };

    let _global_permit = tokio::select! {
        _ = &mut cancel_rx => {
            emit_update(&app, &entry, cancelled_update(&job_id, "Cancelled while queued")).await;
            release_outputs(&reserved_outputs, &guard_outputs.paths).await;
            guard_outputs.disarm();
            return;
        }
        permit = global_slots.acquire() => match permit {
            Ok(p) => p,
            Err(_) => {
                release_outputs(&reserved_outputs, &guard_outputs.paths).await;
                guard_outputs.disarm();
                return;
            }
        }
    };

    let _gpu_permit = if resource == Resource::Gpu {
        tokio::select! {
            _ = &mut cancel_rx => {
                emit_update(&app, &entry, cancelled_update(&job_id, "Cancelled while queued for GPU")).await;
                release_outputs(&reserved_outputs, &guard_outputs.paths).await;
                guard_outputs.disarm();
                return;
            }
            permit = gpu_slot.acquire() => match permit {
                Ok(p) => Some(p),
                Err(_) => {
                    release_outputs(&reserved_outputs, &guard_outputs.paths).await;
                    guard_outputs.disarm();
                    return;
                }
            }
        }
    } else {
        None
    };

    // Create any newly requested output folders (fail if already exists).
    for dir in &plan.created_dirs {
        if let Err(e) = fs::create_dir(dir) {
            let code = if e.kind() == ErrorKind::AlreadyExists {
                ErrorCode::OutputExists
            } else {
                ErrorCode::Io
            };
            emit_update(
                &app,
                &entry,
                failed_update(
                    &job_id,
                    JobError::new(code, format!("failed to create output folder {}: {e}", dir.display())),
                ),
            )
            .await;
            release_outputs(&reserved_outputs, &guard_outputs.paths).await;
            guard_outputs.disarm();
            return;
        }
    }

    // Re-check output existence right before spawning for preset mode.
    if plan.created_dirs.is_empty() {
        if let Some(existing) = plan.outputs.iter().find(|p| p.exists()) {
            let err = JobError::new(
                ErrorCode::OutputExists,
                format!("output file already exists: {}", existing.display()),
            );
            emit_update(&app, &entry, failed_update(&job_id, err)).await;
            release_outputs(&reserved_outputs, &guard_outputs.paths).await;
            guard_outputs.disarm();
            return;
        }
    }

    emit_update(
        &app,
        &entry,
        Update {
            job_id: job_id.clone(),
            state: JobState::Running,
            percent: None,
            message: format!("Running {}", plan.program),
            eta_s: None,
            argv: Some(plan.args.clone()),
            result: None,
            error: None,
        },
    )
    .await;

    let mut cmd = Command::new(&plan.program);
    cmd.args(&plan.args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    #[cfg(unix)]
    {
        cmd.process_group(0);
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let code = if e.kind() == ErrorKind::NotFound {
                ErrorCode::ToolMissing
            } else {
                ErrorCode::Io
            };
            cleanup_on_failure(&plan);
            emit_update(&app, &entry, failed_update(&job_id, JobError::new(code, e.to_string()))).await;
            release_outputs(&reserved_outputs, &guard_outputs.paths).await;
            guard_outputs.disarm();
            return;
        }
    };

    let pid = child.id();

    let (line_tx, mut line_rx) = mpsc::channel::<StreamLine>(256);
    let stdout_task = child.stdout.take().map(|stdout| {
        let tx = line_tx.clone();
        tokio::spawn(async move {
            read_lossy_lines(stdout, tx, true).await;
        })
    });
    let stderr_task = child.stderr.take().map(|stderr| {
        let tx = line_tx.clone();
        tokio::spawn(async move {
            read_lossy_lines(stderr, tx, false).await;
        })
    });
    drop(line_tx);

    let mut state = ParseState::default();
    state.duration_s = plan.total_hint;
    let mut last_progress_emit = Instant::now() - PROGRESS_THROTTLE;
    let mut cancelled = false;

    loop {
        tokio::select! {
            _ = &mut cancel_rx => {
                cancelled = true;
                kill_process_group(pid, &mut child).await;
                break;
            }
            maybe_line = line_rx.recv() => {
                match maybe_line {
                    Some(msg) => {
                        handle_line(
                            &app,
                            &entry,
                            registry.as_ref(),
                            &module_id,
                            &job_id,
                            &mut state,
                            &mut last_progress_emit,
                            msg,
                        )
                        .await;
                    }
                    None => break,
                }
            }
        }
    }

    drop(line_rx);
    if let Some(t) = stdout_task {
        let _ = t.await;
    }
    if let Some(t) = stderr_task {
        let _ = t.await;
    }

    let exit_status = if cancelled {
        let _ = child.wait().await;
        cleanup_on_failure(&plan);
        emit_update(&app, &entry, cancelled_update(&job_id, "Cancelled")).await;
        release_outputs(&reserved_outputs, &guard_outputs.paths).await;
        guard_outputs.disarm();
        return;
    } else {
        tokio::select! {
            _ = &mut cancel_rx => {
                kill_process_group(pid, &mut child).await;
                let _ = child.wait().await;
                cleanup_on_failure(&plan);
                emit_update(&app, &entry, cancelled_update(&job_id, "Cancelled")).await;
                release_outputs(&reserved_outputs, &guard_outputs.paths).await;
                guard_outputs.disarm();
                return;
            }
            status = child.wait() => status,
        }
    };

    let exit_code = match exit_status {
        Ok(status) => status.code().unwrap_or(-1),
        Err(e) => {
            cleanup_on_failure(&plan);
            emit_update(
                &app,
                &entry,
                failed_update(&job_id, JobError::new(ErrorCode::Io, e.to_string())),
            )
            .await;
            release_outputs(&reserved_outputs, &guard_outputs.paths).await;
            guard_outputs.disarm();
            return;
        }
    };

    let finish_res = match registry.get(&module_id) {
        Some(m) => m.finish(exit_code, &state),
        None => Err(JobError::new(ErrorCode::BadInput, "module missing")),
    };

    match finish_res {
        Ok(info) => {
            let update = Update {
                job_id,
                state: JobState::Done,
                percent: Some(100.0),
                message: "Done".to_string(),
                eta_s: Some(0),
                argv: None,
                result: Some(JobResult {
                    outputs: plan.outputs.clone(),
                    info,
                }),
                error: None,
            };
            emit_update(&app, &entry, update).await;
        }
        Err(mut err) => {
            cleanup_on_failure(&plan);
            if err.stderr_tail.is_none() && !state.stderr_tail.is_empty() {
                let tail = state.stderr_tail.iter().cloned().collect::<Vec<_>>().join("\n");
                err = err.with_stderr(tail);
            }
            emit_update(&app, &entry, failed_update(&job_id, err)).await;
        }
    }

    release_outputs(&reserved_outputs, &guard_outputs.paths).await;
    guard_outputs.disarm();
}

async fn read_lossy_lines<R>(reader: R, tx: mpsc::Sender<StreamLine>, is_stdout: bool)
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut buf_reader = BufReader::new(reader);
    let mut raw = Vec::<u8>::new();
    loop {
        raw.clear();
        match buf_reader.read_until(b'\n', &mut raw).await {
            Ok(0) => break,
            Ok(_) => {
                let text = String::from_utf8_lossy(&raw)
                    .trim_end_matches(&['\r', '\n'][..])
                    .to_string();
                let msg = if is_stdout {
                    StreamLine::Stdout(text)
                } else {
                    StreamLine::Stderr(text)
                };
                if tx.send(msg).await.is_err() {
                    break;
                }
            }
            Err(_) => break,
        }
    }
}

async fn handle_line(
    app: &AppHandle,
    entry: &Arc<Mutex<JobEntry>>,
    registry: &Registry,
    module_id: &str,
    job_id: &str,
    state: &mut ParseState,
    last_emit: &mut Instant,
    msg: StreamLine,
) {
    let (stream, line) = match msg {
        StreamLine::Stdout(l) => {
            state.push_stdout(&l);
            (Stream::Stdout, l)
        }
        StreamLine::Stderr(l) => {
            state.push_stderr(&l);
            (Stream::Stderr, l)
        }
    };

    let progress = match registry.get(module_id) {
        Some(m) => m.parse_line(stream, &line, state),
        None => None,
    };

    if let Some(Progress {
        percent,
        message,
        eta_s,
    }) = progress
    {
        if let Some(p) = percent {
            state.set_percent(p);
        }
        let now = Instant::now();
        if now.duration_since(*last_emit) >= PROGRESS_THROTTLE {
            *last_emit = now;
            let update = Update {
                job_id: job_id.to_string(),
                state: JobState::Running,
                percent: state.last_percent,
                message: message.unwrap_or_else(|| "Running".to_string()),
                eta_s,
                argv: None,
                result: None,
                error: None,
            };
            emit_update(app, entry, update).await;
        }
    }
}

#[cfg(unix)]
async fn kill_process_group(pid: Option<u32>, child: &mut tokio::process::Child) {
    if let Some(raw_pid) = pid {
        let pgid = raw_pid as libc::pid_t;
        unsafe {
            let _ = libc::killpg(pgid, libc::SIGKILL);
        }
    }
    let _ = child.kill().await;
}

#[cfg(not(unix))]
async fn kill_process_group(_pid: Option<u32>, child: &mut tokio::process::Child) {
    let _ = child.kill().await;
}

fn failed_update(job_id: &str, error: JobError) -> Update {
    Update {
        job_id: job_id.to_string(),
        state: JobState::Failed,
        percent: None,
        message: error.message.clone(),
        eta_s: None,
        argv: None,
        result: None,
        error: Some(error),
    }
}

fn cancelled_update(job_id: &str, message: &str) -> Update {
    Update {
        job_id: job_id.to_string(),
        state: JobState::Cancelled,
        percent: None,
        message: message.to_string(),
        eta_s: None,
        argv: None,
        result: None,
        error: None,
    }
}

/// Deletes ONLY files inside `created_dirs` on cancel/failure (never outside).
pub fn cleanup_created_dirs_files(created_dirs: &[PathBuf]) {
    for dir in created_dirs {
        let Ok(canon_dir) = fs::canonicalize(dir) else {
            continue;
        };
        cleanup_files_under(&canon_dir, &canon_dir);
    }
}

fn cleanup_files_under(root: &Path, current: &Path) {
    let Ok(entries) = fs::read_dir(current) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            if is_strictly_inside(root, &path) {
                let _ = fs::remove_file(&path);
            }
            continue;
        }
        if meta.is_dir() {
            cleanup_files_under(root, &path);
        } else if meta.is_file() && is_strictly_inside(root, &path) {
            let _ = fs::remove_file(&path);
        }
    }
}

fn is_strictly_inside(root: &Path, candidate: &Path) -> bool {
    let Ok(canon_candidate) = fs::canonicalize(candidate) else {
        return false;
    };
    canon_candidate.starts_with(root) && canon_candidate != root
}

fn cleanup_outputs(outputs: &[PathBuf]) {
    for path in outputs {
        let _ = fs::remove_file(path);
    }
}

fn cleanup_on_failure(plan: &Plan) {
    if !plan.created_dirs.is_empty() {
        cleanup_created_dirs_files(&plan.created_dirs);
    } else {
        cleanup_outputs(&plan.outputs);
    }
}

async fn release_outputs(reserved: &RwLock<HashSet<PathBuf>>, outputs: &[PathBuf]) {
    let mut guard = reserved.write().await;
    for path in outputs {
        guard.remove(path);
    }
}

async fn emit_update(app: &AppHandle, entry: &Arc<Mutex<JobEntry>>, update: Update) {
    {
        let mut guard = entry.lock().await;
        guard.summary.state = update.state;
        guard.summary.percent = update.percent;
        guard.summary.message = update.message.clone();
        if matches!(
            update.state,
            JobState::Done | JobState::Failed | JobState::Cancelled
        ) {
            guard.cancel_tx = None;
        }
    }
    let _ = app.emit(JOB_UPDATE_EVENT, &update);
}

#[tauri::command]
pub async fn job_submit(
    app: AppHandle,
    runner: State<'_, Runner>,
    module: String,
    action: String,
    params: Value,
) -> Result<String, String> {
    Ok(runner.submit(&app, module, action, params).await)
}

#[tauri::command]
pub async fn job_cancel(runner: State<'_, Runner>, job_id: String) -> Result<bool, String> {
    Ok(runner.cancel(&job_id).await)
}

#[tauri::command]
pub async fn job_list(runner: State<'_, Runner>) -> Result<Vec<JobSummary>, String> {
    Ok(runner.list().await)
}
