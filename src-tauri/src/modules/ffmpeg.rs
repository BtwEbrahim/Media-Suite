// src-tauri/src/modules/ffmpeg.rs
// Video and audio conversion module wrapping `ffmpeg` via argv arrays only.

use crate::engine::types::{
    ErrorCode, JobError, Module, ParseState, Plan, Progress, Resource, Stream,
};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// Stateless module handle for FFmpeg.
pub struct Ffmpeg;

/// Supported preset identifiers (no free-text args or shell strings).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preset {
    Mp4H264,
    Mp4H265,
    WebmVp9Opus,
    MkvRemux,
    MkvFlacAudio,
    MkvFfv1Flac,
    AudioMp3,
    AudioFlac,
    AudioWav,
}

impl Preset {
    /// Parses a preset id; defaults to `Mp4H264` only when omitted (`None`),
    /// and rejects any unknown string.
    pub fn parse(raw: Option<&str>) -> Result<Self, JobError> {
        match raw {
            None => Ok(Self::Mp4H264),
            Some("mp4_h264") => Ok(Self::Mp4H264),
            Some("mp4_h265") => Ok(Self::Mp4H265),
            Some("webm_vp9_opus") => Ok(Self::WebmVp9Opus),
            Some("mkv_remux") => Ok(Self::MkvRemux),
            Some("mkv_flac_audio") => Ok(Self::MkvFlacAudio),
            Some("mkv_ffv1_flac") => Ok(Self::MkvFfv1Flac),
            Some("audio_mp3") => Ok(Self::AudioMp3),
            Some("audio_flac") => Ok(Self::AudioFlac),
            Some("audio_wav") => Ok(Self::AudioWav),
            Some(other) => Err(JobError::new(
                ErrorCode::BadInput,
                format!("unknown ffmpeg preset: {other}"),
            )),
        }
    }

    pub const fn expected_ext(self) -> &'static str {
        match self {
            Self::Mp4H264 | Self::Mp4H265 => "mp4",
            Self::WebmVp9Opus => "webm",
            Self::MkvRemux | Self::MkvFlacAudio | Self::MkvFfv1Flac => "mkv",
            Self::AudioMp3 => "mp3",
            Self::AudioFlac => "flac",
            Self::AudioWav => "wav",
        }
    }

    pub const fn is_audio_only(self) -> bool {
        matches!(self, Self::AudioMp3 | Self::AudioFlac | Self::AudioWav)
    }

    pub const fn keeps_all_streams(self) -> bool {
        matches!(
            self,
            Self::MkvRemux | Self::MkvFlacAudio | Self::MkvFfv1Flac
        )
    }
}

/// Parses `Duration: HH:MM:SS.xx` from FFmpeg stderr into seconds.
pub fn parse_duration_secs(line: &str) -> Option<f64> {
    let idx = line.find("Duration:")?;
    let rest = line[idx + "Duration:".len()..].trim_start();
    let time_part = rest.split(',').next()?.trim();
    if time_part.starts_with("N/A") {
        return None;
    }
    parse_hms_secs(time_part)
}

fn parse_hms_secs(raw: &str) -> Option<f64> {
    let mut parts = raw.split(':');
    let hours: f64 = parts.next()?.trim().parse().ok()?;
    let mins: f64 = parts.next()?.trim().parse().ok()?;
    let secs: f64 = parts.next()?.trim().parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    let total = hours * 3600.0 + mins * 60.0 + secs;
    if total.is_finite() && total > 0.0 {
        Some(total)
    } else {
        None
    }
}

fn validate_output_extension(output_path: &Path, preset: Preset) -> Result<(), JobError> {
    let expected = preset.expected_ext();
    let actual = output_path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase());

    match actual.as_deref() {
        Some(ext) if ext == expected => Ok(()),
        Some(ext) => Err(JobError::new(
            ErrorCode::BadInput,
            format!("preset requires .{expected} output, got .{ext}"),
        )),
        None => Err(JobError::new(
            ErrorCode::BadInput,
            format!("preset requires .{expected} output extension"),
        )),
    }
}

fn build_preset_args(preset: Preset, input_str: &str, output_str: &str) -> Vec<String> {
    let even_dims_filter = "crop=trunc(iw/2)*2:trunc(ih/2)*2";

    let mut args = vec![
        "-nostdin".to_string(),
        "-n".to_string(),
        "-i".to_string(),
        input_str.to_string(),
    ];

    match preset {
        Preset::Mp4H264 => {
            args.extend([
                "-vf".into(),
                even_dims_filter.into(),
                "-c:v".into(),
                "libx264".into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
                "-c:a".into(),
                "aac".into(),
            ]);
        }
        Preset::Mp4H265 => {
            args.extend([
                "-vf".into(),
                even_dims_filter.into(),
                "-c:v".into(),
                "libx265".into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
                "-c:a".into(),
                "aac".into(),
            ]);
        }
        Preset::WebmVp9Opus => {
            args.extend([
                "-vf".into(),
                even_dims_filter.into(),
                "-c:v".into(),
                "libvpx-vp9".into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
                "-c:a".into(),
                "libopus".into(),
            ]);
        }
        Preset::MkvRemux => {
            args.extend(["-map".into(), "0".into(), "-c".into(), "copy".into()]);
        }
        Preset::MkvFlacAudio => {
            args.extend([
                "-map".into(),
                "0".into(),
                "-c:v".into(),
                "copy".into(),
                "-c:a".into(),
                "flac".into(),
            ]);
        }
        Preset::MkvFfv1Flac => {
            args.extend([
                "-map".into(),
                "0".into(),
                "-c:v".into(),
                "ffv1".into(),
                "-c:a".into(),
                "flac".into(),
            ]);
        }
        Preset::AudioMp3 => {
            args.extend(["-vn".into(), "-c:a".into(), "libmp3lame".into()]);
        }
        Preset::AudioFlac => {
            args.extend(["-vn".into(), "-c:a".into(), "flac".into()]);
        }
        Preset::AudioWav => {
            args.extend(["-vn".into(), "-c:a".into(), "pcm_s16le".into()]);
        }
    }

    args.extend([
        "-progress".into(),
        "pipe:1".into(),
        "-nostats".into(),
        output_str.to_string(),
    ]);
    args
}

/// Pure planner: validates paths, preset, and output extension; builds argv array.
pub fn plan_ffmpeg_preset(
    input_val: &Value,
    output_val: &Value,
    preset_raw: Option<&str>,
) -> Result<Plan, JobError> {
    let input_str = input_val
        .as_str()
        .ok_or_else(|| JobError::new(ErrorCode::BadInput, "input must be a string path"))?;
    let output_str = output_val
        .as_str()
        .ok_or_else(|| JobError::new(ErrorCode::BadInput, "output must be a string path"))?;

    let input_path = PathBuf::from(input_str);
    let output_path = PathBuf::from(output_str);

    if !input_path.is_absolute() || !output_path.is_absolute() {
        return Err(JobError::new(
            ErrorCode::BadInput,
            "input and output must be absolute paths",
        ));
    }

    if !input_path.is_file() {
        return Err(JobError::new(
            ErrorCode::BadInput,
            format!("input is not a file: {}", input_path.display()),
        ));
    }

    let preset = Preset::parse(preset_raw)?;
    validate_output_extension(&output_path, preset)?;

    if output_path.exists() {
        return Err(JobError::new(
            ErrorCode::OutputExists,
            format!("output file already exists: {}", output_path.display()),
        ));
    }

    let args = build_preset_args(
        preset,
        &input_path.to_string_lossy(),
        &output_path.to_string_lossy(),
    );

    Ok(Plan {
        program: "ffmpeg".to_string(),
        args,
        outputs: vec![output_path],
        total_hint: None,
    })
}

/// Backwards-compatible wrapper defaulting to `mp4_h264`.
pub fn plan_ffmpeg(input_val: &Value, output_val: &Value) -> Result<Plan, JobError> {
    plan_ffmpeg_preset(input_val, output_val, Some("mp4_h264"))
}

/// Parses a single stdout/stderr line from FFmpeg into an optional progress update.
pub fn parse_ffmpeg_line(stream: Stream, line: &str, state: &mut ParseState) -> Option<Progress> {
    match stream {
        Stream::Stderr => {
            if let Some(dur) = parse_duration_secs(line) {
                state.duration_s = Some(dur);
                return Some(Progress {
                    percent: state.last_percent,
                    message: Some(format!("Duration {:.1}s", dur)),
                    eta_s: None,
                });
            }
            None
        }
        Stream::Stdout => {
            let trimmed = line.trim();
            if let Some(val) = trimmed
                .strip_prefix("out_time_us=")
                .or_else(|| trimmed.strip_prefix("out_time_ms="))
            {
                let us: f64 = val.trim().parse().ok()?;
                let elapsed_s = (us / 1_000_000.0).max(0.0);
                return progress_from_elapsed(elapsed_s, state);
            }
            if trimmed == "progress=end" {
                return Some(Progress {
                    percent: Some(100.0),
                    message: Some("Finalizing output".to_string()),
                    eta_s: Some(0),
                });
            }
            None
        }
    }
}

fn progress_from_elapsed(elapsed_s: f64, state: &ParseState) -> Option<Progress> {
    match state.duration_s {
        Some(total_s) if total_s > 0.0 => {
            let pct = ((elapsed_s / total_s) * 100.0).clamp(0.0, 99.9);
            let rem_s = (total_s - elapsed_s).max(0.0).round() as u64;
            Some(Progress {
                percent: Some(pct),
                message: Some(format!("Encoding {:.1}s / {:.1}s", elapsed_s, total_s)),
                eta_s: Some(rem_s),
            })
        }
        _ => Some(Progress {
            percent: None,
            message: Some(format!("Encoding {:.1}s", elapsed_s)),
            eta_s: None,
        }),
    }
}

/// Pure finish handler: maps exit code + stderr tail into result or JobError.
pub fn finish_ffmpeg(exit_code: i32, state: &ParseState) -> Result<Value, JobError> {
    if exit_code == 0 {
        return Ok(json!({}));
    }

    let tail: String = state.stderr_tail.iter().cloned().collect::<Vec<_>>().join("\n");
    let err = JobError::new(
        ErrorCode::ToolFailed,
        format!("ffmpeg exited with code {exit_code}"),
    );
    if tail.is_empty() {
        Err(err)
    } else {
        Err(err.with_stderr(tail))
    }
}

impl Module for Ffmpeg {
    fn id(&self) -> &'static str {
        "ffmpeg"
    }

    fn resource(&self) -> Resource {
        Resource::Cpu
    }

    fn plan(&self, input: &Value) -> Result<Plan, JobError> {
        let obj = input
            .as_object()
            .ok_or_else(|| JobError::new(ErrorCode::BadInput, "params must be a JSON object"))?;

        let action = obj.get("action").and_then(Value::as_str).unwrap_or("convert");
        if action != "convert" {
            return Err(JobError::new(
                ErrorCode::BadInput,
                format!("unsupported ffmpeg action: {action}"),
            ));
        }

        let input_val = obj.get("input").unwrap_or(&Value::Null);
        let output_val = obj.get("output").unwrap_or(&Value::Null);
        let preset_raw = obj.get("preset").and_then(Value::as_str);

        if obj.get("preset").is_some() && preset_raw.is_none() {
            return Err(JobError::new(
                ErrorCode::BadInput,
                "preset must be a string",
            ));
        }

        plan_ffmpeg_preset(input_val, output_val, preset_raw)
    }

    fn parse_line(&self, stream: Stream, line: &str, state: &mut ParseState) -> Option<Progress> {
        parse_ffmpeg_line(stream, line, state)
    }

    fn finish(&self, exit_code: i32, state: &ParseState) -> Result<Value, JobError> {
        finish_ffmpeg(exit_code, state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::types::MAX_STDERR_TAIL;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_path(name: &str) -> PathBuf {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        std::env::temp_dir().join(format!("media-suite-ffmpeg-{nanos}-{name}"))
    }

    #[test]
    fn plan_exact_argv_and_flags() {
        let dir = unique_temp_path("dir");
        fs::create_dir_all(&dir).unwrap();
        let input = dir.join("clip.mkv");
        let output = dir.join("clip.mp4");
        fs::write(&input, b"fake").unwrap();

        let plan = Ffmpeg
            .plan(&json!({
                "action": "convert",
                "input": input.to_string_lossy(),
                "output": output.to_string_lossy(),
                "preset": "mp4_h264"
            }))
            .unwrap();

        assert_eq!(plan.program, "ffmpeg");
        assert_eq!(
            plan.args,
            vec![
                "-nostdin",
                "-n",
                "-i",
                input.to_str().unwrap(),
                "-vf",
                "crop=trunc(iw/2)*2:trunc(ih/2)*2",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-progress",
                "pipe:1",
                "-nostats",
                output.to_str().unwrap(),
            ]
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn all_presets_exact_argv() {
        let dir = unique_temp_path("presets");
        fs::create_dir_all(&dir).unwrap();
        let input = dir.join("src.m2ts");
        fs::write(&input, b"media").unwrap();

        let cases: [(&str, &str, Vec<&str>); 8] = [
            (
                "mp4_h265",
                "out.mp4",
                vec!["-vf", "crop=trunc(iw/2)*2:trunc(ih/2)*2", "-c:v", "libx265", "-pix_fmt", "yuv420p", "-c:a", "aac"],
            ),
            (
                "webm_vp9_opus",
                "out.webm",
                vec!["-vf", "crop=trunc(iw/2)*2:trunc(ih/2)*2", "-c:v", "libvpx-vp9", "-pix_fmt", "yuv420p", "-c:a", "libopus"],
            ),
            (
                "mkv_remux",
                "out.mkv",
                vec!["-map", "0", "-c", "copy"],
            ),
            (
                "mkv_flac_audio",
                "out.mkv",
                vec!["-map", "0", "-c:v", "copy", "-c:a", "flac"],
            ),
            (
                "mkv_ffv1_flac",
                "out.mkv",
                vec!["-map", "0", "-c:v", "ffv1", "-c:a", "flac"],
            ),
            (
                "audio_mp3",
                "out.mp3",
                vec!["-vn", "-c:a", "libmp3lame"],
            ),
            (
                "audio_flac",
                "out.flac",
                vec!["-vn", "-c:a", "flac"],
            ),
            (
                "audio_wav",
                "out.wav",
                vec!["-vn", "-c:a", "pcm_s16le"],
            ),
        ];

        for (preset, out_name, mid_args) in cases {
            let output = dir.join(out_name);
            let plan = Ffmpeg
                .plan(&json!({
                    "action": "convert",
                    "input": input.to_string_lossy(),
                    "output": output.to_string_lossy(),
                    "preset": preset
                }))
                .unwrap();

            let mut expected = vec![
                "-nostdin",
                "-n",
                "-i",
                input.to_str().unwrap(),
            ];
            expected.extend(mid_args);
            expected.extend(["-progress", "pipe:1", "-nostats", output.to_str().unwrap()]);
            assert_eq!(plan.args, expected, "preset {preset} argv mismatch");
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_unknown_preset_and_wrong_extension() {
        let input = unique_temp_path("in.mkv");
        fs::write(&input, b"x").unwrap();

        let bad_preset = Ffmpeg
            .plan(&json!({
                "input": input.to_string_lossy(),
                "output": unique_temp_path("out.mp4").to_string_lossy(),
                "preset": "bogus_codec"
            }))
            .unwrap_err();
        assert_eq!(bad_preset.code, ErrorCode::BadInput);

        let wrong_ext = Ffmpeg
            .plan(&json!({
                "input": input.to_string_lossy(),
                "output": unique_temp_path("out.mp4").to_string_lossy(),
                "preset": "webm_vp9_opus"
            }))
            .unwrap_err();
        assert_eq!(wrong_ext.code, ErrorCode::BadInput);

        let _ = fs::remove_file(&input);
    }

    #[test]
    fn relative_path_is_bad_input() {
        let err = Ffmpeg
            .plan(&json!({
                "input": "clip.mkv",
                "output": "/tmp/out.mp4"
            }))
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::BadInput);
    }

    #[test]
    fn existing_output_is_output_exists() {
        let input = unique_temp_path("in.mkv");
        let output = unique_temp_path("out.mp4");
        fs::write(&input, b"x").unwrap();
        fs::write(&output, b"existing").unwrap();

        let err = Ffmpeg
            .plan(&json!({
                "input": input.to_string_lossy(),
                "output": output.to_string_lossy(),
                "preset": "mp4_h264"
            }))
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::OutputExists);

        let _ = fs::remove_file(&input);
        let _ = fs::remove_file(&output);
    }

    #[test]
    fn percent_uses_stderr_duration_and_none_when_unknown() {
        let mut state = ParseState::default();
        let p_unknown = Ffmpeg
            .parse_line(Stream::Stdout, "out_time_us=5000000", &mut state)
            .unwrap();
        assert_eq!(p_unknown.percent, None);

        let dur_line = "  Duration: 00:00:20.00, start: 0.000000, bitrate: 500 kb/s";
        state.push_stderr(dur_line);
        let _ = Ffmpeg.parse_line(Stream::Stderr, dur_line, &mut state);

        for i in 0..(MAX_STDERR_TAIL + 5) {
            state.push_stderr(format!("frame={i}"));
        }

        let p_known = Ffmpeg
            .parse_line(Stream::Stdout, "out_time_us=10000000", &mut state)
            .unwrap();
        assert_eq!(p_known.percent, Some(50.0));
        assert_eq!(p_known.eta_s, Some(10));
    }

    #[test]
    fn finish_nonzero_includes_stderr_tail() {
        let mut state = ParseState::default();
        state.push_stderr("Error opening input");
        let err = Ffmpeg.finish(1, &state).unwrap_err();
        assert_eq!(err.code, ErrorCode::ToolFailed);
        assert_eq!(err.stderr_tail.as_deref(), Some("Error opening input"));
    }
}
