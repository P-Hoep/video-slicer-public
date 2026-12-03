// The web engine: the video library, transcription, planning (Rust core in
// WebAssembly) and rendering (WebCodecs).

import init, { Planner, Captions, build_transcript, words as narrationWords } from './pkg/video_slicer_wasm.js';
import wasmUrl from './pkg/video_slicer_wasm_bg.wasm?url';
import * as store from './store.js';
import {
  AudioBufferSource,
  BufferTarget,
  CanvasSink,
  CanvasSource,
  Output,
  QUALITY_HIGH,
  STT_RATE,
  decodeAudio,
  decodeForSpeech,
  openInput,
  outputFormat,
  probe,
} from './media.js';

export const ready = init({ module_or_path: wasmUrl });
export { narrationWords };

// ------------------------------------------------------------------ settings

export const MODELS = {
  'onnx-community/whisper-tiny.en_timestamped': 'Tiny (English, fastest, ~40 MB)',
  'onnx-community/whisper-base.en_timestamped': 'Base (English, ~80 MB)',
  'onnx-community/whisper-small.en_timestamped': 'Small (English, most accurate, ~250 MB)',
  'onnx-community/whisper-base_timestamped': 'Base (multilingual, ~80 MB)',
};
export const LISTEN_MODELS = {
  'onnx-community/whisper-tiny.en': 'Tiny (English, fastest)',
  'onnx-community/whisper-base.en': 'Base (English)',
  'onnx-community/whisper-small.en': 'Small (English, most accurate)',
};

const DEFAULT_SETTINGS = {
  model: 'onnx-community/whisper-base.en_timestamped',
  listenModel: 'onnx-community/whisper-base.en',
  language: 'en',
  offsetMs: 0,
};

export async function settings() {
  return { ...DEFAULT_SETTINGS, ...((await store.get('kv', 'settings')) ?? {}) };
}
export async function saveSettings(s) {
  await store.put('kv', 'settings', s);
}

// ------------------------------------------------------------------ whisper worker

let worker;
let nextJob = 0;
const jobs = new Map();
let queue = Promise.resolve();

function whisper(type, payload, onEvent, transfer = []) {
  worker ??= (() => {
    const w = new Worker(new URL('./whisper.worker.js', import.meta.url), { type: 'module' });
    w.onmessage = ({ data }) => {
      const job = jobs.get(data.id);
      if (!job) return;
      if (data.type === 'done') {
        jobs.delete(data.id);
        job.resolve(data.result);
      } else if (data.type === 'error') {
        jobs.delete(data.id);
        job.reject(new Error(data.error));
      } else job.onEvent?.(data);
    };
    return w;
  })();
  // One job at a time: the GPU is shared and the models are large.
  const run = () =>
    new Promise((resolve, reject) => {
      const id = nextJob++;
      jobs.set(id, { resolve, reject, onEvent });
      worker.postMessage({ id, type, ...payload }, transfer);
    });
  const p = queue.then(run, run);
  queue = p.catch(() => {});
  return p;
}

// ------------------------------------------------------------------ library

let samplesIndex;
async function sampleCatalog() {
  samplesIndex ??= fetch('/samples/index.json').then((r) => (r.ok ? r.json() : { samples: [] }));
  return (await samplesIndex).samples;
}

/** Every video: the bundled samples (unless removed) and the person's own. */
export async function listVideos() {
  const removed = new Set((await store.get('kv', 'removedSamples')) ?? []);
  const samples = (await sampleCatalog())
    .filter((s) => !removed.has(s.id))
    .map((s) => ({ ...s, sample: true, url: `/samples/${s.file}` }));
  const own = (await store.all('videos')).map(({ value }) => value);
  const transcripts = new Map((await store.all('transcripts')).map(({ key, value }) => [key, value]));
  for (const v of own) v.transcribed = transcripts.has(v.id);
  const all = [...samples, ...own];
  all.sort((a, b) => a.name.localeCompare(b.name));
  return all;
}

export async function removedSampleCount() {
  return ((await store.get('kv', 'removedSamples')) ?? []).length;
}

export async function addVideos(files) {
  const added = [];
  for (const file of files) {
    const meta = await probe(file);
    if (!meta.hasAudio) throw new Error(`${file.name} has no audio track`);
    const id = `v-${crypto.randomUUID()}`;
    const v = { id, name: file.name, size: file.size, duration: meta.duration, width: meta.width, height: meta.height, added: Date.now(), blob: file };
    await store.put('videos', id, v);
    added.push(v);
  }
  await store.persist();
  return added;
}

export async function removeVideo(video) {
  if (video.sample) {
    const removed = new Set((await store.get('kv', 'removedSamples')) ?? []);
    removed.add(video.id);
    await store.put('kv', 'removedSamples', [...removed]);
  } else {
    await store.del('videos', video.id);
    await store.del('transcripts', video.id);
  }
  speechAudio.delete(video.id);
}

export async function restoreSamples() {
  await store.del('kv', 'removedSamples');
}

const sampleBlobs = new Map(); // sample id -> Promise<Blob>

/**
 * What a video is read from: a stored Blob, or for a sample, the file fetched
 * once per session (reading it from memory is much faster than many small
 * range requests over the network).
 */
function sourceOf(video) {
  if (!video.sample) return Promise.resolve(video.blob);
  if (!sampleBlobs.has(video.id)) {
    const p = fetch(video.url).then((r) => {
      if (!r.ok) throw new Error(`could not load ${video.name}`);
      return r.blob();
    });
    p.catch(() => sampleBlobs.delete(video.id));
    sampleBlobs.set(video.id, p);
  }
  return sampleBlobs.get(video.id);
}

// ------------------------------------------------------------------ transcripts

export async function transcriptOf(video) {
  if (video.sample) {
    const r = await fetch(`/samples/${video.transcript}`);
    if (!r.ok) throw new Error(`missing transcript for ${video.name}`);
    return r.json();
  }
  return (await store.get('transcripts', video.id))?.transcript ?? null;
}

const speechAudio = new Map(); // video id -> Promise<Float32Array> (16 kHz mono)
function speechOf(video) {
  if (!speechAudio.has(video.id)) {
    const p = sourceOf(video).then(decodeForSpeech);
    p.catch(() => speechAudio.delete(video.id));
    speechAudio.set(video.id, p);
  }
  return speechAudio.get(video.id);
}

export async function transcribe(video, onEvent) {
  const s = await settings();
  onEvent?.({ type: 'status', text: 'decoding audio' });
  const audio = await speechOf(video);
  const { tokens } = await whisper('transcribe', { audio: audio.slice(), model: s.model, language: s.language }, onEvent);
  const transcript = JSON.parse(build_transcript(video.id, audio, JSON.stringify(tokens)));
  await store.put('transcripts', video.id, { model: s.model, transcript });
  return transcript;
}

/** Load the Whisper models ahead of time (they are downloaded once, then cached). */
export async function preload(onEvent) {
  const s = await settings();
  await whisper('load', { model: s.model }, onEvent);
  await whisper('load', { model: s.listenModel }, onEvent);
}

// ------------------------------------------------------------------ planning

/** A planner over every transcribed video, plus the videos by id. */
export async function planner() {
  const videos = await listVideos();
  const transcripts = [];
  const byId = new Map();
  for (const v of videos) {
    const t = await transcriptOf(v);
    if (!t) continue;
    t.source = v.id;
    transcripts.push(t);
    byId.set(v.id, v);
  }
  const p = new Planner(JSON.stringify(transcripts));
  const s = await settings();
  const heard = await store.get('kv', `heard:${s.listenModel}`);
  if (heard) p.load_heard(heard);
  return { planner: p, videos: byId, count: transcripts.length };
}

/** Per narration word: "word", "sounds" or "missing". */
export async function coverage(narration) {
  const { planner: p, count } = await planner();
  const out = JSON.parse(p.coverage(narration));
  p.free();
  return { words: out, videos: count };
}

export async function vocab() {
  const { planner: p, count } = await planner();
  const v = JSON.parse(p.vocab());
  p.free();
  return { words: v, videos: count };
}

/** Build the clip the listener hears: the spans back to back, padded with silence. */
async function clipFor(spans, videos) {
  const parts = [];
  for (const s of spans) {
    const audio = await speechOf(videos.get(s.source));
    const a = Math.min(Math.floor(s.start * STT_RATE), audio.length);
    const b = Math.min(Math.max(Math.floor(s.end * STT_RATE), a), audio.length);
    parts.push(audio.subarray(a, b));
  }
  const len = parts.reduce((n, p) => n + p.length, 0);
  const pad = Math.floor(Math.max(0, 1.2 * STT_RATE - len) / 2) + Math.floor(0.2 * STT_RATE);
  const clip = new Float32Array(pad * 2 + len);
  let at = pad;
  for (const p of parts) {
    clip.set(p, at);
    at += p.length;
  }
  return clip;
}

/**
 * Plan a narration. With checking on, each take the planner wants is played to
 * Whisper in isolation; the planner reruns with every answer it gets.
 */
export async function plan(narration, options, onEvent, signal) {
  const { planner: p, videos, count } = await planner();
  if (!count) throw new Error('Transcribe at least one video first.');
  const s = await settings();
  const opts = { offset_ms: s.offsetMs, ...options };
  let checks = 0;
  try {
    for (;;) {
      signal?.throwIfAborted();
      const step = JSON.parse(p.plan(narration, JSON.stringify(opts)));
      if (step.done) return { plan: step.done, videos };
      const clip = await clipFor(step.need.spans, videos);
      const { text } = await whisper('hear', { audio: clip, model: s.listenModel, language: s.language }, onEvent, [clip.buffer]);
      p.add_heard(step.need.key, text);
      checks++;
      onEvent?.({ type: 'check', checks, heard: text });
      if (checks % 20 === 0) await store.put('kv', `heard:${s.listenModel}`, p.heard_json());
    }
  } finally {
    await store.put('kv', `heard:${s.listenModel}`, p.heard_json());
    p.free();
  }
}

/** Measure the timing offset that makes isolated words sound right most often. */
export async function calibrate(samples, onEvent, signal) {
  const { planner: p, videos, count } = await planner();
  if (!count) throw new Error('Transcribe at least one video first.');
  const s = await settings();
  let checks = 0;
  try {
    for (;;) {
      signal?.throwIfAborted();
      const step = JSON.parse(p.calibrate(samples));
      if (step.done) return step.done;
      const clip = await clipFor(step.need.spans, videos);
      const { text } = await whisper('hear', { audio: clip, model: s.listenModel, language: s.language }, onEvent, [clip.buffer]);
      p.add_heard(step.need.key, text);
      onEvent?.({ type: 'check', checks: ++checks, of: samples * 11 });
    }
  } finally {
    await store.put('kv', `heard:${s.listenModel}`, p.heard_json());
    p.free();
  }
}

// ------------------------------------------------------------------ rendering

const AUDIO_RATE = 48000;

/** Peak limiter: keeps samples under `ceiling` with a 5 ms look-ahead and ~80 ms release. */
function limit(channels, ceiling = 0.89) {
  const n = channels[0].length;
  const need = new Float32Array(n);
  for (let i = 0; i < n; i++) {
    let peak = 0;
    for (const c of channels) peak = Math.max(peak, Math.abs(c[i]));
    need[i] = peak > ceiling ? ceiling / peak : 1;
  }
  const look = Math.round(0.005 * AUDIO_RATE);
  const release = Math.exp(-1 / (0.08 * AUDIO_RATE));
  // Running minimum of `need` over the next `look` samples (monotonic deque).
  const deque = new Int32Array(n);
  let head = 0;
  let tail = 0;
  let current = 1;
  for (let i = 0; i < n + look; i++) {
    if (i < n) {
      while (tail > head && need[deque[tail - 1]] >= need[i]) tail--;
      deque[tail++] = i;
    }
    const j = i - look;
    if (j < 0) continue;
    while (deque[head] < j) head++;
    const target = need[deque[head]];
    current = target < current ? target : target + (current - target) * release;
    for (const c of channels) c[j] *= current;
  }
}

/**
 * Render a plan to a video Blob. Mirrors the native renderer: every slice is a
 * whole number of frames centred on its span, its audio gets a short fade at
 * each cut, captions highlight the word being spoken, and the video fades from
 * and to black with a little black padding.
 */
export async function render(plan, videos, options, onEvent, signal) {
  const o = { fps: 30, captions: true, fade_ms: 4, edge_fade_ms: 600, black_secs: 2, ...options };
  if (!plan.slices.length) throw new Error('The plan has no slices to render.');
  const first = videos.get(plan.slices[0].source);
  let width = o.width ?? first.width;
  let height = o.height ?? first.height;
  if (!width || !height) ({ width, height } = await probe(await sourceOf(first)));
  width &= ~1;
  height &= ~1;
  const fps = o.fps;

  const fmt = await outputFormat(width, height);
  const canvas = new OffscreenCanvas(width, height);
  const ctx = canvas.getContext('2d');
  const target = new BufferTarget();
  const output = new Output({ format: fmt.format, target });
  const videoSource = new CanvasSource(canvas, { codec: fmt.video, quality: QUALITY_HIGH, keyFrameInterval: 2 });
  const audioSource = new AudioBufferSource({ codec: fmt.audio, bitrate: 192000 });
  output.addVideoTrack(videoSource, { frameRate: fps });
  output.addAudioTrack(audioSource);
  await output.start();

  const captions = o.captions ? new Captions(plan.narration, width, height) : null;
  const captionCache = new Map();
  async function caption(slice) {
    if (!captions) return null;
    const n = narrationWords(slice.narration).length;
    const key = captions.key(slice.word, slice.word + n);
    if (!key) return null;
    if (!captionCache.has(key)) {
      const img = captions.image(slice.word, slice.word + n);
      const bitmap = img ? await createImageBitmap(new ImageData(new Uint8ClampedArray(img.rgba()), img.width, img.height)) : null;
      img?.free();
      captionCache.set(key, bitmap);
    }
    return captionCache.get(key);
  }
  const captionY = captions ? Math.floor(height * captions.position()) : 0;

  const lengths = plan.slices.map((s) => Math.max(1, Math.round((s.end - s.start) * fps)));
  const bodyFrames = lengths.reduce((a, b) => a + b, 0);
  const total = bodyFrames / fps;
  const d = Math.min(o.edge_fade_ms / 1000, total / 4);
  const padFrames = Math.round(o.black_secs * fps);
  const allFrames = bodyFrames + 2 * padFrames;
  const fadeAt = (t) => (d > 0 ? Math.min(1, t / d, (total - t) / d) : 1);

  const inputs = new Map();
  const sinks = new Map();
  async function track(id) {
    if (!sinks.has(id)) {
      const input = openInput(await sourceOf(videos.get(id)));
      inputs.set(id, input);
      const v = await input.getPrimaryVideoTrack();
      sinks.set(id, v ? new CanvasSink(v, { width, height, fit: 'contain', poolSize: 2 }) : null);
    }
    return { input: inputs.get(id), sink: sinks.get(id) };
  }

  const mix = [new Float32Array(Math.round((total + 2 * o.black_secs) * AUDIO_RATE) + AUDIO_RATE), null];
  mix[1] = new Float32Array(mix[0].length);
  let frame = 0;
  const pushBlack = async () => {
    ctx.fillStyle = '#000';
    ctx.fillRect(0, 0, width, height);
    await videoSource.add(frame / fps, 1 / fps);
    frame++;
  };

  for (let i = 0; i < padFrames; i++) await pushBlack();

  let bodyFrame = 0;
  for (let k = 0; k < plan.slices.length; k++) {
    signal?.throwIfAborted();
    const s = plan.slices[k];
    const frames = lengths[k];
    const dur = frames / fps;
    const begin = Math.max(0, (s.start + s.end) / 2 - dur / 2);
    const { input, sink } = await track(s.source);
    const cap = await caption(s);

    // Picture.
    const stamps = Array.from({ length: frames }, (_, f) => begin + f / fps + 0.001);
    let f = 0;
    const iter = sink ? sink.canvasesAtTimestamps(stamps) : null;
    for (let j = 0; j < frames; j++) {
      const wrapped = iter ? (await iter.next()).value : null;
      ctx.fillStyle = '#000';
      ctx.fillRect(0, 0, width, height);
      if (wrapped) ctx.drawImage(wrapped.canvas, 0, 0, width, height);
      if (cap) ctx.drawImage(cap, 0, captionY);
      const alpha = fadeAt((bodyFrame + 0.5) / fps);
      if (alpha < 1) {
        ctx.fillStyle = `rgba(0,0,0,${1 - alpha})`;
        ctx.fillRect(0, 0, width, height);
      }
      await videoSource.add(frame / fps, 1 / fps);
      frame++;
      bodyFrame++;
      f++;
    }
    await iter?.return?.();

    // Sound: levelled, with a short fade at each cut.
    const buf = await decodeAudio(input, begin, begin + dur, AUDIO_RATE, 2);
    const gain = Math.pow(10, (s.gain_db ?? 0) / 20);
    const fadeN = Math.round(Math.min(o.fade_ms / 1000, dur / 4) * AUDIO_RATE);
    const at = Math.round((o.black_secs + (bodyFrame - frames) / fps) * AUDIO_RATE);
    for (let c = 0; c < 2; c++) {
      const src = buf.getChannelData(Math.min(c, buf.numberOfChannels - 1));
      const dst = mix[c];
      for (let i = 0; i < src.length && at + i < dst.length; i++) {
        let g = gain;
        if (i < fadeN) g *= i / fadeN;
        if (src.length - 1 - i < fadeN) g *= (src.length - 1 - i) / fadeN;
        dst[at + i] = src[i] * g;
      }
    }
    onEvent?.({ type: 'render', done: k + 1, of: plan.slices.length });
  }

  for (let i = 0; i < padFrames; i++) await pushBlack();

  // Whole-video fades and the limiter, then encode the sound in one go.
  const length = Math.round((allFrames / fps) * AUDIO_RATE);
  const startBody = Math.round(o.black_secs * AUDIO_RATE);
  for (const ch of mix) {
    for (let i = 0; i < length; i++) {
      const t = (i - startBody) / AUDIO_RATE;
      if (t < 0 || t > total) ch[i] = 0;
      else ch[i] *= fadeAt(t);
    }
  }
  const out = [mix[0].subarray(0, length), mix[1].subarray(0, length)];
  limit(out);
  const audioBuffer = new AudioBuffer({ length, numberOfChannels: 2, sampleRate: AUDIO_RATE });
  audioBuffer.copyToChannel(out[0], 0);
  audioBuffer.copyToChannel(out[1], 1);
  await audioSource.add(audioBuffer);

  onEvent?.({ type: 'status', text: 'finishing' });
  videoSource.close();
  audioSource.close();
  await output.finalize();
  captions?.free();
  return { blob: new Blob([target.buffer], { type: fmt.mime }), ext: fmt.ext, width, height, duration: allFrames / fps };
}

// ------------------------------------------------------------------ runs

export async function saveRun(run) {
  const id = `r-${Date.now()}`;
  await store.put('runs', id, { id, ...run });
  return id;
}
export async function listRuns() {
  return (await store.all('runs')).map(({ value }) => value).sort((a, b) => b.created - a.created);
}
export const deleteRun = (id) => store.del('runs', id);

export async function clearCaches() {
  for (const { key } of await store.all('kv')) if (String(key).startsWith('heard:')) await store.del('kv', key);
}
