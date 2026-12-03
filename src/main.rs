mod media;
mod render;
mod runs;
mod stt;
mod verify;

use video_slicer_core::{align, calibrate, captions, plan, text};

use anyhow::{bail, Context, Result};
use clap::{Args, Parser, Subcommand};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Re-cut a folder of talking videos so they speak a new narration, word by word.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(flatten)]
    stt: SttArgs,
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Transcribe every video in the input folder (cached; only new or changed files run).
    Index,
    /// List every word available in the transcripts with how often it occurs.
    Vocab {
        /// Sort alphabetically instead of by frequency.
        #[arg(long)]
        alpha: bool,
    },
    /// Match a narration against the transcripts and write the edit plan (JSON).
    Plan(PlanArgs),
    /// Render a previously written (and possibly hand-edited) plan to video.
    Render {
        /// Plan to render (default: the most recent run's plan).
        #[arg(long)]
        plan: Option<PathBuf>,
        #[command(flatten)]
        render: RenderArgs,
    },
    /// Measure whether Whisper's timestamps run early or late on these videos and
    /// store the best correction; `plan` and `build` then use it automatically.
    Calibrate {
        /// Number of words to test at each offset.
        #[arg(long, default_value_t = 80)]
        samples: usize,
    },
    /// Internal: transcribe one video into a cache file (run as a child process).
    #[command(hide = true)]
    TranscribeOne {
        video: PathBuf,
        out: PathBuf,
        #[arg(long)]
        attempt: usize,
    },
    /// Plan and render in one go.
    Build {
        #[command(flatten)]
        plan: PlanArgs,
        #[command(flatten)]
        render: RenderArgs,
    },
    /// Listen to every slice of a plan in isolation and report the ones that don't
    /// sound like their narration word (useful after hand-editing a plan).
    Verify {
        /// Plan to check (default: the most recent run's plan).
        #[arg(long)]
        plan: Option<PathBuf>,
    },
}

#[derive(Args)]
struct SttArgs {
    /// Folder of source videos.
    #[arg(long, global = true, default_value = "input")]
    input: PathBuf,
    /// Where runs are written; each build gets its own dated folder inside.
    #[arg(long, global = true, default_value = "output")]
    output: PathBuf,
    /// Where transcripts are cached.
    #[arg(long, global = true, default_value = "cache")]
    cache: PathBuf,
    /// Whisper model name (downloaded to --models-dir) or a path to a ggml .bin file.
    #[arg(long, global = true, default_value = "large-v3-turbo")]
    model: String,
    #[arg(long, global = true, default_value = "models")]
    models_dir: PathBuf,
    /// Model used to listen to slices in isolation (defaults to --model). A smaller
    /// model such as small.en is much faster here.
    #[arg(long, global = true)]
    check_model: Option<String>,
    /// Spoken language of the source videos.
    #[arg(long, global = true, default_value = "en")]
    language: String,
    #[arg(long, global = true, default_value_t = 5)]
    beam_size: i32,
}

#[derive(Args)]
struct PlanArgs {
    /// Text file containing the narration.
    #[arg(long, short, conflicts_with = "text")]
    narration: Option<PathBuf>,
    /// Narration given inline.
    #[arg(long)]
    text: Option<String>,
    /// Where to write the plan (default: plan.json in a new run folder).
    #[arg(long)]
    plan_out: Option<PathBuf>,
    /// Longest run of consecutive words to take from one source in one cut. 1 = cut on every word.
    #[arg(long, default_value_t = 1)]
    max_run: usize,
    /// How strongly to avoid cutting to the same source twice in a row.
    #[arg(long, default_value_t = 0.4)]
    variety: f32,
    /// Change to get a different selection among equally good takes.
    #[arg(long, default_value_t = 0)]
    seed: u64,
    /// Fail instead of skipping words that can't be matched.
    #[arg(long)]
    strict: bool,
    /// Scale for the pauses held at punctuation and line breaks; 0 cuts straight
    /// from word to word.
    #[arg(long, default_value_t = 1.0)]
    pause_scale: f64,
    /// Don't build missing words out of sub-word sounds.
    #[arg(long)]
    no_sounds: bool,
    /// Skip listening to each chosen take in isolation (faster, less accurate).
    #[arg(long)]
    no_check: bool,
    /// Takes of a word to try before settling for the best-ranked one.
    #[arg(long, default_value_t = 6)]
    max_checks: usize,
    /// Shift applied to Whisper's word times (ms). Defaults to the value found by `calibrate`, else 0.
    #[arg(long, allow_hyphen_values = true)]
    offset_ms: Option<f64>,
    /// Padding (ms) kept before a word's first voiced frame.
    #[arg(long, default_value_t = 15.0)]
    pad_pre_ms: f64,
    /// Padding (ms) kept after a word's last voiced frame.
    #[arg(long, default_value_t = 35.0)]
    pad_post_ms: f64,
}

#[derive(Args)]
struct RenderArgs {
    /// Output video (default: video.mp4 next to the plan).
    #[arg(long, short)]
    out: Option<PathBuf>,
    /// Output width (defaults to the first source's width).
    #[arg(long)]
    width: Option<u32>,
    /// Output height (defaults to the first source's height).
    #[arg(long)]
    height: Option<u32>,
    #[arg(long, default_value_t = 30)]
    fps: u32,
    #[arg(long, default_value_t = 18)]
    crf: u32,
    #[arg(long, default_value = "veryfast")]
    preset: String,
    /// Audio fade (ms) at each cut to prevent clicks.
    #[arg(long, default_value_t = 4.0)]
    fade_ms: f64,
    /// Fade (ms) from black at the start and to black at the end; 0 to disable.
    #[arg(long, default_value_t = 600.0)]
    edge_fade_ms: f64,
    /// Seconds of black before the fade in and after the fade out.
    #[arg(long, default_value_t = 2.0)]
    black_secs: f64,
    /// Don't burn in captions.
    #[arg(long)]
    no_captions: bool,
    /// Font (.ttf/.otf) for the captions (default: the bundled Liberation Sans Bold).
    #[arg(long)]
    font: Option<PathBuf>,
    /// Scratch folder for rendered slices (reused between runs).
    #[arg(long, default_value = "cache/render")]
    work_dir: PathBuf,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Cmd::Index => {
            load_transcripts(&cli.stt)?;
        }
        Cmd::Vocab { alpha } => {
            let transcripts = load_transcripts(&cli.stt)?;
            let mut counts: HashMap<&str, usize> = HashMap::new();
            for w in transcripts.iter().flat_map(|t| &t.words) {
                *counts.entry(w.norm.as_str()).or_default() += 1;
            }
            let mut rows: Vec<_> = counts.into_iter().collect();
            if alpha {
                rows.sort();
            } else {
                rows.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
            }
            for (word, n) in rows {
                println!("{n:6}  {word}");
            }
        }
        Cmd::Plan(args) => {
            make_plan(&cli.stt, &args)?;
        }
        Cmd::Render { plan, render } => {
            let path = plan_path(&cli.stt, plan)?;
            do_render(&read_plan(&path)?, &path, &render)?;
        }
        Cmd::Build { plan, render } => {
            let (plan, path) = make_plan(&cli.stt, &plan)?;
            do_render(&plan, &path, &render)?;
        }
        Cmd::TranscribeOne { video, out, attempt } => {
            stt::transcribe_one(&video, &out, &stt_config(&cli.stt)?, attempt)?;
        }
        Cmd::Calibrate { samples } => {
            let transcripts = load_transcripts(&cli.stt)?;
            let cfg = stt_config(&cli.stt)?;
            let mut listener = stt::Listener::new(&check_config(&cli.stt)?, &cli.stt.cache)?;
            eprintln!("calibrating on up to {samples} words");
            let (offset, pass_rate) =
                calibrate::run(&transcripts, &mut listener, &align::AlignConfig::default(), samples, |ms, rate| {
                    println!("offset {ms:+5} ms: {:5.1}% heard correctly", rate * 100.0)
                })?;
            listener.save()?;
            let model = model_name(&cfg);
            let cal = calibrate::Calibration { model: model.clone(), offset, pass_rate };
            std::fs::write(calibration_path(&cli.stt.cache, &model), serde_json::to_vec_pretty(&cal)?)?;
            println!("using offset {:+.0} ms ({:.1}% heard correctly)", offset * 1000.0, pass_rate * 100.0);
        }
        Cmd::Verify { plan } => {
            let plan = read_plan(&plan_path(&cli.stt, plan)?)?;
            let mut listener = stt::Listener::new(&check_config(&cli.stt)?, &cli.stt.cache)?;
            verify::report(&plan, &mut listener)?;
            listener.save()?;
        }
    }
    Ok(())
}

fn load_transcripts(args: &SttArgs) -> Result<Vec<stt::Transcript>> {
    let videos = media::list_videos(&args.input)?;
    if videos.is_empty() {
        bail!("no videos found in {}", args.input.display());
    }
    stt::index_all(&videos, &args.cache, &stt_config(args)?)
}

fn stt_config(args: &SttArgs) -> Result<stt::SttConfig> {
    resolve_config(args, &args.model)
}

fn check_config(args: &SttArgs) -> Result<stt::SttConfig> {
    resolve_config(args, args.check_model.as_deref().unwrap_or(&args.model))
}

fn resolve_config(args: &SttArgs, model: &str) -> Result<stt::SttConfig> {
    let model_path = if Path::new(model).is_file() {
        PathBuf::from(model)
    } else {
        stt::ensure_model(&args.models_dir, model)?
    };
    Ok(stt::SttConfig { model_path, language: args.language.clone(), beam_size: args.beam_size })
}

fn calibration_path(cache_dir: &Path, model: &str) -> PathBuf {
    cache_dir.join(format!("calibration-{model}.json"))
}

fn load_calibration(cache_dir: &Path, model: &str) -> Option<calibrate::Calibration> {
    serde_json::from_slice(&std::fs::read(calibration_path(cache_dir, model)).ok()?).ok()
}

fn model_name(cfg: &stt::SttConfig) -> String {
    cfg.model_path.file_stem().unwrap_or_default().to_string_lossy().into_owned()
}

fn plan_path(args: &SttArgs, plan: Option<PathBuf>) -> Result<PathBuf> {
    match plan {
        Some(p) => Ok(p),
        None => runs::latest_plan(&args.output)
            .with_context(|| format!("no runs in {}; pass --plan", args.output.display())),
    }
}

fn read_plan(path: &Path) -> Result<plan::Plan> {
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    Ok(serde_json::from_slice(&bytes)?)
}

fn make_plan(stt_args: &SttArgs, args: &PlanArgs) -> Result<(plan::Plan, PathBuf)> {
    let narration = match (&args.narration, &args.text) {
        (Some(path), _) => std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?,
        (None, Some(text)) => text.clone(),
        (None, None) => bail!("give the narration with --narration <file> or --text \"...\""),
    };
    let transcripts = load_transcripts(stt_args)?;
    let offset = match args.offset_ms {
        Some(ms) => ms / 1000.0,
        None => {
            let cal = load_calibration(&stt_args.cache, &model_name(&stt_config(stt_args)?));
            if let Some(c) = &cal {
                eprintln!("using calibrated offset {:+.0} ms", c.offset * 1000.0);
            }
            cal.map(|c| c.offset).unwrap_or(0.0)
        }
    };
    let cfg = plan::PlanConfig {
        max_run: args.max_run,
        variety: args.variety,
        reuse_penalty: 0.3,
        seed: args.seed,
        allow_sounds: !args.no_sounds,
        max_checks: args.max_checks,
        pauses: (args.pause_scale > 0.0).then(|| text::Pauses::scaled(args.pause_scale)),
        align: align::AlignConfig {
            pad_pre: args.pad_pre_ms / 1000.0,
            pad_post: args.pad_post_ms / 1000.0,
            offset,
            ..Default::default()
        },
    };
    let mut listener = match args.no_check {
        true => None,
        false => Some(stt::Listener::new(&check_config(stt_args)?, &stt_args.cache)?),
    };
    let plan = plan::build_plan(
        &transcripts,
        &narration,
        &cfg,
        listener.as_mut().map(|l| l as &mut dyn plan::Listen),
        &mut |i, n| eprint!("\rplanning word {i}/{n}"),
    )?;
    eprintln!();
    if let Some(l) = &listener {
        l.save()?;
    }

    let count = |k: plan::MatchKind| plan.slices.iter().filter(|s| s.kind == k).count();
    eprintln!(
        "plan: {} slices ({} phrases, {} words, {} sounds, {} pauses), {:.1}s",
        plan.slices.len(),
        count(plan::MatchKind::Phrase),
        count(plan::MatchKind::Word),
        count(plan::MatchKind::Sound),
        count(plan::MatchKind::Pause),
        plan.slices.iter().map(|s| s.end - s.start).sum::<f64>(),
    );
    let with = |v: plan::Verdict| -> Vec<&str> {
        plan.slices.iter().filter(|s| s.check.as_ref().is_some_and(|c| c.verdict == v)).map(|s| s.narration.as_str()).collect()
    };
    let (exact, contains, wrong) = (with(plan::Verdict::Exact), with(plan::Verdict::Contains), with(plan::Verdict::Wrong));
    if !exact.is_empty() || !contains.is_empty() || !wrong.is_empty() {
        eprintln!("checked in isolation: {} exact, {} with extra words, {} wrong", exact.len(), contains.len(), wrong.len());
    }
    if !wrong.is_empty() {
        eprintln!("no take sounded right for: {}", wrong.join(", "));
    }
    if !plan.missing.is_empty() {
        eprintln!("missing ({}): {}", plan.missing.len(), plan.missing.join(", "));
        if args.strict {
            bail!("some narration words could not be matched");
        }
    }

    let plan_out = match &args.plan_out {
        Some(p) => {
            if let Some(parent) = p.parent() {
                std::fs::create_dir_all(parent)?;
            }
            p.clone()
        }
        None => {
            let hint = match &args.narration {
                Some(p) => p.file_stem().unwrap_or_default().to_string_lossy().into_owned(),
                None => narration.split_whitespace().take(6).collect::<Vec<_>>().join(" "),
            };
            let dir = runs::new_run_dir(&stt_args.output, &hint)?;
            std::fs::write(dir.join(runs::NARRATION_FILE), &narration)?;
            eprintln!("run: {}", dir.display());
            dir.join(runs::PLAN_FILE)
        }
    };
    std::fs::write(&plan_out, serde_json::to_vec_pretty(&plan)?)?;
    eprintln!("wrote {}", plan_out.display());
    Ok((plan, plan_out))
}

fn do_render(plan: &plan::Plan, plan_path: &Path, args: &RenderArgs) -> Result<()> {
    let out = match &args.out {
        Some(p) => p.clone(),
        None => plan_path.parent().unwrap_or(Path::new(".")).join(runs::VIDEO_FILE),
    };
    let (width, height) = match (args.width, args.height) {
        (Some(w), Some(h)) => (w, h),
        (w, h) => {
            let first = &plan.slices.first().context("the plan has no slices")?.source;
            let (pw, ph) = media::probe_dimensions(first)?;
            (w.unwrap_or(pw), h.unwrap_or(ph))
        }
    };
    let (width, height) = (width & !1, height & !1); // libx264 with yuv420p needs even dimensions
    let captions = match args.no_captions {
        true => None,
        false => {
            let (font, id) = match &args.font {
                Some(p) => (std::fs::read(p).with_context(|| format!("reading font {}", p.display()))?, p.display().to_string()),
                None => (video_slicer_core::DEFAULT_FONT.to_vec(), "default".to_string()),
            };
            Some(captions::Captioner::new(&plan.narration, font, &id, width, height)?)
        }
    };
    let cfg = render::RenderConfig {
        width,
        height,
        captions,
        fps: args.fps,
        crf: args.crf,
        preset: args.preset.clone(),
        fade: args.fade_ms / 1000.0,
        edge_fade: args.edge_fade_ms / 1000.0,
        black_pad: args.black_secs,
        work_dir: args.work_dir.clone(),
    };
    render::render(plan, &out, &cfg)?;
    eprintln!("done: {}", out.display());
    Ok(())
}
