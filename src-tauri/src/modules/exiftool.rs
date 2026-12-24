// src-tauri/src/modules/exiftool.rs
// Metadata inspection, stripping, and editing module wrapping `exiftool` via argv arrays only.

use crate::engine::types::{
    ErrorCode, JobError, Module, ParseState, Plan, Progress, Resource, Stream, MAX_STDOUT_LINES,
};
use serde_json::{json, Value};
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

/// Stateless module handle for ExifTool (never spawns processes outside tests)[cite: 8, 9].
pub struct ExifTool;

const ALLOWED_EDIT_TAGS: [&str; 4] = [
    "Artist",
    "Copyright",
    "ImageDescription",
    "DateTimeOriginal",
];

fn validate_abs_no_parent(path: &Path, label: &str) -> Result<(), JobError> {
    if !path.is_absolute() {
        return Err(JobError::new(
            ErrorCode::BadInput,
            format!("{label} must be an absolute path: {}", path.display()),
        ));
    }
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(JobError::new(
            ErrorCode::BadInput,
            format!("{label} cannot contain '..': {}", path.display()),
        ));
    }
    Ok(())
}

fn validate_jpeg_ext(path: &Path, label: &str) -> Result<(), JobError> {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("jpg") | Some("jpeg") => Ok(()),
        _ => Err(JobError::new(
            ErrorCode::BadInput,
            format!("only JPEG files are supported for {label}: {}", path.display()),
        )),
    }
}

fn validate_jpeg_input(path: &Path) -> Result<(), JobError> {
    validate_abs_no_parent(path, "input")?;
    validate_jpeg_ext(path, "input")?;

    if !path.is_file() {
        return Err(JobError::new(
            ErrorCode::BadInput,
            format!("input is not a file: {}", path.display()),
        ));
    }

    let mut file = fs::File::open(path).map_err(|e| {
        JobError::new(
            ErrorCode::Io,
            format!("failed to open input {}: {e}", path.display()),
        )
    })?;
    let mut soi = [0u8; 3];
    let n = file.read(&mut soi).map_err(|e| {
        JobError::new(
            ErrorCode::Io,
            format!("failed to read input header {}: {e}", path.display()),
        )
    })?;
    if n < 3 || soi != [0xFF, 0xD8, 0xFF] {
        return Err(JobError::new(
            ErrorCode::BadInput,
            format!("input is not a valid JPEG: {}", path.display()),
        ));
    }
    Ok(())
}

fn plan_output_path(
    obj: &serde_json::Map<String, Value>,
    input_path: &Path,
) -> Result<PathBuf, JobError> {
    let output_str = obj
        .get("output")
        .and_then(Value::as_str)
        .ok_or_else(|| JobError::new(ErrorCode::BadInput, "output must be a string path"))?;
    let output_path = PathBuf::from(output_str);

    validate_abs_no_parent(&output_path, "output")?;
    validate_jpeg_ext(&output_path, "output")?;

    if input_path == output_path {
        return Err(JobError::new(
            ErrorCode::BadInput,
            "output must differ from input",
        ));
    }
    if output_path.exists() || fs::symlink_metadata(&output_path).is_ok() {
        return Err(JobError::new(
            ErrorCode::OutputExists,
            format!("output file already exists: {}", output_path.display()),
        ));
    }
    Ok(output_path)
}

/// Pure planner: validates inputs and constructs `exiftool` argv for `"read"`, `"strip"`, or `"edit"`.
pub fn plan_exiftool(params: &Value) -> Result<Plan, JobError> {
    let obj = params
        .as_object()
        .ok_or_else(|| JobError::new(ErrorCode::BadInput, "params must be a JSON object"))?;

    let op = obj
        .get("op")
        .and_then(Value::as_str)
        .ok_or_else(|| JobError::new(ErrorCode::BadInput, "op must be 'read', 'strip', or 'edit'"))?;

    let input_str = obj
        .get("input")
        .and_then(Value::as_str)
        .ok_or_else(|| JobError::new(ErrorCode::BadInput, "input must be a string path"))?;
    let input_path = PathBuf::from(input_str);
    validate_jpeg_input(&input_path)?;

    match op {
        "read" => Ok(Plan {
            program: "exiftool".to_string(),
            args: vec![
                "-a".to_string(),
                "-j".to_string(),
                "-G1".to_string(),
                "-struct".to_string(),
                input_path.to_string_lossy().into_owned(),
            ],
            outputs: Vec::new(),
            created_dirs: Vec::new(),
            total_hint: None,
        }),
        "strip" => {
            let output_path = plan_output_path(obj, &input_path)?;
            Ok(Plan {
                program: "exiftool".to_string(),
                args: vec![
                    "-q".to_string(),
                    "-all=".to_string(),
                    "-tagsFromFile".to_string(),
                    "@".to_string(),
                    "-Orientation".to_string(),
                    "-ICC_Profile".to_string(),
                    "-o".to_string(),
                    output_path.to_string_lossy().into_owned(),
                    input_path.to_string_lossy().into_owned(),
                ],
                outputs: vec![output_path],
                created_dirs: Vec::new(),
                total_hint: None,
            })
        }
        "edit" => {
            let output_path = plan_output_path(obj, &input_path)?;
            let tags_obj = obj
                .get("tags")
                .and_then(Value::as_object)
                .ok_or_else(|| JobError::new(ErrorCode::BadInput, "tags must be a JSON object"))?;

            if tags_obj.is_empty() {
                return Err(JobError::new(ErrorCode::BadInput, "tags must not be empty"));
            }

            let mut args = vec!["-q".to_string()];
            for (key, val) in tags_obj {
                if !ALLOWED_EDIT_TAGS.contains(&key.as_str()) {
                    return Err(JobError::new(
                        ErrorCode::BadInput,
                        format!("tag not allowed for edit: {key}"),
                    ));
                }
                let val_str = val.as_str().ok_or_else(|| {
                    JobError::new(ErrorCode::BadInput, format!("tag {key} must be a string"))
                })?;
                args.push(format!("-{key}={val_str}"));
            }

            args.push("-o".to_string());
            args.push(output_path.to_string_lossy().into_owned());
            args.push(input_path.to_string_lossy().into_owned());

            Ok(Plan {
                program: "exiftool".to_string(),
                args,
                outputs: vec![output_path],
                created_dirs: Vec::new(),
                total_hint: None,
            })
        }
        _ => Err(JobError::new(
            ErrorCode::BadInput,
            format!("unsupported exiftool op: {op}"),
        )),
    }
}

/// Pure finish handler: never guesses strip on failed or empty read output[cite: 8, 9].
pub fn finish_exiftool(exit_code: i32, state: &ParseState) -> Result<Value, JobError> {
    let stderr_tail = state
        .stderr_tail
        .iter()
        .cloned()
        .collect::<Vec<_>>()
        .join("\n");

    if exit_code != 0 {
        let err = JobError::new(
            ErrorCode::ToolFailed,
            format!("exiftool exited with code {exit_code}"),
        );
        return Err(if stderr_tail.is_empty() {
            err
        } else {
            err.with_stderr(stderr_tail)
        });
    }

    if state.stdout_lines.is_empty() {
        return Ok(json!({}));
    }

    let first = state.stdout_lines.front().map(|s| s.trim_start()).unwrap_or("");
    if !first.starts_with('[') && !first.starts_with('{') {
        return Err(JobError::new(
            ErrorCode::ToolFailed,
            "exiftool read returned non-JSON stdout",
        ));
    }

    if state.stdout_lines.len() >= MAX_STDOUT_LINES {
        let err = JobError::new(
            ErrorCode::ToolFailed,
            "exiftool stdout reached MAX_STDOUT_LINES; JSON output may be truncated",
        );
        return Err(if stderr_tail.is_empty() {
            err
        } else {
            err.with_stderr(stderr_tail)
        });
    }

    let raw = state
        .stdout_lines
        .iter()
        .cloned()
        .collect::<Vec<_>>()
        .join("\n");

    let mut rows: Vec<Value> = serde_json::from_str(&raw).map_err(|e| {
        let err = JobError::new(
            ErrorCode::ToolFailed,
            format!("exiftool JSON truncated or invalid: {e}"),
        );
        if stderr_tail.is_empty() {
            err
        } else {
            err.with_stderr(stderr_tail)
        }
    })?;

    let entry = rows.pop().ok_or_else(|| {
        JobError::new(ErrorCode::ToolFailed, "exiftool returned empty metadata array")
    })?;

    Ok(json!({ "metadata": entry }))
}

impl Module for ExifTool {
    fn id(&self) -> &'static str {
        "exiftool"
    }

    fn resource(&self) -> Resource {
        Resource::Cpu
    }

    fn plan(&self, input: &Value) -> Result<Plan, JobError> {
        plan_exiftool(input)
    }

    fn parse_line(&self, _stream: Stream, _line: &str, _state: &mut ParseState) -> Option<Progress> {
        None
    }

    fn finish(&self, exit_code: i32, state: &ParseState) -> Result<Value, JobError> {
        finish_exiftool(exit_code, state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use std::time::{SystemTime, UNIX_EPOCH};

    const SAMPLE_JPEG: &[u8] = &[
        0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46, 0x49, 0x46, 0x00, 0x01, 0x01, 0x00, 0x00,
        0x01, 0x00, 0x01, 0x00, 0x00, 0xFF, 0xDB, 0x00, 0x43, 0x00, 0x08, 0x06, 0x06, 0x07, 0x06,
        0x05, 0x08, 0x07, 0x07, 0x07, 0x09, 0x09, 0x08, 0x0A, 0x0C, 0x14, 0x0D, 0x0C, 0x0B, 0x0B,
        0x0C, 0x19, 0x12, 0x13, 0x0F, 0x14, 0x1D, 0x1A, 0x1F, 0x1E, 0x1D, 0x1A, 0x1C, 0x1C, 0x20,
        0x24, 0x2E, 0x27, 0x20, 0x22, 0x2C, 0x23, 0x1C, 0x1C, 0x28, 0x37, 0x29, 0x2C, 0x30, 0x31,
        0x34, 0x34, 0x34, 0x1F, 0x27, 0x39, 0x3D, 0x38, 0x32, 0x3C, 0x2E, 0x33, 0x34, 0x32, 0xFF,
        0xC0, 0x00, 0x0B, 0x08, 0x00, 0x01, 0x00, 0x01, 0x01, 0x01, 0x11, 0x00, 0xFF, 0xC4, 0x00,
        0x14, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x09, 0xFF, 0xC4, 0x00, 0x14, 0x10, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xFF, 0xDA, 0x00, 0x08,
        0x01, 0x01, 0x00, 0x00, 0x3F, 0x00, 0xD2, 0xCF, 0x20, 0xFF, 0xD9,
    ];

    fn test_dir() -> PathBuf {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = home.join("media-suite-test").join(format!("exif-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn run_plan(plan: &Plan) -> (i32, ParseState) {
        let out = Command::new(&plan.program)
            .args(&plan.args)
            .output()
            .expect("failed to execute planned argv");
        let mut state = ParseState::default();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            state.push_stdout(line);
        }
        for line in String::from_utf8_lossy(&out.stderr).lines() {
            state.push_stderr(line);
        }
        (out.status.code().unwrap_or(-1), state)
    }

    fn exiftool_available() -> bool {
        Command::new("exiftool")
            .arg("-ver")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    fn make_gps_jpeg(dir: &Path) -> PathBuf {
        let jpg = dir.join("sample_gps.jpg");
        fs::write(&jpg, SAMPLE_JPEG).unwrap();
        let out = Command::new("exiftool")
            .args([
                "-overwrite_original",
                "-GPSLatitude=19.0760",
                "-GPSLatitudeRef=N",
                "-GPSLongitude=72.8777",
                "-GPSLongitudeRef=E",
            ])
            .arg(&jpg)
            .output()
            .expect("exiftool GPS injection failed");
        assert!(out.status.success());
        jpg
    }

    #[test]
    fn strip_plan_exact_args_include_quiet_flag() {
        let m = ExifTool;
        let dir = test_dir();
        let src = dir.join("in.jpg");
        let dst = dir.join("out.jpg");
        fs::write(&src, SAMPLE_JPEG).unwrap();

        let plan = m
            .plan(&json!({
                "op": "strip",
                "input": src.to_string_lossy(),
                "output": dst.to_string_lossy()
            }))
            .unwrap();

        assert_eq!(plan.program, "exiftool");
        assert_eq!(
            plan.args,
            vec![
                "-q",
                "-all=",
                "-tagsFromFile",
                "@",
                "-Orientation",
                "-ICC_Profile",
                "-o",
                dst.to_str().unwrap(),
                src.to_str().unwrap(),
            ]
        );
        assert_eq!(plan.outputs, vec![dst]);
    }

    #[test]
    fn read_plan_exact_args_include_a_flag() {
        let m = ExifTool;
        let dir = test_dir();
        let src = dir.join("in.jpg");
        fs::write(&src, SAMPLE_JPEG).unwrap();

        let plan = m
            .plan(&json!({ "op": "read", "input": src.to_string_lossy() }))
            .unwrap();

        assert_eq!(plan.program, "exiftool");
        assert_eq!(
            plan.args,
            vec!["-a", "-j", "-G1", "-struct", src.to_str().unwrap()]
        );
        assert!(plan.outputs.is_empty());
    }

    #[test]
    fn plan_validation_guards() {
        let m = ExifTool;
        let dir = test_dir();
        let src = dir.join("in.jpg");
        let dst = dir.join("out.jpg");
        let png = dir.join("bad.png");
        fs::write(&src, SAMPLE_JPEG).unwrap();
        fs::write(&dst, b"exists").unwrap();
        fs::write(&png, b"\x89PNG\r\n\x1a\n").unwrap();

        assert_eq!(
            m.plan(&json!({"op": "read", "input": "rel.jpg"})).unwrap_err().code,
            ErrorCode::BadInput
        );
        assert_eq!(
            m.plan(&json!({"op": "read", "input": dir.join("../in.jpg").to_string_lossy()}))
                .unwrap_err()
                .code,
            ErrorCode::BadInput
        );
        assert_eq!(
            m.plan(&json!({"op": "read", "input": png.to_string_lossy()})).unwrap_err().code,
            ErrorCode::BadInput
        );
        assert_eq!(
            m.plan(&json!({"op": "strip", "input": src.to_string_lossy(), "output": dst.to_string_lossy()}))
                .unwrap_err()
                .code,
            ErrorCode::OutputExists
        );
    }

    #[test]
    fn finish_handles_empty_strip_and_rejects_failed_or_truncated() {
        let m = ExifTool;
        let empty = ParseState::default();
        assert_eq!(m.finish(0, &empty).unwrap(), json!({}));
        assert_eq!(m.finish(1, &empty).unwrap_err().code, ErrorCode::ToolFailed);

        let mut non_json = ParseState::default();
        non_json.push_stdout("1 image files created");
        assert_eq!(m.finish(0, &non_json).unwrap_err().code, ErrorCode::ToolFailed);

        let mut truncated = ParseState::default();
        truncated.push_stdout("[{\"SourceFile\": \"a.jpg\"");
        assert_eq!(m.finish(0, &truncated).unwrap_err().code, ErrorCode::ToolFailed);

        let mut capped = ParseState::default();
        for i in 0..MAX_STDOUT_LINES {
            capped.push_stdout(format!("line-{i}"));
        }
        assert_eq!(m.finish(0, &capped).unwrap_err().code, ErrorCode::ToolFailed);
    }

    #[test]
    fn read_and_strip_via_planned_argv() {
        if !exiftool_available() {
            return;
        }
        let m = ExifTool;
        let dir = test_dir();
        let src = make_gps_jpeg(&dir);
        let dst = dir.join("clean.jpg");
        let orig = fs::read(&src).unwrap();

        let read_plan = m.plan(&json!({"op": "read", "input": src.to_string_lossy()})).unwrap();
        let (code, state) = run_plan(&read_plan);
        let meta = m.finish(code, &state).unwrap();
        assert!(meta.to_string().contains("GPSLatitude"));

        let strip_plan = m
            .plan(&json!({"op": "strip", "input": src.to_string_lossy(), "output": dst.to_string_lossy()}))
            .unwrap();
        let (code, state) = run_plan(&strip_plan);
        assert_eq!(m.finish(code, &state).unwrap(), json!({}));
        assert_eq!(fs::read(&src).unwrap(), orig);

        let clean_read = m.plan(&json!({"op": "read", "input": dst.to_string_lossy()})).unwrap();
        let (code, state) = run_plan(&clean_read);
        assert!(!m.finish(code, &state).unwrap().to_string().contains("GPSLatitude"));
    }

    #[test]
    fn orientation_6_survives_planned_strip() {
        if !exiftool_available() {
            return;
        }
        let m = ExifTool;
        let dir = test_dir();
        let src = make_gps_jpeg(&dir);
        let orient = Command::new("exiftool")
            .args(["-n", "-overwrite_original", "-Orientation=6"])
            .arg(&src)
            .output()
            .unwrap();
        assert!(orient.status.success());

        let dst = dir.join("rot.jpg");
        let strip_plan = m
            .plan(&json!({"op": "strip", "input": src.to_string_lossy(), "output": dst.to_string_lossy()}))
            .unwrap();
        let (code, state) = run_plan(&strip_plan);
        assert_eq!(m.finish(code, &state).unwrap(), json!({}));

        let read_plan = m.plan(&json!({"op": "read", "input": dst.to_string_lossy()})).unwrap();
        let (code, state) = run_plan(&read_plan);
        let meta = m.finish(code, &state).unwrap().to_string();
        assert!(meta.contains("Rotate 90 CW") || meta.contains("\"Orientation\":6"));
        assert!(!meta.contains("GPSLatitude"));
    }

    #[test]
    fn edit_rejects_filename_and_allows_empty_removal_arg() {
        let m = ExifTool;
        let dir = test_dir();
        let src = dir.join("in.jpg");
        let dst = dir.join("out.jpg");
        fs::write(&src, SAMPLE_JPEG).unwrap();

        let bad = m
            .plan(&json!({
                "op": "edit",
                "input": src.to_string_lossy(),
                "output": dst.to_string_lossy(),
                "tags": { "FileName": "hacked.jpg" }
            }))
            .unwrap_err();
        assert_eq!(bad.code, ErrorCode::BadInput);

        let plan = m
            .plan(&json!({
                "op": "edit",
                "input": src.to_string_lossy(),
                "output": dst.to_string_lossy(),
                "tags": { "Artist": "Ebrahim", "Copyright": "" }
            }))
            .unwrap();
        assert!(plan.args.contains(&"-Artist=Ebrahim".to_string()));
        assert!(plan.args.contains(&"-Copyright=".to_string()));
        assert_eq!(plan.outputs, vec![dst]);
    }

    #[test]
    fn edit_removes_one_tag_and_keeps_source_and_other_metadata() {
        if !exiftool_available() {
            return;
        }
        let m = ExifTool;
        let dir = test_dir();
        let src = make_gps_jpeg(&dir);
        let orig = fs::read(&src).unwrap();

        let seed_dst = dir.join("seeded.jpg");
        let seed_plan = m
            .plan(&json!({
                "op": "edit",
                "input": src.to_string_lossy(),
                "output": seed_dst.to_string_lossy(),
                "tags": { "Artist": "Seed", "Copyright": "2026" }
            }))
            .unwrap();
        let (code, state) = run_plan(&seed_plan);
        assert!(m.finish(code, &state).is_ok());

        let edited_dst = dir.join("edited.jpg");
        let edit_plan = m
            .plan(&json!({
                "op": "edit",
                "input": seed_dst.to_string_lossy(),
                "output": edited_dst.to_string_lossy(),
                "tags": { "Artist": "Ebrahim", "Copyright": "" }
            }))
            .unwrap();
        let (code, state) = run_plan(&edit_plan);
        assert!(m.finish(code, &state).is_ok());

        assert_eq!(fs::read(&src).unwrap(), orig, "source must remain unchanged");

        let read_plan = m
            .plan(&json!({ "op": "read", "input": edited_dst.to_string_lossy() }))
            .unwrap();
        let (code, state) = run_plan(&read_plan);
        let meta = m.finish(code, &state).unwrap().to_string();
        assert!(meta.contains("Ebrahim"));
        assert!(meta.contains("GPSLatitude"));
        assert!(!meta.contains("\"Copyright\":\"2026\""));
    }
}
