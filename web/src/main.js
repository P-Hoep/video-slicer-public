import * as engine from './engine.js';

const $ = (sel, root = document) => root.querySelector(sel);
const $$ = (sel, root = document) => [...root.querySelectorAll(sel)];
function el(tag, props = {}, ...children) {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(props)) {
    if (k === 'class') e.className = v;
    else if (k.startsWith('on')) e.addEventListener(k.slice(2), v);
    else if (v !== undefined && v !== null && v !== false) e.setAttribute(k, v === true ? '' : v);
  }
  for (const c of children.flat()) if (c != null) e.append(c);
  return e;
}
function toast(text, kind = '') {
  const t = el('div', { class: `toast ${kind}` }, text);
  $('#toasts').append(t);
  setTimeout(() => t.remove(), kind === 'bad' ? 8000 : 4000);
}
const fmtTime = (s) => `${Math.floor(s / 60)}:${String(Math.round(s % 60)).padStart(2, '0')}`;
const fmtSize = (b) => (b > 1e9 ? `${(b / 1e9).toFixed(1)} GB` : `${(b / 1e6).toFixed(1)} MB`);

// ------------------------------------------------------------------ tabs

function show(view) {
  for (const t of $$('.tab')) t.classList.toggle('active', t.dataset.view === view);
  for (const v of $$('.view')) v.classList.toggle('hidden', v.id !== `view-${view}`);
  if (view === 'generate') refreshCoverage();
  if (view === 'results') refreshRuns();
  if (view === 'settings') refreshSettings();
  history.replaceState(null, '', `#${view}`);
}
for (const t of $$('.tab')) t.onclick = () => show(t.dataset.view);
addEventListener('hashchange', () => {
  const view = location.hash.slice(1);
  if (['videos', 'generate', 'results', 'settings'].includes(view)) show(view);
});

// ------------------------------------------------------------------ videos

const transcribing = new Map(); // video id -> progress element
let busy = false;

async function refreshVideos() {
  const videos = await engine.listVideos();
  const grid = $('#videos');
  grid.replaceChildren();
  const removed = await engine.removedSampleCount();
  $('#restore-samples').hidden = removed === 0;
  $('#sample-notice').classList.toggle('hidden', !videos.some((v) => v.sample) && removed === 0);
  $('#video-count').textContent = videos.length || '';
  if (!videos.length) {
    grid.append(el('div', { class: 'empty' }, 'No videos yet. Add some talking videos, or restore the samples.'));
    return;
  }
  for (const v of videos) {
    const src = v.sample ? v.url : URL.createObjectURL(v.blob);
    const status = v.sample || v.transcribed
      ? el('span', { class: 'badge ok' }, 'transcribed')
      : el('span', { class: 'badge' }, 'not transcribed');
    const progress = el('div', { class: 'progress hidden' }, el('div'));
    if (transcribing.has(v.id)) {
      progress.classList.remove('hidden');
      transcribing.set(v.id, progress);
    }
    const card = el('div', { class: 'card' },
      el('video', { src: `${src}#t=${v.sample ? 20 : 2}`, preload: 'metadata', muted: true, playsinline: true,
        onclick: (e) => (e.target.paused ? e.target.play() : e.target.pause()) }),
      el('button', { class: 'x', title: v.sample ? 'Remove this sample' : 'Delete this video', onclick: () => remove(v) }, '✕'),
      el('div', { class: 'body' },
        el('div', { class: 'name', title: v.name }, v.title ?? v.name),
        el('div', { class: 'meta' },
          v.sample ? el('span', { class: 'badge sample' }, 'sample') : null,
          status,
          v.duration ? el('span', {}, fmtTime(v.duration)) : null,
          v.size ? el('span', {}, fmtSize(v.size)) : null,
          v.sample || v.transcribed || transcribing.has(v.id) ? null
            : el('button', { class: 'link', onclick: () => transcribeVideos([v]) }, 'transcribe')),
        v.credit ? el('div', { class: 'meta' }, v.credit) : null,
        progress));
    grid.append(card);
  }
}

async function remove(v) {
  const what = v.sample ? `Remove the sample "${v.title ?? v.name}"? You can restore it later.` : `Delete "${v.name}" from this browser?`;
  if (!confirm(what)) return;
  await engine.removeVideo(v);
  await refreshVideos();
  invalidateCoverage();
}

async function addFiles(files) {
  files = [...files].filter((f) => f.type.startsWith('video/') || /\.(mp4|mov|m4v|webm|mkv)$/i.test(f.name));
  if (!files.length) return;
  try {
    const added = await engine.addVideos(files);
    toast(`Added ${added.length} video${added.length === 1 ? '' : 's'}`, 'ok');
    await refreshVideos();
    transcribeVideos(added);
  } catch (e) {
    toast(String(e.message ?? e), 'bad');
  }
}

async function transcribeVideos(list) {
  for (const v of list) transcribing.set(v.id, null);
  await refreshVideos();
  for (const v of list) {
    const bar = () => transcribing.get(v.id)?.firstChild;
    try {
      await engine.transcribe(v, (e) => {
        if (e.type === 'progress' && bar()) bar().style.width = `${Math.round(e.value * 100)}%`;
        if (e.type === 'download' && bar()) bar().style.width = `${Math.round((e.loaded / e.total) * 100)}%`;
      });
      toast(`Transcribed ${v.name}`, 'ok');
    } catch (e) {
      toast(`Could not transcribe ${v.name}: ${e.message ?? e}`, 'bad');
    }
    transcribing.delete(v.id);
    await refreshVideos();
    invalidateCoverage();
  }
}

$('#file-input').onchange = (e) => {
  addFiles(e.target.files);
  e.target.value = '';
};
$('#transcribe-all').onclick = async () => {
  const todo = (await engine.listVideos()).filter((v) => !v.sample && !v.transcribed && !transcribing.has(v.id));
  if (!todo.length) return toast('Every video is already transcribed.');
  transcribeVideos(todo);
};
$('#restore-samples').onclick = async () => {
  await engine.restoreSamples();
  await refreshVideos();
  invalidateCoverage();
};
let dragDepth = 0;
addEventListener('dragenter', (e) => { if (e.dataTransfer?.types.includes('Files')) { dragDepth++; document.body.classList.add('dragging'); } });
addEventListener('dragleave', () => { if (--dragDepth <= 0) { dragDepth = 0; document.body.classList.remove('dragging'); } });
addEventListener('dragover', (e) => e.preventDefault());
addEventListener('drop', (e) => {
  e.preventDefault();
  dragDepth = 0;
  document.body.classList.remove('dragging');
  if (e.dataTransfer?.files.length) {
    show('videos');
    addFiles(e.dataTransfer.files);
  }
});

// ------------------------------------------------------------------ narration

const DEFAULT_NARRATION = `My fellow Americans, this week I want to share something important with you.
We have done great things together, and the American people deserve the truth.
Every family in this country deserves a great job and more time.
Thank you, and have a great week.`;

const narration = $('#narration');
narration.value = localStorage.getItem('narration') ?? DEFAULT_NARRATION;
let coverageTimer;
let coverageDirty = true;
function invalidateCoverage() {
  coverageDirty = true;
  if (!$('#view-generate').classList.contains('hidden')) refreshCoverage();
}
narration.oninput = () => {
  localStorage.setItem('narration', narration.value);
  clearTimeout(coverageTimer);
  coverageTimer = setTimeout(refreshCoverage, 250);
};
async function refreshCoverage() {
  coverageDirty = false;
  const { words, videos } = await engine.coverage(narration.value);
  const avail = $('#avail');
  avail.replaceChildren();
  if (!videos) {
    avail.append(el('span', { class: 'dim' }, 'No transcribed videos yet.'));
    return;
  }
  const cls = { word: 'ok', sounds: 'warn', missing: 'bad' };
  for (const [w, status] of words) avail.append(el('span', { class: `w ${cls[status]}` }, w), ' ');
  const found = words.filter(([, s]) => s !== 'missing').length;
  avail.append(el('div', { class: 'dim small' }, `${found} of ${words.length} words available from ${videos} video${videos === 1 ? '' : 's'}`));
}

// ------------------------------------------------------------------ generate

let abort = null;
let lastResult = null;

function setJob(title, value, detail = '') {
  $('#job').classList.remove('hidden');
  $('#job-title').textContent = title;
  $('#job-bar').style.width = `${Math.round(value * 100)}%`;
  $('#job-detail').textContent = detail;
}

function options() {
  return {
    max_run: Number($('#opt-max-run').value),
    variety: Number($('#opt-variety').value),
    pause_scale: Number($('#opt-pause').value),
    seed: Number($('#opt-seed').value) || 0,
    check: $('#opt-check').checked,
    sounds: $('#opt-sounds').checked,
  };
}

$('#generate').onclick = async () => {
  if (busy) return;
  const text = narration.value.trim();
  if (!text) return toast('Write a narration first.', 'bad');
  busy = true;
  abort = new AbortController();
  $('#generate').disabled = true;
  $('#result').classList.add('hidden');
  const started = performance.now();
  try {
    const words = engine.narrationWords(text).length;
    setJob('Planning cuts', 0.02, 'Matching each word to a moment in your videos…');
    const opts = options();
    const { plan, videos } = await engine.plan(text, opts, (e) => {
      if (e.type === 'check') setJob('Listening to takes', Math.min(0.45, 0.05 + (e.checks / (words * 1.6)) * 0.4), `Checked ${e.checks} takes — last heard “${e.heard}”`);
      if (e.type === 'download') setJob('Downloading the listening model (once)', 0.05, `${e.file}: ${Math.round((e.loaded / e.total) * 100)}%`);
    }, abort.signal);
    if (!plan.slices.length) throw new Error('None of the narration words were found in your videos.');
    setJob('Rendering', 0.5, `${plan.slices.length} cuts`);
    const out = await engine.render(plan, videos, { captions: $('#opt-captions').checked }, (e) => {
      if (e.type === 'render') setJob('Rendering', 0.5 + (e.done / e.of) * 0.48, `Cut ${e.done} of ${e.of}`);
      if (e.type === 'status') setJob('Rendering', 0.99, e.text);
    }, abort.signal);
    const run = { created: Date.now(), narration: text, plan, video: out.blob, ext: out.ext, duration: out.duration, missing: plan.missing };
    await engine.saveRun(run);
    showResult(run, (performance.now() - started) / 1000);
    $('#job').classList.add('hidden');
    refreshRunCount();
  } catch (e) {
    if (e.name === 'AbortError') toast('Cancelled.');
    else {
      console.error(e);
      toast(String(e.message ?? e), 'bad');
    }
    $('#job').classList.add('hidden');
  } finally {
    busy = false;
    abort = null;
    $('#generate').disabled = false;
  }
};
$('#job-cancel').onclick = () => abort?.abort();

function download(blob, name) {
  const a = el('a', { href: URL.createObjectURL(blob), download: name });
  document.body.append(a);
  a.click();
  a.remove();
  setTimeout(() => URL.revokeObjectURL(a.href), 10000);
}
const runName = (run) => `video-slicer-${new Date(run.created).toISOString().slice(0, 19).replace(/[:T]/g, '-')}`;

function showResult(run, secs) {
  lastResult = run;
  const url = URL.createObjectURL(run.video);
  $('#result').classList.remove('hidden');
  $('#result-video').src = url;
  const dl = $('#result-download');
  dl.href = url;
  dl.download = `${runName(run)}.${run.ext}`;
  const missing = run.missing?.length ? ` Skipped (not found): ${run.missing.join(', ')}.` : '';
  $('#result-info').textContent = `${run.plan.slices.length} cuts, ${fmtTime(run.duration)} long, made in ${Math.round(secs)} s.${missing}`;
  $('#result').scrollIntoView({ behavior: 'smooth' });
}
$('#result-plan').onclick = () => lastResult && download(new Blob([JSON.stringify(lastResult.plan, null, 2)], { type: 'application/json' }), `${runName(lastResult)}-plan.json`);

// ------------------------------------------------------------------ results

async function refreshRunCount() {
  $('#run-count').textContent = (await engine.listRuns()).length || '';
}
async function refreshRuns() {
  const runs = await engine.listRuns();
  const list = $('#runs');
  list.replaceChildren();
  $('#run-count').textContent = runs.length || '';
  if (!runs.length) list.append(el('div', { class: 'empty' }, 'Nothing yet. Write a narration and generate a video.'));
  for (const r of runs) {
    list.append(el('div', { class: 'run' },
      el('video', { src: URL.createObjectURL(r.video), controls: true, preload: 'metadata', playsinline: true }),
      el('div', {},
        el('div', { class: 'dim small' }, `${new Date(r.created).toLocaleString()} · ${r.plan.slices.length} cuts · ${fmtTime(r.duration)}`),
        el('div', { class: 'text' }, r.narration),
        el('div', { class: 'actions' },
          el('button', { class: 'btn small', onclick: () => download(r.video, `${runName(r)}.${r.ext}`) }, 'Download'),
          el('button', { class: 'btn small', onclick: () => download(new Blob([JSON.stringify(r.plan, null, 2)]), `${runName(r)}-plan.json`) }, 'Edit plan (JSON)'),
          el('button', { class: 'btn small', onclick: () => { narration.value = r.narration; localStorage.setItem('narration', r.narration); show('generate'); } }, 'Reuse narration'),
          el('button', { class: 'btn small', onclick: async () => { if (confirm('Delete this result?')) { await engine.deleteRun(r.id); refreshRuns(); } } }, 'Delete')))));
  }
}

// ------------------------------------------------------------------ settings

async function refreshSettings() {
  const s = await engine.settings();
  const fill = (sel, opts, value) => {
    sel.replaceChildren(...Object.entries(opts).map(([k, v]) => el('option', { value: k, selected: k === value }, v)));
  };
  fill($('#set-model'), engine.MODELS, s.model);
  fill($('#set-listen'), engine.LISTEN_MODELS, s.listenModel);
  $('#set-offset').value = s.offsetMs;
  $('#cal-status').textContent = s.calibration
    ? `Measured ${s.calibration.offset_ms} ms (${Math.round(s.calibration.pass_rate * 100)}% of test words heard cleanly).`
    : 'Not measured yet. The sample transcripts need no correction.';
  const gpu = await navigator.gpu?.requestAdapter().catch(() => null);
  $('#device').textContent = gpu ? 'WebGPU is available: Whisper runs on your graphics card.' : 'WebGPU is not available in this browser, so Whisper runs on the CPU (slower). Chrome or Edge recommended.';
  const est = await navigator.storage?.estimate?.();
  $('#storage').textContent = est ? `Using ${fmtSize(est.usage ?? 0)} of browser storage.` : '';
}
async function saveSetting(patch) {
  await engine.saveSettings({ ...(await engine.settings()), ...patch });
}
$('#set-model').onchange = (e) => saveSetting({ model: e.target.value }).then(() => toast('Used for videos you transcribe from now on.'));
$('#set-listen').onchange = (e) => saveSetting({ listenModel: e.target.value });
$('#set-offset').onchange = (e) => saveSetting({ offsetMs: Number(e.target.value) || 0 });
$('#preload').onclick = async (e) => {
  e.target.disabled = true;
  try {
    await engine.preload((ev) => { if (ev.type === 'download') e.target.textContent = `Downloading ${Math.round((ev.loaded / ev.total) * 100)}%`; });
    toast('Models ready.', 'ok');
  } catch (err) {
    toast(String(err.message ?? err), 'bad');
  }
  e.target.textContent = 'Download models now';
  e.target.disabled = false;
};
$('#calibrate').onclick = async (e) => {
  if (busy) return;
  busy = true;
  e.target.disabled = true;
  try {
    const r = await engine.calibrate(40, (ev) => { if (ev.type === 'check') e.target.textContent = `Listening… ${ev.checks}/${ev.of}`; });
    const offset_ms = Math.round(r.offset * 1000);
    await saveSetting({ offsetMs: offset_ms, calibration: { offset_ms, pass_rate: r.pass_rate } });
    toast(`Timing shift set to ${offset_ms} ms.`, 'ok');
    refreshSettings();
  } catch (err) {
    toast(String(err.message ?? err), 'bad');
  }
  busy = false;
  e.target.textContent = 'Measure automatically';
  e.target.disabled = false;
};
$('#clear-heard').onclick = async () => {
  await engine.clearCaches();
  toast('Listening cache cleared.');
};

// ------------------------------------------------------------------ start

(async function start() {
  if (!('VideoEncoder' in window)) toast('This browser lacks WebCodecs, which rendering needs. Use a recent Chrome, Edge or Safari.', 'bad');
  await engine.ready;
  await refreshVideos();
  refreshRunCount();
  const view = location.hash.slice(1);
  show(['videos', 'generate', 'results', 'settings'].includes(view) ? view : 'videos');
})();
