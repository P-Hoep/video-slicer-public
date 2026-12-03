// Video Slicer UI. Talks to the Tauri backend (app/src/main.rs) through
// `invoke`; long jobs stream their output back as `job-log` / `job-done` events.

const { invoke, convertFileSrc } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const $ = (sel, root = document) => root.querySelector(sel);
const $$ = (sel, root = document) => [...root.querySelectorAll(sel)];
const el = (tag, props = {}, ...children) => {
  const node = Object.assign(document.createElement(tag), props);
  for (const c of children) if (c != null) node.append(c);
  return node;
};

const state = {
  project: null,
  narrations: [],
  inputs: [],
  runs: [],
  vocab: null,
  editing: null, // { path, savedName, savedText }
  selectedRun: null,
  job: null, // { kind, title }
  lastRunDir: null,
};

// ------------------------------------------------------------ text helpers
// These mirror src/text.rs so word checks in the UI match the engine.

function normalize(s) {
  const cleaned = [...s.replace(/[‘’]/g, "'")]
    .filter((c) => /[\p{L}\p{N}']/u.test(c))
    .join("")
    .toLowerCase();
  return cleaned.replace(/^'+|'+$/g, "");
}

function narrationWords(text) {
  return text.split(/[\s\-–—/]+/).map(normalize).filter(Boolean);
}

const fmtTime = (s) => {
  if (s == null) return "–";
  const m = Math.floor(s / 60);
  const sec = Math.round(s % 60);
  return m ? `${m}:${String(sec).padStart(2, "0")}` : `${sec}s`;
};
const fmtSize = (b) => (b > 1e9 ? `${(b / 1e9).toFixed(1)} GB` : `${(b / 1e6).toFixed(0)} MB`);
const fmtDate = (secs) => new Date(secs * 1000).toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" });

// ------------------------------------------------------------ settings

const OPTION_IDS = ["opt-pause", "opt-variety", "opt-seed", "opt-sounds", "opt-check", "opt-max-checks", "opt-captions", "opt-black", "opt-fade", "opt-fps"];

function loadOptions() {
  let saved = {};
  try {
    saved = JSON.parse(localStorage.getItem("options") || "{}");
  } catch {}
  for (const id of OPTION_IDS) {
    const input = $("#" + id);
    if (!(id in saved)) continue;
    if (input.type === "checkbox") input.checked = saved[id];
    else input.value = saved[id];
  }
  syncOutputs();
}

function saveOptions() {
  const out = {};
  for (const id of OPTION_IDS) {
    const input = $("#" + id);
    out[id] = input.type === "checkbox" ? input.checked : input.value;
  }
  try {
    localStorage.setItem("options", JSON.stringify(out));
  } catch {}
}

function syncOutputs() {
  $("#opt-pause-out").textContent = Number($("#opt-pause").value) === 0 ? "off" : `×${Number($("#opt-pause").value).toFixed(1)}`;
  $("#opt-variety-out").textContent = Number($("#opt-variety").value).toFixed(2);
}

function checkModel() {
  return $("#opt-check").value;
}

function planArgs() {
  const args = [
    "--pause-scale", $("#opt-pause").value,
    "--variety", $("#opt-variety").value,
    "--seed", String(Math.max(0, parseInt($("#opt-seed").value || "0", 10))),
    "--max-checks", $("#opt-max-checks").value || "40",
  ];
  if (!$("#opt-sounds").checked) args.push("--no-sounds");
  if (checkModel() === "off") args.push("--no-check");
  else args.push("--check-model", checkModel());
  return args;
}

function renderArgs() {
  const args = ["--black-secs", $("#opt-black").value || "0", "--edge-fade-ms", $("#opt-fade").value || "0", "--fps", $("#opt-fps").value];
  if (!$("#opt-captions").checked) args.push("--no-captions");
  return args;
}

// ------------------------------------------------------------ UI primitives

function toast(message, kind = "") {
  const t = el("div", { className: `toast ${kind}`, textContent: message });
  $("#toasts").append(t);
  setTimeout(() => t.remove(), kind === "bad" ? 8000 : 4000);
}

function modal(build) {
  const wrap = $("#modal");
  const box = $(".modal-box", wrap);
  box.className = "modal-box";
  box.replaceChildren();
  return new Promise((resolve) => {
    const close = (value) => {
      wrap.classList.add("hidden");
      document.removeEventListener("keydown", onKey);
      box.querySelectorAll("video").forEach((v) => v.pause());
      resolve(value);
    };
    const onKey = (e) => {
      if (e.key === "Escape") close(null);
    };
    document.addEventListener("keydown", onKey);
    wrap.onclick = (e) => {
      if (e.target === wrap) close(null);
    };
    build(box, close);
    wrap.classList.remove("hidden");
    box.querySelector("input, .btn.primary, .btn.danger")?.focus();
  });
}

function confirmDialog(title, message, action = "Delete") {
  return modal((box, close) => {
    box.append(
      el("h3", { textContent: title }),
      el("p", { textContent: message }),
      el("div", { className: "row" },
        el("button", { className: "btn ghost", textContent: "Cancel", onclick: () => close(false) }),
        el("button", { className: "btn danger", textContent: action, onclick: () => close(true) })),
    );
  });
}

function promptDialog(title, value, action = "Save") {
  return modal((box, close) => {
    const input = el("input", { type: "text", value });
    input.onkeydown = (e) => {
      if (e.key === "Enter") close(input.value);
    };
    box.append(
      el("h3", { textContent: title }),
      input,
      el("div", { className: "row" },
        el("button", { className: "btn ghost", textContent: "Cancel", onclick: () => close(null) }),
        el("button", { className: "btn primary", textContent: action, onclick: () => close(input.value) })),
    );
    setTimeout(() => input.select(), 0);
  });
}

function playerDialog(title, path) {
  return modal((box, close) => {
    box.classList.add("wide");
    box.append(
      el("h3", { textContent: title }),
      el("video", { src: convertFileSrc(path), controls: true, autoplay: true }),
      el("div", { className: "row" }, el("button", { className: "btn", textContent: "Close", onclick: () => close() })),
    );
  });
}

async function call(cmd, args) {
  try {
    return await invoke(cmd, args);
  } catch (e) {
    toast(String(e), "bad");
    throw e;
  }
}

// ------------------------------------------------------------ navigation

function show(view) {
  for (const b of $$(".nav-item")) b.classList.toggle("active", b.dataset.view === view);
  for (const v of $$(".view")) v.classList.toggle("active", v.id === `view-${view}`);
  if (view === "inputs") refreshInputs();
  if (view === "outputs") refreshRuns();
  if (view === "settings") refreshProject();
}

for (const b of $$(".nav-item")) b.onclick = () => show(b.dataset.view);

// ------------------------------------------------------------ project / settings

async function refreshProject() {
  state.project = await call("project");
  const p = state.project;
  $("#project-root").textContent = p.root;
  $("#cli-status").textContent = !p.ffmpeg_found
    ? "ffmpeg wasn't found. Install it (brew install ffmpeg) and restart the app."
    : p.bundled
    ? "The engine is bundled with the app."
    : !p.cli_built
    ? "The engine isn't built yet. Build it once before generating."
    : p.cli_outdated
      ? "The engine's source changed since it was built. Rebuild to pick up the changes."
      : "The engine is built and up to date.";
  $("#cli-build").textContent = p.cli_built ? "Rebuild engine" : "Build engine";
  $("#cli-build").classList.toggle("hidden", p.bundled);
  $("#nav-settings-dot").classList.toggle("hidden", p.ffmpeg_found && p.cli_built && !p.cli_outdated);
  const cal = p.calibration;
  $("#cal-status").textContent = cal
    ? `Timestamps are shifted by ${Math.round(cal.offset * 1000)} ms (${Math.round(cal.pass_rate * 100)}% of test words heard cleanly).`
    : "Not calibrated yet; timestamps are used as they are.";
  if (p.job && !state.job) setJob(p.job, "Running", { reattach: true });
}

$("#cli-build").onclick = () => runJob("compile", [], "Building engine");
$("#cal-run").onclick = () => {
  const model = checkModel() === "off" ? "small.en" : checkModel();
  runJob("calibrate", ["calibrate", "--check-model", model], "Calibrating timing");
};
for (const b of $$("[data-folder]")) b.onclick = () => call("reveal", { path: `${state.project.root}/${b.dataset.folder}` });

// ------------------------------------------------------------ vocabulary / availability

async function loadVocab(force = false) {
  if (state.vocab && !force) return state.vocab;
  if (!state.project?.cli_built) return null;
  try {
    state.vocab = await invoke("vocab");
  } catch {
    state.vocab = null;
  }
  return state.vocab;
}

function renderAvailability(container, text) {
  container.replaceChildren();
  const words = narrationWords(text);
  if (!words.length) {
    container.append(el("p", { className: "hint", textContent: "No words yet." }));
    return;
  }
  if (!state.vocab) {
    container.append(el("p", { className: "hint", textContent: "Transcribe your input videos to see which words are available." }));
    return;
  }
  const unique = [...new Set(words)];
  const count = (w) => state.vocab[w] || 0;
  const missing = unique.filter((w) => count(w) === 0);
  const rare = unique.filter((w) => count(w) > 0 && count(w) <= 3);
  const okWords = unique.filter((w) => count(w) > 3);

  container.append(
    el("div", { className: "summary" },
      el("span", { className: "stat", textContent: `${words.length} words` }),
      el("span", { className: `stat ${missing.length ? "quality-bad" : "quality-ok"}`, textContent: `${missing.length} not in your videos` }),
      el("span", { className: `stat ${rare.length ? "quality-warn" : ""}`, textContent: `${rare.length} rare` })),
  );
  const chips = el("div", { className: "chips" });
  for (const w of [...missing, ...rare, ...okWords.sort((a, b) => count(a) - count(b))]) {
    const c = count(w);
    chips.append(el("span", { className: `chip ${c === 0 ? "missing" : c <= 3 ? "rare" : "ok"}`, title: `${c} takes in your videos` }, w, el("b", { textContent: String(c) })));
  }
  container.append(chips, el("div", { className: "legend" },
    el("span", { className: "m", textContent: "red: built from pieces of other words (may sound garbled)" }),
    el("span", { className: "r", textContent: "amber: few takes" })));
}

// ------------------------------------------------------------ narrations

async function refreshNarrations(selectPath) {
  state.narrations = await call("list_narrations");
  const list = $("#nar-list");
  list.replaceChildren();
  for (const n of state.narrations) {
    const li = el("li", {}, el("div", { className: "title", textContent: n.name }), el("div", { className: "meta", textContent: n.preview || "(empty)" }));
    li.classList.toggle("active", state.editing?.path === n.path);
    li.onclick = () => openNarration(n.path);
    list.append(li);
  }
  // Generate tab selector
  const sel = $("#gen-narration");
  const keep = selectPath || sel.value;
  sel.replaceChildren(...state.narrations.map((n) => el("option", { value: n.path, textContent: n.name })));
  if (state.narrations.some((n) => n.path === keep)) sel.value = keep;
  updateGeneratePreview();
  if (!state.editing && state.narrations.length) openNarration(state.narrations[0].path, true);
  if (!state.narrations.length) newNarration(true);
}

function isDirty() {
  return state.editing && ($("#nar-text").value !== state.editing.savedText || $("#nar-name").value !== state.editing.savedName);
}

async function openNarration(path, quiet = false) {
  if (!quiet && isDirty() && !(await confirmDialog("Discard changes?", "This narration has unsaved changes.", "Discard"))) return;
  const text = await call("read_text", { path });
  const name = state.narrations.find((n) => n.path === path)?.name || "";
  state.editing = { path, savedName: name, savedText: text };
  $("#nar-name").value = name;
  $("#nar-text").value = text;
  for (const li of $$("#nar-list li")) li.classList.toggle("active", li.querySelector(".title").textContent === name);
  onNarrationEdited();
}

function newNarration(quiet = false) {
  if (!quiet && isDirty()) {
    confirmDialog("Discard changes?", "This narration has unsaved changes.", "Discard").then((ok) => ok && newNarration(true));
    return;
  }
  state.editing = { path: null, savedName: "", savedText: "" };
  $("#nar-name").value = "";
  $("#nar-text").value = "";
  for (const li of $$("#nar-list li")) li.classList.remove("active");
  onNarrationEdited();
  $("#nar-name").focus();
}

let availabilityTimer;
function onNarrationEdited() {
  $("#nar-unsaved").classList.toggle("hidden", !isDirty());
  clearTimeout(availabilityTimer);
  availabilityTimer = setTimeout(() => renderAvailability($("#nar-availability"), $("#nar-text").value), 200);
}

async function saveNarration() {
  if (!state.editing) return null;
  const name = $("#nar-name").value.trim() || narrationWords($("#nar-text").value).slice(0, 5).join(" ");
  if (!name) {
    toast("Give the narration a name first.", "bad");
    return null;
  }
  const text = $("#nar-text").value;
  const path = await call("save_narration", { name, text, previous: state.editing.path });
  state.editing = { path, savedName: name, savedText: text };
  $("#nar-name").value = name;
  await refreshNarrations();
  onNarrationEdited();
  toast(`Saved "${name}"`, "ok");
  return path;
}

$("#nar-new").onclick = () => newNarration();
$("#nar-save").onclick = saveNarration;
$("#nar-text").oninput = onNarrationEdited;
$("#nar-name").oninput = onNarrationEdited;
$("#nar-delete").onclick = async () => {
  if (!state.editing?.path) return newNarration(true);
  if (!(await confirmDialog(`Delete "${state.editing.savedName}"?`, "It will be moved to the Trash."))) return;
  await call("trash", { path: state.editing.path });
  state.editing = null;
  await refreshNarrations();
};
$("#nar-generate").onclick = async () => {
  const path = isDirty() || !state.editing?.path ? await saveNarration() : state.editing.path;
  if (!path) return;
  $("#gen-narration").value = path;
  updateGeneratePreview();
  show("generate");
};
document.addEventListener("keydown", (e) => {
  if ((e.metaKey || e.ctrlKey) && e.key === "s" && $("#view-narrations").classList.contains("active")) {
    e.preventDefault();
    saveNarration();
  }
});

// ------------------------------------------------------------ generate

async function updateGeneratePreview() {
  const path = $("#gen-narration").value;
  if (!path) {
    $("#gen-preview").textContent = "Create a narration first.";
    $("#gen-availability").replaceChildren();
    return;
  }
  const text = await call("read_text", { path });
  $("#gen-preview").textContent = text;
  renderAvailability($("#gen-availability"), text);
}

$("#gen-narration").onchange = updateGeneratePreview;
$("#gen-edit").onclick = () => {
  const path = $("#gen-narration").value;
  show("narrations");
  if (path) openNarration(path);
};
$("#opt-seed-shuffle").onclick = () => {
  $("#opt-seed").value = Math.floor(Math.random() * 100000);
  saveOptions();
};
for (const id of OPTION_IDS) $("#" + id).addEventListener("input", () => {
  syncOutputs();
  saveOptions();
});

$("#gen-run").onclick = async () => {
  const path = $("#gen-narration").value;
  if (!path) return toast("Pick a narration first.", "bad");
  if (state.editing?.path === path && isDirty()) await saveNarration();
  const name = state.narrations.find((n) => n.path === path)?.name || "narration";
  runJob("build", ["build", "--narration", path, ...planArgs(), ...renderArgs()], `Generating "${name}"`);
};

// ------------------------------------------------------------ inputs

let thumbObserver;
async function refreshInputs() {
  state.inputs = await call("list_inputs");
  const done = state.inputs.filter((v) => v.transcribed);
  const fresh = state.inputs.length - done.length;
  const words = done.reduce((a, v) => a + (v.words || 0), 0);
  const secs = done.reduce((a, v) => a + (v.duration || 0), 0);
  $("#inputs-summary").textContent = `${state.inputs.length} videos · ${done.length} transcribed (${words.toLocaleString()} words, ${fmtTime(secs)})${fresh ? ` · ${fresh} new` : ""}`;
  $("#nav-inputs").textContent = state.inputs.length || "";
  $("#inputs-index").textContent = fresh ? `Transcribe ${fresh} new` : "Transcribe new";
  renderInputs();
}

function renderInputs() {
  const q = $("#inputs-filter").value.trim().toLowerCase();
  const grid = $("#inputs-grid");
  thumbObserver?.disconnect();
  // Load video thumbnails only when they scroll into view.
  thumbObserver = new IntersectionObserver((entries) => {
    for (const e of entries) {
      if (e.isIntersecting && !e.target.src) {
        e.target.src = convertFileSrc(e.target.dataset.path) + "#t=1";
        thumbObserver.unobserve(e.target);
      }
    }
  }, { root: $("#view-inputs"), rootMargin: "200px" });
  grid.replaceChildren();
  for (const v of state.inputs.filter((v) => !q || v.name.toLowerCase().includes(q))) {
    const thumb = el("video", { className: "thumb", muted: true, preload: "metadata", playsInline: true });
    thumb.dataset.path = v.path;
    thumb.onclick = () => playerDialog(v.name, v.path);
    thumbObserver.observe(thumb);
    const remove = el("button", { className: "remove", textContent: "Remove", title: "Move to Trash" });
    remove.onclick = async () => {
      if (!(await confirmDialog(`Remove "${v.name}"?`, "The video will be moved to the Trash. Its transcript stays cached."))) return;
      await call("trash", { path: v.path });
      refreshInputs();
    };
    grid.append(el("div", { className: "card" },
      thumb,
      el("span", { className: `badge ${v.transcribed ? "" : "new"}`, textContent: v.transcribed ? `${v.words} words` : "New" }),
      remove,
      el("div", { className: "info" },
        el("div", { className: "name", textContent: v.name, title: v.name }),
        el("div", { className: "meta", textContent: `${fmtTime(v.duration)} · ${fmtSize(v.size)}` }))));
  }
}

$("#inputs-filter").oninput = renderInputs;
$("#inputs-reveal").onclick = () => call("reveal", { path: `${state.project.root}/input` });
$("#inputs-import").onclick = async () => {
  const n = await call("import_videos");
  if (n) {
    toast(`Added ${n} video${n === 1 ? "" : "s"}. Transcribe them to use their words.`, "ok");
    refreshInputs();
  }
};
$("#inputs-index").onclick = () => runJob("index", ["index"], "Transcribing videos");

// Drag and drop from Finder anywhere in the window.
listen("tauri://drag-enter", () => $("#drop-overlay").classList.remove("hidden"));
listen("tauri://drag-leave", () => $("#drop-overlay").classList.add("hidden"));
listen("tauri://drag-drop", async (e) => {
  $("#drop-overlay").classList.add("hidden");
  const n = await call("import_paths", { paths: e.payload.paths || [] });
  toast(n ? `Added ${n} video${n === 1 ? "" : "s"} to the input folder.` : "No video files in that drop.", n ? "ok" : "bad");
  if (n) {
    show("inputs");
    refreshInputs();
  }
});

// ------------------------------------------------------------ outputs

async function refreshRuns(selectPath) {
  state.runs = await call("list_runs");
  $("#nav-outputs").textContent = state.runs.length || "";
  const list = $("#runs-list");
  list.replaceChildren();
  if (selectPath) state.selectedRun = selectPath;
  if (!state.runs.some((r) => r.path === state.selectedRun)) state.selectedRun = state.runs[0]?.path || null;
  for (const r of state.runs) {
    const s = r.stats;
    const quality = s && s.exact + s.contains + s.wrong ? `${s.exact}/${s.words} clean` : s ? `${s.words} words` : "no plan";
    const li = el("li", {},
      el("div", { className: "title", textContent: r.name }),
      el("div", { className: "meta", textContent: `${s ? fmtTime(s.seconds) : "–"} · ${quality} · ${r.narration.split("\n")[0]}` }));
    li.classList.toggle("active", r.path === state.selectedRun);
    li.onclick = () => {
      state.selectedRun = r.path;
      refreshRuns();
    };
    list.append(li);
  }
  renderRunDetail();
}

function statBox(v, k, cls = "") {
  return el("div", { className: "stat-box" }, el("div", { className: `v ${cls}`, textContent: v }), el("div", { className: "k", textContent: k }));
}

function renderRunDetail() {
  const box = $("#run-detail");
  const r = state.runs.find((r) => r.path === state.selectedRun);
  if (!r) {
    box.replaceChildren(el("div", { className: "empty", textContent: "Generate a video to see it here." }));
    return;
  }
  const s = r.stats;
  const video = r.video
    ? el("video", { src: convertFileSrc(r.video) + `?v=${r.created}`, controls: true, preload: "metadata" })
    : el("div", { className: "empty", textContent: "This run has a plan but no video yet. Render it." });

  const info = el("div");
  const rename = el("button", { className: "btn ghost", textContent: "Rename" });
  rename.onclick = async () => {
    const name = await promptDialog("Rename run", r.name);
    if (!name || name === r.name) return;
    const path = await call("rename_run", { path: r.path, name });
    refreshRuns(path);
  };
  info.append(el("div", { className: "run-title" }, el("h3", { textContent: r.name }), rename));
  info.append(el("div", { className: "hint", textContent: `${fmtDate(r.created)}${r.video_size ? ` · ${fmtSize(r.video_size)}` : ""}` }));

  if (s) {
    const checked = s.exact + s.contains + s.wrong;
    const cls = s.wrong ? "quality-bad" : s.contains ? "quality-warn" : "quality-ok";
    info.append(el("div", { className: "stats" },
      statBox(fmtTime(s.seconds + 0), "length (content)"),
      statBox(String(s.words), "words cut"),
      statBox(checked ? `${s.exact}/${checked}` : "–", "heard exactly", checked ? cls : ""),
      statBox(String(s.sounds), "pieced together", s.sounds ? "quality-warn" : ""),
      statBox(String(s.pauses), "pauses"),
      statBox(String(s.sources), "videos used")));
    if (s.weak.length || (s.missing || []).length) {
      const ul = el("ul", { className: "weak" });
      for (const w of s.weak) ul.append(el("li", {}, el("strong", { textContent: w.word }), el("span", { className: "heard", textContent: ` heard as "${w.heard}"` })));
      for (const m of s.missing || []) ul.append(el("li", {}, el("strong", { textContent: m }), el("span", { className: "heard", textContent: " skipped: not in any video" })));
      info.append(el("h2", { textContent: "Cuts to listen for" }), ul);
    }
  }

  const actions = el("div", { className: "actions" });
  const btn = (text, onclick, cls = "") => actions.append(el("button", { className: `btn ${cls}`, textContent: text, onclick }));
  btn("Show in Finder", () => call("reveal", { path: r.video || r.path }), "ghost");
  if (r.plan) {
    btn("Re-render", () => runJob("render", ["render", "--plan", r.plan, ...renderArgs()], `Re-rendering ${r.name}`));
    btn("Check every cut", () => runJob("verify", ["verify", "--plan", r.plan, "--check-model", checkModel() === "off" ? "small.en" : checkModel()], `Checking ${r.name}`));
  }
  if (r.narration) {
    btn("Copy narration to editor", () => {
      show("narrations");
      newNarration(true);
      $("#nar-name").value = `${r.name} copy`;
      $("#nar-text").value = r.narration;
      onNarrationEdited();
    }, "ghost");
  }
  btn("Delete", async () => {
    if (!(await confirmDialog(`Delete "${r.name}"?`, "The run folder (video, plan and narration) will be moved to the Trash."))) return;
    await call("trash", { path: r.path });
    refreshRuns();
  }, "danger ghost");
  info.append(actions);
  if (r.narration) info.append(el("h2", { textContent: "Narration" }), el("pre", { className: "narration-preview", textContent: r.narration }));

  box.replaceChildren(el("div", { className: "run-layout" }, video, info));
}

$("#outputs-reveal").onclick = () => call("reveal", { path: `${state.project.root}/output` });

// ------------------------------------------------------------ jobs

const jobLog = [];

function setJob(kind, title, { reattach = false } = {}) {
  state.job = { kind, title };
  state.lastRunDir = null;
  if (!reattach) jobLog.length = 0;
  $("#job-log").replaceChildren();
  $("#jobbar").classList.remove("hidden");
  $("#job-title").textContent = title;
  $("#job-phase").textContent = "Starting…";
  const bar = $("#job-bar");
  bar.className = "bar indeterminate";
  bar.style.width = "0";
  $("#job-cancel").classList.remove("hidden");
  $("#job-dismiss").classList.add("hidden");
  for (const b of [$("#gen-run"), $("#inputs-index"), $("#cli-build"), $("#cal-run")]) b.disabled = true;
}

async function runJob(kind, args, title) {
  if (state.job) return toast("Another job is still running.", "bad");
  if (kind !== "compile" && !state.project?.cli_built) {
    toast("Build the engine first (Settings).", "bad");
    return show("settings");
  }
  setJob(kind, title);
  try {
    await invoke("start_job", { kind, args });
  } catch (e) {
    finishJob({ kind, success: false, cancelled: false }, String(e));
  }
}

function progress(fraction, phase) {
  const bar = $("#job-bar");
  if (phase) $("#job-phase").textContent = phase;
  if (fraction == null) {
    bar.className = "bar indeterminate";
  } else {
    bar.className = "bar";
    bar.style.width = `${Math.max(0, Math.min(1, fraction)) * 100}%`;
  }
}

// Turns CLI output lines into progress. Transcription: "[k/N] transcribing x",
// "  NN%"; planning: "planning word k/N"; rendering: "rendering slices k/N".
const parse = { file: null };
function onLogLine(line) {
  jobLog.push(line);
  if (jobLog.length > 3000) jobLog.shift();
  const log = $("#job-log");
  const isErr = /^(Error|error|warning)|failed|crashed/.test(line.trim());
  log.append(el("div", { className: isErr ? "err" : "", textContent: line }));
  if (log.childElementCount > 3000) log.firstChild.remove();
  log.scrollTop = log.scrollHeight;

  let m;
  if ((m = line.match(/^\[(\d+)\/(\d+)\] (transcribing|cached)\s+(.*)/))) {
    parse.file = { k: +m[1], n: +m[2] };
    const name = m[4].split("/").pop();
    if (m[3] === "transcribing") progress((parse.file.k - 1) / parse.file.n, `Transcribing ${m[1]} of ${m[2]}: ${name}`);
    else progress(parse.file.k / parse.file.n, `Loading transcripts ${m[1]}/${m[2]}`);
  } else if ((m = line.match(/^\s+(\d+)%$/)) && parse.file) {
    progress((parse.file.k - 1 + +m[1] / 100) / parse.file.n);
  } else if ((m = line.match(/^planning word (\d+)\/(\d+)/))) {
    progress(+m[1] / +m[2], `Choosing and checking takes: word ${m[1]} of ${m[2]}`);
  } else if ((m = line.match(/^rendering slices (\d+)\/(\d+)/))) {
    progress(+m[1] / +m[2], `Rendering cuts ${m[1]} of ${m[2]}`);
  } else if (line.startsWith("concatenating")) {
    progress(null, "Joining cuts and encoding");
  } else if (line.startsWith("downloading Whisper model")) {
    progress(null, "Downloading a speech model (one time)");
  } else if ((m = line.match(/^calibrating on (\d+)/))) {
    parse.calib = 0;
    progress(0, `Calibrating on ${m[1]} words`);
  } else if (line.startsWith("offset ")) {
    parse.calib = (parse.calib || 0) + 1;
    progress(parse.calib / 11, `Calibrating: ${line.trim()}`);
  } else if ((m = line.match(/^run: (.*)/))) {
    state.lastRunDir = m[1].trim();
  } else if (line.startsWith("plan:")) {
    $("#job-phase").textContent = line;
  } else if ((m = line.match(/^\s*Compiling (\S+)/))) {
    progress(null, `Compiling ${m[1]}`);
  } else if (line.startsWith("Error:")) {
    $("#job-phase").textContent = line;
  }
}

async function finishJob(done, error) {
  const job = state.job;
  state.job = null;
  for (const b of [$("#gen-run"), $("#inputs-index"), $("#cli-build"), $("#cal-run")]) b.disabled = false;
  $("#job-cancel").classList.add("hidden");
  $("#job-dismiss").classList.remove("hidden");
  const bar = $("#job-bar");
  bar.className = `bar ${done.success ? "done" : "failed"}`;
  bar.style.width = "100%";
  if (done.success) {
    $("#job-phase").textContent = "Finished";
  } else if (done.cancelled) {
    $("#job-phase").textContent = "Cancelled";
  } else {
    const lastError = error || [...jobLog].reverse().find((l) => /^Error|failed/.test(l.trim())) || "Failed. Open the log for details.";
    $("#job-phase").textContent = lastError;
    toast(lastError, "bad");
  }

  await refreshProject();
  if (["index", "build", "calibrate"].includes(done.kind)) {
    state.vocab = null;
    await loadVocab(true);
    updateGeneratePreview();
    onNarrationEdited();
  }
  if (done.kind === "index" || done.kind === "build") refreshInputs();
  if (done.kind === "compile" && done.success) {
    toast("Engine built.", "ok");
    loadVocab(true).then(updateGeneratePreview);
  }
  if (["build", "render"].includes(done.kind)) {
    // A build announces its new run folder ("run: output/…"); a re-render stays on the selected run.
    const runPath = done.kind === "build" && state.lastRunDir
      ? `${state.project.root}/${state.lastRunDir.replace(/^\.\//, "")}`
      : state.selectedRun;
    await refreshRuns(runPath || undefined);
    if (done.success) {
      toast(done.kind === "render" ? "Video re-rendered." : "Your video is ready.", "ok");
      show("outputs");
    }
  }
}

listen("job-log", (e) => onLogLine(e.payload.line));
listen("job-done", (e) => finishJob(e.payload));

$("#job-cancel").onclick = () => call("cancel_job");
$("#job-dismiss").onclick = () => $("#jobbar").classList.add("hidden");
$("#job-log-toggle").onclick = () => $("#job-log").classList.toggle("hidden");

// ------------------------------------------------------------ start

(async function init() {
  loadOptions();
  await refreshProject();
  await refreshNarrations();
  refreshInputs();
  refreshRuns();
  if (!state.project.ffmpeg_found) toast("ffmpeg wasn't found. Install it with Homebrew: brew install ffmpeg", "bad");
  if (!state.project.cli_built) {
    toast("Build the engine once in Settings before generating.", "bad");
  } else if (await loadVocab()) {
    updateGeneratePreview();
    onNarrationEdited();
  }
})();
