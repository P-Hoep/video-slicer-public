//! WebAssembly bindings for the video-slicer core, used by the web app.
//!
//! The planner listens to candidate takes in isolation, but in the browser the
//! listening model (Whisper on WebGPU) is asynchronous and lives in JavaScript.
//! So planning is resumable: `Planner::plan` runs the deterministic planner
//! against a cache of what has been heard so far. When it needs a span that
//! hasn't been heard yet it stops and returns `{"need": ...}`; the page transcribes
//! that span, calls `add_heard`, and plans again. Earlier answers come from the
//! cache, so each rerun picks up where the last one stopped.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use video_slicer_core::align::AlignConfig;
use video_slicer_core::captions::Captioner;
use video_slicer_core::plan::{self, Listen, PlanConfig};
use video_slicer_core::text::{narration_words, Pauses};
use video_slicer_core::transcript::{self, RawToken, Transcript};
use wasm_bindgen::prelude::*;

fn js_err(e: impl std::fmt::Display) -> JsError {
    JsError::new(&e.to_string())
}

/// Normalized narration words, as the planner sees them.
#[wasm_bindgen]
pub fn words(text: &str) -> Vec<String> {
    narration_words(text)
}

/// Build a transcript (JSON) from 16 kHz mono audio and Whisper tokens (JSON
/// array of `{text, t, p, seg_first, seg_last}`).
#[wasm_bindgen]
pub fn build_transcript(source: &str, audio: &[f32], tokens_json: &str) -> Result<String, JsError> {
    let raw: Vec<RawToken> = serde_json::from_str(tokens_json).map_err(js_err)?;
    let t = transcript::transcript(source.into(), audio, &raw);
    serde_json::to_string(&t).map_err(js_err)
}

/// Spans the planner wants to hear, keyed like the native listener's cache.
#[derive(Serialize)]
struct Need {
    key: String,
    spans: Vec<NeedSpan>,
}

#[derive(Serialize)]
struct NeedSpan {
    source: String,
    start: f64,
    end: f64,
}

fn span_key(spans: &[(&Path, f64, f64)]) -> String {
    spans.iter().map(|(p, a, b)| format!("{}|{a:.3}|{b:.3}", p.display())).collect::<Vec<_>>().join(";")
}

/// Answers from the cache; on a miss, records what is needed and fails.
struct CacheListener<'a> {
    heard: &'a HashMap<String, String>,
    need: Option<Need>,
}

impl Listen for CacheListener<'_> {
    fn hear(&mut self, spans: &[(&Path, f64, f64)]) -> anyhow::Result<String> {
        let key = span_key(spans);
        if let Some(text) = self.heard.get(&key) {
            return Ok(text.clone());
        }
        let spans = spans.iter().map(|(p, a, b)| NeedSpan { source: p.display().to_string(), start: *a, end: *b }).collect();
        self.need = Some(Need { key, spans });
        anyhow::bail!("needs listening")
    }
}

/// Options the page can set; anything left out takes the CLI's default.
#[derive(Deserialize)]
#[serde(default)]
struct Options {
    max_run: usize,
    variety: f32,
    seed: u64,
    pause_scale: f64,
    sounds: bool,
    check: bool,
    max_checks: usize,
    offset_ms: f64,
    pad_pre_ms: f64,
    pad_post_ms: f64,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            max_run: 1,
            variety: 0.4,
            seed: 0,
            pause_scale: 1.0,
            sounds: true,
            check: true,
            max_checks: 6,
            offset_ms: 0.0,
            pad_pre_ms: 15.0,
            pad_post_ms: 35.0,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
enum Step<T> {
    Done(T),
    Need(Need),
}

#[wasm_bindgen]
pub struct Planner {
    transcripts: Vec<Transcript>,
    heard: HashMap<String, String>,
}

#[wasm_bindgen]
impl Planner {
    /// `transcripts_json`: a JSON array of transcripts. Each `source` is the id
    /// the page uses for that video.
    #[wasm_bindgen(constructor)]
    pub fn new(transcripts_json: &str) -> Result<Planner, JsError> {
        Ok(Planner { transcripts: serde_json::from_str(transcripts_json).map_err(js_err)?, heard: HashMap::new() })
    }

    /// Record what was heard for a span key (raw text; it is normalized here).
    pub fn add_heard(&mut self, key: String, text: &str) {
        self.heard.insert(key, narration_words(text).join(" "));
    }

    /// The listening cache as JSON, so the page can keep it between sessions.
    pub fn heard_json(&self) -> String {
        serde_json::to_string(&self.heard).unwrap_or_default()
    }

    pub fn load_heard(&mut self, json: &str) {
        if let Ok(map) = serde_json::from_str::<HashMap<String, String>>(json) {
            self.heard.extend(map);
        }
    }

    /// Word counts over all transcripts, as JSON `{word: count}`.
    pub fn vocab(&self) -> String {
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for w in self.transcripts.iter().flat_map(|t| &t.words) {
            *counts.entry(w.norm.as_str()).or_default() += 1;
        }
        serde_json::to_string(&counts).unwrap_or_default()
    }

    /// For each narration word: "word" when it is spoken somewhere, "sounds" when it
    /// can be spelled from sub-word tokens of other words, otherwise "missing".
    pub fn coverage(&self, narration: &str) -> String {
        let mut known: std::collections::HashSet<&str> = std::collections::HashSet::new();
        let mut pieces: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for w in self.transcripts.iter().flat_map(|t| &t.words) {
            known.insert(&w.norm);
            for t in &w.tokens {
                pieces.insert(&t.norm);
            }
        }
        let spellable = |word: &str| {
            let chars: Vec<char> = word.chars().collect();
            let mut ok = vec![false; chars.len() + 1];
            ok[0] = true;
            for end in 1..=chars.len() {
                ok[end] = (end.saturating_sub(12)..end)
                    .any(|start| ok[start] && pieces.contains(chars[start..end].iter().collect::<String>().as_str()));
            }
            ok[chars.len()]
        };
        let out: Vec<(String, &str)> = narration_words(narration)
            .into_iter()
            .map(|w| {
                let status = if known.contains(w.as_str()) {
                    "word"
                } else if spellable(&w) {
                    "sounds"
                } else {
                    "missing"
                };
                (w, status)
            })
            .collect();
        serde_json::to_string(&out).unwrap_or_default()
    }

    /// Plan `narration`. Returns JSON: `{"done": plan}` or `{"need": {key, spans}}`.
    pub fn plan(&self, narration: &str, options_json: &str) -> Result<String, JsError> {
        let o: Options = serde_json::from_str(options_json).map_err(js_err)?;
        let cfg = PlanConfig {
            max_run: o.max_run,
            variety: o.variety,
            reuse_penalty: 0.3,
            seed: o.seed,
            allow_sounds: o.sounds,
            max_checks: o.max_checks,
            pauses: (o.pause_scale > 0.0).then(|| Pauses::scaled(o.pause_scale)),
            align: AlignConfig {
                pad_pre: o.pad_pre_ms / 1000.0,
                pad_post: o.pad_post_ms / 1000.0,
                offset: o.offset_ms / 1000.0,
                ..Default::default()
            },
        };
        let mut listener = CacheListener { heard: &self.heard, need: None };
        let result = plan::build_plan(
            &self.transcripts,
            narration,
            &cfg,
            o.check.then_some(&mut listener as &mut dyn Listen),
            &mut |_, _| {},
        );
        let step = match (result, listener.need) {
            (Ok(p), _) => Step::Done(p),
            (Err(_), Some(need)) => Step::Need(need),
            (Err(e), None) => return Err(js_err(e)),
        };
        serde_json::to_string(&step).map_err(js_err)
    }

    /// Calibrate the timing offset. Returns `{"done": {offset, pass_rate}}` or a need.
    pub fn calibrate(&self, samples: usize) -> Result<String, JsError> {
        let mut listener = CacheListener { heard: &self.heard, need: None };
        let result = video_slicer_core::calibrate::run(&self.transcripts, &mut listener, &AlignConfig::default(), samples, |_, _| {});
        let step = match (result, listener.need) {
            (Ok((offset, pass_rate)), _) => Step::Done(serde_json::json!({ "offset": offset, "pass_rate": pass_rate })),
            (Err(_), Some(need)) => Step::Need(need),
            (Err(e), None) => return Err(js_err(e)),
        };
        serde_json::to_string(&step).map_err(js_err)
    }
}

/// Whether what was heard matches the target words: "exact", "contains" or "wrong".
#[wasm_bindgen]
pub fn judge(heard: &str, target: &str) -> String {
    let v = plan::judge(&narration_words(heard).join(" "), &narration_words(target));
    format!("{v:?}").to_lowercase()
}

#[wasm_bindgen]
pub struct Captions {
    inner: Captioner,
}

#[wasm_bindgen]
pub struct CaptionImage {
    pub width: u32,
    pub height: u32,
    rgba: Vec<u8>,
}

#[wasm_bindgen]
impl CaptionImage {
    /// Straight-alpha RGBA pixels.
    pub fn rgba(&self) -> Vec<u8> {
        self.rgba.clone()
    }
}

#[wasm_bindgen]
impl Captions {
    #[wasm_bindgen(constructor)]
    pub fn new(narration: &str, width: u32, height: u32) -> Result<Captions, JsError> {
        let inner = Captioner::new(narration, video_slicer_core::DEFAULT_FONT.to_vec(), "default", width, height).map_err(js_err)?;
        Ok(Captions { inner })
    }

    /// Top of the caption block as a fraction of the frame height.
    pub fn position(&self) -> f32 {
        self.inner.position
    }

    pub fn key(&self, start: usize, end: usize) -> Option<String> {
        self.inner.key(start..end)
    }

    pub fn image(&self, start: usize, end: usize) -> Option<CaptionImage> {
        self.inner.image(start..end).map(|i| CaptionImage { width: i.width, height: i.height, rgba: i.rgba })
    }
}
