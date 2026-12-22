// src-tauri/src/modules/ffmpeg.rs
// Video, GIF, and audio conversion module wrapping `ffmpeg` via argv arrays only.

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
    GifPalette,
    AudioMp3,
    AudioFlac,
    AudioWav,
}

impl Preset {
    pub fn parse(raw: Option<&str>) -> Result<Self, JobError> {
        match raw {
            None => Ok(Self::Mp4H264),
            Some("mp4_h264") => Ok(Self::Mp4H264),
            Some("mp4_h265") => Ok(Self::Mp4H265),
            Some("webm_vp9_opus") => Ok(Self::WebmVp9Opus),
            Some("mkv_remux") => Ok(Self::MkvRemux),
            Some("mkv_flac_audio") => Ok(Self::MkvFlacAudio),
            Some("mkv_ffv1_flac") => Ok(Self::MkvFfv1Flac),
            Some("gif_palette") => Ok(Self::GifPalette),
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
            Self::GifPalette => "gif",
            Self::AudioMp3 => "mp3",
            Self::AudioFlac => "flac",
            Self::AudioWav => "wav",
        }
    }

    pub const fn rejects_fps_or_aspect(self) -> bool {
        matches!(
            self,
            Self::MkvRemux
                | Self::MkvFlacAudio
                | Self::AudioMp3
                | Self::AudioFlac
                | Self::AudioWav
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FpsOption {
    Original,
    Fps24,
    Fps30,
    Fps60,
}

impl FpsOption {
    pub fn parse(raw: Option<&str>) -> Result<Self, JobError> {
        match raw {
            None | Some("") | Some("original") => Ok(Self::Original),
            Some("24") => Ok(Self::Fps24),
            Some("30") => Ok(Self::Fps30),
            Some("60") => Ok(Self::Fps60),
            Some(other) => Err(JobError::new(
                ErrorCode::BadInput,
                format!("invalid fps option: {other}"),
            )),
        }
    }

    pub const fn as_filter_val(self) -> Option<&'static str> {
        match self {
            Self::Original => None,
            Self::Fps24 => Some("24"),
            Self::Fps30 => Some("30"),
            Self::Fps60 => Some("60"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AspectOption {
    Original,
    Ratio16x9,
    Ratio9x16,
    Ratio1x1,
    Ratio4x3,
}

impl AspectOption {
    pub fn parse(raw: Option<&str>) -> Result<Self, JobError> {
        match raw {
            None | Some("") | Some("original") => Ok(Self::Original),
            Some("16:9") => Ok(Self::Ratio16x9),
            Some("9:16") => Ok(Self::Ratio9x16),
            Some("1:1") => Ok(Self::Ratio1x1),
            Some("4:3") => Ok(Self::Ratio4x3),
            Some(other) => Err(JobError::new(
                ErrorCode::BadInput,
                format!("invalid aspect ratio option: {other}"),
            )),
        }
    }

    pub const fn ratio_expr(self) -> Option<&'static str> {
        match self {
            Self::Original => None,
            Self::Ratio16x9 => Some("16/9"),
            Self::Ratio9x16 => Some("9/16"),
            Self::Ratio1x1 => Some("1/1"),
            Self::Ratio4x3 => Some("4/3"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AspectMode {
    Pad,
    Crop,
}

impl AspectMode {
    pub fn parse(raw: Option<&str>) -> Result<Self, JobError> {
        match raw {
            None | Some("") | Some("pad") => Ok(Self::Pad),
            Some("crop") => Ok(Self::Crop),
            Some(other) => Err(JobError::new(
                ErrorCode::BadInput,
                format!("invalid aspect mode: {other}"),
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GifOptions {
    pub fps: u32,
    pub width: u32,
    pub start_s: f64,
    pub duration_s: f64,
}

impl Default for GifOptions {
    fn default() -> Self {
        Self {
            fps: 15,
            width: 480,
            start_s: 0.0,
            duration_s: 10.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FfmpegOptions {
    pub preset: Preset,
    pub fps: FpsOption,
    pub aspect: AspectOption,
    pub aspect_mode: AspectMode,
    pub gif: GifOptions,
}

fn parse_gif_fps(val: Option<&Value>) -> Result<u32, JobError> {
    match val {
        None | Some(Value::Null) => Ok(15),
        Some(Value::Number(n)) => {
            let fps = n
                .as_u64()
                .ok_or_else(|| JobError::new(ErrorCode::BadInput, "gif_fps must be an integer"))?;
            if (1..=30).contains(&fps) {
                Ok(fps as u32)
            } else {
                Err(JobError::new(
                    ErrorCode::BadInput,
                    "gif_fps must be between 1 and 30",
                ))
            }
        }
        Some(_) => Err(JobError::new(ErrorCode::BadInput, "gif_fps must be a number")),
    }
}

fn parse_gif_width(val: Option<&Value>) -> Result<u32, JobError> {
    match val {
        None | Some(Value::Null) => Ok(480),
        Some(Value::Number(n)) => {
            let w = n
                .as_u64()
                .ok_or_else(|| JobError::new(ErrorCode::BadInput, "gif_width must be an integer"))?;
            if (64..=720).contains(&w) {
                Ok(w as u32)
            } else {
                Err(JobError::new(
                    ErrorCode::BadInput,
                    "gif_width must be between 64 and 720",
                ))
            }
        }
        Some(_) => Err(JobError::new(
            ErrorCode::BadInput,
            "gif_width must be a number",
        )),
    }
}

fn parse_gif_start(val: Option<&Value>) -> Result<f64, JobError> {
    match val {
        None | Some(Value::Null) => Ok(0.0),
        Some(Value::Number(n)) => {
            let s = n
                .as_f64()
                .ok_or_else(|| JobError::new(ErrorCode::BadInput, "gif_start must be a number"))?;
            if s.is_finite() && s >= 0.0 {
                Ok(s)
            } else {
                Err(JobError::new(
                    ErrorCode::BadInput,
                    "gif_start must be >= 0",
                ))
            }
        }
        Some(_) => Err(JobError::new(
            ErrorCode::BadInput,
            "gif_start must be a number",
        )),
    }
}

fn parse_gif_duration(val: Option<&Value>) -> Result<f64, JobError> {
    match val {
        None | Some(Value::Null) => Ok(10.0),
        Some(Value::Number(n)) => {
            let d = n
                .as_f64()
                .ok_or_else(|| JobError::new(ErrorCode::BadInput, "gif_duration must be a number"))?;
            if d.is_finite() && d > 0.0 && d <= 15.0 {
                Ok(d)
            } else {
                Err(JobError::new(
                    ErrorCode::BadInput,
                    "gif_duration must be > 0 and <= 15",
                ))
            }
        }
        Some(_) => Err(JobError::new(
            ErrorCode::BadInput,
            "gif_duration must be a number",
        )),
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

/// Builds a single combined `-vf` chain for video presets (including odd-dimension handling).
pub fn build_combined_vf(opts: FfmpegOptions) -> String {
    let mut stages: Vec<String> = Vec::new();

    if let Some(ratio) = opts.aspect.ratio_expr() {
        match opts.aspect_mode {
            AspectMode::Crop => {
                stages.push(format!(
                    "crop=if(gt(a\\,{ratio})\\,ih*{ratio}\\,iw):if(gt(a\\,{ratio})\\,ih\\,iw/({ratio}))"
                ));
            }
            AspectMode::Pad => {
                stages.push(format!(
                    "pad=if(gt(a\\,{ratio})\\,iw\\,ih*({ratio})):if(gt(a\\,{ratio})\\,iw/({ratio})\\,ih):(ow-iw)/2:(oh-ih)/2:black"
                ));
            }
        }
    }

    // Ensure even dimensions before yuv420p / libx264 / libx265 / libvpx-vp9 / ffv1.
    stages.push("crop=trunc(iw/2)*2:trunc(ih/2)*2".to_string());

    if let Some(fps) = opts.fps.as_filter_val() {
        stages.push(format!("fps={fps}"));
    }

    stages.join(",")
}

fn format_secs(secs: f64) -> String {
    if (secs - secs.round()).abs() < 1e-6 {
        format!("{}", secs.round() as u64)
    } else {
        format!("{secs:.3}")
    }
}

fn build_preset_args(opts: FfmpegOptions, input_str: &str, output_str: &str) -> Vec<String> {
    let mut args = vec![
        "-nostdin".to_string(),
        "-n".to_string(),
    ];

    if opts.preset == Preset::GifPalette {
        args.extend([
            "-ss".into(),
            format_secs(opts.gif.start_s),
            "-t".into(),
            format_secs(opts.gif.duration_s),
        ]);
    }

    args.extend(["-i".to_string(), input_str.to_string()]);

    match opts.preset {
        Preset::Mp4H264 => {
            args.extend([
                "-vf".into(),
                build_combined_vf(opts),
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
                build_combined_vf(opts),
                "-c:v".into(),
                "libx265".into(),
                "-tag:v".into(),
                "hvc1".into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
                "-c:a".into(),
                "aac".into(),
            ]);
        }
        Preset::WebmVp9Opus => {
            args.extend([
                "-vf".into(),
                build_combined_vf(opts),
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
                "-c:s".into(),
                "copy".into(),
            ]);
        }
        Preset::MkvFfv1Flac => {
            args.extend([
                "-map".into(),
                "0".into(),
                "-vf".into(),
                build_combined_vf(opts),
                "-c:v".into(),
                "ffv1".into(),
                "-c:a".into(),
                "flac".into(),
                "-c:s".into(),
                "copy".into(),
            ]);
        }
        Preset::GifPalette => {
            let filter_complex = format!(
                "fps={},scale={}:-1:flags=lanczos,split[s0][s1];[s0]palettegen[p];[s1][p]paletteuse",
                opts.gif.fps, opts.gif.width
            );
            args.extend(["-filter_complex".into(), filter_complex]);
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

/// Pure planner: validates paths, preset, fps/aspect rules, and output extension.
pub fn plan_ffmpeg_with_options(
    input_val: &Value,
    output_val: &Value,
    opts: FfmpegOptions,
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

    validate_output_extension(&output_path, opts.preset)?;

    if opts.preset.rejects_fps_or_aspect()
        && (opts.fps != FpsOption::Original || opts.aspect != AspectOption::Original)
    {
        return Err(JobError::new(
            ErrorCode::BadInput,
            "fps and aspect options are not allowed for stream-copy or audio presets",
        ));
    }

    if opts.preset == Preset::GifPalette
        && (opts.fps != FpsOption::Original || opts.aspect != AspectOption::Original)
    {
        return Err(JobError::new(
            ErrorCode::BadInput,
            "use gif_fps instead of fps for gif_palette, and keep aspect as original",
        ));
    }

    if output_path.exists() {
        return Err(JobError::new(
            ErrorCode::OutputExists,
            format!("output file already exists: {}", output_path.display()),
        ));
    }

    let args = build_preset_args(
        opts,
        &input_path.to_string_lossy(),
        &output_path.to_string_lossy(),
    );

    let total_hint = if opts.preset == Preset::GifPalette {
        Some(opts.gif.duration_s)
    } else {
        None
    };

    Ok(Plan {
        program: "ffmpeg".to_string(),
        args,
        outputs: vec![output_path],
        total_hint,
    })
}

/// Parses a single stdout/stderr line from FFmpeg into an optional progress update.
pub fn parse_ffmpeg_line(stream: Stream, line: &str, state: &mut ParseState) -> Option<Progress> {
    match stream {
        Stream::Stderr => {
            if let Some(dur) = parse_duration_secs(line) {
                if state.duration_s.is_none() {
                   state.duration_s = Some(dur);
                }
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

        let preset = Preset::parse(obj.get("preset").and_then(Value::as_str))?;
        let fps = FpsOption::parse(obj.get("fps").and_then(Value::as_str))?;
        let aspect = AspectOption::parse(obj.get("aspect").and_then(Value::as_str))?;
        let aspect_mode = AspectMode::parse(obj.get("aspect_mode").and_then(Value::as_str))?;

        let gif = if preset == Preset::GifPalette {
            GifOptions {
                fps: parse_gif_fps(obj.get("gif_fps"))?,
                width: parse_gif_width(obj.get("gif_width"))?,
                start_s: parse_gif_start(obj.get("gif_start"))?,
                duration_s: parse_gif_duration(obj.get("gif_duration"))?,
            }
        } else {
            GifOptions::default()
        };

        plan_ffmpeg_with_options(
            input_val,
            output_val,
            FfmpegOptions {
                preset,
                fps,
                aspect,
                aspect_mode,
                gif,
            },
        )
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
        assert_eq!(plan.outputs, vec![output]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn all_presets_exact_argv() {
        let dir = unique_temp_path("presets");
        fs::create_dir_all(&dir).unwrap();
        let input = dir.join("src.m2ts");
        fs::write(&input, b"media").unwrap();

        let cases: [(&str, &str, Vec<&str>, Vec<&str>); 9] = [
            (
                "mp4_h264",
                "out.mp4",
                vec![],
                vec!["-vf", "crop=trunc(iw/2)*2:trunc(ih/2)*2", "-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac"],
            ),
            (
                "mp4_h265",
                "out.mp4",
                vec![],
                vec!["-vf", "crop=trunc(iw/2)*2:trunc(ih/2)*2", "-c:v", "libx265", "-tag:v", "hvc1", "-pix_fmt", "yuv420p", "-c:a", "aac"],
            ),
            (
                "webm_vp9_opus",
                "out.webm",
                vec![],
                vec!["-vf", "crop=trunc(iw/2)*2:trunc(ih/2)*2", "-c:v", "libvpx-vp9", "-pix_fmt", "yuv420p", "-c:a", "libopus"],
            ),
            (
                "mkv_remux",
                "out.mkv",
                vec![],
                vec!["-map", "0", "-c", "copy"],
            ),
            (
                "mkv_flac_audio",
                "out.mkv",
                vec![],
                vec!["-map", "0", "-c:v", "copy", "-c:a", "flac", "-c:s", "copy"],
            ),
            (
                "mkv_ffv1_flac",
                "out.mkv",
                vec![],
                vec!["-map", "0", "-vf", "crop=trunc(iw/2)*2:trunc(ih/2)*2", "-c:v", "ffv1", "-c:a", "flac", "-c:s", "copy"],
            ),
            (
                "audio_mp3",
                "out.mp3",
                vec![],
                vec!["-vn", "-c:a", "libmp3lame"],
            ),
            (
                "audio_flac",
                "out.flac",
                vec![],
                vec!["-vn", "-c:a", "flac"],
            ),
            (
                "audio_wav",
                "out.wav",
                vec![],
                vec!["-vn", "-c:a", "pcm_s16le"],
            ),
        ];

        for (preset, out_name, pre_args, mid_args) in cases {
            let output = dir.join(out_name);
            let plan = Ffmpeg
                .plan(&json!({
                    "action": "convert",
                    "input": input.to_string_lossy(),
                    "output": output.to_string_lossy(),
                    "preset": preset
                }))
                .unwrap();

            let mut expected = vec!["-nostdin", "-n"];
            expected.extend(pre_args);
            expected.extend(["-i", input.to_str().unwrap()]);
            expected.extend(mid_args);
            expected.extend(["-progress", "pipe:1", "-nostats", output.to_str().unwrap()]);
            assert_eq!(plan.args, expected, "preset {preset} argv mismatch");
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn combined_vf_chain_fps_and_aspect_pad() {
        let dir = unique_temp_path("vf_pad");
        fs::create_dir_all(&dir).unwrap();
        let input = dir.join("clip.mkv");
        let output = dir.join("clip.mp4");
        fs::write(&input, b"fake").unwrap();

        let plan = Ffmpeg
            .plan(&json!({
                "input": input.to_string_lossy(),
                "output": output.to_string_lossy(),
                "preset": "mp4_h264",
                "fps": "30",
                "aspect": "16:9",
                "aspect_mode": "pad"
            }))
            .unwrap();

        let vf_idx = plan.args.iter().position(|a| a == "-vf").unwrap();
        let vf = &plan.args[vf_idx + 1];
        assert!(vf.starts_with("pad="));
        assert!(vf.contains("crop=trunc(iw/2)*2:trunc(ih/2)*2"));
        assert!(vf.ends_with("fps=30"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn gif_palette_preset_argv() {
        let dir = unique_temp_path("gif");
        fs::create_dir_all(&dir).unwrap();
        let input = dir.join("clip.mp4");
        let output = dir.join("anim.gif");
        fs::write(&input, b"fake").unwrap();

        let plan = Ffmpeg
            .plan(&json!({
                "input": input.to_string_lossy(),
                "output": output.to_string_lossy(),
                "preset": "gif_palette",
                "gif_start": 2,
                "gif_duration": 8,
                "gif_fps": 12,
                "gif_width": 320
            }))
            .unwrap();

        assert_eq!(plan.total_hint, Some(8.0));
        assert_eq!(
            plan.args,
            vec![
                "-nostdin",
                "-n",
                "-ss",
                "2",
                "-t",
                "8",
                "-i",
                input.to_str().unwrap(),
                "-filter_complex",
                "fps=12,scale=320:-1:flags=lanczos,split[s0][s1];[s0]palettegen[p];[s1][p]paletteuse",
                "-progress",
                "pipe:1",
                "-nostats",
                output.to_str().unwrap(),
            ]
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_fps_and_aspect_on_stream_copy_and_audio() {
        let input = unique_temp_path("in.mkv");
        fs::write(&input, b"x").unwrap();

        for (preset, out_ext) in [
            ("mkv_remux", "mkv"),
            ("mkv_flac_audio", "mkv"),
            ("audio_mp3", "mp3"),
            ("audio_flac", "flac"),
            ("audio_wav", "wav"),
        ] {
            let err = Ffmpeg
                .plan(&json!({
                    "input": input.to_string_lossy(),
                    "output": unique_temp_path(&format!("out.{out_ext}")).to_string_lossy(),
                    "preset": preset,
                    "fps": "24"
                }))
                .unwrap_err();
            assert_eq!(err.code, ErrorCode::BadInput);
        }

        let _ = fs::remove_file(&input);
    }

    #[test]
    fn rejects_unknown_preset_and_wrong_extension() {
        let input = unique_temp_path("in.mkv");
        fs::write(&input, b"x").unwrap();

        assert_eq!(
            Ffmpeg
                .plan(&json!({
                    "input": input.to_string_lossy(),
                    "output": unique_temp_path("out.mp4").to_string_lossy(),
                    "preset": "nope"
                }))
                .unwrap_err()
                .code,
            ErrorCode::BadInput
        );

        assert_eq!(
            Ffmpeg
                .plan(&json!({
                    "input": input.to_string_lossy(),
                    "output": unique_temp_path("out.mp4").to_string_lossy(),
                    "preset": "webm_vp9_opus"
                }))
                .unwrap_err()
                .code,
            ErrorCode::BadInput
        );

        let _ = fs::remove_file(&input);
    }

    #[test]
    fn gif_validation_only_applies_to_gif_preset_and_enforces_caps() {
        let input = unique_temp_path("in.mkv");
        fs::write(&input, b"x").unwrap();

        // Invalid gif_width/gif_duration are ignored for non-GIF presets.
        let plan = Ffmpeg
            .plan(&json!({
                "input": input.to_string_lossy(),
                "output": unique_temp_path("out.mp4").to_string_lossy(),
                "preset": "mp4_h264",
                "gif_width": 99999,
                "gif_duration": 99999,
                "gif_fps": 999
            }))
            .unwrap();
        assert_eq!(plan.total_hint, None);

        // Caps enforced on gif_palette.
        assert_eq!(
            Ffmpeg
                .plan(&json!({
                    "input": input.to_string_lossy(),
                    "output": unique_temp_path("out.gif").to_string_lossy(),
                    "preset": "gif_palette",
                    "gif_width": 721
                }))
                .unwrap_err()
                .code,
            ErrorCode::BadInput
        );
        assert_eq!(
            Ffmpeg
                .plan(&json!({
                    "input": input.to_string_lossy(),
                    "output": unique_temp_path("out.gif").to_string_lossy(),
                    "preset": "gif_palette",
                    "gif_fps": 31
                }))
                .unwrap_err()
                .code,
            ErrorCode::BadInput
        );
        assert_eq!(
            Ffmpeg
                .plan(&json!({
                    "input": input.to_string_lossy(),
                    "output": unique_temp_path("out.gif").to_string_lossy(),
                    "preset": "gif_palette",
                    "gif_duration": 16
                }))
                .unwrap_err()
                .code,
            ErrorCode::BadInput
        );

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
