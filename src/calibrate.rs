//! Measures whether Whisper's word timestamps run early or late for these
//! recordings and this model, by listening to a sample of words cut at a range of
//! offsets and counting how many are heard correctly in isolation.

use crate::align::{AlignConfig, Aligner};
use crate::stt::{Listener, Transcript};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Serialize, Deserialize)]
pub struct Calibration {
    pub model: String,
    pub offset: f64,
    pub pass_rate: f64,
}

const OFFSETS_MS: &[i32] = &[-300, -250, -200, -150, -100, -60, -30, 0, 30, 60, 100];

pub fn run(transcripts: &[Transcript], listener: &mut Listener, base: &AlignConfig, samples: usize) -> Result<(f64, f64)> {
    // Spread the sample evenly over all words long enough to be recognizable alone.
    let all: Vec<(usize, usize)> = transcripts
        .iter()
        .enumerate()
        .flat_map(|(si, t)| {
            t.words.iter().enumerate().filter(|(_, w)| w.norm.len() >= 3 && !w.seg_edge).map(move |(wi, _)| (si, wi))
        })
        .collect();
    let step = (all.len() as f64 / samples.max(1) as f64).max(1.0);
    let picked: Vec<(usize, usize)> = (0..samples.min(all.len())).map(|k| all[(k as f64 * step) as usize]).collect();
    eprintln!("calibrating on {} words", picked.len());

    let mut best: (f64, f64) = (0.0, -1.0);
    for &ms in OFFSETS_MS {
        let cfg = AlignConfig { offset: ms as f64 / 1000.0, ..base.clone() };
        let spans: Vec<_> = transcripts.iter().map(|t| Aligner::new(t, &cfg).refine_words()).collect();
        let mut pass = 0;
        for &(si, wi) in &picked {
            let span = spans[si][wi];
            let heard = listener.hear(&[(transcripts[si].source.as_path(), span.start, span.end)])?;
            if heard.replace(' ', "") == transcripts[si].words[wi].norm {
                pass += 1;
            }
        }
        let rate = pass as f64 / picked.len().max(1) as f64;
        println!("offset {ms:+5} ms: {:5.1}% heard correctly", rate * 100.0);
        // Ties go to the smaller correction.
        if rate > best.1 + 1e-9 || ((rate - best.1).abs() < 1e-9 && (ms as f64 / 1000.0).abs() < best.0.abs()) {
            best = (ms as f64 / 1000.0, rate);
        }
    }
    Ok(best)
}

pub fn path(cache_dir: &Path, model: &str) -> std::path::PathBuf {
    cache_dir.join(format!("calibration-{model}.json"))
}

pub fn load(cache_dir: &Path, model: &str) -> Option<Calibration> {
    serde_json::from_slice(&std::fs::read(path(cache_dir, model)).ok()?).ok()
}
