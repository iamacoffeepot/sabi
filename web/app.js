// Main UI controller for the wasm-rustc pure-browser playground.

import { PRESETS } from './examples.js';

const $ = (id) => document.getElementById(id);

const presetSelect = $('preset-select');
const optSelect = $('opt-select');
const stripSelect = $('strip-select');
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
const inspectorOutput = $('inspector-output');
const tabConsoleBtn = $('tab-console');
const tabInspectorBtn = $('tab-inspector');
const bootOverlay = $('boot-overlay');
const bootOptIn = $('boot-optin');
const bootLoadBtn = $('boot-load-btn');
const bootProgressBox = $('boot-progress-box');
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

// Minimal pure-JS WebAssembly binary section & metadata parser for the live Inspector tab.
const WASM_SECTION_NAMES = {
  0: 'custom',
  1: 'type',
  2: 'import',
  3: 'function',
  4: 'table',
  5: 'memory',
  6: 'global',
  7: 'export',
  8: 'start',
  9: 'element',
  10: 'code',
  11: 'data',
  12: 'data_count',
  13: 'tag',
};

const WASM_SECTION_COLORS = {
  code: '#f97316',
  data: '#38bdf8',
  name: '#c084fc',
  type: '#10b981',
  function: '#22c55e',
  export: '#eab308',
  import: '#ec4899',
  element: '#6366f1',
};

function readUleb128(bytes, pos) {
  let result = 0;
  let shift = 0;
  let cursor = pos;
  while (cursor < bytes.length) {
    const b = bytes[cursor++];
    result |= (b & 0x7f) << shift;
    if ((b & 0x80) === 0) break;
    shift += 7;
  }
  return [result >>> 0, cursor];
}

function inspectWasmBinary(bytes) {
  if (bytes.length < 8 || bytes[0] !== 0x00 || bytes[1] !== 0x61 || bytes[2] !== 0x73 || bytes[3] !== 0x6d) {
    return null;
  }
  let pos = 8;
  const sections = [];
  let functionCount = 0;
  let typeCount = 0;
  let dataSegmentCount = 0;
  const exportsList = [];
  const importsList = [];

  while (pos < bytes.length) {
    const start = pos;
    const id = bytes[pos++];
    const [size, payloadStart] = readUleb128(bytes, pos);
    const payloadEnd = Math.min(bytes.length, payloadStart + size);
    let name = WASM_SECTION_NAMES[id] || `section_${id}`;

    if (id === 0) {
      const [nameLen, nameStart] = readUleb128(bytes, payloadStart);
      if (nameStart + nameLen <= payloadEnd) {
        const customName = decoder.decode(bytes.subarray(nameStart, nameStart + nameLen));
        name = customName || 'custom';
      }
    } else if (id === 1) {
      [typeCount] = readUleb128(bytes, payloadStart);
    } else if (id === 3) {
      [functionCount] = readUleb128(bytes, payloadStart);
    } else if (id === 11) {
      [dataSegmentCount] = readUleb128(bytes, payloadStart);
    } else if (id === 2) {
      let p = payloadStart;
      const [count, nextP] = readUleb128(bytes, p);
      p = nextP;
      for (let i = 0; i < count && p < payloadEnd; i++) {
        const [modLen, mp] = readUleb128(bytes, p);
        const mod = decoder.decode(bytes.subarray(mp, mp + modLen));
        p = mp + modLen;
        const [fieldLen, fp] = readUleb128(bytes, p);
        const field = decoder.decode(bytes.subarray(fp, fp + fieldLen));
        p = fp + fieldLen;
        const kind = bytes[p++];
        const kindName = ['func', 'table', 'mem', 'global', 'tag'][kind] || 'item';
        importsList.push(`${mod}.${field} (${kindName})`);
        // Skip import descriptor
        if (kind === 0) {
          [, p] = readUleb128(bytes, p);
        } else if (kind === 1) {
          p += 1;
          const flags = bytes[p++];
          [, p] = readUleb128(bytes, p);
          if (flags & 1) [, p] = readUleb128(bytes, p);
        } else if (kind === 2) {
          const flags = bytes[p++];
          [, p] = readUleb128(bytes, p);
          if (flags & 1) [, p] = readUleb128(bytes, p);
        } else if (kind === 3) {
          p += 2;
        } else if (kind === 4) {
          p += 1;
          [, p] = readUleb128(bytes, p);
        } else {
          break;
        }
      }
    } else if (id === 7) {
      let p = payloadStart;
      const [count, nextP] = readUleb128(bytes, p);
      p = nextP;
      for (let i = 0; i < count && p < payloadEnd; i++) {
        const [nameLen, np] = readUleb128(bytes, p);
        const expName = decoder.decode(bytes.subarray(np, np + nameLen));
        p = np + nameLen;
        const kind = bytes[p++];
        [, p] = readUleb128(bytes, p);
        const kindName = ['func', 'table', 'mem', 'global', 'tag'][kind] || 'item';
        exportsList.push(`${expName} (${kindName})`);
      }
    }

    sections.push({
      id,
      name,
      bytes: payloadEnd - start,
      payloadBytes: size,
    });
    pos = payloadEnd;
  }

  return {
    totalBytes: bytes.length,
    sections,
    functionCount,
    typeCount,
    dataSegmentCount,
    importsList,
    exportsList,
  };
}

function renderInspector(bytes) {
  const info = inspectWasmBinary(bytes);
  if (!info) {
    inspectorOutput.innerHTML = '<div class="inspector-empty">Invalid WebAssembly binary.</div>';
    return;
  }

  const sorted = [...info.sections].sort((a, b) => b.bytes - a.bytes);
  const barSegs = sorted
    .filter((s) => s.bytes / info.totalBytes >= 0.004)
    .map((s) => {
      const pct = ((s.bytes / info.totalBytes) * 100).toFixed(2);
      const color = WASM_SECTION_COLORS[s.name] || '#64748b';
      return `<div class="insp-bar-seg" style="width:${pct}%;background:${color}" title="${escapeHtml(s.name)}: ${formatBytes(s.bytes)} (${pct}%)"></div>`;
    })
    .join('');

  const rows = sorted
    .map((s) => {
      const pct = ((s.bytes / info.totalBytes) * 100).toFixed(1);
      const color = WASM_SECTION_COLORS[s.name] || '#64748b';
      return `
        <div class="insp-row">
          <div class="insp-name">
            <span class="insp-swatch" style="background:${color}"></span>
            <code>${escapeHtml(s.name)}</code>
          </div>
          <div class="insp-size">${formatBytes(s.bytes)} <span class="insp-pct">${pct}%</span></div>
        </div>`;
    })
    .join('');

  const importPills = info.importsList.length
    ? info.importsList.map((x) => `<span class="insp-chip">${escapeHtml(x)}</span>`).join('')
    : '<span class="insp-muted">None</span>';

  const exportPills = info.exportsList.length
    ? info.exportsList.map((x) => `<span class="insp-chip exp">${escapeHtml(x)}</span>`).join('')
    : '<span class="insp-muted">None</span>';

  inspectorOutput.innerHTML = `
    <div class="insp-summary">
      <div class="insp-kpi"><span>Total</span><strong>${formatBytes(info.totalBytes)}</strong></div>
      <div class="insp-kpi"><span>Functions</span><strong>${info.functionCount.toLocaleString()}</strong></div>
      <div class="insp-kpi"><span>Types</span><strong>${info.typeCount.toLocaleString()}</strong></div>
      <div class="insp-kpi"><span>Sections</span><strong>${info.sections.length}</strong></div>
    </div>
    <div class="insp-bar">${barSegs}</div>
    <div class="insp-section-title">SECTIONS BY SIZE</div>
    <div class="insp-table">${rows}</div>
    <div class="insp-section-title">IMPORTS (${info.importsList.length})</div>
    <div class="insp-chips">${importPills}</div>
    <div class="insp-section-title">EXPORTS (${info.exportsList.length})</div>
    <div class="insp-chips">${exportPills}</div>
  `;
}

function setOutputTab(tab) {
  const isConsole = tab === 'console';
  tabConsoleBtn.classList.toggle('active', isConsole);
  tabInspectorBtn.classList.toggle('active', !isConsole);
  tabConsoleBtn.setAttribute('aria-selected', String(isConsole));
  tabInspectorBtn.setAttribute('aria-selected', String(!isConsole));
  consoleOutput.classList.toggle('hidden', !isConsole);
  inspectorOutput.classList.toggle('hidden', isConsole);
  clearConsoleBtn.classList.toggle('hidden', !isConsole);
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
    animFrameCount = totalFrames > 0 ? 18 : 0;
  }
  fpsSamples = [];
  lastTickMs = performance.now();
  let accumulatorMs = 0;
  playPauseBtn.textContent = '❚❚ Pause';
  activeGuest = { render_frame, canvas_ptr, memory, ctx, imageData, w, h, totalFrames, targetFps };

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
  const lineBuffers = { 0: '', 1: '', 2: '' };

  const streamKind = (stream) => (stream === 2 ? 'error' : stream === 1 ? 'stderr' : 'stdout');

  const flushStream = (stream, chunk) => {
    const buf = (lineBuffers[stream] || '') + chunk;
    const parts = buf.split('\n');
    lineBuffers[stream] = parts.pop();
    for (const line of parts) {
      appendLog(line, streamKind(stream));
    }
  };

  const flushAll = () => {
    for (const stream of [0, 1, 2]) {
      if (lineBuffers[stream]) {
        appendLog(lineBuffers[stream], streamKind(stream));
        lineBuffers[stream] = '';
      }
    }
  };

  const imports = {
    env: {
      host_log(ptr, len) {
        if (!guestMemory) return;
        const text = decoder.decode(new Uint8Array(guestMemory.buffer, ptr, len));
        appendLog(text, 'stdout');
      },
      host_write(stream, ptr, len) {
        if (!guestMemory) return;
        const text = decoder.decode(new Uint8Array(guestMemory.buffer, ptr, len));
        flushStream(stream, text);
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

    if (typeof instance.exports.__pg_main === 'function') {
      instance.exports.__pg_main();
    } else if (typeof instance.exports.main_run === 'function') {
      instance.exports.main_run();
    }
    flushAll();

    if (
      typeof instance.exports.render_frame === 'function' &&
      typeof instance.exports.canvas_ptr === 'function' &&
      guestMemory
    ) {
      startCanvasLoop(instance, preserveFrame);
    }
  } catch (err) {
    flushAll();
    appendLog(`Runtime error: ${err instanceof Error ? err.message : String(err)}`, 'error');
  }
}

// Worker wiring
const worker = new Worker('worker.js', { type: 'module' });

function startCompilerDownload() {
  bootOptIn.classList.add('hidden');
  bootProgressBox.classList.remove('hidden');
  bootStatus.textContent = 'Downloading compiler assets…';
  setStage('Booting compiler…');
  cacheBadge.textContent = 'Downloading…';
  worker.postMessage({ type: 'init' });
}

worker.onmessage = async (event) => {
  const msg = event.data;
  if (msg.type === 'cache-status') {
    if (msg.cached) {
      // Returning visitor: assets are already in Cache API, boot immediately!
      startCompilerDownload();
    } else {
      // First visit: let the user opt in before downloading ~62 MB.
      bootProgressBox.classList.add('hidden');
      bootOptIn.classList.remove('hidden');
      cacheBadge.textContent = 'Not cached';
      setStage('Click Load to start');
    }
  } else if (msg.type === 'status') {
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
      renderInspector(lastCompiledBytes);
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
      setOutputTab('console');
      setStage(`Compile failed (${msg.stage})`, 'err');
      appendLog(`Compilation failed during ${msg.stage} stage (${t.totalMillis} ms).`, 'error');
    }
  } else if (msg.type === 'error') {
    compiling = false;
    if (msg.fatal) {
      bootOptIn.classList.add('hidden');
      bootProgressBox.classList.remove('hidden');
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
    strip: stripSelect.value,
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
optSelect.addEventListener('change', () => {
  if (compilerReady && !compiling) triggerCompile();
});
stripSelect.addEventListener('change', () => {
  if (compilerReady && !compiling) triggerCompile();
});
runBtn.addEventListener('click', triggerCompile);
bootLoadBtn.addEventListener('click', startCompilerDownload);
clearConsoleBtn.addEventListener('click', clearConsole);
tabConsoleBtn.addEventListener('click', () => setOutputTab('console'));
tabInspectorBtn.addEventListener('click', () => setOutputTab('inspector'));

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

// Initialize default preset and check browser cache before downloading
loadPreset('bad_apple', false);
worker.postMessage({ type: 'check-cache' });
