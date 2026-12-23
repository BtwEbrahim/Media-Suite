// src-tauri/src/engine/types.rs
// Shared data contracts for modules, job progress updates, and errors.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::VecDeque;
use std::path::PathBuf;

pub const MAX_STDOUT_LINES: usize = 10_000;
pub const MAX_STDERR_TAIL: usize = 20;

/// Hardware/IO bucket a module primarily competes for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Resource {
    Cpu,
    Gpu,
    Net,
}

/// Which child-process stream produced a line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stream {
    Stdout,
    Stderr,
}

/// Lifecycle state of a submitted job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Queued,
    Running,
    Done,
    Failed,
    Cancelled,
}

/// Stable error codes returned to the UI and runner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    BadInput,
    ToolMissing,
    ToolFailed,
    OutputExists,
    Cancelled,
    Timeout,
    Io,
}

/// Structured failure payload attached to failed updates (cancelled has no error).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobError {
    pub code: ErrorCode,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stderr_tail: Option<String>,
}

impl JobError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            stderr_tail: None,
        }
    }

    pub fn with_stderr(mut self, tail: impl Into<String>) -> Self {
        self.stderr_tail = Some(tail.into());
        self
    }
}

/// Final artifact summary for completed jobs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobResult {
    pub outputs: Vec<PathBuf>,
    pub info: Value,
}

/// Execution plan produced from validated JSON input.
/// Always use `program` + `args` (never shell strings).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Plan {
    pub program: String,
    pub args: Vec<String>,
    pub outputs: Vec<PathBuf>,
    #[serde(default)]
    pub created_dirs: Vec<PathBuf>,
    pub total_hint: Option<f64>,
}

/// Incremental progress hint returned by a module while parsing a line.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Progress {
    pub percent: Option<f64>,
    pub message: Option<String>,
    pub eta_s: Option<u64>,
}

/// Bounded accumulator used while streaming child stdout and stderr.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ParseState {
    pub stdout_lines: VecDeque<String>,
    pub stderr_tail: VecDeque<String>,
    pub last_percent: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_s: Option<f64>,
}

impl ParseState {
    /// Appends a stdout line, dropping the oldest if over `MAX_STDOUT_LINES`.
    pub fn push_stdout(&mut self, line: impl Into<String>) {
        if self.stdout_lines.len() >= MAX_STDOUT_LINES {
            self.stdout_lines.pop_front();
        }
        self.stdout_lines.push_back(line.into());
    }

    /// Appends a stderr line, keeping only the last `MAX_STDERR_TAIL` lines.
    pub fn push_stderr(&mut self, line: impl Into<String>) {
        if self.stderr_tail.len() >= MAX_STDERR_TAIL {
            self.stderr_tail.pop_front();
        }
        self.stderr_tail.push_back(line.into());
    }

    /// Returns the most recently recorded stdout line, if any.
    pub fn last_stdout_line(&self) -> Option<&str> {
        self.stdout_lines.back().map(String::as_str)
    }

    pub fn set_percent(&mut self, pct: f64) {
        self.last_percent = Some(pct.clamp(0.0, 100.0));
    }
}

/// Event payload emitted to the frontend as jobs progress.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Update {
    pub job_id: String,
    pub state: JobState,
    pub percent: Option<f64>,
    pub message: String,
    pub eta_s: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub argv: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<JobResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<JobError>,
}

/// Contract implemented by every CLI tool wrapper (e.g., pandoc, ffmpeg).
pub trait Module: Send + Sync {
    fn id(&self) -> &'static str;
    fn resource(&self) -> Resource;
    fn plan(&self, input: &Value) -> Result<Plan, JobError>;
    fn parse_line(&self, stream: Stream, line: &str, state: &mut ParseState) -> Option<Progress>;
    fn finish(&self, exit_code: i32, state: &ParseState) -> Result<Value, JobError>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    // Verifies SCREAMING_SNAKE_CASE serialization for error codes.
    #[test]
    fn error_code_bad_input_serializes_as_screaming_snake() {
        let encoded = serde_json::to_string(&ErrorCode::BadInput).unwrap();
        assert_eq!(encoded, "\"BAD_INPUT\"");
    }

    // Verifies done omits `error` and failed omits `result` in JSON output.
    #[test]
    fn update_serde_skips_opposite_terminal_field() {
        let done = Update {
            job_id: "job-1".into(),
            state: JobState::Done,
            percent: Some(100.0),
            message: "completed".into(),
            eta_s: None,
            argv: None,
            result: Some(JobResult {
                outputs: vec![PathBuf::from("/tmp/out.pdf")],
                info: json!({}),
            }),
            error: None,
        };
        let done_val: Value = serde_json::to_value(&done).unwrap();
        assert!(done_val.get("result").is_some());
        assert!(done_val.get("error").is_none());

        let failed = Update {
            job_id: "job-2".into(),
            state: JobState::Failed,
            percent: None,
            message: "boom".into(),
            eta_s: None,
            argv: None,
            result: None,
            error: Some(JobError::new(ErrorCode::ToolFailed, "exit 1")),
        };
        let failed_val: Value = serde_json::to_value(&failed).unwrap();
        assert!(failed_val.get("error").is_some());
        assert!(failed_val.get("result").is_none());
    }

    // Verifies stderr ring buffer retains only the newest MAX_STDERR_TAIL lines.
    #[test]
    fn push_stderr_keeps_only_last_20_lines() {
        let mut state = ParseState::default();
        for i in 0..25 {
            state.push_stderr(format!("err-{i}"));
        }
        assert_eq!(state.stderr_tail.len(), MAX_STDERR_TAIL);
        assert_eq!(state.stderr_tail.front().map(String::as_str), Some("err-5"));
        assert_eq!(state.stderr_tail.back().map(String::as_str), Some("err-24"));
    }

    // Verifies clamping on out-of-range percentage updates.
    #[test]
    fn set_percent_clamps_above_100() {
        let mut state = ParseState::default();
        state.set_percent(150.0);
        assert_eq!(state.last_percent, Some(100.0));
    }
}
