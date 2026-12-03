// Decoding and encoding with WebCodecs (through mediabunny): audio for
// transcription and listening, and the final render.

import {
  ALL_FORMATS,
  AudioBufferSink,
  AudioBufferSource,
  BlobSource,
  BufferTarget,
  CanvasSink,
  CanvasSource,
  Input,
  Mp4OutputFormat,
  Output,
  QUALITY_HIGH,
  UrlSource,
  WebMOutputFormat,
  getFirstEncodableAudioCodec,
  getFirstEncodableVideoCodec,
} from 'mediabunny';

export const STT_RATE = 16000;

/** An Input for a video: a stored Blob or a URL (the bundled samples). */
export function openInput(src) {
  const source = typeof src === 'string' ? new UrlSource(src) : new BlobSource(src);
  return new Input({ source, formats: ALL_FORMATS });
}

/** Duration and display size of a video. */
export async function probe(src) {
  const input = openInput(src);
  const video = await input.getPrimaryVideoTrack();
  const duration = await input.computeDuration();
  return { duration, width: video?.displayWidth ?? 0, height: video?.displayHeight ?? 0, hasAudio: !!(await input.getPrimaryAudioTrack()) };
}

/**
 * Decode the audio track between `from` and `to` (seconds) and resample it to
 * `rate` Hz with `channels` channels. Returns an AudioBuffer of exactly
 * round((to - from) * rate) frames; silence fills gaps.
 */
export async function decodeAudio(input, from, to, rate, channels) {
  const track = await input.getPrimaryAudioTrack();
  const frames = Math.max(1, Math.round((to - from) * rate));
  if (!track) return new AudioBuffer({ length: frames, numberOfChannels: channels, sampleRate: rate });

  // Collect the decoded chunks into one buffer at the source rate, then resample
  // once (scheduling a node per chunk is very slow for long spans).
  const srcRate = track.sampleRate;
  const srcChannels = track.numberOfChannels;
  const start = Math.max(0, from - 0.1);
  const span = new AudioBuffer({ length: Math.ceil((to - start + 0.2) * srcRate), numberOfChannels: srcChannels, sampleRate: srcRate });
  const sink = new AudioBufferSink(track);
  for await (const { buffer, timestamp } of sink.buffers(start, to)) {
    let offset = Math.round((timestamp - start) * srcRate);
    let skip = 0;
    if (offset < 0) {
      skip = -offset;
      offset = 0;
    }
    const n = Math.min(buffer.length - skip, span.length - offset);
    if (n <= 0) continue;
    for (let c = 0; c < srcChannels; c++) {
      span.copyToChannel(buffer.getChannelData(Math.min(c, buffer.numberOfChannels - 1)).subarray(skip, skip + n), c, offset);
    }
  }
  const ctx = new OfflineAudioContext(channels, frames, rate);
  const node = ctx.createBufferSource();
  node.buffer = span;
  node.connect(ctx.destination);
  node.start(0, from - start);
  return ctx.startRendering();
}

/** The whole audio track as 16 kHz mono samples, the format Whisper expects. */
export async function decodeForSpeech(src) {
  // The browser's own decoder is much faster for whole files; it resamples to
  // the context's rate. Fall back to WebCodecs for formats it can't open.
  try {
    const bytes = typeof src === 'string' ? await (await fetch(src)).arrayBuffer() : await src.arrayBuffer();
    const buf = await new OfflineAudioContext(1, 1, STT_RATE).decodeAudioData(bytes);
    if (buf.numberOfChannels === 1) return buf.getChannelData(0);
    const out = new Float32Array(buf.length);
    for (let c = 0; c < buf.numberOfChannels; c++) {
      const ch = buf.getChannelData(c);
      for (let i = 0; i < out.length; i++) out[i] += ch[i] / buf.numberOfChannels;
    }
    return out;
  } catch {
    const input = openInput(src);
    const duration = await input.computeDuration();
    const buf = await decodeAudio(input, 0, duration, STT_RATE, 1);
    return buf.getChannelData(0);
  }
}

/** Pick the output container and codecs this browser can encode. */
export async function outputFormat(width, height) {
  const mp4Video = await getFirstEncodableVideoCodec(['avc', 'hevc', 'vp9', 'av1'], { width, height });
  const mp4Audio = await getFirstEncodableAudioCodec(['aac', 'opus']);
  if (mp4Video && mp4Audio) {
    return { format: new Mp4OutputFormat({ fastStart: 'in-memory' }), video: mp4Video, audio: mp4Audio, ext: 'mp4', mime: 'video/mp4' };
  }
  const webmVideo = await getFirstEncodableVideoCodec(['vp9', 'vp8', 'av1'], { width, height });
  const webmAudio = await getFirstEncodableAudioCodec(['opus', 'vorbis']);
  if (webmVideo && webmAudio) {
    return { format: new WebMOutputFormat(), video: webmVideo, audio: webmAudio, ext: 'webm', mime: 'video/webm' };
  }
  throw new Error('This browser cannot encode video. Try a recent Chrome, Edge or Safari.');
}

export { BufferTarget, CanvasSink, CanvasSource, AudioBufferSource, Output, QUALITY_HIGH };
