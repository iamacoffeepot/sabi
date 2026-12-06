// Main UI controller for the wasm-rustc pure-browser playground.

import { PRESETS } from './examples.js';

const $ = (id) => document.getElementById(id);

const presetSelect = $('preset-select');
const optSelect = $('opt-select');
const runBtn = $('run-btn');
const runBtnLabel = $('run-btn-label');
const downloadBtn = $('download-btn');
const newFileBtn = $('new-file-btn');
const fileListEl = $('file-list');
const activeFileTab = $('active-file-tab');
const stagePill = $('stage-pill');
const lineNumbersEl = $('line-numbers');
const codeHighlightEl = $('code-highlight');
const codeInputEl = $('code-input');
const canvasSection = $('canvas-section');
const previewCanvas = $('preview-canvas');
const fpsChip = $('fps-chip');
const frameChip = $('frame-chip');
const playPauseBtn = $('play-pause-btn');
const resetFrameBtn = $('reset-frame-btn');
const scrubberRow = $('scrubber-row');
const frameScrubber = $('frame-scrubber');
const timeNowEl = $('time-now');
const timeTotalEl = $('time-total');
const clearConsoleBtn = $('clear-console-btn');
const consoleOutput = $('console-output');
const bootOverlay = $('boot-overlay');
const bootStatus = $('boot-status');
const bootBars = $('boot-bars');
const bootError = $('boot-error');
const rustcBadge = $('rustc-badge');
const cacheBadge = $('cache-badge');

const wfAnalyse = $('wf-analyse');
const wfEmit = $('wf-emit');
const wfLink = $('wf-link');
const wfTotal = $('wf-total');
const wfSize = $('wf-size');

const decoder = new TextDecoder();

// Project state
let files = {};
let rootFile = 'src/lib.rs';
let crateName = 'bad_apple';
let activeFile = 'src/lib.rs';
let compilerReady = false;
let compiling = false;
let lastCompiledBytes = null;

// Live canvas animation state
let animFrameId = null;
let animPlaying = true;
let animFrameCount = 0;
let activeGuest = null;
let fpsSamples = [];
let lastTickMs = 0;
let badAppleBytesPromise = null;

async function getBadAppleBytes() {
  if (!badAppleBytesPromise) {
    badAppleBytesPromise = (async () => {
      const res = await fetch('assets/bad_apple.rle.gz');
      if (!res.ok) throw new Error(`Failed to fetch assets/bad_apple.rle.gz: HTTP ${res.status}`);
      const ds = new DecompressionStream('gzip');
      const stream = res.body.pipeThrough(ds);
      return new Uint8Array(await new Response(stream).arrayBuffer());
    })();
  }
  return badAppleBytesPromise;
}

function formatClock(seconds) {
  const s = Math.max(0, Math.floor(seconds));
  const mins = Math.floor(s / 60);
  const secs = s % 60;
  return `${mins}:${secs.toString().padStart(2, '0')}`;
}

// Boot progress bars
const barElements = new Map();

function formatBytes(bytes) {
  if (bytes >= 1e6) return `${(bytes / 1e6).toFixed(2)} MB`;
  if (bytes >= 1e3) return `${(bytes / 1e3).toFixed(1)} KB`;
  return `${bytes} B`;
}

function updateProgressBar(label, loaded, total, cached) {
  let entry = barElements.get(label);
  if (!entry) {
    const row = document.createElement('div');
    row.className = 'bar-row';
    const meta = document.createElement('div');
    meta.className = 'bar-meta';
    const nameSpan = document.createElement('span');
    nameSpan.textContent = label;
    const sizeSpan = document.createElement('span');
    meta.append(nameSpan, sizeSpan);
    const track = document.createElement('div');
    track.className = 'bar-track';
    const fill = document.createElement('div');
    fill.className = 'bar-fill';
    track.appendChild(fill);
    row.append(meta, track);
    bootBars.appendChild(row);
    entry = { sizeSpan, fill };
    barElements.set(label, entry);
  }
  const pct = total > 0 ? Math.min(100, Math.round((loaded / total) * 100)) : 100;
  entry.fill.style.width = `${pct}%`;
  entry.sizeSpan.textContent = cached
    ? `${formatBytes(loaded)} (cached)`
    : `${formatBytes(loaded)} / ${formatBytes(total)}`;
}

// Rust syntax highlighter
const RUST_KEYWORDS = new Set([
  'as', 'async', 'await', 'break', 'const', 'continue', 'crate', 'dyn', 'else', 'enum',
  'extern', 'false', 'fn', 'for', 'if', 'impl', 'in', 'let', 'loop', 'match', 'mod',
  'move', 'mut', 'pub', 'ref', 'return', 'self', 'Self', 'static', 'struct', 'super',
  'trait', 'true', 'type', 'unsafe', 'use', 'where', 'while',
]);

const RUST_TYPES = new Set([
  'bool', 'char', 'str', 'i8', 'i16', 'i32', 'i64', 'i128', 'isize',
  'u8', 'u16', 'u32', 'u64', 'u128', 'usize', 'f32', 'f64',
  'String', 'Vec', 'Option', 'Result', 'Box', 'BTreeMap', 'BTreeSet', 'HashMap', 'HashSet',
]);

function escapeHtml(str) {
  return str.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
}

function highlightRust(source) {
  const tokenRe =
    /(\/\/[^\n]*|\/\*[\s\S]*?\*\/|#!?\[[^\]]*\]|"(?:\\.|[^"\\])*"|\b\d+(?:\.\d+)?(?:_[a-zA-Z0-9]+|[a-zA-Z0-9]+)?\b|\b[A-Za-z_][A-Za-z0-9_]*!|\b[A-Za-z_][A-Za-z0-9_]*\b)/g;

  let result = '';
  let last = 0;
  let match;
  while ((match = tokenRe.exec(source)) !== null) {
    if (match.index > last) {
      result += escapeHtml(source.slice(last, match.index));
    }
    const tok = match[0];
    let cls = null;
    if (tok.startsWith('//') || tok.startsWith('/*')) cls = 'tok-com';
    else if (tok.startsWith('#')) cls = 'tok-attr';
    else if (tok.startsWith('"')) cls = 'tok-str';
    else if (/^\d/.test(tok)) cls = 'tok-num';
    else if (tok.endsWith('!')) cls = 'tok-mac';
    else if (RUST_KEYWORDS.has(tok)) cls = 'tok-kw';
    else if (RUST_TYPES.has(tok)) cls = 'tok-ty';

    result += cls ? `<span class="${cls}">${escapeHtml(tok)}</span>` : escapeHtml(tok);
    last = match.index + tok.length;
  }
  if (last < source.length) {
    result += escapeHtml(source.slice(last));
  }
  return result + '\n';
}

function syncEditor() {
  const text = codeInputEl.value;
  files[activeFile] = text;
  codeHighlightEl.innerHTML = highlightRust(text);
  const lines = text.split('\n').length;
  let nums = '';
  for (let i = 1; i <= lines; i++) nums += `${i}\n`;
  lineNumbersEl.textContent = nums;
}

function syncScroll() {
  codeHighlightEl.scrollTop = codeInputEl.scrollTop;
  codeHighlightEl.scrollLeft = codeInputEl.scrollLeft;
  lineNumbersEl.scrollTop = codeInputEl.scrollTop;
}

function renderFileList() {
  fileListEl.innerHTML = '';
  const names = Object.keys(files).sort();
  for (const name of names) {
    const li = document.createElement('li');
    li.className = `file-item${name === activeFile ? ' active' : ''}`;
    const label = document.createElement('span');
    label.textContent = name;
    li.appendChild(label);

    if (name !== rootFile) {
      const del = document.createElement('button');
      del.className = 'file-delete';
      del.textContent = '×';
      del.title = `Delete ${name}`;
      del.addEventListener('click', (e) => {
        e.stopPropagation();
        delete files[name];
        if (activeFile === name) {
          selectFile(rootFile);
        } else {
          renderFileList();
        }
      });
      li.appendChild(del);
    }

    li.addEventListener('click', () => selectFile(name));
    fileListEl.appendChild(li);
  }
}

function selectFile(name, lineNumber = null) {
  if (!(name in files)) return;
  activeFile = name;
  activeFileTab.textContent = name;
  codeInputEl.value = files[name];
  syncEditor();
  renderFileList();

  if (lineNumber && lineNumber > 0) {
    const lines = files[name].split('\n');
    let offset = 0;
    for (let i = 0; i < Math.min(lineNumber - 1, lines.length); i++) {
      offset += lines[i].length + 1;
    }
    codeInputEl.focus();
    codeInputEl.setSelectionRange(offset, offset);
  }
}

function loadPreset(key, autoRun = false) {
  const preset = PRESETS[key];
  if (!preset) return;
  files = { ...preset.files };
  rootFile = preset.root;
  crateName = preset.crateName;
  optSelect.value = preset.optLevel;
  selectFile(rootFile);
  stopAnimation();
  clearConsole();
  appendLog(`Loaded preset: ${preset.title} — ${preset.description}`, 'info');
  if (autoRun && compilerReady && !compiling) {
    triggerCompile();
  }
}

function clearConsole() {
  consoleOutput.innerHTML = '';
}

function appendLog(text, kind = 'stdout') {
  const div = document.createElement('div');
  div.className = `log-line ${kind}`;
  div.textContent = text;
  consoleOutput.appendChild(div);
  consoleOutput.scrollTop = consoleOutput.scrollHeight;
}

function renderDiagnostics(diagnostics) {
  for (const diag of diagnostics) {
    const level = diag.level || 'error';
    const card = document.createElement('div');
    card.className = `diag-card ${level}`;

    const head = document.createElement('div');
    head.className = 'diag-head';

    const badge = document.createElement('span');
    badge.className = `diag-badge ${level}`;
    const code = diag.code && diag.code.code ? `[${diag.code.code}]` : '';
    badge.textContent = `${level}${code}: ${diag.message || ''}`;
    head.appendChild(badge);

    const primarySpan = (diag.spans || []).find((s) => s.is_primary) || (diag.spans || [])[0];
    if (primarySpan && primarySpan.file_name) {
      const loc = document.createElement('span');
      loc.className = 'diag-loc';
      loc.textContent = `${primarySpan.file_name}:${primarySpan.line_start}:${primarySpan.column_start}`;
      loc.addEventListener('click', () => {
        selectFile(primarySpan.file_name, primarySpan.line_start);
      });
      head.appendChild(loc);
    }
    card.appendChild(head);

    if (diag.rendered) {
      const pre = document.createElement('pre');
      pre.className = 'diag-rendered';
      pre.textContent = diag.rendered.trimEnd();
      card.appendChild(pre);
    }

    consoleOutput.appendChild(card);
  }
  consoleOutput.scrollTop = consoleOutput.scrollHeight;
}

function setStage(text, state = '') {
  stagePill.textContent = text;
  stagePill.className = `stage-pill${state ? ` ${state}` : ''}`;
}

function stopAnimation() {
  if (animFrameId !== null) {
    cancelAnimationFrame(animFrameId);
    animFrameId = null;
  }
  activeGuest = null;
  canvasSection.classList.add('hidden');
}

function renderGuestFrame(frameIdx) {
  if (!activeGuest) return;
  const { render_frame, canvas_ptr, memory, ctx, imageData, w, h, totalFrames, targetFps } = activeGuest;
  const f = totalFrames > 0 ? frameIdx % totalFrames : frameIdx;
  render_frame(f);
  const ptr = canvas_ptr();
  const bytes = new Uint8Array(memory.buffer, ptr, w * h * 4);
  imageData.data.set(bytes);
  ctx.putImageData(imageData, 0, 0);
  frameChip.textContent = totalFrames > 0 ? `frame ${f} / ${totalFrames}` : `frame ${f}`;
  if (totalFrames > 0) {
    frameScrubber.value = String(f);
    timeNowEl.textContent = formatClock(f / (targetFps || 15));
  }
}

function startCanvasLoop(instance, preserveFrame = false) {
  const { render_frame, canvas_ptr, canvas_width, canvas_height, video_fps, video_frame_count, memory } =
    instance.exports;
  const w = canvas_width ? canvas_width() : 160;
  const h = canvas_height ? canvas_height() : 120;
  const targetFps = typeof video_fps === 'function' ? video_fps() : 0;
  const totalFrames = typeof video_frame_count === 'function' ? video_frame_count() : 0;

  previewCanvas.width = w;
  previewCanvas.height = h;
  const ctx = previewCanvas.getContext('2d');
  const imageData = ctx.createImageData(w, h);

  canvasSection.classList.remove('hidden');
  if (totalFrames > 0) {
    scrubberRow.classList.remove('hidden');
    frameScrubber.max = String(Math.max(0, totalFrames - 1));
    timeTotalEl.textContent = formatClock(totalFrames / (targetFps || 15));
  } else {
    scrubberRow.classList.add('hidden');
  }

  animPlaying = true;
  if (!preserveFrame) {
    animFrameCount = totalFrames > 0 ? 18 : 0; // Start right as the iconic apple appears!
  }
  fpsSamples = [];
  lastTickMs = performance.now();
  let accumulatorMs = 0;
  playPauseBtn.textContent = '❚❚ Pause';
  activeGuest = { render_frame, canvas_ptr, memory, ctx, imageData, w, h, totalFrames, targetFps };

  // Paint initial frame immediately.
  renderGuestFrame(animFrameCount);

  const frameIntervalMs = targetFps > 0 ? 1000 / targetFps : 0;

  const tick = (now) => {
    if (!activeGuest) return;
    const dt = Math.min(250, now - lastTickMs);
    lastTickMs = now;
    if (animPlaying) {
      if (frameIntervalMs > 0) {
        accumulatorMs += dt;
        if (accumulatorMs >= frameIntervalMs) {
          const steps = Math.floor(accumulatorMs / frameIntervalMs);
          accumulatorMs -= steps * frameIntervalMs;
          animFrameCount = (animFrameCount + steps) % totalFrames;
          renderGuestFrame(animFrameCount);
          fpsChip.textContent = `${targetFps} fps`;
        }
      } else {
        if (dt > 0) {
          fpsSamples.push(1000 / dt);
          if (fpsSamples.length > 20) fpsSamples.shift();
        }
        renderGuestFrame(animFrameCount);
        animFrameCount += 1;
        const avgFps = fpsSamples.length
          ? Math.round(fpsSamples.reduce((a, b) => a + b, 0) / fpsSamples.length)
          : 0;
        fpsChip.textContent = `${avgFps} fps`;
      }
    }
    animFrameId = requestAnimationFrame(tick);
  };
  animFrameId = requestAnimationFrame(tick);
}

async function runCompiledWasm(wasmBytes, preserveFrame = false) {
  const prevFrame = animFrameCount;
  stopAnimation();
  if (preserveFrame) {
    animFrameCount = prevFrame;
  }
  let guestMemory = null;
  const imports = {
    env: {
      host_log(ptr, len) {
        if (!guestMemory) return;
        const text = decoder.decode(new Uint8Array(guestMemory.buffer, ptr, len));
        appendLog(text, 'stdout');
      },
    },
  };

  try {
    const { instance } = await WebAssembly.instantiate(wasmBytes, imports);
    guestMemory = instance.exports.memory || null;

    if (
      typeof instance.exports.load_video === 'function' &&
      typeof instance.exports.alloc === 'function' &&
      guestMemory
    ) {
      const videoBytes = await getBadAppleBytes();
      const ptr = instance.exports.alloc(videoBytes.length);
      new Uint8Array(guestMemory.buffer, ptr, videoBytes.length).set(videoBytes);
      instance.exports.load_video(ptr, videoBytes.length);
    }

    if (typeof instance.exports.main_run === 'function') {
      instance.exports.main_run();
    }
    if (
      typeof instance.exports.render_frame === 'function' &&
      typeof instance.exports.canvas_ptr === 'function' &&
      guestMemory
    ) {
      startCanvasLoop(instance, preserveFrame);
    }
  } catch (err) {
    appendLog(`Runtime error: ${err instanceof Error ? err.message : String(err)}`, 'error');
  }
}

// Worker wiring
const worker = new Worker('worker.js', { type: 'module' });

worker.onmessage = async (event) => {
  const msg = event.data;
  if (msg.type === 'status') {
    bootStatus.textContent = msg.text;
  } else if (msg.type === 'progress') {
    updateProgressBar(msg.label, msg.loaded, msg.total, msg.cached);
  } else if (msg.type === 'ready') {
    compilerReady = true;
    rustcBadge.textContent = `rustc ${msg.rustVersion} • browser WASM`;
    cacheBadge.textContent = msg.fromCache ? 'Cache API hit' : 'Cached locally';
    bootOverlay.classList.add('hidden');
    runBtn.disabled = false;
    runBtnLabel.textContent = 'Run';
    setStage('Ready', 'ok');
    appendLog(
      `wasm-rustc ready (rustc ${msg.rustVersion}, ${msg.sysrootArtifacts} stdlib artifacts, ${
        msg.fromCache ? 'loaded from browser cache' : 'downloaded & cached'
      }).`,
      'info'
    );
    // Auto-run the initial Bad Apple!! preset!
    triggerCompile();
  } else if (msg.type === 'compile-stage') {
    setStage(msg.text);
  } else if (msg.type === 'compile-result') {
    compiling = false;
    runBtn.disabled = false;
    runBtnLabel.textContent = 'Run';

    const t = msg.timings;
    wfAnalyse.textContent = `${t.analyseMillis} ms`;
    wfEmit.textContent = t.units > 0 ? `${t.emitMillis} ms (${t.units})` : '—';
    wfLink.textContent = t.linkMillis > 0 ? `${t.linkMillis} ms` : '—';
    wfTotal.textContent = `${t.totalMillis} ms`;

    if (msg.diagnostics && msg.diagnostics.length > 0) {
      renderDiagnostics(msg.diagnostics);
    }

    if (msg.ok) {
      lastCompiledBytes = new Uint8Array(msg.wasmBytes);
      downloadBtn.disabled = false;
      wfSize.textContent = formatBytes(msg.wasmSizeBytes);
      setStage(`Compiled in ${t.totalMillis} ms`, 'ok');
      appendLog(
        `Compiled ${crateName}.wasm (${formatBytes(msg.wasmSizeBytes)}) in ${t.totalMillis} ms ` +
          `[analyse ${t.analyseMillis} ms · emit ${t.emitMillis} ms (${t.units} CGU) · link ${t.linkMillis} ms]`,
        'success'
      );
      await runCompiledWasm(lastCompiledBytes, activeGuest !== null);
    } else {
      lastCompiledBytes = null;
      downloadBtn.disabled = true;
      wfSize.textContent = 'failed';
      setStage(`Compile failed (${msg.stage})`, 'err');
      appendLog(`Compilation failed during ${msg.stage} stage (${t.totalMillis} ms).`, 'error');
    }
  } else if (msg.type === 'error') {
    compiling = false;
    if (msg.fatal) {
      bootError.textContent = msg.message;
      bootError.classList.remove('hidden');
      bootStatus.textContent = 'Compiler initialization failed.';
    } else {
      runBtn.disabled = !compilerReady;
      runBtnLabel.textContent = 'Run';
      setStage('Error', 'err');
      appendLog(`Compiler worker error: ${msg.message}`, 'error');
    }
  }
};

function triggerCompile() {
  if (!compilerReady || compiling) return;
  compiling = true;
  runBtn.disabled = true;
  runBtnLabel.textContent = 'Compiling…';
  clearConsole();
  setStage('Packing source tree…');
  worker.postMessage({
    type: 'compile',
    files: { ...files },
    root: rootFile,
    crateName,
    optLevel: optSelect.value,
  });
}

// Event bindings
for (const [key, preset] of Object.entries(PRESETS)) {
  const opt = document.createElement('option');
  opt.value = key;
  opt.textContent = `${preset.title}`;
  presetSelect.appendChild(opt);
}

presetSelect.addEventListener('change', () => loadPreset(presetSelect.value, true));
runBtn.addEventListener('click', triggerCompile);
clearConsoleBtn.addEventListener('click', clearConsole);

downloadBtn.addEventListener('click', () => {
  if (!lastCompiledBytes) return;
  const blob = new Blob([lastCompiledBytes], { type: 'application/wasm' });
  const url = URL.createObjectURL(blob);
  const a = document.createElement('a');
  a.href = url;
  a.download = `${crateName}.wasm`;
  a.click();
  URL.revokeObjectURL(url);
});

newFileBtn.addEventListener('click', () => {
  const name = prompt('New file path (relative to crate root):', 'src/helper.rs');
  if (!name) return;
  const cleaned = name.trim().replace(/^\/+/, '');
  if (!cleaned || cleaned in files) return;
  files[cleaned] = `//! ${cleaned}\n\npub fn helper() -> i32 {\n    42\n}\n`;
  selectFile(cleaned);
});

playPauseBtn.addEventListener('click', () => {
  animPlaying = !animPlaying;
  playPauseBtn.textContent = animPlaying ? '❚❚ Pause' : '▶ Play';
  lastTickMs = performance.now();
});

resetFrameBtn.addEventListener('click', () => {
  animFrameCount = 0;
  renderGuestFrame(0);
});

frameScrubber.addEventListener('input', () => {
  animFrameCount = Number(frameScrubber.value) || 0;
  renderGuestFrame(animFrameCount);
});

codeInputEl.addEventListener('input', syncEditor);
codeInputEl.addEventListener('scroll', syncScroll);
codeInputEl.addEventListener('keydown', (e) => {
  if ((e.metaKey || e.ctrlKey) && e.key === 'Enter') {
    e.preventDefault();
    triggerCompile();
    return;
  }
  if (e.key === 'Tab') {
    e.preventDefault();
    const start = codeInputEl.selectionStart;
    const end = codeInputEl.selectionEnd;
    codeInputEl.value =
      codeInputEl.value.slice(0, start) + '    ' + codeInputEl.value.slice(end);
    codeInputEl.selectionStart = codeInputEl.selectionEnd = start + 4;
    syncEditor();
  }
});

// Initialize default preset and boot worker
loadPreset('bad_apple', false);
worker.postMessage({ type: 'init' });
