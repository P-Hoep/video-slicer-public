//! Matches narration words against the transcribed clips and produces an edit
//! decision list (the plan) that `render` turns into video.
//!
//! For each position in the narration we try, in order:
//!   1. a run of up to `max_run` consecutive narration words spoken consecutively
//!      in one source (only when `max_run > 1`),
//!   2. the single word,
//!   3. "sounds": the word spelled out of Whisper sub-word tokens taken from other
//!      words (e.g. "unstoppable" = "un" + "stop" + "pable"), fewest pieces first.
//!
//! Among candidates we prefer confident, voiced, unused occurrences from a
//! different source than the previous cut, which keeps the edit jumping between videos.
//! With a `Listener`, each chosen take is also transcribed on its own and rejected
//! if it doesn't sound like the target (e.g. it caught part of a neighbouring word).

use crate::align::{AlignConfig, Aligner, Span};
use crate::text::{narration_words, word_pauses, Pauses};
use crate::transcript::Transcript;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Something that can transcribe short excerpts in isolation: Whisper in the CLI,
/// or the browser's model in the web app.
pub trait Listen {
    /// What is heard in the given spans played back to back, as normalized words.
    fn hear(&mut self, spans: &[(&Path, f64, f64)]) -> Result<String>;
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum MatchKind {
    Phrase,
    Word,
    Sound,
    /// A stretch where nobody speaks, held at punctuation and line breaks.
    Pause,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Slice {
    /// The narration word(s) this slice voices.
    pub narration: String,
    /// Index of the (first) narration word this slice voices, for captions.
    #[serde(default)]
    pub word: usize,
    pub kind: MatchKind,
    /// What Whisper heard in the source for this slice.
    pub heard: String,
    pub source: PathBuf,
    pub start: f64,
    pub end: f64,
    /// Volume change applied to this slice to even out levels between sources.
    #[serde(default)]
    pub gain_db: f64,
    /// Result of listening to this slice in isolation, when checking was enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<Check>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Check {
    pub heard: String,
    pub verdict: Verdict,
}

/// How well an isolated slice matched its target, best first.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    /// Heard as exactly the target.
    Exact,
    /// The target was heard with extra words around it. Usually Whisper completing
    /// a lone word into a phrase ("morning" -> "good morning"), sometimes real bleed.
    Contains,
    /// Heard as something else, e.g. a clipped or merged sound ("hard" -> "card").
    Wrong,
}

pub fn judge(heard: &str, target: &[String]) -> Verdict {
    let heard: Vec<&str> = heard.split_whitespace().collect();
    if heard.concat() == target.concat() {
        Verdict::Exact
    } else if heard.windows(target.len()).any(|w| w.iter().zip(target).all(|(a, b)| a == b)) {
        Verdict::Contains
    } else {
        Verdict::Wrong
    }
}

#[derive(Serialize, Deserialize)]
pub struct Plan {
    pub narration: String,
    pub slices: Vec<Slice>,
    /// Narration words that couldn't be matched at all; they are skipped in the render.
    pub missing: Vec<String>,
}

/// Loudness (RMS over the voiced part of a word) every word is levelled to.
const TARGET_LOUDNESS_DB: f64 = -20.0;

pub struct PlanConfig {
    pub max_run: usize,
    /// Score penalty for cutting to the same source as the previous slice.
    pub variety: f32,
    /// Score penalty per previous use of the same occurrence.
    pub reuse_penalty: f32,
    pub seed: u64,
    pub allow_sounds: bool,
    /// How many takes of a word to listen to before settling for the best-ranked one.
    pub max_checks: usize,
    /// Pause lengths; `None` cuts straight from word to word.
    pub pauses: Option<Pauses>,
    pub align: AlignConfig,
}

/// A word occurrence with its refined span.
struct Occ {
    src: usize,
    span: Span,
    prob: f32,
    seg_edge: bool,
}

/// A sub-word token occurrence.
struct Piece {
    src: usize,
    word: usize,
    start: f64,
    end: f64,
    prob: f32,
    word_initial: bool,
}

pub fn build_plan(
    transcripts: &[Transcript],
    narration: &str,
    cfg: &PlanConfig,
    mut listener: Option<&mut dyn Listen>,
    progress: &mut dyn FnMut(usize, usize),
) -> Result<Plan> {
    let aligners: Vec<Aligner> = transcripts.iter().map(|t| Aligner::new(t, &cfg.align)).collect();

    // occs[src][word] -> refined occurrence; index maps normalized text -> (src, word).
    let mut occs: Vec<Vec<Occ>> = Vec::new();
    let mut index: HashMap<&str, Vec<(usize, usize)>> = HashMap::new();
    let mut pieces: HashMap<String, Vec<Piece>> = HashMap::new();

    for (si, t) in transcripts.iter().enumerate() {
        let al = &aligners[si];
        let spans = al.refine_words();
        let mut row = Vec::with_capacity(t.words.len());
        for (wi, (w, &span)) in t.words.iter().zip(&spans).enumerate() {
            index.entry(w.norm.as_str()).or_default().push((si, wi));

            for (k, tok) in w.tokens.iter().enumerate() {
                let start = if k == 0 { span.start } else { al.snap_inner(tok.start) };
                let end = match w.tokens.get(k + 1) {
                    Some(next) => al.snap_inner(next.start),
                    None => span.end,
                };
                if end - start >= 0.03 && span.voiced {
                    pieces.entry(tok.norm.clone()).or_default().push(Piece {
                        src: si,
                        word: wi,
                        start,
                        end,
                        prob: w.prob,
                        word_initial: k == 0,
                    });
                }
            }
            row.push(Occ { src: si, span, prob: w.prob, seg_edge: w.seg_edge });
        }
        occs.push(row);
    }

    // Quiet stretches between words, for pauses.
    let gaps: Vec<(usize, f64, f64)> = occs
        .iter()
        .enumerate()
        .flat_map(|(si, row)| {
            let mut edges = vec![0.0];
            for o in row {
                edges.push(o.span.start);
                edges.push(o.span.end);
            }
            edges.push(transcripts[si].duration);
            edges.chunks(2).map(|g| (si, g[0] + 0.05, g[1] - 0.05)).collect::<Vec<_>>()
        })
        .filter(|&(si, a, b)| b - a >= 0.25 && aligners[si].is_quiet(a, b))
        .collect();
    let source_index: HashMap<&Path, usize> =
        transcripts.iter().enumerate().map(|(si, t)| (t.source.as_path(), si)).collect();

    let words = narration_words(narration);
    let pauses = match &cfg.pauses {
        Some(p) => word_pauses(narration, p),
        None => vec![0.0; words.len()],
    };
    let mut uses: HashMap<(usize, usize), u32> = HashMap::new();
    let mut gap_uses: HashMap<usize, u32> = HashMap::new();
    let mut prev_src: Option<usize> = None;
    let mut slices: Vec<Slice> = Vec::new();
    let mut missing = Vec::new();
    let mut i = 0;
    let mut paused_through = 0;

    // A quiet stretch of `d` seconds, preferably from video `prefer`.
    let mut pick_gap = |d: f64, prefer: Option<usize>, salt: usize| -> Option<(usize, f64)> {
        let (g, &(si, a, b)) = gaps.iter().enumerate().filter(|(_, g)| g.2 - g.1 >= d).max_by(|(ga, a), (gb, b)| {
            let score = |g: usize, x: &(usize, f64, f64)| {
                (prefer == Some(x.0)) as u32 as f32 - 0.5 * gap_uses.get(&g).copied().unwrap_or(0) as f32
                    + jitter(cfg.seed, x.0, g, salt)
            };
            score(*ga, a).total_cmp(&score(*gb, b))
        })?;
        *gap_uses.entry(g).or_default() += 1;
        Some((si, (a + b) / 2.0 - d / 2.0))
    };
    let pause_slice = |si: usize, start: f64, d: f64, word: usize| Slice {
        narration: String::new(),
        word,
        kind: MatchKind::Pause,
        heard: String::new(),
        source: transcripts[si].source.clone(),
        start,
        end: start + d,
        gain_db: 0.0,
        check: None,
    };
    // After a word: keep rolling the clip that just spoke if the speaker stays
    // quiet, otherwise cut to a quiet gap (preferably from the same video).
    let mut hold_pause = |slices: &mut Vec<Slice>, prev_src: &mut Option<usize>, d: f64, salt: usize| {
        let Some(last) = slices.last().filter(|_| d > 0.0) else { return };
        let src = source_index.get(last.source.as_path()).copied();
        let pick = match src {
            Some(si) if aligners[si].is_quiet(last.end + 0.03, last.end + d) => Some((si, last.end)),
            _ => pick_gap(d, src, salt),
        };
        if let Some((si, start)) = pick {
            let word = last.word + narration_words(&last.narration).len().max(1) - 1;
            slices.push(pause_slice(si, start, d, word));
            *prev_src = Some(si);
        }
    };

    while i < words.len() {
        progress(i + 1, words.len());

        // Hold the pause owed by the previous word before voicing the next one.
        if i > paused_through {
            paused_through = i;
            hold_pause(&mut slices, &mut prev_src, pauses.get(i - 1).copied().unwrap_or(0.0), i);
        }

        // 1 + 2: phrases (longest first), then the single word.
        let mut matched = false;
        for len in (1..=cfg.max_run.max(1).min(words.len() - i)).rev() {
            let target = &words[i..i + len];
            let Some(cands) = index.get(target[0].as_str()) else { continue };
            let mut ranked: Vec<(f32, usize, usize)> = cands
                .iter()
                .filter(|&&(si, wi)| {
                    let tw = &transcripts[si].words;
                    wi + len <= tw.len() && (0..len).all(|k| tw[wi + k].norm == target[k])
                })
                .map(|&(si, wi)| {
                    let run = &occs[si][wi..wi + len];
                    let mut score = run.iter().map(|o| o.prob).sum::<f32>() / len as f32;
                    if run.iter().any(|o| !o.span.voiced) {
                        score -= 1.0;
                    }
                    if run[0].seg_edge || run[len - 1].seg_edge {
                        score -= 0.1;
                    }
                    if run[len - 1].span.end - run[0].span.start < 0.08 {
                        score -= 0.5;
                    }
                    if prev_src == Some(si) {
                        score -= cfg.variety;
                    }
                    score -= cfg.reuse_penalty * uses.get(&(si, wi)).copied().unwrap_or(0) as f32;
                    score += jitter(cfg.seed, si, wi, i);
                    (score, si, wi)
                })
                .collect();
            ranked.sort_by(|a, b| b.0.total_cmp(&a.0));
            if ranked.is_empty() {
                continue;
            }

            // With a listener, take the best-ranked occurrence with the best verdict in
            // isolation (stopping at the first exact one). A phrase must be heard exactly,
            // otherwise it is retried as shorter pieces.
            let chosen;
            if let Some(listener) = listener.as_deref_mut() {
                let mut best: Option<(Verdict, usize, usize, String)> = None;
                for &(_, si, wi) in ranked.iter().take(cfg.max_checks) {
                    let run = &occs[si][wi..wi + len];
                    let source = transcripts[si].source.as_path();
                    let heard = listener.hear(&[(source, run[0].span.start, run[len - 1].span.end)])?;
                    let verdict = judge(&heard, target);
                    if best.as_ref().is_none_or(|b| verdict < b.0) {
                        best = Some((verdict, si, wi, heard));
                    }
                    if verdict == Verdict::Exact {
                        break;
                    }
                }
                let best = best.unwrap();
                if len > 1 && best.0 != Verdict::Exact {
                    continue;
                }
                chosen = Some((best.1, best.2, Some(Check { heard: best.3, verdict: best.0 })));
            } else {
                chosen = Some((ranked[0].1, ranked[0].2, None));
            }

            if let Some((si, wi, check)) = chosen {
                let run = &occs[si][wi..wi + len];
                let heard: Vec<&str> = transcripts[si].words[wi..wi + len].iter().map(|w| w.text.as_str()).collect();
                slices.push(Slice {
                    narration: target.join(" "),
                    word: i,
                    kind: if len > 1 { MatchKind::Phrase } else { MatchKind::Word },
                    heard: heard.join(" "),
                    source: transcripts[si].source.clone(),
                    start: run[0].span.start,
                    end: run[len - 1].span.end,
                    gain_db: 0.0,
                    check,
                });
                *uses.entry((si, wi)).or_default() += 1;
                prev_src = Some(run[0].src);
                i += len;
                matched = true;
                break;
            }
        }
        if matched {
            continue;
        }

        // 3: build the word from sub-word sounds.
        let word = &words[i];
        match cfg.allow_sounds.then(|| spell_with_pieces(word, &pieces)).flatten() {
            Some(parts) => {
                for (k, part) in parts.iter().enumerate() {
                    let cands = &pieces[part];
                    let best = cands
                        .iter()
                        .max_by(|a, b| {
                            piece_score(a, k == 0, prev_src, cfg, &uses, i)
                                .total_cmp(&piece_score(b, k == 0, prev_src, cfg, &uses, i))
                        })
                        .unwrap();
                    slices.push(Slice {
                        narration: word.clone(),
                        word: i,
                        kind: MatchKind::Sound,
                        heard: format!("{part} (from \"{}\")", transcripts[best.src].words[best.word].text),
                        source: transcripts[best.src].source.clone(),
                        start: best.start,
                        end: best.end,
                        gain_db: 0.0,
                        check: None,
                    });
                    *uses.entry((best.src, best.word)).or_default() += 1;
                    prev_src = Some(best.src);
                }
            }
            None => missing.push(word.clone()),
        }
        i += 1;
    }

    // Quiet lead-in and lead-out, so the fades from and to black never swallow a word.
    if let Some(p) = &cfg.pauses {
        hold_pause(&mut slices, &mut prev_src, p.stanza, words.len());
        if let Some(first) = slices.first().cloned() {
            let src = source_index.get(first.source.as_path()).copied();
            let pick = match src {
                Some(si) if first.start >= p.stanza && aligners[si].is_quiet(first.start - p.stanza, first.start - 0.03) => {
                    Some((si, first.start - p.stanza))
                }
                _ => pick_gap(p.stanza, src, usize::MAX),
            };
            if let Some((si, start)) = pick {
                slices.insert(0, pause_slice(si, start, p.stanza, first.word));
            }
        }
    }

    // Level each word to the same loudness: the sources were recorded at very
    // different volumes, and a quiet clip between loud ones sounds like a dropout.
    for s in slices.iter_mut().filter(|s| s.kind != MatchKind::Pause) {
        if let Some(&si) = source_index.get(s.source.as_path()) {
            if let Some(level) = transcripts[si].loudness_db(s.start, s.end) {
                s.gain_db = (TARGET_LOUDNESS_DB - level).clamp(-10.0, 18.0);
            }
        }
    }

    Ok(Plan { narration: narration.to_string(), slices, missing })
}

fn piece_score(
    p: &Piece,
    want_initial: bool,
    prev_src: Option<usize>,
    cfg: &PlanConfig,
    uses: &HashMap<(usize, usize), u32>,
    pos: usize,
) -> f32 {
    let mut score = p.prob;
    // A sound taken from the same position in a word (start vs. middle) is pronounced more alike.
    if p.word_initial == want_initial {
        score += 0.2;
    }
    if prev_src == Some(p.src) {
        score -= cfg.variety * 0.5;
    }
    score -= cfg.reuse_penalty * 0.5 * uses.get(&(p.src, p.word)).copied().unwrap_or(0) as f32;
    score + jitter(cfg.seed, p.src, p.word, pos)
}

/// Fewest-pieces segmentation of `word` into known token strings. Single letters
/// cost extra because they rarely sound like the letter in a different word.
fn spell_with_pieces(word: &str, pieces: &HashMap<String, Vec<Piece>>) -> Option<Vec<String>> {
    let chars: Vec<char> = word.chars().collect();
    let n = chars.len();
    let mut best: Vec<Option<(f32, usize)>> = vec![None; n + 1];
    best[0] = Some((0.0, 0));
    for end in 1..=n {
        for start in end.saturating_sub(12)..end {
            let Some((cost, _)) = best[start] else { continue };
            let piece: String = chars[start..end].iter().collect();
            if !pieces.contains_key(&piece) {
                continue;
            }
            let c = cost + if end - start == 1 { 2.0 } else { 1.0 };
            if best[end].is_none_or(|(b, _)| c < b) {
                best[end] = Some((c, start));
            }
        }
    }
    best[n]?;
    let mut parts = Vec::new();
    let mut end = n;
    while end > 0 {
        let (_, start) = best[end].unwrap();
        parts.push(chars[start..end].iter().collect());
        end = start;
    }
    parts.reverse();
    Some(parts)
}

/// Small deterministic noise so equally good takes rotate with the seed.
fn jitter(seed: u64, a: usize, b: usize, c: usize) -> f32 {
    let mut x = seed ^ (a as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (b as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F)
        ^ (c as u64).wrapping_mul(0x1656_67B1_9E37_79F9);
    x ^= x >> 33;
    x = x.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    x ^= x >> 33;
    (x % 1000) as f32 / 1000.0 * 0.05
}
