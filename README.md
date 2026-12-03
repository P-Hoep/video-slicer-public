# video-slicer

Re-cuts a folder of talking videos so that, played back to back, the cuts speak a
narration you supply. Every word of the narration is a quick cut to a moment in
one of the source videos where that word is spoken, with burned-in captions that
highlight the word being said.

There's a command-line engine and a desktop app (Tauri) that drives it.

## How it works

1. **Index.** Each video in `input/` is transcribed with Whisper (whisper.cpp,
   GPU-accelerated on Apple Silicon) using DTW token timestamps, so every word gets
   a start and an end. Results are cached in `cache/` per file, so a video is only
   transcribed again when it changes.
2. **Align.** Whisper's word boundaries are tightened against the audio. Each cut
   snaps to the quietest point near Whisper's boundary, leading and trailing
   silence is trimmed, and a little padding is kept so consonants aren't clipped.
   Adjacent words share one cut point, so a slice never contains part of its
   neighbour. `calibrate` can measure a timing correction for your videos.
3. **Plan.** For each narration word the planner ranks every occurrence in the
   sources by confidence, prefers a different video than the previous cut, and
   avoids reusing the same take. Each choice is then **listened to in isolation**:
   the slice is transcribed on its own with no context. If it isn't heard as the
   target word, the next take is tried. A word that appears in no video is built
   from sub-word **sounds** taken from other words (for example "walks" from
   "walk" + "s"). Punctuation and line breaks become short pauses.
4. **Render.** Each slice is cut frame-accurately with ffmpeg, scaled to a common
   size, and given a few milliseconds of audio fade so the cut doesn't click.
   Captions show the current line of narration with the spoken word highlighted.
   The video fades in from and out to black. Slices are whole frames long and
   carry PCM audio until the final encode, so sound and picture stay in sync over
   hundreds of cuts.

## Download

Prebuilt macOS builds are on the
[Releases](https://github.com/P-Hoep/video-slicer-public/releases) page:

| file | what it is |
|---|---|
| `Video-Slicer-<version>-macos-arm64.dmg` | desktop app for Apple Silicon |
| `Video-Slicer-<version>-macos-x86_64.dmg` | desktop app for Intel Macs |
| `video-slicer-<version>-macos-<arch>.tar.gz` | command-line engine only |

The app has the engine built in. You only need ffmpeg (`brew install ffmpeg`).
It keeps its videos, narrations, transcripts and renders in
`~/Documents/Video Slicer` (set `VIDEO_SLICER_ROOT` to use another folder).

The builds are not signed with an Apple Developer ID, so macOS blocks them on
first launch. Open the app once, then go to **System Settings → Privacy &
Security** and click **Open Anyway**. You can also clear the quarantine flag:

```sh
xattr -dr com.apple.quarantine "/Applications/Video Slicer.app"
```

## Requirements (building from source)

- macOS 13 or later. Apple Silicon is recommended: Whisper is built with Metal, and captions default to
  the system Arial Bold font (use `--font` to pick another `.ttf`/`.otf`).
- Rust (cargo), ffmpeg/ffprobe, cmake (to build whisper.cpp), curl.

  ```sh
  brew install ffmpeg cmake
  ```

- The Whisper model is downloaded automatically to `models/` on first use
  (`large-v3-turbo` by default, about 1.6 GB).

## Quick start

```sh
git clone https://github.com/P-Hoep/video-slicer-public.git
cd video-slicer-public
cargo build --release
alias vs=./target/release/video-slicer

mkdir input                  # put your source videos here
vs index                     # transcribe (cached)
vs vocab                     # which words are available, by frequency
vs calibrate                 # optional: measure a timing correction for these videos
echo "your narration here" > narration.txt
vs build -n narration.txt    # plan + render -> output/<date>_<time>_narration/video.mp4
```

Narrations work best when they use words that `vs vocab` lists.

## Desktop app

`app/` is a desktop interface for everything the CLI does. You can manage input
videos (import, drag and drop, preview, transcribe), write narrations with a live
check of which words your videos contain, generate with all options, and browse
every output run with its quality report.

```sh
cargo build --release                 # the engine the app drives
cd app && cargo build --release
./target/release/video-slicer-app     # run from app/
```

Built from source, the app works on the project folder it was built in (set
`VIDEO_SLICER_ROOT` to use another) and calls the engine at
`target/release/video-slicer`. Narrations are kept in `narrations/`.

### Packaging

`scripts/build-macos.sh` builds the release files into `dist/`. That means the
`.app` and `.dmg` with the engine bundled inside, and a CLI archive. It needs the
Tauri CLI (`cargo install tauri-cli --version "^2"`). To cross-build for Intel,
set `TARGET=x86_64-apple-darwin`.

Pushing a `v*` tag runs `.github/workflows/release.yml`. It builds Apple Silicon
and Intel versions and attaches them to a draft GitHub release.

## Commands

| command | what it does |
|---|---|
| `index` | transcribe every video in `input/` (only new or changed files run) |
| `vocab` | list every available word with how often it occurs (`--alpha` to sort A–Z) |
| `calibrate` | measure whether Whisper's timestamps run early or late and store the correction |
| `plan` | match a narration against the transcripts and write the edit plan |
| `render` | render a plan (by default the most recent run's) to video |
| `build` | `plan` + `render` in one go |
| `verify` | listen to every slice of a plan in isolation and report the ones that don't match |

## Outputs

Every build writes a new run folder, `output/<date>_<time>_<name>/`, holding
`video.mp4`, `plan.json` and the `narration.txt` used, so nothing is overwritten.
`render` and `verify` default to the most recent run.

Each run's `plan.json` lists every slice: narration word, what Whisper heard,
source file, start and end, and the isolated-listening result. You can edit it by
hand, re-render it with `vs render`, and check it with `vs verify`.

## Options

See `--help` on each command for the full list.

**Planning**

| option | effect |
|---|---|
| `-n FILE` / `--text "..."` | narration from a file, or inline |
| `--max-run N` | allow up to N consecutive words from one take (smoother, fewer cuts) |
| `--variety 0.4` | how strongly to avoid cutting to the same video twice in a row |
| `--seed N` | different selection among equally good takes |
| `--pause-scale 1.0` | length of pauses at punctuation and line breaks (0 = none) |
| `--strict` | fail instead of skipping words that can't be matched |
| `--no-sounds` | skip words that aren't spoken anywhere instead of building them from sounds |
| `--no-check` | skip isolated listening (faster, less accurate) |
| `--max-checks 6` | takes of a word to try before settling for the best-ranked one |
| `--offset-ms`, `--pad-pre-ms`, `--pad-post-ms` | manual cut timing adjustments |

**Rendering**

| option | effect |
|---|---|
| `-o FILE` | output video (default: `video.mp4` in the run folder) |
| `--width`, `--height`, `--fps` | output format (defaults: first source's size, 30 fps) |
| `--crf 18`, `--preset veryfast` | x264 quality and speed |
| `--no-captions` | don't burn in captions |
| `--font PATH` | caption font |
| `--fade-ms 4` | audio fade at each cut |
| `--edge-fade-ms 600`, `--black-secs 2` | fade from and to black at the start and end (0 to disable) |

**Transcription** (all commands)

| option | effect |
|---|---|
| `--input`, `--output`, `--cache`, `--models-dir` | folder locations |
| `--model large-v3-turbo` | Whisper model name (e.g. `medium.en`) or a path to a ggml `.bin` |
| `--check-model small.en` | smaller, much faster model for isolated listening (turbo takes ~1.5 s per check on an M2) |
| `--language en` | spoken language of the source videos |

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
