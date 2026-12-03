<p align="center"><img src="assets/logo.svg" width="128" alt="Video Slicer logo"></p>

# video-slicer

Re-cuts a folder of talking videos so that, played back to back, the cuts speak a
narration you supply. Every word of the narration is a quick cut to a moment in
one of the source videos where that word is spoken, with burned-in captions that
highlight the word being said.

It comes in three forms that share one Rust core:

- a **command-line engine** for macOS, Windows and Linux,
- a **desktop app** (Tauri) for macOS, Windows and Linux, with the engine built in,
- a **web version** that runs entirely in your browser: **[try it](https://video-slicer.16522c10-f242-4259-99e3-d2ed66bee984.workers.dev)**.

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

Prebuilt builds are on the
[Releases](https://github.com/P-Hoep/video-slicer-public/releases) page:

| file | what it is |
|---|---|
| `Video-Slicer-<version>-macos-arm64.dmg` | desktop app for Apple Silicon |
| `Video-Slicer-<version>-macos-x86_64.dmg` | desktop app for Intel Macs |
| `Video-Slicer-<version>-windows-x86_64-setup.exe` / `.msi` | desktop app for Windows |
| `Video-Slicer-<version>-linux-<arch>.deb` / `.AppImage` | desktop app for Linux (x86_64 and arm64) |
| `video-slicer-<version>-<os>-<arch>.tar.gz` / `.zip` | command-line engine only |

`SHA256SUMS.txt` lists a checksum for every file.

The apps have the engine built in. You also need ffmpeg:

| OS | install ffmpeg |
|---|---|
| macOS | `brew install ffmpeg` |
| Windows | `winget install ffmpeg` |
| Debian/Ubuntu | `sudo apt install ffmpeg` (the `.deb` pulls it in) |
| Fedora | `sudo dnf install ffmpeg` |

The app keeps its videos, narrations, transcripts and renders in
`Documents/Video Slicer` (set `VIDEO_SLICER_ROOT` to use another folder).

The builds are not code-signed:

- **macOS** blocks them on first launch. Open the app once, then go to
  **System Settings → Privacy & Security** and click **Open Anyway**, or clear
  the quarantine flag:

  ```sh
  xattr -dr com.apple.quarantine "/Applications/Video Slicer.app"
  ```

- **Windows** SmartScreen may warn about an unknown publisher. Click
  **More info → Run anyway**.

Only Apple Silicon uses the GPU (Metal) for Whisper. Windows and Linux builds run
Whisper on the CPU, which is slower; use a smaller model (Settings → Engine, or
`--model small.en`) on those machines.

## Web version

**[Open the web version]({URL})**. Nothing is uploaded: your videos, transcripts
and renders stay in the browser (IndexedDB), and all processing happens on your
device.

- The planner, aligner, sound builder and caption renderer are the same Rust code
  as the CLI, compiled to WebAssembly (`web/wasm`).
- Whisper runs as ONNX models through
  [transformers.js](https://github.com/huggingface/transformers.js), on WebGPU where
  available and WebAssembly otherwise. Models are downloaded from Hugging Face on
  first use and cached by the browser.
- Video is decoded and encoded with WebCodecs through
  [Mediabunny](https://mediabunny.dev). The output is an MP4 (H.264/AAC), or WebM
  where the browser can't encode H.264.

It works best in a recent Chrome or Edge on a machine with a GPU. Safari and
Firefox work if they support WebCodecs, but transcription is slower without WebGPU.

### Sample videos

The web version ships four White House weekly addresses, two by Barack Obama and
two by Donald Trump. They are works of the U.S. federal government and in the
public domain, from Wikimedia Commons. They are already transcribed, so you can
generate a video right away. Anything made from them is an obvious word-by-word
re-cut: use it for parody, not to put words in anyone's mouth. Remove any sample
with its ✕ button; **Restore samples** brings them back. See
[`web/public/samples/README.md`](web/public/samples/README.md) to drop them from the
build.

### Building and deploying the web version

Needs Node 20+, the `wasm32-unknown-unknown` Rust target and `wasm-bindgen-cli`
0.2.130:

```sh
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.130
cd web
npm install
npm run wasm      # Rust core -> web/src/pkg
npm run dev       # http://localhost:5173
npm run deploy    # build and deploy to Cloudflare Workers (needs `npx wrangler login`)
```

The site is static files plus a small Worker (`web/worker/index.js`) that sets
response headers. In particular it sends no `Referer`, because Hugging Face refuses
model downloads referred from `workers.dev` addresses.

## Requirements (building from source)

- macOS 13 or later, Windows 10 or later, or Linux. On Apple Silicon Whisper is
  built with Metal; elsewhere it runs on the CPU.
- Rust (cargo), ffmpeg/ffprobe, cmake and a C++ compiler (to build whisper.cpp),
  and curl. On macOS: `brew install ffmpeg cmake`. On Linux, building the app
  also needs the Tauri system packages (WebKitGTK, see `.github/workflows/ci.yml`).
- Captions use the bundled Liberation Sans Bold font (SIL Open Font License); use
  `--font` to pick another `.ttf`/`.otf`.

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

`scripts/build-release.sh` builds the release files for the machine it runs on
into `dist/`: the app installers with the engine bundled inside (`.dmg` on macOS,
`.exe`/`.msi` on Windows, `.deb`/`.AppImage` on Linux) and a CLI archive. It needs
the Tauri CLI (`cargo install tauri-cli --version "^2"`). Set `TARGET` to
cross-build, for example `TARGET=x86_64-apple-darwin` on an Apple Silicon Mac.
On Windows, run it from Git Bash.

Pushing a `v*` tag runs `.github/workflows/release.yml`. It builds macOS (Apple
Silicon and Intel), Windows (x86_64) and Linux (x86_64 and arm64) versions and
attaches them to a draft GitHub release.

## Code layout

| path | what it is |
|---|---|
| `core/` | `video-slicer-core`: transcripts, alignment, planning, sounds, calibration and captions, with no file or process I/O |
| `src/` | the CLI: Whisper (whisper.cpp), ffmpeg rendering, folders and caching |
| `app/` | the Tauri desktop app (not a workspace member; it has its own lockfile) |
| `web/wasm/` | WebAssembly bindings for the core |
| `web/` | the browser app (Vite), its Worker and the sample videos |
| `assets/` | the logo |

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
| `--font PATH` | caption font (default: bundled Liberation Sans Bold) |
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

The bundled Liberation Sans font is under the SIL Open Font License
(`core/fonts/LiberationSans-LICENSE.txt`). The sample videos are public domain.
