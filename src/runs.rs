//! Output runs: every build writes into its own folder,
//! `output/<date>_<time>_<name>/`, so earlier videos are never overwritten.

use anyhow::Result;
use std::path::{Path, PathBuf};

pub const VIDEO_FILE: &str = "video.mp4";
pub const PLAN_FILE: &str = "plan.json";
pub const NARRATION_FILE: &str = "narration.txt";

/// Create a fresh run folder named after the time and `hint` (e.g. the narration file).
pub fn new_run_dir(output: &Path, hint: &str) -> Result<PathBuf> {
    let stamp = chrono::Local::now().format("%Y-%m-%d_%H%M%S");
    let slug = slug(hint);
    let base = if slug.is_empty() { stamp.to_string() } else { format!("{stamp}_{slug}") };
    let mut dir = output.join(&base);
    let mut n = 2;
    while dir.exists() {
        dir = output.join(format!("{base}-{n}"));
        n += 1;
    }
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// The plan of the most recent run, for `render` and `verify` without `--plan`.
pub fn latest_plan(output: &Path) -> Option<PathBuf> {
    let mut runs: Vec<PathBuf> = std::fs::read_dir(output)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.join(PLAN_FILE).is_file())
        .collect();
    // Folder names start with a sortable timestamp.
    runs.sort();
    runs.pop().map(|p| p.join(PLAN_FILE))
}

/// Lowercase ASCII words joined by dashes, at most 40 characters.
fn slug(s: &str) -> String {
    let mut out = String::new();
    for w in s.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()) {
        if out.len() + w.len() + 1 > 40 {
            break;
        }
        if !out.is_empty() {
            out.push('-');
        }
        out.push_str(&w.to_ascii_lowercase());
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn slugs() {
        assert_eq!(super::slug("I love generative AI, you too!"), "i-love-generative-ai-you-too");
        assert_eq!(super::slug("My Poem.txt"), "my-poem-txt");
    }
}
