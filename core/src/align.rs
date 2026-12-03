//! Tightens Whisper's word boundaries against the audio itself.
//!
//! DTW timestamps are usually within a few tens of milliseconds, which is enough to
//! clip a consonant or catch the tail of a neighbouring word. For each boundary we
//! snap to the quietest point nearby (the natural gap between words), trim leading
//! and trailing silence, then add a little padding back so onsets and releases
//! aren't clipped.

use crate::transcript::{Transcript, ENV_HOP_SECS};

#[derive(Clone, Debug)]
pub struct AlignConfig {
    /// How far (seconds) a boundary may move to find a quieter cut point.
    pub snap_window: f64,
    /// Padding kept before the first voiced frame.
    pub pad_pre: f64,
    /// Padding kept after the last voiced frame.
    pub pad_post: f64,
    /// Words longer than this are assumed to include a pause and are capped.
    pub max_word: f64,
    /// Silence threshold as a fraction of the way from noise floor to speech level.
    pub silence_rel: f32,
    /// Constant correction (seconds) added to Whisper's timestamps; see `calibrate`.
    pub offset: f64,
}

impl Default for AlignConfig {
    fn default() -> Self {
        Self { snap_window: 0.06, pad_pre: 0.015, pad_post: 0.035, max_word: 1.4, silence_rel: 0.3, offset: 0.0 }
    }
}

/// Per-transcript alignment state (the silence threshold depends on the recording).
pub struct Aligner<'a> {
    t: &'a Transcript,
    cfg: AlignConfig,
    threshold_db: f32,
}

#[derive(Clone, Copy, Debug)]
pub struct Span {
    pub start: f64,
    pub end: f64,
    /// False when no frame inside the span rose above the silence threshold,
    /// which usually means Whisper mistimed the word.
    pub voiced: bool,
}

impl<'a> Aligner<'a> {
    pub fn new(t: &'a Transcript, cfg: &AlignConfig) -> Self {
        let mut levels: Vec<i16> = t.envelope_ddb.clone();
        levels.sort_unstable();
        let pct = |p: f64| -> f32 {
            if levels.is_empty() {
                return -100.0;
            }
            levels[((levels.len() - 1) as f64 * p) as usize] as f32 / 10.0
        };
        let floor = pct(0.10);
        let speech = pct(0.90);
        let threshold_db = floor + cfg.silence_rel * (speech - floor);
        Self { t, cfg: cfg.clone(), threshold_db }
    }

    /// Refine every word of the transcript. Where one word runs straight into the
    /// next, both share a single cut point, so neighbouring slices never overlap.
    pub fn refine_words(&self) -> Vec<Span> {
        let words = &self.t.words;
        let (w, off) = (self.cfg.snap_window, self.cfg.offset);
        let mut spans = Vec::with_capacity(words.len());
        let mut left = 0.0;

        for (i, word) in words.iter().enumerate() {
            let connected_prev = i > 0 && self.connected(i - 1);
            let start = if connected_prev { left } else { self.quietest(word.start + off, w, w * 0.6).max(left) };
            let mut end = if self.connected(i) {
                self.quietest(words[i + 1].start + off, w, w)
            } else {
                let raw_end = word.end.min(word.start + self.cfg.max_word) + off;
                self.quietest(raw_end.min(self.t.duration), w * 0.6, w)
            };
            if end <= start + 0.04 {
                end = start + 0.04;
            }
            left = end;
            spans.push(self.trim(start, end));
        }
        spans
    }

    /// Whether word `i` runs directly into word `i + 1` (no pause between them).
    fn connected(&self, i: usize) -> bool {
        let words = &self.t.words;
        i + 1 < words.len()
            && words[i + 1].start - words[i].end < 0.01
            && words[i + 1].start - words[i].start <= self.cfg.max_word
    }

    /// Trim silence inside `[s, e]`, then pad back out without leaving it.
    fn trim(&self, s: f64, e: f64) -> Span {
        let mut a = s;
        while a < e && self.t.envelope_db(a) < self.threshold_db {
            a += ENV_HOP_SECS;
        }
        let mut b = e;
        while b > a && self.t.envelope_db(b) < self.threshold_db {
            b -= ENV_HOP_SECS;
        }
        if b - a < 0.02 {
            return Span { start: s, end: e, voiced: false };
        }
        Span {
            start: (a - self.cfg.pad_pre).max(s),
            end: (b + self.cfg.pad_post).min(e),
            voiced: true,
        }
    }

    /// Whether `[from, to]` stays below the silence threshold (nobody speaking).
    pub fn is_quiet(&self, from: f64, to: f64) -> bool {
        let mut t = from.max(0.0);
        while t <= to.min(self.t.duration) {
            if self.t.envelope_db(t) >= self.threshold_db {
                return false;
            }
            t += ENV_HOP_SECS;
        }
        to <= self.t.duration
    }

    /// Snap a point inside a word (between sub-word sounds) to the quietest nearby frame.
    pub fn snap_inner(&self, t: f64) -> f64 {
        let w = self.cfg.snap_window * 0.5;
        self.quietest(t + self.cfg.offset, w, w)
    }

    /// The quietest frame in `[at - before, at + after]`, biased towards `at` so a
    /// near-tie doesn't drag the cut away from where Whisper put it.
    fn quietest(&self, at: f64, before: f64, after: f64) -> f64 {
        let from = (at - before).max(0.0);
        let to = (at + after).min(self.t.duration).max(from);
        let reach = before.max(after).max(1e-6);
        let mut best = (at.clamp(from, to), f32::MAX);
        let mut t = from;
        while t <= to {
            let score = self.t.envelope_db(t) + 3.0 * ((t - at).abs() / reach) as f32;
            if score < best.1 {
                best = (t, score);
            }
            t += ENV_HOP_SECS;
        }
        best.0
    }
}
