//! Thin wrappers around the ffmpeg / ffprobe command line tools.

use anyhow::{bail, Context, Result};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const STT_SAMPLE_RATE: u32 = 16_000;

const VIDEO_EXTENSIONS: &[&str] = &["mp4", "mov", "mkv", "webm", "avi", "m4v", "mts", "ts"];

/// All video files directly inside `dir`, sorted by name so runs are deterministic.
pub fn list_videos(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let path = entry?.path();
        let is_video = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| VIDEO_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
            .unwrap_or(false);
        if path.is_file() && is_video {
            out.push(path);
        }
    }
    out.sort();
    Ok(out)
}

/// Decode the audio track to 16 kHz mono f32, the format Whisper expects.
pub fn decode_audio_16k_mono(path: &Path) -> Result<Vec<f32>> {
    let mut child = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(path)
        .args(["-vn", "-ac", "1", "-ar", &STT_SAMPLE_RATE.to_string(), "-f", "f32le", "-"])
        .stdout(Stdio::piped())
        .spawn()
        .context("failed to start ffmpeg (is it installed?)")?;

    let mut bytes = Vec::new();
    child.stdout.take().unwrap().read_to_end(&mut bytes)?;
    let status = child.wait()?;
    if !status.success() {
        bail!("ffmpeg failed to decode audio from {}", path.display());
    }
    Ok(bytes
        .chunks_exact(4)
        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .collect())
}

/// Width and height of the first video stream.
pub fn probe_dimensions(path: &Path) -> Result<(u32, u32)> {
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v:0", "-show_entries", "stream=width,height"])
        .args(["-of", "csv=p=0:s=x"])
        .arg(path)
        .output()
        .context("failed to run ffprobe")?;
    let text = String::from_utf8_lossy(&out.stdout);
    let mut parts = text.trim().split('x');
    let (Some(w), Some(h)) = (parts.next(), parts.next()) else {
        bail!("could not read video dimensions of {}", path.display());
    };
    Ok((w.trim().parse()?, h.trim().parse()?))
}

/// Run an ffmpeg command, surfacing its stderr on failure.
pub fn run_ffmpeg(cmd: &mut Command) -> Result<()> {
    let out = cmd.output().context("failed to run ffmpeg")?;
    if !out.status.success() {
        bail!("ffmpeg failed:\n{}", String::from_utf8_lossy(&out.stderr));
    }
    Ok(())
}

/// A temp path next to `path`, unique within this process, so parallel workers
/// producing the same cached file never write to the same temp file.
pub fn temp_path(path: &Path) -> PathBuf {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("tmp");
    path.with_extension(format!("{}-{n}.part.{ext}", std::process::id()))
}
