//! Checks a plan by listening to every slice in isolation and comparing what
//! Whisper hears with the narration word(s) the slice is meant to voice.
//! (Transcribing the finished video as a whole is unreliable: Whisper's language
//! model "repairs" word salad into plausible phrases.)

use crate::stt::Listener;
use video_slicer_core::plan::{judge, Listen, MatchKind, Plan, Verdict};
use video_slicer_core::text::narration_words;
use anyhow::Result;
use std::path::Path;

pub fn report(plan: &Plan, listener: &mut Listener) -> Result<()> {
    // Sounds that together spell one narration word are played back to back as a unit.
    let mut units: Vec<(usize, usize)> = Vec::new();
    for (k, s) in plan.slices.iter().enumerate() {
        if s.kind == MatchKind::Pause {
            continue;
        }
        match units.last_mut() {
            Some((_, end))
                if s.kind == MatchKind::Sound
                    && plan.slices[*end - 1].kind == MatchKind::Sound
                    && plan.slices[*end - 1].narration == s.narration =>
            {
                *end = k + 1
            }
            _ => units.push((k, k + 1)),
        }
    }

    let mut counts = [0usize; 3];
    let mut cursor = 0.0;
    println!("{:>8}  {:<20} {:<24} {:<8} {:<6} source", "at", "expected", "heard", "verdict", "kind");
    for &(a, b) in &units {
        let slices = &plan.slices[a..b];
        let spans: Vec<(&Path, f64, f64)> = slices.iter().map(|s| (s.source.as_path(), s.start, s.end)).collect();
        let heard = listener.hear(&spans)?;
        let at = cursor;
        cursor += slices.iter().map(|s| s.end - s.start).sum::<f64>();
        let verdict = judge(&heard, &narration_words(&slices[0].narration));
        counts[verdict as usize] += 1;
        if verdict == Verdict::Exact {
            continue;
        }
        println!(
            "{:>7.2}s  {:<20} {:<24} {:<8} {:<6} {} @ {:.2}s",
            at,
            slices[0].narration,
            if heard.is_empty() { "(nothing)" } else { &heard },
            format!("{verdict:?}").to_lowercase(),
            format!("{:?}", slices[0].kind).to_lowercase(),
            slices[0].source.file_name().unwrap_or_default().to_string_lossy(),
            slices[0].start,
        );
    }
    println!(
        "\n{} words: {} exact, {} with extra words around them, {} wrong",
        units.len(),
        counts[0],
        counts[1],
        counts[2]
    );
    if !plan.missing.is_empty() {
        println!("(missing from the plan, not rendered: {})", plan.missing.join(", "));
    }
    Ok(())
}
