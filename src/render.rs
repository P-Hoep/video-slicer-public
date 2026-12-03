//! Renders a plan: each slice is cut and normalized to a common format, then all
//! slices are concatenated losslessly and the audio is encoded once at the end.
//!
//! Two details keep sound and picture locked over hundreds of tiny cuts:
//! - every slice is a whole number of video frames, centred on the planned span,
//!   with its audio padded/trimmed to exactly that length;
//! - slices carry PCM audio, so the AAC encoder's priming delay is paid once for
//!   the whole video rather than once per slice.

use crate::media::run_ffmpeg;
use video_slicer_core::captions::Captioner;
use video_slicer_core::plan::Plan;
use video_slicer_core::text::narration_words;
use anyhow::{bail, Result};
use rayon::prelude::*;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

pub struct RenderConfig {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub crf: u32,
    pub preset: String,
    /// Fade length at each slice edge, to avoid clicks at the cut.
    pub fade: f64,
    /// Fade from black at the start and to black at the end of the whole video.
    pub edge_fade: f64,
    /// Seconds of black (and silence) before the fade in and after the fade out.
    pub black_pad: f64,
    pub work_dir: PathBuf,
    pub captions: Option<Captioner>,
}

pub fn render(plan: &Plan, out: &Path, cfg: &RenderConfig) -> Result<()> {
    if plan.slices.is_empty() {
        bail!("the plan has no slices to render");
    }
    let slice_dir = cfg.work_dir.join("slices");
    std::fs::create_dir_all(&slice_dir)?;

    let done = AtomicUsize::new(0);
    let total = plan.slices.len();
    let files: Vec<PathBuf> = plan
        .slices
        .par_iter()
        .map(|s| {
            let caption = match &cfg.captions {
                // During a pause the line stays up with nothing highlighted.
                Some(c) => caption_png(c, s.word..s.word + narration_words(&s.narration).len(), &cfg.work_dir.join("captions"))?,
                None => None,
            };
            let path = render_slice(&s.source, s.start, s.end, s.gain_db, caption.as_deref(), &slice_dir, cfg)?;
            let n = done.fetch_add(1, Ordering::Relaxed) + 1;
            eprint!("\rrendering slices {n}/{total}");
            Ok(path)
        })
        .collect::<Result<_>>()?;
    eprintln!();

    let list_path = cfg.work_dir.join("concat.txt");
    let list: String = files
        .iter()
        .map(|f| format!("file '{}'\n", std::fs::canonicalize(f).unwrap_or(f.clone()).display().to_string().replace('\'', "'\\''")))
        .collect();
    std::fs::write(&list_path, list)?;

    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent)?;
    }
    eprintln!("concatenating {} slices -> {}", files.len(), out.display());
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-nostdin", "-y", "-hide_banner", "-loglevel", "error"])
        .args(["-f", "concat", "-safe", "0", "-i"])
        .arg(&list_path);

    // Fading from/to black means re-encoding the picture; without it the slices are
    // joined losslessly.
    let fps = cfg.fps as f64;
    let total: f64 = plan.slices.iter().map(|s| ((s.end - s.start) * fps).round().max(1.0) / fps).sum();
    let d = cfg.edge_fade.min(total / 4.0);
    let pad = cfg.black_pad;
    // Levelled words can peak above full scale; a limiter keeps them clean.
    let limiter = "alimiter=limit=0.89:level=disabled";
    if d > 0.0 || pad > 0.0 {
        let out_at = total - d;
        let mut vf = format!("fade=t=in:st=0:d={d:.3},fade=t=out:st={out_at:.3}:d={d:.3}");
        let mut af = format!("{limiter},afade=t=in:st=0:d={d:.3},afade=t=out:st={out_at:.3}:d={d:.3}");
        if pad > 0.0 {
            vf += &format!(",tpad=start_duration={pad:.3}:stop_duration={pad:.3}:color=black");
            af += &format!(",adelay={}:all=1,apad=pad_dur={pad:.3}", (pad * 1000.0).round() as u64);
        }
        cmd.args(["-vf", &vf])
            .args(["-af", &af])
            .args(["-c:v", "libx264", "-preset", &cfg.preset, "-crf", &cfg.crf.to_string(), "-pix_fmt", "yuv420p"]);
    } else {
        cmd.args(["-af", limiter, "-c:v", "copy"]);
    }
    run_ffmpeg(cmd.args(["-c:a", "aac", "-b:a", "192k", "-movflags", "+faststart"]).arg(out))
}

/// The caption for narration words `words` as a PNG, cached in `dir`.
fn caption_png(c: &Captioner, words: std::ops::Range<usize>, dir: &Path) -> Result<Option<PathBuf>> {
    let Some(key) = c.key(words.clone()) else { return Ok(None) };
    let hash: String = Sha256::digest(key.as_bytes())[..10].iter().map(|b| format!("{b:02x}")).collect();
    let path = dir.join(format!("{hash}.png"));
    if path.exists() {
        return Ok(Some(path));
    }
    let Some(img) = c.image(words) else { return Ok(None) };
    let img = image::RgbaImage::from_raw(img.width, img.height, img.rgba).expect("caption buffer size");
    std::fs::create_dir_all(dir)?;
    let tmp = crate::media::temp_path(&path);
    img.save_with_format(&tmp, image::ImageFormat::Png)?;
    std::fs::rename(&tmp, &path)?;
    Ok(Some(path))
}

fn render_slice(
    source: &Path,
    start: f64,
    end: f64,
    gain_db: f64,
    caption: Option<&Path>,
    dir: &Path,
    cfg: &RenderConfig,
) -> Result<PathBuf> {
    let fps = cfg.fps as f64;
    let frames = ((end - start) * fps).round().max(1.0) as u64;
    let dur = frames as f64 / fps;
    let begin = ((start + end) / 2.0 - dur / 2.0).max(0.0);

    let key = format!(
        "v3|{}|{begin:.4}|{frames}|{gain_db:.1}|{}x{}@{}|{}|{}|{}|{:?}",
        source.display(),
        cfg.width,
        cfg.height,
        cfg.fps,
        cfg.crf,
        cfg.preset,
        cfg.fade,
        caption,
    );
    let hash: String = Sha256::digest(key.as_bytes())[..10].iter().map(|b| format!("{b:02x}")).collect();
    let path = dir.join(format!("{hash}.mkv"));
    if path.exists() {
        return Ok(path);
    }

    let (w, h, fade) = (cfg.width, cfg.height, cfg.fade.min(dur / 4.0));
    let filter = format!(
        "[0:v:0]scale={w}:{h}:force_original_aspect_ratio=decrease,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2,setsar=1,\
         setpts=PTS-STARTPTS,fps={fps},tpad=stop_mode=clone:stop={frames}{overlay},format=yuv420p[v];\
         [0:a:0]aresample=48000,aformat=sample_fmts=flt:channel_layouts=stereo,volume={gain_db:.2}dB,apad,atrim=0:{dur:.6},\
         afade=t=in:d={fade:.4},afade=t=out:st={st:.6}:d={fade:.4}[a]",
        fps = cfg.fps,
        st = dur - fade,
        overlay = match (caption, &cfg.captions) {
            (Some(_), Some(c)) => format!("[base];[base][1:v]overlay=0:{}", (h as f32 * c.position) as u32),
            _ => String::new(),
        },
    );

    let tmp = crate::media::temp_path(&path);
    run_ffmpeg(
        Command::new("ffmpeg")
            .args(["-nostdin", "-y", "-hide_banner", "-loglevel", "error"])
            // Read a little past the end; the exact length comes from -frames:v and atrim.
            .args(["-ss", &format!("{begin:.6}"), "-t", &format!("{:.6}", dur + 0.5), "-i"])
            .arg(source)
            .args(caption.map(|c| ["-i".as_ref(), c.as_os_str()]).into_iter().flatten())
            .args(["-filter_complex", &filter])
            .args(["-map", "[v]", "-map", "[a]", "-frames:v", &frames.to_string()])
            .args(["-c:v", "libx264", "-preset", &cfg.preset, "-crf", &cfg.crf.to_string(), "-threads", "2"])
            .args(["-c:a", "pcm_f32le"])
            .arg(&tmp),
    )?;
    std::fs::rename(&tmp, &path)?;
    Ok(path)
}
