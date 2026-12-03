//! Speech-to-text with word-level timestamps, cached per input video.
//!
//! Whisper's DTW token timestamps (`t_dtw`) are turned into timed words by
//! `video_slicer_core::transcript`; `align` later tightens these bounds against
//! the audio energy, so the cache stores the raw times plus an energy envelope.

use crate::media;
use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};
use video_slicer_core::plan::Listen;
use video_slicer_core::text::narration_words;
pub use video_slicer_core::transcript::{RawToken, Transcript, CACHE_VERSION};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use whisper_rs::{
    DtwMode, DtwModelPreset, DtwParameters, FullParams, SamplingStrategy, WhisperContext,
    WhisperContextParameters, WhisperState,
};

pub struct SttConfig {
    pub model_path: PathBuf,
    pub language: String,
    pub beam_size: i32,
}

/// Load cached transcripts, transcribing any video that is missing or changed.
/// Decode strategies, tried in order. whisper.cpp can abort inside its DTW code when
/// a decoding window advances by only a few frames, killing the whole process. A
/// different decode moves the windows, and giving up DTW avoids the code entirely
/// at the cost of rougher word timings.
const ATTEMPTS: &[(&str, bool, bool)] = &[
    // (description, greedy, dtw)
    ("beam search", false, true),
    ("greedy decoding", true, true),
    ("without DTW timestamps (less precise word timings)", true, false),
];

/// Load cached transcripts, transcribing any video that is missing or changed.
/// Each transcription runs in a child process so a crash in whisper.cpp only
/// costs that attempt, not the whole run.
pub fn index_all(videos: &[PathBuf], cache_dir: &Path, cfg: &SttConfig) -> Result<Vec<Transcript>> {
    std::fs::create_dir_all(cache_dir)?;
    let exe = std::env::current_exe()?;
    let mut out = Vec::with_capacity(videos.len());

    for (i, video) in videos.iter().enumerate() {
        let cache_path = cache_dir.join(cache_file_name(video, cfg)?);
        if let Some(t) = read_cached(&cache_path) {
            eprintln!("[{}/{}] cached   {}", i + 1, videos.len(), video.display());
            out.push(t);
            continue;
        }

        eprintln!("[{}/{}] transcribing {}", i + 1, videos.len(), video.display());
        let mut done = None;
        for (attempt, (desc, _, _)) in ATTEMPTS.iter().enumerate() {
            if attempt > 0 {
                eprintln!("\n      whisper.cpp crashed; retrying {desc}");
            }
            let status = Command::new(&exe)
                .arg("--model")
                .arg(&cfg.model_path)
                .args(["--language", &cfg.language, "--beam-size", &cfg.beam_size.to_string()])
                .arg("transcribe-one")
                .arg(video)
                .arg(&cache_path)
                .args(["--attempt", &attempt.to_string()])
                .status()?;
            if status.success() {
                done = read_cached(&cache_path);
                if done.is_some() {
                    break;
                }
            }
        }
        match done {
            Some(t) => {
                eprintln!("      {} words, {:.1}s", t.words.len(), t.duration);
                out.push(t);
            }
            None => eprintln!("      warning: could not transcribe {}, skipping it", video.display()),
        }
    }
    Ok(out)
}

fn read_cached(path: &Path) -> Option<Transcript> {
    let t: Transcript = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    (t.version == CACHE_VERSION).then_some(t)
}

/// Child-process entry point: transcribe one video with the given attempt's settings.
pub fn transcribe_one(video: &Path, out: &Path, cfg: &SttConfig, attempt: usize) -> Result<()> {
    let (_, greedy, dtw) = *ATTEMPTS.get(attempt).context("unknown attempt")?;
    let ctx = load_model(cfg, dtw)?;
    let t = transcribe(&ctx, video, cfg, greedy)?;
    let tmp = out.with_extension("part");
    std::fs::write(&tmp, serde_json::to_vec(&t)?)?;
    std::fs::rename(&tmp, out)?;
    Ok(())
}

fn cache_file_name(video: &Path, cfg: &SttConfig) -> Result<String> {
    let meta = std::fs::metadata(video)?;
    let mtime = meta
        .modified()?
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let key = format!(
        "{CACHE_VERSION}|{}|{}|{mtime}|{}|{}|{}",
        std::fs::canonicalize(video)?.display(),
        meta.len(),
        cfg.model_path.file_name().unwrap_or_default().to_string_lossy(),
        cfg.language,
        cfg.beam_size,
    );
    let hash = hex(&Sha256::digest(key.as_bytes())[..8]);
    let stem = video.file_stem().unwrap_or_default().to_string_lossy();
    Ok(format!("{stem}-{hash}.json"))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn dtw_preset(model_path: &Path) -> Option<DtwModelPreset> {
    let name = model_path.file_stem()?.to_str()?.trim_start_matches("ggml-");
    // Quantized models (e.g. "large-v3-turbo-q5_0") share the base model's alignment heads.
    let base = name.split("-q").next().unwrap_or(name);
    Some(match base {
        "tiny.en" => DtwModelPreset::TinyEn,
        "tiny" => DtwModelPreset::Tiny,
        "base.en" => DtwModelPreset::BaseEn,
        "base" => DtwModelPreset::Base,
        "small.en" => DtwModelPreset::SmallEn,
        "small" => DtwModelPreset::Small,
        "medium.en" => DtwModelPreset::MediumEn,
        "medium" => DtwModelPreset::Medium,
        "large-v1" => DtwModelPreset::LargeV1,
        "large-v2" => DtwModelPreset::LargeV2,
        "large-v3" | "large" => DtwModelPreset::LargeV3,
        "large-v3-turbo" => DtwModelPreset::LargeV3Turbo,
        _ => return None,
    })
}

/// Download `ggml-<name>.bin` from the whisper.cpp model repository if it isn't present.
pub fn ensure_model(models_dir: &Path, name: &str) -> Result<PathBuf> {
    let path = models_dir.join(format!("ggml-{name}.bin"));
    if path.exists() {
        return Ok(path);
    }
    std::fs::create_dir_all(models_dir)?;
    let url = format!("https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-{name}.bin");
    eprintln!("downloading Whisper model {name} -> {}", path.display());
    let partial = path.with_extension("bin.part");
    let status = Command::new("curl")
        .args(["-L", "--fail", "--progress-bar", "-o"])
        .arg(&partial)
        .arg(&url)
        .status()
        .context("failed to run curl")?;
    if !status.success() {
        let _ = std::fs::remove_file(&partial);
        bail!("model download failed: {url}");
    }
    std::fs::rename(&partial, &path)?;
    Ok(path)
}

fn load_model(cfg: &SttConfig, with_dtw: bool) -> Result<WhisperContext> {
    // Silences whisper.cpp's console output; set VS_DEBUG=1 to see it.
    if std::env::var_os("VS_DEBUG").is_none() {
        whisper_rs::install_logging_hooks();
    }
    let mut params = WhisperContextParameters::default();
    // DTW timestamps are incompatible with flash attention in whisper.cpp.
    params.use_gpu(true).flash_attn(!with_dtw);
    match dtw_preset(&cfg.model_path).filter(|_| with_dtw) {
        Some(model_preset) => {
            params.dtw_parameters(DtwParameters {
                mode: DtwMode::ModelPreset { model_preset },
                ..Default::default()
            });
        }
        None if !with_dtw => {}
        None => eprintln!(
            "warning: no DTW preset for {}, word timings will be less precise",
            cfg.model_path.display()
        ),
    }
    WhisperContext::new_with_params(&cfg.model_path, params)
        .with_context(|| format!("loading model {}", cfg.model_path.display()))
}

fn transcribe(ctx: &WhisperContext, video: &Path, cfg: &SttConfig, greedy: bool) -> Result<Transcript> {
    let audio = media::decode_audio_16k_mono(video)?;
    if audio.is_empty() {
        return Ok(video_slicer_core::transcript::transcript(video.to_path_buf(), &audio, &[]));
    }

    let strategy = match greedy {
        true => SamplingStrategy::Greedy { best_of: 1 },
        false => SamplingStrategy::BeamSearch { beam_size: cfg.beam_size, patience: -1.0 },
    };
    let mut params = FullParams::new(strategy);
    params.set_language(Some(&cfg.language));
    params.set_token_timestamps(true);
    params.set_suppress_nst(true);
    params.set_print_progress(false);
    params.set_print_realtime(false);
    params.set_print_special(false);
    params.set_print_timestamps(false);
    params.set_progress_callback_safe(|p: i32| eprint!("\r      {p:3}%"));

    let mut state = ctx.create_state()?;
    state.full(params, &audio)?;
    eprintln!();

    // The text tokens with their DTW time, which falls inside the token.
    let eot = ctx.token_eot();
    let mut raw: Vec<RawToken> = Vec::new();
    for seg in state.as_iter() {
        let first = raw.len();
        for i in 0..seg.n_tokens() {
            let Some(tok) = seg.get_token(i) else { continue };
            if tok.token_id() >= eot {
                continue; // special and timestamp tokens
            }
            let data = tok.token_data();
            let t = if data.t_dtw >= 0 { data.t_dtw } else { data.t0 } as f64 / 100.0;
            raw.push(RawToken {
                text: tok.to_str_lossy()?.into_owned(),
                t,
                p: data.p,
                seg_first: raw.len() == first,
                seg_last: false,
            });
        }
        if raw.len() > first {
            raw.last_mut().unwrap().seg_last = true;
        }
    }
    Ok(video_slicer_core::transcript::transcript(video.to_path_buf(), &audio, &raw))
}

/// Transcribes short excerpts in isolation, to check that a slice really contains
/// the word it is supposed to. Each excerpt is padded with silence and decoded
/// without any preceding text, so Whisper can't guess the word from context.
pub struct Listener {
    state: WhisperState,
    language: String,
    audio: HashMap<PathBuf, Vec<f32>>,
    heard: HashMap<String, String>,
    cache_path: PathBuf,
}

impl Listener {
    pub fn new(cfg: &SttConfig, cache_dir: &Path) -> Result<Self> {
        let model = cfg.model_path.file_stem().unwrap_or_default().to_string_lossy();
        let cache_path = cache_dir.join(format!("heard-v3-{model}-{}.json", cfg.language));
        let heard = std::fs::read(&cache_path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let state = load_model(cfg, false)?.create_state()?;
        Ok(Self { state, language: cfg.language.clone(), audio: HashMap::new(), heard, cache_path })
    }

    pub fn save(&self) -> Result<()> {
        std::fs::write(&self.cache_path, serde_json::to_vec(&self.heard)?)?;
        Ok(())
    }
}

impl Listen for Listener {
    /// What Whisper hears in the given spans played back to back, as normalized words.
    fn hear(&mut self, spans: &[(&Path, f64, f64)]) -> Result<String> {
        let key: Vec<String> = spans.iter().map(|(p, a, b)| format!("{}|{a:.3}|{b:.3}", p.display())).collect();
        let key = key.join(";");
        if let Some(text) = self.heard.get(&key) {
            return Ok(text.clone());
        }

        let sr = media::STT_SAMPLE_RATE as f64;
        let mut speech = Vec::new();
        for &(path, start, end) in spans {
            if !self.audio.contains_key(path) {
                self.audio.insert(path.to_path_buf(), media::decode_audio_16k_mono(path)?);
            }
            let audio = &self.audio[path];
            let a = ((start * sr) as usize).min(audio.len());
            let b = ((end * sr) as usize).clamp(a, audio.len());
            speech.extend_from_slice(&audio[a..b]);
        }
        let pad = ((1.2 * sr) as usize).saturating_sub(speech.len()) / 2 + (0.2 * sr) as usize;
        let mut clip = vec![0.0; pad];
        clip.extend_from_slice(&speech);
        clip.resize(clip.len() + pad, 0.0);

        let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
        params.set_language(Some(&self.language));
        params.set_no_context(true);
        params.set_single_segment(true);
        params.set_no_timestamps(true);
        params.set_suppress_nst(true);
        params.set_print_progress(false);
        params.set_print_realtime(false);
        params.set_print_special(false);
        params.set_print_timestamps(false);
        // A clip holds a word or two; cap the output and skip temperature fallback so
        // a confused decode can't run on for hundreds of hallucinated tokens.
        params.set_max_tokens(12);
        params.set_temperature_inc(0.0);

        self.state.full(params, &clip)?;
        let mut text = String::new();
        for seg in self.state.as_iter() {
            text.push_str(&seg.to_str_lossy()?);
        }
        let words = narration_words(&text).join(" ");
        self.heard.insert(key, words.clone());
        Ok(words)
    }
}
