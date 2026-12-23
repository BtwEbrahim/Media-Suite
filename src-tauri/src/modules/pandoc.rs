// src-tauri/src/modules/pandoc.rs
// Document conversion module wrapping the `pandoc` CLI using argv arrays only.

use crate::engine::types::{ErrorCode, JobError, Module, ParseState, Plan, Progress, Resource, Stream};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// Supported Pandoc formats for MVP conversions (PDF stays a stretch goal).
const ALLOWED_FORMATS: [&str; 5] = ["docx", "html", "epub", "markdown", "odt"];

/// Stateless module handle for Pandoc.
pub struct Pandoc;

/// Normalizes format aliases like `"md"` to `"markdown"`, or returns `None`.
pub fn normalize_format(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "docx" => Some("docx"),
        "html" => Some("html"),
        "epub" => Some("epub"),
        "md" | "markdown" => Some("markdown"),
        "odt" => Some("odt"),
        _ => None,
    }
}

/// Infers a normalized format name from the input file's extension.
pub fn infer_from_extension(path: &Path) -> Result<&'static str, JobError> {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .ok_or_else(|| JobError::new(ErrorCode::BadInput, "cannot infer input format: missing extension"))?;

    normalize_format(ext)
        .ok_or_else(|| JobError::new(ErrorCode::BadInput, format!("unsupported input format: {ext}")))
}

/// Pure planner: validates paths/formats and builds the `pandoc` argument list.
pub fn plan_pandoc(input_val: &Value, output_val: &Value, from_val: Option<&str>, to_val: &Value) -> Result<Plan, JobError> {
    let input_str = input_val
        .as_str()
        .ok_or_else(|| JobError::new(ErrorCode::BadInput, "input must be a string path"))?;
    let output_str = output_val
        .as_str()
        .ok_or_else(|| JobError::new(ErrorCode::BadInput, "output must be a string path"))?;
    let to_raw = to_val
        .as_str()
        .ok_or_else(|| JobError::new(ErrorCode::BadInput, "to format is required"))?;

    let input_path = PathBuf::from(input_str);
    let output_path = PathBuf::from(output_str);

    // Absolute paths prevent filenames from ever looking like CLI flags.
    if !input_path.is_absolute() || !output_path.is_absolute() {
        return Err(JobError::new(ErrorCode::BadInput, "input and output must be absolute paths"));
    }

    if !input_path.is_file() {
       return Err(JobError::new(ErrorCode::BadInput, format!("input is not a file: {}", input_path.display())));
     }

    // Never overwrite existing files in place or silently clobber outputs.
    if output_path.exists() {
        return Err(JobError::new(
            ErrorCode::OutputExists,
            format!("output file already exists: {}", output_path.display()),
        ));
    }

    let to_fmt = normalize_format(to_raw)
        .filter(|f| ALLOWED_FORMATS.contains(f))
        .ok_or_else(|| JobError::new(ErrorCode::BadInput, format!("unsupported output format: {to_raw}")))?;

    let from_fmt = match from_val {
        Some(raw) => normalize_format(raw)
            .filter(|f| ALLOWED_FORMATS.contains(f))
            .ok_or_else(|| JobError::new(ErrorCode::BadInput, format!("unsupported input format: {raw}")))?,
        None => infer_from_extension(&input_path)?,
    };

    let args = vec![
        "-f".to_string(),
        from_fmt.to_string(),
        "-t".to_string(),
        to_fmt.to_string(),
        "-o".to_string(),
        output_path.to_string_lossy().into_owned(),
        input_path.to_string_lossy().into_owned(),
    ];

    Ok(Plan {
        program: "pandoc".to_string(),
        args,
        outputs: vec![output_path],
        created_dirs: Vec::new(),
        total_hint: None,
    })
}

/// Pure finish handler: turns process exit status + buffered stderr into a result or error.
pub fn finish_pandoc(exit_code: i32, state: &ParseState) -> Result<Value, JobError> {
    if exit_code == 0 {
        return Ok(json!({}));
    }

    let tail: String = state.stderr_tail.iter().cloned().collect::<Vec<_>>().join("\n");
    let err = JobError::new(ErrorCode::ToolFailed, format!("pandoc exited with code {exit_code}"));
    if tail.is_empty() {
        Err(err)
    } else {
        Err(err.with_stderr(tail))
    }
}

impl Module for Pandoc {
    fn id(&self) -> &'static str {
        "pandoc"
    }

    fn resource(&self) -> Resource {
        Resource::Cpu
    }

    fn plan(&self, input: &Value) -> Result<Plan, JobError> {
        let obj = input
            .as_object()
            .ok_or_else(|| JobError::new(ErrorCode::BadInput, "params must be a JSON object"))?;

        let input_val = obj.get("input").unwrap_or(&Value::Null);
        let output_val = obj.get("output").unwrap_or(&Value::Null);
        let from_val = obj.get("from").and_then(Value::as_str);
        let to_val = obj.get("to").unwrap_or(&Value::Null);

        plan_pandoc(input_val, output_val, from_val, to_val)
    }

    fn parse_line(&self, _stream: Stream, _line: &str, _state: &mut ParseState) -> Option<Progress> {
        None
    }

    fn finish(&self, exit_code: i32, state: &ParseState) -> Result<Value, JobError> {
        finish_pandoc(exit_code, state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_path(name: &str) -> PathBuf {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        std::env::temp_dir().join(format!("media-suite-pandoc-{nanos}-{name}"))
    }

    // Checks exact argv for an inferred md -> docx conversion.
    #[test]
    fn md_to_docx_exact_args() {
        let dir = unique_temp_path("dir");
        fs::create_dir_all(&dir).unwrap();
        let input = dir.join("notes.md");
        let output = dir.join("notes.docx");
        fs::write(&input, "# Hi").unwrap();

        let module = Pandoc;
        let plan = module
            .plan(&json!({
                "input": input.to_string_lossy(),
                "output": output.to_string_lossy(),
                "to": "docx"
            }))
            .unwrap();

        assert_eq!(plan.program, "pandoc");
        assert_eq!(
            plan.args,
            vec![
                "-f",
                "markdown",
                "-t",
                "docx",
                "-o",
                output.to_str().unwrap(),
                input.to_str().unwrap(),
            ]
        );
        assert_eq!(plan.outputs, vec![output]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn relative_path_is_bad_input() {
        let module = Pandoc;
        let err = module
            .plan(&json!({
                "input": "notes.md",
                "output": "/tmp/out.docx",
                "to": "docx"
            }))
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::BadInput);
    }

    #[test]
    fn pdf_target_is_bad_input() {
        let input = unique_temp_path("in.md");
        fs::write(&input, "hello").unwrap();
        let module = Pandoc;
        let err = module
            .plan(&json!({
                "input": input.to_string_lossy(),
                "output": unique_temp_path("out.pdf").to_string_lossy(),
                "to": "pdf"
            }))
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::BadInput);
        let _ = fs::remove_file(&input);
    }

    #[test]
    fn existing_output_is_output_exists() {
        let input = unique_temp_path("in.md");
        let output = unique_temp_path("out.docx");
        fs::write(&input, "hello").unwrap();
        fs::write(&output, "existing").unwrap();

        let module = Pandoc;
        let err = module
            .plan(&json!({
                "input": input.to_string_lossy(),
                "output": output.to_string_lossy(),
                "to": "docx"
            }))
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::OutputExists);

        let _ = fs::remove_file(&input);
        let _ = fs::remove_file(&output);
    }

    #[test]
    fn spaces_and_semicolon_stay_one_arg() {
        let dir = unique_temp_path("folder");
        fs::create_dir_all(&dir).unwrap();
        let input = dir.join("my notes; rm -rf.md");
        let output = dir.join("out; file.docx");
        fs::write(&input, "safe").unwrap();

        let module = Pandoc;
        let plan = module
            .plan(&json!({
                "input": input.to_string_lossy(),
                "output": output.to_string_lossy(),
                "to": "docx"
            }))
            .unwrap();

        assert_eq!(plan.args[5], output.to_string_lossy());
        assert_eq!(plan.args[6], input.to_string_lossy());

        let _ = fs::remove_dir_all(&dir);
    }
}
