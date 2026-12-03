//! Transcripts: words with timings, built from Whisper's tokens, plus an audio
//! energy envelope that `align` uses to tighten word boundaries.
//!
//! Whisper's DTW token timestamps fall inside each token, so the cut between two
//! tokens is placed halfway between their timestamps. A word is the run of tokens
//! from one space-prefixed token to the next.

use crate::text::normalize;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Bump when the cached format or the transcription settings change.
pub const CACHE_VERSION: u32 = 3;

/// Sample rate Whisper (and the envelope) work at.
pub const SAMPLE_RATE: u32 = 16_000;

/// Envelope resolution: one RMS value every 5 ms over a 10 ms window.
pub const ENV_HOP_SECS: f64 = 0.005;
const ENV_HOP: usize = 80;
const ENV_WIN: usize = 160;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Token {
    /// Normalized text of the token (lowercase letters/digits/apostrophes).
    pub norm: String,
    /// Start in seconds.
    pub start: f64,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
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

#[derive(Serialize, Deserialize, Clone, Debug)]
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

/// RMS envelope of 16 kHz mono audio, in tenths of a dB.
pub fn envelope(audio: &[f32]) -> Vec<i16> {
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

/// One text token as Whisper produced it.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct RawToken {
    /// Token text, with its leading space if it starts a word.
    pub text: String,
    /// Time (seconds) inside the token, e.g. its DTW timestamp.
    pub t: f64,
    /// Token probability.
    pub p: f32,
    /// First / last token of a Whisper segment.
    pub seg_first: bool,
    pub seg_last: bool,
}

/// Group Whisper's text tokens into timed words.
pub fn build_words(raw: &[RawToken], duration: f64) -> Vec<Word> {
    let norms: Vec<String> = raw.iter().map(|r| normalize(&r.text)).collect();

    // Times of the sounding tokens only; punctuation carries no sound.
    let voiced: Vec<usize> = (0..raw.len()).filter(|&k| !norms[k].is_empty()).collect();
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
        if norms[k].is_empty() {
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
        w.tokens.push(Token { norm: norms[k].clone(), start: bounds[k].0 });
        probs.push(r.p);
    }
    flush(&mut current, &mut probs, &mut words);
    words
}

/// Build a transcript from 16 kHz mono audio and Whisper's tokens.
pub fn transcript(source: PathBuf, audio: &[f32], raw: &[RawToken]) -> Transcript {
    let duration = audio.len() as f64 / SAMPLE_RATE as f64;
    Transcript { version: CACHE_VERSION, source, duration, words: build_words(raw, duration), envelope_ddb: envelope(audio) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tok(text: &str, t: f64, seg_first: bool, seg_last: bool) -> RawToken {
        RawToken { text: text.into(), t, p: 0.9, seg_first, seg_last }
    }

    #[test]
    fn groups_tokens_into_words() {
        let raw = [
            tok(" Hel", 0.2, true, false),
            tok("lo", 0.4, false, false),
            tok(",", 0.45, false, false),
            tok(" world", 0.8, false, false),
            tok(".", 0.9, false, true),
        ];
        let words = build_words(&raw, 2.0);
        assert_eq!(words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>(), ["Hello,", "world."]);
        assert_eq!(words[0].tokens.len(), 2);
        assert!((words[0].end - 0.6).abs() < 1e-9);
        assert!(words[1].seg_edge);
    }
}
