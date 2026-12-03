// Whisper in a worker, on WebGPU when available (ONNX Runtime Web via
// transformers.js). Two jobs:
//  - transcribe: a whole video's audio -> raw tokens with DTW timestamps, which
//    the Rust core (WebAssembly) groups into timed words;
//  - hear: a short clip in isolation -> plain text, to check a planned cut.

import { AutoProcessor, AutoTokenizer, WhisperForConditionalGeneration, BaseStreamer, env } from '@huggingface/transformers';

env.allowLocalModels = false;
// Hugging Face refuses downloads whose Referer is a workers.dev address. Send
// none, whatever policy the page was served with.
const baseFetch = env.fetch;
env.fetch = (url, init = {}) => baseFetch(url, { ...init, referrerPolicy: 'no-referrer' });

const loaded = new Map(); // model id -> Promise<{ processor, tokenizer, model }>
let device = null;

async function pickDevice() {
  if (device) return device;
  try {
    const adapter = await navigator.gpu?.requestAdapter();
    device = adapter ? 'webgpu' : 'wasm';
  } catch {
    device = 'wasm';
  }
  return device;
}

function load(modelId, report) {
  if (!loaded.has(modelId)) {
    const p = (async () => {
      const dev = await pickDevice();
      const progress_callback = (e) => {
        if (e.status === 'progress' && e.total) report({ type: 'download', file: e.file, loaded: e.loaded, total: e.total });
      };
      const dtype = dev === 'webgpu' ? { encoder_model: 'fp32', decoder_model_merged: 'q4' } : 'q8';
      const [processor, tokenizer, model] = await Promise.all([
        AutoProcessor.from_pretrained(modelId, { progress_callback }),
        AutoTokenizer.from_pretrained(modelId, { progress_callback }),
        WhisperForConditionalGeneration.from_pretrained(modelId, { device: dev, dtype, progress_callback }),
      ]);
      return { processor, tokenizer, model, device: dev };
    })();
    p.catch(() => loaded.delete(modelId));
    loaded.set(modelId, p);
  }
  return loaded.get(modelId);
}

class TokenCounter extends BaseStreamer {
  constructor(onToken) {
    super();
    this.onToken = onToken;
  }
  put(value) {
    this.onToken(value[0]?.length ?? 1);
  }
  end() {}
}

async function transcribe({ audio, model: modelId, language }, report) {
  const { processor, tokenizer, model, device: dev } = await load(modelId, report);
  report({ type: 'status', text: `transcribing on ${dev === 'webgpu' ? 'the GPU' : 'the CPU'}` });
  const duration = audio.length / 16000;
  // Full-length features: generate() steps through them 30 s at a time.
  const hop = 160;
  const length = Math.max(480000, Math.ceil(audio.length / hop) * hop);
  const { input_features } = await processor.feature_extractor(audio, { max_length: length });

  let tokens = 0;
  const expected = Math.max(10, duration * 3.4); // rough tokens per second of speech
  const streamer = new TokenCounter((n) => {
    tokens += n;
    report({ type: 'progress', value: Math.min(0.99, tokens / expected) });
  });

  const out = await model.generate({
    inputs: input_features,
    language: modelId.includes('.en') ? undefined : language,
    task: modelId.includes('.en') ? undefined : 'transcribe',
    return_timestamps: true,
    return_token_timestamps: true,
    streamer,
  });

  const ids = out.sequences[0].tolist().map(Number);
  const times = out.token_timestamps[0].tolist();
  const cfg = model.generation_config;
  const eot = Array.isArray(cfg.eos_token_id) ? cfg.eos_token_id[0] : cfg.eos_token_id;
  const noTimestamps = cfg.no_timestamps_token_id;

  // Text tokens with their time; timestamp tokens mark segment boundaries.
  const raw = [];
  let segStart = true;
  for (let i = 0; i < ids.length; i++) {
    const id = ids[i];
    if (id > noTimestamps) {
      // A timestamp token: closes the current segment and opens the next.
      if (raw.length) raw[raw.length - 1].seg_last = true;
      segStart = true;
      continue;
    }
    if (id >= eot) continue; // other special tokens
    const text = tokenizer.decode([id], { skip_special_tokens: false });
    raw.push({ text, t: Math.min(times[i], duration), p: 0.9, seg_first: segStart, seg_last: false });
    segStart = false;
  }
  if (raw.length) raw[raw.length - 1].seg_last = true;
  return { tokens: raw };
}

async function hear({ audio, model: modelId, language }, report) {
  const { processor, tokenizer, model } = await load(modelId, report);
  const { input_features } = await processor.feature_extractor(audio);
  const out = await model.generate({
    inputs: input_features,
    language: modelId.includes('.en') ? undefined : language,
    task: modelId.includes('.en') ? undefined : 'transcribe',
    max_new_tokens: 12,
  });
  const text = tokenizer.decode(out[0] ?? out.sequences[0], { skip_special_tokens: true });
  return { text };
}

self.onmessage = async ({ data }) => {
  const { id, type } = data;
  const report = (msg) => self.postMessage({ id, ...msg });
  try {
    let result;
    if (type === 'transcribe') result = await transcribe(data, report);
    else if (type === 'hear') result = await hear(data, report);
    else if (type === 'load') result = await load(data.model, report).then((m) => ({ device: m.device }));
    else throw new Error(`unknown job ${type}`);
    self.postMessage({ id, type: 'done', result });
  } catch (e) {
    self.postMessage({ id, type: 'error', error: String(e?.message ?? e) });
  }
};
