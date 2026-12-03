# video-slicer

Re-cuts a folder of talking videos so that, played back to back, the cuts speak a
narration you supply. Every word of the narration is a quick cut to a moment in
one of the source videos where that word is spoken.

## How it works

1. **Index.** Each video in `input/` is transcribed with Whisper (whisper.cpp,
   GPU-accelerated on Apple Silicon) using DTW token timestamps, so every word gets
   a start and an end. Results are cached in `cache/` per file, so a video is only
   transcribed again when it changes.
2. **Align.** Whisper's word boundaries are tightened against the audio. Each cut
   snaps to the quietest point near Whisper's boundary, leading and trailing
   silence is trimmed, and a little padding is kept so consonants aren't clipped.
   Adjacent words share one cut point, so a slice never contains part of its
   neighbour.
3. **Plan.** For each narration word the planner ranks every occurrence in the
   sources by confidence, prefers a different video than the previous cut, and
   avoids reusing the same take. Each choice is then **listened to in isolation**:
   the slice is transcribed on its own with no context. If it isn't heard as the
   target word, the next take is tried. A word that appears in no video is built
   from sub-word **sounds** taken from other words (for example "walks" from
   "walk" + "s").
4. **Render.** Each slice is cut frame-accurately with ffmpeg, scaled to a common
   size, and given a few milliseconds of audio fade so the cut doesn't click.
   The slices are then concatenated. Slices are whole frames long and carry PCM
   audio until the final encode, so sound and picture stay in sync over hundreds
   of cuts.

## Desktop app

`app/` is a Tauri interface for everything below: manage input videos (import,
drag and drop, preview, transcribe), write narrations with a live check of which
words your videos contain, generate with all options, and browse every output
run with its quality report.

```sh
cargo build --release                 # the engine (CLI) the app drives
cd app && cargo build --release
./target/release/video-slicer-app     # run from app/
```

The app works on the project folder it was built in (set `VIDEO_SLICER_ROOT` to
use another). Narrations live in `narrations/`.

## Outputs

Every build writes a new run folder, `output/<date>_<time>_<name>/`, holding
`video.mp4`, `plan.json` and the `narration.txt` used, so nothing is overwritten.
`render` and `verify` default to the most recent run.

## Requirements

- Rust (cargo), ffmpeg/ffprobe, cmake (to build whisper.cpp), curl.
- The Whisper model is downloaded automatically to `models/` on first use
  (`large-v3-turbo` by default, about 1.6 GB).

## Usage

```sh
cargo build --release
alias vs=./target/release/video-slicer

# put videos in ./input, then:
vs index                     # transcribe (cached)
vs vocab                     # which words are available, by frequency
vs calibrate                 # measure and store a timing correction for these videos
vs build -n narration.txt    # plan + render -> output/<date>_<time>_narration/video.mp4
```

Each run's `plan.json` lists every slice: narration word, what Whisper heard, source
file, start and end, and the isolated-listening result. You can edit it by hand
and re-render with `vs render`, and check it with `vs verify`.

Useful options (see `--help` on each command):

| option | effect |
|---|---|
| `--text "..."` | narration inline instead of a file |
| `--max-run N` | allow up to N consecutive words from one take (smoother, fewer cuts) |
| `--variety 0.4` | how strongly to avoid cutting to the same video twice in a row |
| `--seed N` | different selection among equally good takes |
| `--no-check` | skip isolated listening (faster, less accurate) |
| `--check-model small.en` | listen with a smaller, much faster model (turbo takes ~1.5 s per check on an M2) |
| `--no-sounds` | skip words that aren't spoken anywhere instead of building them from sounds |
| `--offset-ms`, `--pad-pre-ms`, `--pad-post-ms` | manual cut timing adjustments |
| `--width`, `--height`, `--fps` | output format (defaults: first source's size, 30 fps) |
| `--model` | Whisper model name (e.g. `medium.en`) or path to a ggml `.bin` |
