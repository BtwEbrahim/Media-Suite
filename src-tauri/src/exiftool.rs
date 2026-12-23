use serde_json::Value;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const STRIP_TIMEOUT: Duration = Duration::from_secs(30);
const POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Single public interface for ExifTool operations `[INFERRED]`.
pub struct ExifTool {
    binary: String,
}

impl Default for ExifTool {
    fn default() -> Self {
        Self::new()
    }
}

impl ExifTool {
    pub fn new() -> Self {
        Self {
            binary: "exiftool".to_string(),
        }
    }

    /// Reads metadata as JSON using an explicit argv array (no shell) `[INFERRED]`.
    pub fn read_metadata(&self, path: &Path) -> Result<Value, String> {
        validate_abs_path(path, "input")?;
        validate_jpeg_input(path)?;

        let output = Command::new(&self.binary)
            .args(["-j", "-G1", "-struct"])
            .arg(path)
            .output()
            .map_err(|e| format!("Failed to spawn exiftool: {e}"))?;

        if !output.status.success() {
            let stderr = tail_stderr(&output.stderr);
            return Err(format!(
                "exiftool read failed (status {}): {stderr}",
                output.status
            ));
        }

        let mut parsed: Vec<Value> = serde_json::from_slice(&output.stdout)
            .map_err(|e| format!("Failed to parse exiftool JSON: {e}"))?;

        parsed
            .pop()
            .ok_or_else(|| "exiftool returned empty metadata array".to_string())
    }

    /// Strips metadata into a NEW JPEG file `dst`, preserving Orientation and ICC_Profile `[KNOWN]`.
    pub fn strip_metadata(&self, src: &Path, dst: &Path) -> Result<PathBuf, String> {
        validate_abs_path(src, "source")?;
        validate_abs_path(dst, "destination")?;
        validate_jpeg_input(src)?;
        validate_jpeg_extension(dst, "destination")?;

        if src == dst {
            return Err("Destination must differ from source to avoid overwrite".to_string());
        }
        if dst.exists() || fs::symlink_metadata(dst).is_ok() {
            return Err(format!("Destination already exists: {}", dst.display()));
        }

        let dst_dir = dst
            .parent()
            .ok_or_else(|| format!("Destination has no parent directory: {}", dst.display()))?;
        let temp_path = unique_temp_path(dst_dir, src, dst)?;

        // Strip all tags, then copy Orientation and ICC_Profile back from source via argv array `[UNCERTAIN]`.
        let mut child = Command::new(&self.binary)
            .args([
                "-all=",
                "-tagsFromFile",
                "@",
                "-Orientation",
                "-ICC_Profile",
                "-o",
            ])
            .arg(&temp_path)
            .arg(src)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("Failed to spawn exiftool: {e}"))?;

        let (status, stderr) = match wait_with_timeout(&mut child, STRIP_TIMEOUT) {
            Ok(res) => res,
            Err(err) => {
                let _ = fs::remove_file(&temp_path);
                return Err(err);
            }
        };

        if !status.success() {
            let _ = fs::remove_file(&temp_path);
            return Err(format!(
                "exiftool strip failed (status {status}): {}",
                tail_stderr(&stderr)
            ));
        }

        if !temp_path.is_file() {
            return Err(format!(
                "exiftool reported success but temp output missing: {}",
                temp_path.display()
            ));
        }

        if dst.exists() || fs::symlink_metadata(dst).is_ok() {
            let _ = fs::remove_file(&temp_path);
            return Err(format!("Destination appeared before link: {}", dst.display()));
        }

        fs::hard_link(&temp_path, dst).map_err(|e| {
            let _ = fs::remove_file(&temp_path);
            format!("Failed to link stripped file into destination: {e}")
        })?;

        fs::remove_file(&temp_path)
            .map_err(|e| format!("Linked destination, but failed to remove temp file: {e}"))?;

        Ok(dst.to_path_buf())
    }
}

fn validate_abs_path(path: &Path, label: &str) -> Result<(), String> {
    if !path.is_absolute() {
        return Err(format!("{label} path must be absolute: {}", path.display()));
    }
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(format!("{label} path cannot contain '..': {}", path.display()));
    }
    Ok(())
}

fn validate_jpeg_extension(path: &Path, label: &str) -> Result<(), String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    match ext.as_deref() {
        Some("jpg") | Some("jpeg") => Ok(()),
        _ => Err(format!(
            "Only JPEG inputs/outputs are supported for {label}: {}",
            path.display()
        )),
    }
}

fn validate_jpeg_input(path: &Path) -> Result<(), String> {
    if !path.is_file() {
        return Err(format!("Input file does not exist: {}", path.display()));
    }
    validate_jpeg_extension(path, "input")?;

    let mut header = [0u8; 3];
    let mut file = fs::File::open(path)
        .map_err(|e| format!("Failed to open input file {}: {e}", path.display()))?;
    let n = file
        .read(&mut header)
        .map_err(|e| format!("Failed to read header of {}: {e}", path.display()))?;
    if n < 3 || header != [0xFF, 0xD8, 0xFF] {
        return Err(format!("File is not a valid JPEG (SOI mismatch): {}", path.display()));
    }
    Ok(())
}

fn unique_temp_path(dir: &Path, src: &Path, dst: &Path) -> Result<PathBuf, String> {
    let stem = dst
        .file_stem()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("output");
    let ext = src
        .extension()
        .and_then(|e| e.to_str())
        .filter(|e| !e.is_empty());
    let pid = std::process::id();

    for attempt in 0..32u32 {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let filename = match ext {
            Some(ext) => format!(".{stem}.tmp.{pid}.{nanos}.{attempt}.{ext}"),
            None => format!(".{stem}.tmp.{pid}.{nanos}.{attempt}"),
        };
        let candidate = dir.join(filename);
        if !candidate.exists() && fs::symlink_metadata(&candidate).is_err() {
            return Ok(candidate);
        }
    }
    Err("Could not allocate unique temp path in destination directory".to_string())
}

fn wait_with_timeout(child: &mut Child, timeout: Duration) -> Result<(ExitStatus, Vec<u8>), String> {
    let mut stderr_pipe = child.stderr.take();
    let stderr_thread = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stderr_pipe.take() {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });

    let start = Instant::now();
    let status = loop {
        if let Some(status) = child
            .try_wait()
            .map_err(|e| format!("Failed waiting on exiftool: {e}"))?
        {
            break status;
        }
        if start.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            let _ = stderr_thread.join();
            return Err(format!(
                "exiftool strip timed out after {}s",
                timeout.as_secs()
            ));
        }
        thread::sleep(POLL_INTERVAL);
    };

    let stderr = stderr_thread.join().unwrap_or_default();
    Ok((status, stderr))
}

fn tail_stderr(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    text.lines()
        .rev()
        .take(5)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join(" | ")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Minimal valid 1x1 baseline JPEG (SOF0 + DHT + SOS + EOI) `[KNOWN]`.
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

    fn make_gps_jpeg(dir: &Path) -> PathBuf {
        let jpg = dir.join("sample_gps.jpg");
        fs::write(&jpg, SAMPLE_JPEG).unwrap();

        let output = Command::new("exiftool")
            .args([
                "-overwrite_original",
                "-GPSLatitude=19.0760",
                "-GPSLatitudeRef=N",
                "-GPSLongitude=72.8777",
                "-GPSLongitudeRef=E",
            ])
            .arg(&jpg)
            .output()
            .expect("failed to run exiftool for GPS injection");

        assert!(
            output.status.success(),
            "GPS injection failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        jpg
    }

    fn exiftool_available() -> bool {
        Command::new("exiftool")
            .arg("-ver")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    #[test]
    fn rejects_relative_existing_dst_and_non_jpeg() {
        let tool = ExifTool::new();
        let dir = test_dir();
        let src = dir.join("a.jpg");
        let dst = dir.join("b.jpg");
        let png = dir.join("not_jpeg.png");
        fs::write(&src, SAMPLE_JPEG).unwrap();
        fs::write(&dst, b"exists").unwrap();
        fs::write(&png, b"\x89PNG\r\n\x1a\n").unwrap();

        assert!(tool.read_metadata(Path::new("rel/a.jpg")).is_err());
        assert!(tool.read_metadata(&png).is_err());
        assert!(tool.strip_metadata(&png, &dir.join("out.jpg")).is_err());
        assert!(tool.strip_metadata(&src, &dst).is_err());
        assert_eq!(fs::read(&dst).unwrap(), b"exists");
    }

    #[test]
    fn reads_gps_and_strips_without_touching_src() {
        if !exiftool_available() {
            return;
        }
        let tool = ExifTool::new();
        let dir = test_dir();
        let src = make_gps_jpeg(&dir);
        let src_before = fs::read(&src).unwrap();
        let dst = dir.join("clean.jpg");

        let meta = tool.read_metadata(&src).unwrap();
        let serialized = meta.to_string();
        assert!(
            serialized.contains("GPSLatitude") || serialized.contains("Composite:GPSLatitude"),
            "expected GPS tag in metadata: {serialized}"
        );

        let out_path = tool.strip_metadata(&src, &dst).unwrap();
        assert_eq!(out_path, dst);
        assert_eq!(fs::read(&src).unwrap(), src_before, "src was modified");

        let stripped_meta = tool.read_metadata(&dst).unwrap();
        assert!(!stripped_meta.to_string().contains("GPSLatitude"));
    }

    #[test]
    fn preserves_orientation_6_when_stripping() {
        if !exiftool_available() {
            return;
        }
        let tool = ExifTool::new();
        let dir = test_dir();
        let src = make_gps_jpeg(&dir);

        let orient_out = Command::new("exiftool")
            .args(["-n", "-overwrite_original", "-Orientation=6"])
            .arg(&src)
            .output()
            .expect("failed to set Orientation=6");
        assert!(
            orient_out.status.success(),
            "Orientation=6 injection failed: {}",
            String::from_utf8_lossy(&orient_out.stderr)
        );

        let dst = dir.join("oriented_clean.jpg");
        tool.strip_metadata(&src, &dst).unwrap();

        let stripped_meta = tool.read_metadata(&dst).unwrap();
        let serialized = stripped_meta.to_string();
        assert!(
            serialized.contains("Rotate 90 CW")
                || serialized.contains("\"Orientation\":6")
                || serialized.contains("\"Orientation\":\"6\""),
            "expected Orientation=6 preserved in metadata: {serialized}"
        );
        assert!(!serialized.contains("GPSLatitude"));
    }
}
