//! Desktop interface for video-slicer. The UI (in `ui/`) manages the project's
//! files directly; transcription, planning and rendering run the `video-slicer`
//! command-line tool as a child process, with its output streamed to the UI as
//! `job-log` events and a final `job-done` event.

use serde::Serialize;
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::UNIX_EPOCH;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_dialog::DialogExt;

const VIDEO_EXTENSIONS: &[&str] = &["mp4", "mov", "mkv", "webm", "avi", "m4v", "mts", "ts"];

type CmdResult<T> = Result<T, String>;

/// A command that opens no console window on Windows (the app has none of its own).
fn command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

struct Job {
    kind: String,
    pid: u32,
}

struct AppState {
    root: PathBuf,
    /// The engine binary: bundled next to the app executable in a release build,
    /// or `target/release/video-slicer` in the project when run from source.
    cli: PathBuf,
    /// Running from a packaged `.app` (the engine ships inside it; no cargo build).
    bundled: bool,
    job: Mutex<Option<Job>>,
    vocab: Mutex<Option<HashMap<String, u32>>>,
}

impl AppState {
    fn cli(&self) -> PathBuf {
        self.cli.clone()
    }

    /// Resolve a path the UI sent and refuse anything outside the project.
    fn inside(&self, path: &str) -> CmdResult<PathBuf> {
        let p = PathBuf::from(path);
        let p = if p.is_absolute() { p } else { self.root.join(p) };
        let canon = dunce::canonicalize(&p).map_err(|e| format!("{}: {e}", p.display()))?;
        if !canon.starts_with(&self.root) {
            return Err(format!("{} is outside the project folder", canon.display()));
        }
        Ok(canon)
    }
}

fn err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

fn modified_secs(p: &Path) -> u64 {
    std::fs::metadata(p)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[derive(Serialize)]
struct ProjectInfo {
    root: PathBuf,
    bundled: bool,
    ffmpeg_found: bool,
    cli_built: bool,
    cli_outdated: bool,
    job: Option<String>,
    calibration: Option<serde_json::Value>,
}

#[tauri::command]
fn project(state: State<AppState>) -> ProjectInfo {
    let cli = state.cli();
    // The CLI is outdated when any of its sources is newer than the binary.
    let built_at = modified_secs(&cli);
    let ffmpeg_found = ["ffmpeg", "ffprobe"].iter().all(|b| {
        command(b).arg("-version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
    });
    let newest_src = std::fs::read_dir(state.root.join("src"))
        .map(|rd| rd.filter_map(|e| e.ok()).map(|e| modified_secs(&e.path())).max().unwrap_or(0))
        .unwrap_or(0);
    let calibration = std::fs::read_dir(state.root.join("cache"))
        .ok()
        .and_then(|rd| {
            rd.filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("calibration-")))
                .max_by_key(|p| modified_secs(p))
        })
        .and_then(|p| serde_json::from_slice(&std::fs::read(p).ok()?).ok());
    ProjectInfo {
        root: state.root.clone(),
        bundled: state.bundled,
        ffmpeg_found,
        cli_built: cli.is_file(),
        cli_outdated: !state.bundled && cli.is_file() && newest_src > built_at,
        job: state.job.lock().unwrap().as_ref().map(|j| j.kind.clone()),
        calibration,
    }
}

// ---------------------------------------------------------------- inputs

#[derive(Serialize)]
struct InputVideo {
    name: String,
    path: PathBuf,
    size: u64,
    transcribed: bool,
    words: Option<usize>,
    duration: Option<f64>,
}

/// The fields of a cached transcript the UI needs (the rest is skipped).
#[derive(serde::Deserialize)]
struct CachedTranscript {
    version: u32,
    source: PathBuf,
    duration: f64,
    words: Vec<serde::de::IgnoredAny>,
}

#[tauri::command]
async fn list_inputs(state: State<'_, AppState>) -> CmdResult<Vec<InputVideo>> {
    let mut transcribed: HashMap<String, (u32, usize, f64)> = HashMap::new();
    if let Ok(rd) = std::fs::read_dir(state.root.join("cache")) {
        for p in rd.filter_map(|e| e.ok().map(|e| e.path())) {
            if p.extension().is_some_and(|e| e == "json") {
                if let Ok(t) = std::fs::read(&p).map_err(err).and_then(|b| serde_json::from_slice::<CachedTranscript>(&b).map_err(err)) {
                    let name = t.source.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    // Keep the newest cache format if a video was transcribed more than once.
                    let entry = transcribed.entry(name).or_insert((0, 0, 0.0));
                    if t.version >= entry.0 {
                        *entry = (t.version, t.words.len(), t.duration);
                    }
                }
            }
        }
    }
    let mut out = Vec::new();
    for e in std::fs::read_dir(state.root.join("input")).map_err(err)?.filter_map(|e| e.ok()) {
        let path = e.path();
        let is_video = path
            .extension()
            .and_then(|x| x.to_str())
            .is_some_and(|x| VIDEO_EXTENSIONS.contains(&x.to_ascii_lowercase().as_str()));
        if !is_video {
            continue;
        }
        let name = e.file_name().to_string_lossy().into_owned();
        let t = transcribed.get(&name);
        out.push(InputVideo {
            size: e.metadata().map(|m| m.len()).unwrap_or(0),
            transcribed: t.is_some(),
            words: t.map(|t| t.1),
            duration: t.map(|t| t.2),
            name,
            path,
        });
    }
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    Ok(out)
}

fn copy_into_input(state: &AppState, paths: &[PathBuf]) -> CmdResult<usize> {
    let dir = state.root.join("input");
    std::fs::create_dir_all(&dir).map_err(err)?;
    let mut n = 0;
    for src in paths {
        let is_video = src
            .extension()
            .and_then(|x| x.to_str())
            .is_some_and(|x| VIDEO_EXTENSIONS.contains(&x.to_ascii_lowercase().as_str()));
        if !is_video || !src.is_file() {
            continue;
        }
        let name = src.file_name().unwrap_or_default();
        let mut dst = dir.join(name);
        if dst.exists() {
            let stem = src.file_stem().unwrap_or_default().to_string_lossy();
            let ext = src.extension().unwrap_or_default().to_string_lossy();
            let mut k = 2;
            while dst.exists() {
                dst = dir.join(format!("{stem}-{k}.{ext}"));
                k += 1;
            }
        }
        std::fs::copy(src, &dst).map_err(err)?;
        n += 1;
    }
    Ok(n)
}

#[tauri::command]
async fn import_videos(app: AppHandle, state: State<'_, AppState>) -> CmdResult<usize> {
    let picked = app.dialog().file().add_filter("Videos", VIDEO_EXTENSIONS).blocking_pick_files();
    let paths: Vec<PathBuf> = picked.unwrap_or_default().into_iter().filter_map(|f| f.into_path().ok()).collect();
    copy_into_input(&state, &paths)
}

#[tauri::command]
async fn import_paths(state: State<'_, AppState>, paths: Vec<String>) -> CmdResult<usize> {
    copy_into_input(&state, &paths.into_iter().map(PathBuf::from).collect::<Vec<_>>())
}

/// Move a project file or folder to the Trash / Recycle Bin (recoverable).
#[tauri::command]
fn trash(state: State<AppState>, path: String) -> CmdResult<()> {
    let p = state.inside(&path)?;
    if p == state.root {
        return Err("refusing to trash the project folder".into());
    }
    trash::delete(&p).map_err(err)
}

#[tauri::command]
fn reveal(state: State<AppState>, path: String) -> CmdResult<()> {
    let p = state.inside(&path)?;
    if p.is_dir() {
        tauri_plugin_opener::open_path(&p, None::<&str>).map_err(err)
    } else {
        tauri_plugin_opener::reveal_item_in_dir(&p).map_err(err)
    }
}

// ---------------------------------------------------------------- narrations

#[derive(Serialize)]
struct Narration {
    name: String,
    path: PathBuf,
    modified: u64,
    preview: String,
}

fn narrations_dir(state: &AppState) -> PathBuf {
    state.root.join("narrations")
}

#[tauri::command]
fn list_narrations(state: State<AppState>) -> CmdResult<Vec<Narration>> {
    let dir = narrations_dir(&state);
    std::fs::create_dir_all(&dir).map_err(err)?;
    let mut out: Vec<Narration> = std::fs::read_dir(&dir)
        .map_err(err)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "txt"))
        .map(|p| {
            let text = std::fs::read_to_string(&p).unwrap_or_default();
            Narration {
                name: p.file_stem().unwrap_or_default().to_string_lossy().into_owned(),
                modified: modified_secs(&p),
                preview: text.lines().find(|l| !l.trim().is_empty()).unwrap_or("").chars().take(80).collect(),
                path: p,
            }
        })
        .collect();
    out.sort_by(|a, b| b.modified.cmp(&a.modified));
    Ok(out)
}

#[tauri::command]
fn read_text(state: State<AppState>, path: String) -> CmdResult<String> {
    std::fs::read_to_string(state.inside(&path)?).map_err(err)
}

fn clean_name(name: &str) -> CmdResult<String> {
    let name: String = name.trim().chars().filter(|c| !matches!(c, '/' | '\\' | ':' | '\0')).collect();
    let name = name.trim_end_matches(".txt").trim().to_string();
    if name.is_empty() || name.starts_with('.') {
        return Err("please give it a name".into());
    }
    Ok(name)
}

/// Save a narration. Renames the file when `previous` names a different file.
#[tauri::command]
fn save_narration(state: State<AppState>, name: String, text: String, previous: Option<String>) -> CmdResult<PathBuf> {
    let dir = narrations_dir(&state);
    std::fs::create_dir_all(&dir).map_err(err)?;
    let path = dir.join(format!("{}.txt", clean_name(&name)?));
    if let Some(prev) = previous {
        let prev = state.inside(&prev)?;
        if prev != path && path.exists() {
            return Err(format!("a narration called \"{name}\" already exists"));
        }
        if prev != path {
            std::fs::rename(&prev, &path).map_err(err)?;
        }
    }
    std::fs::write(&path, text).map_err(err)?;
    Ok(path)
}

/// Counts of every word in the transcripts (from `video-slicer vocab`), cached
/// until the next transcription job.
#[tauri::command]
async fn vocab(state: State<'_, AppState>) -> CmdResult<HashMap<String, u32>> {
    if let Some(v) = state.vocab.lock().unwrap().clone() {
        return Ok(v);
    }
    let out = command(state.cli()).arg("vocab").current_dir(&state.root).output().map_err(err)?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).lines().last().unwrap_or("vocab failed").to_string());
    }
    let map: HashMap<String, u32> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            let n = it.next()?.parse().ok()?;
            Some((it.next()?.to_string(), n))
        })
        .collect();
    *state.vocab.lock().unwrap() = Some(map.clone());
    Ok(map)
}

// ---------------------------------------------------------------- outputs

#[derive(Serialize)]
struct Run {
    name: String,
    path: PathBuf,
    created: u64,
    video: Option<PathBuf>,
    video_size: u64,
    plan: Option<PathBuf>,
    narration: String,
    stats: Option<serde_json::Value>,
}

fn plan_stats(plan: &serde_json::Value, fps: f64) -> serde_json::Value {
    let slices = plan["slices"].as_array().cloned().unwrap_or_default();
    let kind = |k: &str| slices.iter().filter(|s| s["kind"] == k).count();
    let verdict = |v: &str| slices.iter().filter(|s| s["check"]["verdict"] == v).count();
    let weak: Vec<serde_json::Value> = slices
        .iter()
        .filter(|s| s["check"]["verdict"].as_str().is_some_and(|v| v != "exact"))
        .map(|s| serde_json::json!({ "word": s["narration"], "heard": s["check"]["heard"], "verdict": s["check"]["verdict"] }))
        .collect();
    let seconds: f64 = slices
        .iter()
        .map(|s| ((s["end"].as_f64().unwrap_or(0.0) - s["start"].as_f64().unwrap_or(0.0)) * fps).round().max(1.0) / fps)
        .sum();
    let sources: std::collections::HashSet<&str> = slices.iter().filter_map(|s| s["source"].as_str()).collect();
    serde_json::json!({
        "slices": slices.len(),
        "words": kind("word") + kind("phrase"),
        "sounds": kind("sound"),
        "pauses": kind("pause"),
        "exact": verdict("exact"),
        "contains": verdict("contains"),
        "wrong": verdict("wrong"),
        "weak": weak,
        "missing": plan["missing"],
        "seconds": seconds,
        "sources": sources.len(),
    })
}

#[tauri::command]
async fn list_runs(state: State<'_, AppState>) -> CmdResult<Vec<Run>> {
    let dir = state.root.join("output");
    let Ok(rd) = std::fs::read_dir(&dir) else { return Ok(vec![]) };
    let mut runs = Vec::new();
    for p in rd.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_dir()) {
        let plan_path = p.join("plan.json");
        let video = p.join("video.mp4");
        let plan: Option<serde_json::Value> =
            std::fs::read(&plan_path).ok().and_then(|b| serde_json::from_slice(&b).ok());
        if plan.is_none() && !video.exists() {
            continue;
        }
        let narration = std::fs::read_to_string(p.join("narration.txt"))
            .ok()
            .or_else(|| plan.as_ref().and_then(|v| v["narration"].as_str().map(String::from)))
            .unwrap_or_default();
        runs.push(Run {
            name: p.file_name().unwrap_or_default().to_string_lossy().into_owned(),
            created: modified_secs(&plan_path).max(modified_secs(&video)),
            video_size: std::fs::metadata(&video).map(|m| m.len()).unwrap_or(0),
            video: video.exists().then_some(video),
            plan: plan.is_some().then_some(plan_path),
            stats: plan.as_ref().map(|v| plan_stats(v, 30.0)),
            narration,
            path: p,
        });
    }
    runs.sort_by(|a, b| b.name.cmp(&a.name));
    Ok(runs)
}

#[tauri::command]
fn rename_run(state: State<AppState>, path: String, name: String) -> CmdResult<PathBuf> {
    let from = state.inside(&path)?;
    let name = clean_name(&name)?;
    let to = from.with_file_name(&name);
    if to.exists() {
        return Err(format!("\"{name}\" already exists"));
    }
    std::fs::rename(&from, &to).map_err(err)?;
    Ok(to)
}

// ---------------------------------------------------------------- jobs

#[derive(Serialize, Clone)]
struct LogLine {
    line: String,
}

#[derive(Serialize, Clone)]
struct JobDone {
    kind: String,
    success: bool,
    cancelled: bool,
}

/// Start a job: `compile` builds the CLI with cargo; any other kind runs the CLI
/// with `args`. Output lines (split on both \n and \r, so progress counters come
/// through) are sent as `job-log` events.
#[tauri::command]
fn start_job(app: AppHandle, state: State<AppState>, kind: String, args: Vec<String>) -> CmdResult<()> {
    let mut slot = state.job.lock().unwrap();
    if let Some(j) = slot.as_ref() {
        return Err(format!("\"{}\" is still running", j.kind));
    }
    let mut cmd = if kind == "compile" {
        if state.bundled {
            return Err("the engine is bundled with the app and can't be rebuilt from here".into());
        }
        let mut c = command("cargo");
        c.args(["build", "--release"]);
        c
    } else {
        if !state.cli().is_file() {
            return Err("the video-slicer CLI isn't built yet (Settings → Build CLI)".into());
        }
        let mut c = command(state.cli());
        c.args(&args);
        c
    };
    // Its own process group, so cancelling also stops ffmpeg and transcription children.
    cmd.current_dir(&state.root).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().map_err(err)?;
    *slot = Some(Job { kind: kind.clone(), pid: child.id() });
    drop(slot);

    let readers: Vec<_> = [child.stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>), child.stderr.take().map(|s| Box::new(s) as Box<dyn Read + Send>)]
        .into_iter()
        .flatten()
        .map(|mut stream| {
            let app = app.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                let mut pending = Vec::new();
                while let Ok(n) = stream.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    for &b in &buf[..n] {
                        if b == b'\n' || b == b'\r' {
                            if !pending.is_empty() {
                                let _ = app.emit("job-log", LogLine { line: String::from_utf8_lossy(&pending).into_owned() });
                                pending.clear();
                            }
                        } else {
                            pending.push(b);
                        }
                    }
                }
                if !pending.is_empty() {
                    let _ = app.emit("job-log", LogLine { line: String::from_utf8_lossy(&pending).into_owned() });
                }
            })
        })
        .collect();

    std::thread::spawn(move || {
        let status = child.wait();
        for r in readers {
            let _ = r.join();
        }
        let state = app.state::<AppState>();
        let job = state.job.lock().unwrap().take();
        if matches!(kind.as_str(), "index" | "build" | "plan" | "calibrate") {
            *state.vocab.lock().unwrap() = None;
        }
        let cancelled = job.is_none_or(|j| j.pid == 0);
        let success = status.map(|s| s.success()).unwrap_or(false);
        let _ = app.emit("job-done", JobDone { kind, success, cancelled: cancelled && !success });
    });
    Ok(())
}

#[tauri::command]
fn cancel_job(state: State<AppState>) -> CmdResult<()> {
    let mut slot = state.job.lock().unwrap();
    if let Some(job) = slot.as_mut() {
        let pid = job.pid;
        job.pid = 0; // marks it as cancelled for the job-done event
        #[cfg(unix)]
        command("kill").args(["-TERM", &format!("-{pid}")]).status().map_err(err)?;
        #[cfg(windows)]
        command("taskkill").args(["/PID", &pid.to_string(), "/T", "/F"]).status().map_err(err)?;
    }
    Ok(())
}

/// Move a root-level `narration.txt` into `narrations/` the first time the app runs.
fn migrate_narration(root: &Path) {
    let dir = root.join("narrations");
    let old = root.join("narration.txt");
    if !dir.exists() && old.is_file() {
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::copy(&old, dir.join("narration.txt"));
    }
}

/// Apps started from Finder get a minimal PATH, which misses Homebrew's ffmpeg.
#[cfg(target_os = "macos")]
fn extend_path() {
    let current = std::env::var_os("PATH").unwrap_or_default();
    let mut dirs: Vec<PathBuf> = std::env::split_paths(&current).collect();
    for extra in ["/opt/homebrew/bin", "/usr/local/bin"] {
        let extra = PathBuf::from(extra);
        if extra.is_dir() && !dirs.contains(&extra) {
            dirs.push(extra);
        }
    }
    if let Ok(path) = std::env::join_paths(dirs) {
        std::env::set_var("PATH", path);
    }
}

#[cfg(not(target_os = "macos"))]
fn extend_path() {}

const ENGINE: &str = if cfg!(windows) { "video-slicer.exe" } else { "video-slicer" };

/// The engine shipped next to the app executable, in a packaged build (set by
/// scripts/build-release.sh through VIDEO_SLICER_BUNDLED).
fn bundled_cli() -> Option<PathBuf> {
    option_env!("VIDEO_SLICER_BUNDLED")?;
    let exe = std::env::current_exe().ok()?;
    Some(exe.parent()?.join(ENGINE)).filter(|p| p.is_file())
}

fn main() {
    extend_path();
    let bundled = bundled_cli();
    let (root, cli) = match &bundled {
        // Packaged app: the project lives in Documents/Video Slicer unless
        // VIDEO_SLICER_ROOT says otherwise.
        Some(cli) => {
            let root = std::env::var_os("VIDEO_SLICER_ROOT").map(PathBuf::from).unwrap_or_else(|| {
                dirs::document_dir().or_else(dirs::home_dir).unwrap_or_else(std::env::temp_dir).join("Video Slicer")
            });
            for sub in ["input", "output", "cache", "models", "narrations"] {
                let _ = std::fs::create_dir_all(root.join(sub));
            }
            (root, cli.clone())
        }
        // From source: the project is the folder holding the CLI crate
        // (VIDEO_SLICER_ROOT, or the parent of this app's crate).
        None => {
            let root = std::env::var_os("VIDEO_SLICER_ROOT")
                .map(PathBuf::from)
                .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join(".."));
            let _ = std::fs::create_dir_all(root.join("input"));
            let cli = root.join("target/release").join(ENGINE);
            (root, cli)
        }
    };
    let root = dunce::canonicalize(&root).expect("project folder not found");
    if bundled.is_none() {
        migrate_narration(&root);
    }
    let asset_root = root.clone();

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .setup(move |app| {
            // Let the webview play videos from the project folder, and nothing else.
            app.asset_protocol_scope().allow_directory(&asset_root, true)?;
            Ok(())
        })
        .manage(AppState { root, cli, bundled: bundled.is_some(), job: Mutex::new(None), vocab: Mutex::new(None) })
        .invoke_handler(tauri::generate_handler![
            project,
            list_inputs,
            import_videos,
            import_paths,
            trash,
            reveal,
            list_narrations,
            read_text,
            save_narration,
            vocab,
            list_runs,
            rename_run,
            start_job,
            cancel_job,
        ])
        .run(tauri::generate_context!())
        .expect("error while running the app");
}
