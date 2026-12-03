//! Speech-to-text with word-level timestamps, cached per input video.
//!
//! Whisper's DTW token timestamps (`t_dtw`) fall inside each token, so the cut
//! between two tokens is placed halfway between their timestamps. A word is the
//! run of tokens from one space-prefixed token to the next. `align` later tightens these bounds against
//! the audio energy, so the cache stores the raw times plus an energy envelope.

use crate::media;
use crate::text::{narration_words, normalize};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use whisper_rs::{
    DtwMode, DtwModelPreset, DtwParameters, FullParams, SamplingStrategy, WhisperContext,
    WhisperContextParameters, WhisperState,
};

/// Bump when the cached format or the transcription settings change.
const CACHE_VERSION: u32 = 3;

/// Envelope resolution: one RMS value every 5 ms over a 10 ms window.
pub const ENV_HOP_SECS: f64 = 0.005;
const ENV_HOP: usize = 80;
const ENV_WIN: usize = 160;

#[derive(Serialize, Deserialize, Clone)]
pub struct Token {
    /// Normalized text of the token (lowercase letters/digits/apostrophes).
    pub norm: String,
    /// Start in seconds.
    pub start: f64,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Word {
    /// Text as Whisper wrote it, including punctuation.
    pub text: String,
    pub norm: String,
    pub start: f64,
    pub end: f64,
    /// Mean token probability, a rough confidence score.
    pub prob: f32,
    /// True when the word starts or ends a Whisper segment, where timings are less reliable.
    pub seg_edge: bool,
    pub tokens: Vec<Token>,
}

#[derive(Serialize, Deserialize)]
pub struct Transcript {
    pub version: u32,
    pub source: PathBuf,
    pub duration: f64,
    pub words: Vec<Word>,
    /// RMS level in tenths of a dB, one value per `ENV_HOP_SECS`.
    pub envelope_ddb: Vec<i16>,
}

impl Transcript {
    /// Speech loudness of `[from, to]`: the power average of its loudest 60% of
    /// frames, so short silences inside the span don't drag it down.
    pub fn loudness_db(&self, from: f64, to: f64) -> Option<f64> {
        let a = (from / ENV_HOP_SECS).max(0.0) as usize;
        let b = ((to / ENV_HOP_SECS) as usize).min(self.envelope_ddb.len());
        let mut levels: Vec<i16> = self.envelope_ddb.get(a..b)?.to_vec();
        if levels.is_empty() {
            return None;
        }
        levels.sort_unstable_by(|x, y| y.cmp(x));
        levels.truncate((levels.len() * 3).div_ceil(5));
        let power = levels.iter().map(|&v| 10f64.powf(v as f64 / 100.0)).sum::<f64>() / levels.len() as f64;
        Some(10.0 * power.log10())
    }

    pub fn envelope_db(&self, t: f64) -> f32 {
        let i = ((t / ENV_HOP_SECS).round().max(0.0) as usize).min(self.envelope_ddb.len().saturating_sub(1));
        self.envelope_ddb.get(i).map(|&v| v as f32 / 10.0).unwrap_or(-100.0)
    }
}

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
    let duration = audio.len() as f64 / media::STT_SAMPLE_RATE as f64;
    let envelope_ddb = envelope(&audio);
    if audio.is_empty() {
        return Ok(Transcript { version: CACHE_VERSION, source: video.to_path_buf(), duration, words: vec![], envelope_ddb });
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

    // Collect the text tokens with their DTW time. That time falls inside the
    // token, so the cut between two tokens goes halfway between their times.
    struct Raw {
        text: String,
        norm: String,
        t: f64,
        p: f32,
        seg_first: bool,
        seg_last: bool,
    }
    let eot = ctx.token_eot();
    let mut raw: Vec<Raw> = Vec::new();
    for seg in state.as_iter() {
        let first = raw.len();
        for i in 0..seg.n_tokens() {
            let Some(tok) = seg.get_token(i) else { continue };
            if tok.token_id() >= eot {
                continue; // special and timestamp tokens
            }
            let text = tok.to_str_lossy()?.into_owned();
            let data = tok.token_data();
            let t = if data.t_dtw >= 0 { data.t_dtw } else { data.t0 } as f64 / 100.0;
            let norm = normalize(&text);
            raw.push(Raw { text, norm, t, p: data.p, seg_first: raw.len() == first, seg_last: false });
        }
        if raw.len() > first {
            raw.last_mut().unwrap().seg_last = true;
        }
    }

    // Times of the sounding tokens only; punctuation carries no sound.
    let voiced: Vec<usize> = (0..raw.len()).filter(|&k| !raw[k].norm.is_empty()).collect();
    let mut bounds = vec![(0.0, 0.0); raw.len()];
    for (n, &k) in voiced.iter().enumerate() {
        let t = raw[k].t;
        let before = n.checked_sub(1).map(|m| (raw[voiced[m]].t + t) / 2.0).unwrap_or(t - 0.15);
        let after = voiced.get(n + 1).map(|&m| (t + raw[m].t) / 2.0).unwrap_or(t + 0.15);
        bounds[k] = (before.max(0.0), after.min(duration));
    }

    let mut words: Vec<Word> = Vec::new();
    let mut current: Option<Word> = None;
    let mut probs: Vec<f32> = Vec::new();
    let flush = |current: &mut Option<Word>, probs: &mut Vec<f32>, words: &mut Vec<Word>| {
        if let Some(mut w) = current.take() {
            w.prob = probs.iter().sum::<f32>() / probs.len().max(1) as f32;
            w.text = w.text.trim().to_string();
            w.norm = normalize(&w.text);
            if !w.norm.is_empty() {
                words.push(w);
            }
        }
        probs.clear();
    };

    for (k, r) in raw.iter().enumerate() {
        if r.seg_first {
            flush(&mut current, &mut probs, &mut words);
        }
        if r.norm.is_empty() {
            if let Some(w) = current.as_mut() {
                w.text.push_str(&r.text);
                w.seg_edge |= r.seg_last;
            }
            continue;
        }
        let hyphen_join = current.as_ref().is_some_and(|w| w.text.ends_with('-'));
        if current.is_none() || r.text.starts_with(' ') || r.text.starts_with('-') || hyphen_join {
            flush(&mut current, &mut probs, &mut words);
            current = Some(Word {
                text: String::new(),
                norm: String::new(),
                start: bounds[k].0,
                end: bounds[k].1,
                prob: 0.0,
                seg_edge: r.seg_first,
                tokens: Vec::new(),
            });
        }
        let w = current.as_mut().unwrap();
        w.text.push_str(&r.text);
        w.end = bounds[k].1;
        w.seg_edge |= r.seg_last;
        w.tokens.push(Token { norm: r.norm.clone(), start: bounds[k].0 });
        probs.push(r.p);
    }
    flush(&mut current, &mut probs, &mut words);

    Ok(Transcript { version: CACHE_VERSION, source: video.to_path_buf(), duration, words, envelope_ddb })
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

    /// What Whisper hears in the given spans played back to back, as normalized words.
    pub fn hear(&mut self, spans: &[(&Path, f64, f64)]) -> Result<String> {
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

    pub fn save(&self) -> Result<()> {
        std::fs::write(&self.cache_path, serde_json::to_vec(&self.heard)?)?;
        Ok(())
    }
}

fn envelope(audio: &[f32]) -> Vec<i16> {
    let n = audio.len() / ENV_HOP + 1;
    (0..n)
        .map(|i| {
            let center = i * ENV_HOP;
            let lo = center.saturating_sub(ENV_WIN / 2);
            let hi = (center + ENV_WIN / 2).min(audio.len());
            if hi <= lo {
                return -1000;
            }
            let ms = audio[lo..hi].iter().map(|s| s * s).sum::<f32>() / (hi - lo) as f32;
            let db = 10.0 * (ms + 1e-10).log10();
            (db * 10.0).round().clamp(-1000.0, 0.0) as i16
        })
        .collect()
}
