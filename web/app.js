// Main UI controller for the sabi pure-browser parallel Rust compiler playground.

import { PRESETS } from './examples.js';

const $ = (id) => document.getElementById(id);

const presetSelect = $('preset-select');
const optSelect = $('opt-select');
const stripSelect = $('strip-select');
const workersSelect = $('workers-select');
const runBtn = $('run-btn');
const runBtnLabel = $('run-btn-label');
const cleanBtn = $('clean-btn');
const downloadBtn = $('download-btn');
const themeToggleBtn = $('theme-toggle-btn');
const newFileBtn = $('new-file-btn');
const sidebarTitleEl = $('sidebar-title');
const fileListEl = $('file-list');
const activeFileTab = $('active-file-tab');
const stagePill = $('stage-pill');
const lineNumbersEl = $('line-numbers');
const codeHighlightEl = $('code-highlight');
const codeInputEl = $('code-input');
const canvasSection = $('canvas-section');
const canvasToolsEl = $('canvas-tools');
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
const timelineOutput = $('timeline-output');
const inspectorOutput = $('inspector-output');
const tabConsoleBtn = $('tab-console');
const tabTimelineBtn = $('tab-timeline');
const timelineBadge = $('timeline-badge');
const tabInspectorBtn = $('tab-inspector');
const bootOverlay = $('boot-overlay');
const bootOptIn = $('boot-optin');
const bootLoadBtn = $('boot-load-btn');
const bootCompilerSize = $('boot-compiler-size');
const bootSysrootSize = $('boot-sysroot-size');
const bootWorkersInfo = $('boot-workers-info');
const bootProgressBox = $('boot-progress-box');
const bootStatus = $('boot-status');
const bootBars = $('boot-bars');
const bootError = $('boot-error');
const rustcBadge = $('rustc-badge');
const workersBadge = $('workers-badge');
const cacheBadge = $('cache-badge');

const wfAnalyse = $('wf-analyse');
const wfEmit = $('wf-emit');
const wfLink = $('wf-link');
const wfTotal = $('wf-total');
const wfSize = $('wf-size');

const decoder = new TextDecoder();

// Project state: unified representation as an array of crates (1 crate for single-crate presets, N for workspaces).
let currentPresetKey = 'elementia';
let workspaceCrates = []; // [{ id, name, kind, edition, root, deps, files, ... }]
const corpusBundleCache = new Map(); // url -> parsed JSON bundle
let loadingPresetToken = 0;
let isMultiCrate = false;
let activeCrateId = '';
let activeFilePath = ''; // path relative to active crate
let crateName = 'elementia';
let crateStatuses = new Map(); // crateId -> { status, detail }

let compilerReady = false;
let compiling = false;
let lastCompiledBytes = null;

// Live canvas & interactive pointer state
let animFrameId = null;
let animPlaying = true;
let animFrameCount = 0;
let activeGuest = null;
let fpsSamples = [];
let lastTickMs = 0;
let badAppleBytesPromise = null;
let activeTool = 0;
let pointerDown = false;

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

function formatDuration(millis) {
  if (millis >= 1000) return `${(millis / 1000).toFixed(2)} s`;
  return `${millis} ms`;
}

function resetBuildMetrics() {
  wfAnalyse.textContent = '—';
  wfEmit.textContent = '—';
  wfLink.textContent = '—';
  wfTotal.textContent = '—';
  wfSize.textContent = '—';
  downloadBtn.disabled = true;
  lastCompiledBytes = null;
  if (timelineBadge) {
    timelineBadge.textContent = '';
    timelineBadge.classList.add('hidden');
  }
  renderTimeline(null);
  inspectorOutput.innerHTML =
    '<div class="inspector-empty">Compile a crate to inspect its WebAssembly sections, imports, and exports.</div>';
}

function formatBytes(bytes) {
  if (bytes >= 1e6) return `${(bytes / 1e6).toFixed(2)} MB`;
  if (bytes >= 1e3) return `${(bytes / 1e3).toFixed(1)} KB`;
  return `${bytes} B`;
}

// Boot progress bars
const barElements = new Map();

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

    sections.push({ id, name, bytes: payloadEnd - start, payloadBytes: size });
    pos = payloadEnd;
  }

  return { totalBytes: bytes.length, sections, functionCount, typeCount, dataSegmentCount, importsList, exportsList };
}

function escapeHtml(str) {
  return String(str).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
}

function renderInspector(bytes) {
  const info = inspectWasmBinary(bytes);
  if (!info) {
    inspectorOutput.innerHTML = '<div class="inspector-empty">Invalid WebAssembly binary.</div>';
    return;
  }
  const sorted = [...info.sections].sort((a, b) => b.bytes - a.bytes);
  const barSegs = sorted
    .filter((s) => s.bytes > 0)
    .map((s) => {
      const pct = Math.max(0.5, (s.bytes / info.totalBytes) * 100);
      const color = WASM_SECTION_COLORS[s.name] || '#64748b';
      return `<div style="width:${pct.toFixed(2)}%;background:${color}" title="${escapeHtml(s.name)}: ${formatBytes(s.bytes)}"></div>`;
    })
    .join('');

  const rows = sorted
    .map((s) => {
      const pct = ((s.bytes / info.totalBytes) * 100).toFixed(1);
      const color = WASM_SECTION_COLORS[s.name] || '#64748b';
      return `<div class="insp-row">
        <span class="insp-name"><span class="insp-swatch" style="background:${color}"></span>${escapeHtml(s.name)}</span>
        <span><span class="insp-size">${formatBytes(s.bytes)}</span><span class="insp-pct">${pct}%</span></span>
      </div>`;
    })
    .join('');

  const importPills = info.importsList.length
    ? info.importsList.map((i) => `<span class="insp-chip">${escapeHtml(i)}</span>`).join('')
    : '<span class="insp-muted">none</span>';
  const exportPills = info.exportsList.length
    ? info.exportsList.map((e) => `<span class="insp-chip exp">${escapeHtml(e)}</span>`).join('')
    : '<span class="insp-muted">none</span>';

  inspectorOutput.innerHTML = `
    <div class="insp-grid">
      <div class="insp-card"><span>Total Size</span><strong>${formatBytes(info.totalBytes)}</strong></div>
      <div class="insp-card"><span>Functions</span><strong>${info.functionCount}</strong></div>
      <div class="insp-card"><span>Types</span><strong>${info.typeCount}</strong></div>
      <div class="insp-card"><span>Data Segs</span><strong>${info.dataSegmentCount}</strong></div>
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

function renderTimeline(timeline) {
  if (!timeline || !timeline.events || timeline.events.length === 0) {
    timelineOutput.innerHTML =
      '<div class="inspector-empty">Compile a workspace to inspect parallel Web Worker lanes, .rmeta pipelining, and cache hits.</div>';
    return;
  }

  const fmtDur = formatDuration;
  const totalMillis = Math.max(1, timeline.totalMillis);
  const cpuMillis = timeline.cpuMillis || 0;
  const speedup = cpuMillis > 0 ? (cpuMillis / totalMillis).toFixed(2) : '1.00';
  const pipelinedCount = timeline.events.filter((e) => e.pipelined && !e.cached).length;

  const liveEvents = timeline.events.filter((e) => !e.cached);
  const cachedEvents = timeline.events.filter((e) => e.cached);

  const laneMap = new Map();
  for (let i = 0; i < timeline.workers; i++) {
    laneMap.set(i, []);
  }
  for (const ev of liveEvents) {
    const lane = ev.workerId >= 0 ? ev.workerId : 0;
    if (!laneMap.has(lane)) laneMap.set(lane, []);
    laneMap.get(lane).push(ev);
  }

  const lanesHtml = Array.from(laneMap.entries())
    .sort((a, b) => a[0] - b[0])
    .map(([workerId, laneEvents]) => {
      const bars = laneEvents
        .map((ev) => {
          const leftPct = Math.min(99, (ev.startMillis / totalMillis) * 100);
          const widthPct = Math.max(1.2, Math.min(100 - leftPct, ((ev.endMillis - ev.startMillis) / totalMillis) * 100));
          const cls = `tl-bar ${ev.role}${ev.pipelined ? ' pipelined' : ''}`;
          const pipeNote = ev.pipelined ? ' [.rmeta pipelined]' : '';
          const tip = `${ev.label} (${ev.wallMillis} ms, t=${ev.startMillis}..${ev.endMillis} ms)${pipeNote}`;
          return `<div class="${cls}" style="left:${leftPct.toFixed(2)}%;width:${widthPct.toFixed(2)}%" title="${escapeHtml(tip)}">${escapeHtml(ev.label)} (${ev.wallMillis}ms)</div>`;
        })
        .join('');
      return `<div class="tl-lane">
        <span class="tl-lane-label">Worker ${workerId + 1}</span>
        <div class="tl-track">${bars}</div>
      </div>`;
    })
    .join('');

  const cachedHtml = cachedEvents.length
    ? `<div class="insp-section-title">CONTENT-ADDRESSED CACHE HITS (${cachedEvents.length} · 0 ms)</div>
       <div class="tl-cached-list">${cachedEvents
         .map((ev) => `<span class="tl-cached-chip">⚡ ${escapeHtml(ev.label)}</span>`)
         .join('')}</div>`
    : '';

  timelineOutput.innerHTML = `
    <div class="tl-summary">
      <div class="tl-stat"><span>Wall Time</span><strong>${fmtDur(totalMillis)}</strong></div>
      <div class="tl-stat"><span>Parallelism</span><strong>${speedup}×</strong><small class="tl-sub">${fmtDur(cpuMillis)} CPU</small></div>
      <div class="tl-stat"><span>Pipelined</span><strong>${pipelinedCount} crate${pipelinedCount === 1 ? '' : 's'}</strong><small class="tl-sub">.rmeta overlap</small></div>
      <div class="tl-stat"><span>Cache Hits</span><strong>${timeline.cacheHits} / ${timeline.totalTasks}</strong></div>
    </div>
    <div class="tl-legend">
      <span class="tl-legend-item"><span class="tl-swatch analyse"></span>analyse.wasm</span>
      <span class="tl-legend-item"><span class="tl-swatch emit"></span>emit.wasm (Opt+LTO)</span>
      <span class="tl-legend-item"><span class="tl-swatch link"></span>link.wasm (libwild)</span>
      <span class="tl-legend-item"><span class="tl-swatch cached"></span>memoized (0 ms)</span>
    </div>
    <div class="tl-ruler">
      <span></span>
      <div class="tl-ruler-ticks">
        <span>0 ms</span>
        <span>${fmtDur(Math.round(totalMillis / 2))}</span>
        <span>${fmtDur(totalMillis)}</span>
      </div>
    </div>
    <div class="tl-lanes">${lanesHtml}</div>
    ${cachedHtml}
  `;
}

function setOutputTab(tab) {
  const isConsole = tab === 'console';
  const isTimeline = tab === 'timeline';
  const isInspector = tab === 'inspector';
  tabConsoleBtn.classList.toggle('active', isConsole);
  tabTimelineBtn.classList.toggle('active', isTimeline);
  tabInspectorBtn.classList.toggle('active', isInspector);
  tabConsoleBtn.setAttribute('aria-selected', String(isConsole));
  tabTimelineBtn.setAttribute('aria-selected', String(isTimeline));
  tabInspectorBtn.setAttribute('aria-selected', String(isInspector));
  consoleOutput.classList.toggle('hidden', !isConsole);
  timelineOutput.classList.toggle('hidden', !isTimeline);
  inspectorOutput.classList.toggle('hidden', !isInspector);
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
  'Mutex', 'OnceLock',
]);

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

function getCrate(crateId) {
  return workspaceCrates.find((c) => c.id === crateId) || workspaceCrates[0];
}

function syncEditor() {
  const text = codeInputEl.value;
  const crate = getCrate(activeCrateId);
  if (crate) {
    crate.files[activeFilePath] = text;
  }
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

function depLabelList(deps) {
  return (deps || []).map((d) => (typeof d === 'string' ? d : d.id));
}

function renderFileList() {
  fileListEl.innerHTML = '';
  sidebarTitleEl.textContent = isMultiCrate ? `CRATES (${workspaceCrates.length})` : 'FILES';

  for (const crate of workspaceCrates) {
    const names = Object.keys(crate.files).sort();
    if (isMultiCrate) {
      const hdr = document.createElement('li');
      hdr.className = 'crate-group-header';
      const st = crateStatuses.get(crate.id) || { status: '', detail: '' };
      const dotCls = `crate-dot${st.status ? ` ${st.status}` : ''}`;
      const depNames = depLabelList(crate.deps);
      const depsTip = depNames.length > 0 ? `← ${depNames.join(', ')}` : crate.kind;
      const rightLabel = crate.version
        ? `v${crate.version} · ${names.length}f`
        : depNames.length > 0
          ? `← ${depNames.join(', ')}`
          : crate.kind;
      const chevron = crate.collapsed ? '▸' : '▾';
      hdr.innerHTML =
        `<span class="crate-group-name"><span class="crate-chevron">${chevron}</span><span class="${dotCls}"></span>${escapeHtml(crate.name)}</span>` +
        `<span class="crate-deps" title="${escapeHtml(depsTip)}">${escapeHtml(rightLabel)}</span>`;
      hdr.addEventListener('click', () => {
        crate.collapsed = !crate.collapsed;
        renderFileList();
      });
      fileListEl.appendChild(hdr);
    }

    if (isMultiCrate && crate.collapsed) {
      continue;
    }

    for (const path of names) {
      const li = document.createElement('li');
      const isActive = crate.id === activeCrateId && path === activeFilePath;
      li.className = `file-item${isMultiCrate ? ' indented' : ''}${isActive ? ' active' : ''}`;
      const label = document.createElement('span');
      label.textContent = path;
      li.appendChild(label);

      if (path !== crate.root && !crate.isRegistry) {
        const del = document.createElement('button');
        del.className = 'file-delete';
        del.textContent = '×';
        del.title = `Delete ${path}`;
        del.addEventListener('click', (e) => {
          e.stopPropagation();
          delete crate.files[path];
          if (activeCrateId === crate.id && activeFilePath === path) {
            selectFile(crate.id, crate.root);
          } else {
            renderFileList();
          }
        });
        li.appendChild(del);
      }

      li.addEventListener('click', () => selectFile(crate.id, path));
      fileListEl.appendChild(li);
    }
  }
}

function selectFile(crateId, path, lineNumber = null) {
  const crate = getCrate(crateId);
  if (!crate || !(path in crate.files)) return;
  activeCrateId = crate.id;
  activeFilePath = path;
  activeFileTab.textContent = isMultiCrate ? `${crate.id}/${path}` : path;
  codeInputEl.value = crate.files[path];
  syncEditor();
  renderFileList();

  if (lineNumber && lineNumber > 0) {
    const lines = crate.files[path].split('\n');
    let offset = 0;
    for (let i = 0; i < Math.min(lineNumber - 1, lines.length); i++) {
      offset += lines[i].length + 1;
    }
    codeInputEl.focus();
    codeInputEl.setSelectionRange(offset, offset);
  }
}

function jumpToDiagnosticFile(fileName, lineNumber) {
  if (isMultiCrate && fileName.includes('/')) {
    const slash = fileName.indexOf('/');
    const maybeCrate = fileName.slice(0, slash);
    const rest = fileName.slice(slash + 1);
    const found = workspaceCrates.find((c) => c.id === maybeCrate);
    if (found && rest in found.files) {
      selectFile(found.id, rest, lineNumber);
      return;
    }
  }
  for (const crate of workspaceCrates) {
    if (fileName in crate.files) {
      selectFile(crate.id, fileName, lineNumber);
      return;
    }
  }
}

function renderCanvasTools(preset) {
  canvasToolsEl.innerHTML = '';
  if (!preset.controls || preset.controls.length === 0) {
    canvasToolsEl.classList.add('hidden');
    return;
  }
  activeTool = preset.defaultTool ?? preset.controls[0].id;
  canvasToolsEl.classList.remove('hidden');

  for (const ctrl of preset.controls) {
    const btn = document.createElement('button');
    btn.className = `tool-pill${ctrl.id === activeTool ? ' active' : ''}`;
    btn.dataset.toolId = String(ctrl.id);
    btn.innerHTML = `<span class="tool-swatch" style="background:${ctrl.color}"></span>${escapeHtml(ctrl.label)}`;
    btn.addEventListener('click', () => {
      activeTool = ctrl.id;
      for (const el of canvasToolsEl.querySelectorAll('.tool-pill')) {
        el.classList.toggle('active', Number(el.dataset.toolId) === activeTool);
      }
      if (activeGuest && typeof activeGuest.on_pointer === 'function') {
        activeGuest.on_pointer(0, 0, 0, activeTool);
      }
    });
    canvasToolsEl.appendChild(btn);
  }
}

async function fetchCorpusBundle(url) {
  if (corpusBundleCache.has(url)) {
    return corpusBundleCache.get(url);
  }
  const resp = await fetch(url);
  if (!resp.ok) {
    throw new Error(`HTTP ${resp.status} fetching ${url}`);
  }
  const gzBytes = new Uint8Array(await resp.arrayBuffer());
  let rawBytes;
  if (typeof DecompressionStream !== 'undefined') {
    const ds = new DecompressionStream('gzip');
    const stream = new Blob([gzBytes]).stream().pipeThrough(ds);
    rawBytes = new Uint8Array(await new Response(stream).arrayBuffer());
  } else {
    throw new Error('DecompressionStream(gzip) is required to unpack the corpus crate bundle.');
  }
  const parsed = JSON.parse(decoder.decode(rawBytes));
  corpusBundleCache.set(url, parsed);
  return parsed;
}

async function loadPreset(key, autoRun = false) {
  const preset = PRESETS[key];
  if (!preset) return;
  const token = ++loadingPresetToken;
  currentPresetKey = key;
  crateName = preset.crateName;
  crateStatuses = new Map();

  if (preset.bundleUrl && preset.appCrate) {
    isMultiCrate = true;
    stopAnimation();
    renderCanvasTools(preset);
    clearConsole();
    resetBuildMetrics();
    setStage('Loading 14 crates.io crates (1.7 MB gz)…');
    appendLog(`Fetching real crates.io corpus bundle (${preset.bundleUrl})…`, 'info');
    runBtn.disabled = true;
    cleanBtn.disabled = true;
    try {
      const bundle = await fetchCorpusBundle(preset.bundleUrl);
      if (token !== loadingPresetToken) return;
      const appSpec = preset.appCrate;
      const appCrate = {
        id: appSpec.id,
        name: appSpec.name,
        kind: appSpec.kind,
        edition: appSpec.edition || '2024',
        root: appSpec.root,
        deps: [...(appSpec.deps || [])],
        files: { ...appSpec.files },
        collapsed: false,
        isRegistry: false,
      };
      const depCrates = bundle.crates.map((c) => ({
        id: c.id,
        name: c.name,
        version: c.version,
        kind: c.kind,
        edition: c.edition,
        root: c.root,
        deps: [...(c.deps || [])],
        cfgs: [...(c.cfgs || [])],
        check_cfgs: [...(c.check_cfgs || [])],
        env: (c.env || []).map(([k, v]) => [k, v]),
        codegen_metadata: c.codegen_metadata || '',
        cap_lints_allow: Boolean(c.cap_lints_allow),
        files: { ...c.files },
        collapsed: true,
        isRegistry: true,
      }));
      workspaceCrates = [appCrate, ...depCrates];
    } catch (err) {
      if (token !== loadingPresetToken) return;
      setStage('Bundle load failed', 'err');
      appendLog(`Failed to load ${preset.bundleUrl}: ${err instanceof Error ? err.message : String(err)}`, 'error');
      runBtn.disabled = !compilerReady;
      cleanBtn.disabled = !compilerReady;
      return;
    }
    runBtn.disabled = !compilerReady || compiling;
    cleanBtn.disabled = !compilerReady || compiling;
  } else if (preset.crates) {
    isMultiCrate = true;
    workspaceCrates = preset.crates.map((c) => ({
      id: c.id,
      name: c.name,
      kind: c.kind,
      edition: c.edition || '2024',
      root: c.root,
      deps: [...(c.deps || [])],
      files: { ...c.files },
      collapsed: false,
      isRegistry: false,
    }));
  } else {
    isMultiCrate = false;
    workspaceCrates = [
      {
        id: preset.crateName,
        name: preset.crateName,
        kind: 'cdylib',
        edition: preset.edition || '2024',
        root: preset.root,
        deps: [],
        files: { ...preset.files },
        collapsed: false,
        isRegistry: false,
      },
    ];
  }

  optSelect.value = preset.optLevel;
  const entryCrate = workspaceCrates.find((c) => c.kind === 'cdylib') || workspaceCrates[0];
  selectFile(entryCrate.id, entryCrate.root);
  renderCanvasTools(preset);
  stopAnimation();
  clearConsole();
  resetBuildMetrics();
  appendLog(`Loaded preset: ${preset.title} — ${preset.description}`, 'info');
  if (autoRun && compilerReady && !compiling) {
    triggerCompile(false);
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
        jumpToDiagnosticFile(primarySpan.file_name, primarySpan.line_start);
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
  pointerDown = false;
  previewCanvas.classList.remove('interactive');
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
  const {
    render_frame,
    canvas_ptr,
    canvas_width,
    canvas_height,
    video_fps,
    video_frame_count,
    on_pointer,
    memory,
  } = instance.exports;
  const w = canvas_width ? canvas_width() : 160;
  const h = canvas_height ? canvas_height() : 120;
  const targetFps = typeof video_fps === 'function' ? video_fps() : 0;
  const totalFrames = typeof video_frame_count === 'function' ? video_frame_count() : 0;

  previewCanvas.width = w;
  previewCanvas.height = h;
  previewCanvas.classList.toggle('interactive', typeof on_pointer === 'function');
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
  activeGuest = { render_frame, canvas_ptr, on_pointer, memory, ctx, imageData, w, h, totalFrames, targetFps };

  if (typeof on_pointer === 'function') {
    on_pointer(0, 0, 0, activeTool);
  }
  renderGuestFrame(animFrameCount);
  if (totalFrames === 0) {
    animFrameCount += 1;
  }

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

function forwardCanvasPointer(event, isDown) {
  if (!activeGuest || typeof activeGuest.on_pointer !== 'function') return;
  const rect = previewCanvas.getBoundingClientRect();
  if (rect.width <= 0 || rect.height <= 0) return;
  const x = ((event.clientX - rect.left) / rect.width) * activeGuest.w;
  const y = ((event.clientY - rect.top) / rect.height) * activeGuest.h;
  activeGuest.on_pointer(x, y, isDown ? 1 : 0, activeTool);
}

previewCanvas.addEventListener('pointerdown', (e) => {
  if (!activeGuest || typeof activeGuest.on_pointer !== 'function') return;
  pointerDown = true;
  previewCanvas.setPointerCapture(e.pointerId);
  forwardCanvasPointer(e, true);
});
previewCanvas.addEventListener('pointermove', (e) => {
  if (!pointerDown) return;
  forwardCanvasPointer(e, true);
});
previewCanvas.addEventListener('pointerup', (e) => {
  if (!pointerDown) return;
  pointerDown = false;
  forwardCanvasPointer(e, false);
});
previewCanvas.addEventListener('pointercancel', () => {
  pointerDown = false;
});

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

    if (typeof instance.exports.render_frame === 'function' && typeof instance.exports.canvas_ptr === 'function') {
      startCanvasLoop(instance, preserveFrame);
    }
  } catch (err) {
    flushAll();
    appendLog(`Runtime error: ${err instanceof Error ? err.message : String(err)}`, 'error');
  }
}

// Compiler worker lifecycle
const worker = new Worker('worker.js', { type: 'module' });

function startCompilerDownload() {
  bootOptIn.classList.add('hidden');
  bootProgressBox.classList.remove('hidden');
  bootStatus.textContent = 'Downloading & compiling compiler modules…';
  worker.postMessage({ type: 'init' });
}

worker.onmessage = async (event) => {
  const msg = event.data;
  if (msg.type === 'cache-status') {
    if (msg.manifest && msg.manifest.assets) {
      const a = msg.manifest.assets;
      const compGz = (a.analyse?.gzip_bytes || 0) + (a.emit?.gzip_bytes || 0) + (a.link?.gzip_bytes || 0);
      const sysGz = a.sysroot?.gzip_bytes || 0;
      const totalGz = compGz + sysGz;
      if (bootCompilerSize) bootCompilerSize.textContent = `${formatBytes(compGz)} gz`;
      if (bootSysrootSize) bootSysrootSize.textContent = `${formatBytes(sysGz)} gz`;
      if (bootWorkersInfo) {
        const workers = Math.min(Math.max(msg.hardwareConcurrency || 4, 2), 8);
        bootWorkersInfo.textContent = `${workers} Web Workers`;
      }
      if (totalGz > 0) {
        bootLoadBtn.textContent = `▶ Load Compiler (~${Math.round(totalGz / 1e6)} MB, cached locally)`;
      }
    }
    if (msg.cached) {
      startCompilerDownload();
    } else {
      bootProgressBox.classList.add('hidden');
      bootOptIn.classList.remove('hidden');
    }
  } else if (msg.type === 'status') {
    bootStatus.textContent = msg.text;
  } else if (msg.type === 'progress') {
    updateProgressBar(msg.label, msg.loaded, msg.total, msg.cached);
  } else if (msg.type === 'ready') {
    compilerReady = true;
    rustcBadge.textContent = `Rust ${msg.rustVersion} • browser WASM`;
    const activeW = msg.workerCount || 1;
    const defW = msg.defaultWorkerCount || activeW;
    workersBadge.textContent = `${activeW} Web Worker${activeW === 1 ? '' : 's'}`;
    if (workersSelect && workersSelect.options[0]) {
      workersSelect.options[0].textContent = `Auto (${defW})`;
    }
    cacheBadge.textContent = msg.fromCache ? 'Warm Cache API' : 'Cached locally';
    bootOverlay.classList.add('hidden');
    runBtn.disabled = false;
    cleanBtn.disabled = false;
    runBtnLabel.textContent = 'Run';
    setStage('Ready', 'ok');
    triggerCompile(false);
  } else if (msg.type === 'workers-updated') {
    const activeW = msg.workers || 1;
    workersBadge.textContent = `${activeW} Web Worker${activeW === 1 ? '' : 's'}`;
    if (!compiling && compilerReady) {
      runBtn.disabled = false;
      cleanBtn.disabled = false;
      setStage(`Pool: ${activeW} Web Worker${activeW === 1 ? '' : 's'}`, 'ok');
    }
  } else if (msg.type === 'compile-stage') {
    if (compiling) setStage(msg.text);
  } else if (msg.type === 'crate-status') {
    if (compiling) {
      crateStatuses.set(msg.crateId, { status: msg.status, detail: msg.detail || '' });
      if (isMultiCrate) renderFileList();
    }
  } else if (msg.type === 'compile-result') {
    compiling = false;
    delete document.body.dataset.compiling;
    runBtn.disabled = false;
    cleanBtn.disabled = false;
    runBtnLabel.textContent = 'Run';
    const t = msg.timings;
    const cpuMillis = t.analyseMillis + t.emitMillis + t.linkMillis;
    const speedup = t.totalMillis > 0 && cpuMillis > 0 ? cpuMillis / t.totalMillis : 1;
    const showSpeedup = speedup >= 1.1;

    wfAnalyse.textContent = t.analyseMillis > 0 ? formatDuration(t.analyseMillis) : '0 ms ⚡';
    wfEmit.textContent = t.emitMillis > 0 ? `${formatDuration(t.emitMillis)} (${t.units})` : '0 ms ⚡';
    wfLink.textContent = t.linkMillis > 0 ? formatDuration(t.linkMillis) : '0 ms ⚡';
    wfTotal.innerHTML = showSpeedup
      ? `${escapeHtml(formatDuration(t.totalMillis))}<span class="wf-speedup">${speedup.toFixed(2)}×</span>`
      : escapeHtml(formatDuration(t.totalMillis));

    if (msg.timeline) {
      renderTimeline(msg.timeline);
      if (timelineBadge) {
        if (showSpeedup) {
          timelineBadge.textContent = `${speedup.toFixed(1)}×`;
          timelineBadge.classList.remove('hidden');
        } else if (msg.timeline.cacheHits > 0) {
          timelineBadge.textContent = `⚡${msg.timeline.cacheHits}`;
          timelineBadge.classList.remove('hidden');
        } else {
          timelineBadge.textContent = '';
          timelineBadge.classList.add('hidden');
        }
      }
    }

    if (msg.diagnostics && msg.diagnostics.length > 0) {
      renderDiagnostics(msg.diagnostics);
    }

    if (msg.ok) {
      lastCompiledBytes = new Uint8Array(msg.wasmBytes);
      downloadBtn.disabled = false;
      wfSize.textContent = formatBytes(msg.wasmSizeBytes);
      renderInspector(lastCompiledBytes);
      const cacheTag = msg.timeline && msg.timeline.cacheHits > 0 ? ` · ${msg.timeline.cacheHits} cached` : '';
      const speedNote = showSpeedup ? ` (${speedup.toFixed(2)}× parallel)` : '';
      setStage(`Compiled in ${formatDuration(t.totalMillis)}${cacheTag}`, 'ok');
      const crateNote = t.crates > 1 ? `${t.crates} crates · ` : '';
      appendLog(
        `Compiled ${crateName}.wasm (${formatBytes(msg.wasmSizeBytes)}) in ${formatDuration(t.totalMillis)}${speedNote} ` +
          `[${crateNote}${formatDuration(t.analyseMillis)} analyse CPU · ${formatDuration(t.emitMillis)} emit CPU (${t.units} CGU) · ${formatDuration(t.linkMillis)} link${cacheTag}]`,
        'success'
      );
      await runCompiledWasm(lastCompiledBytes, false);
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
      cleanBtn.disabled = !compilerReady;
      runBtnLabel.textContent = 'Run';
      wfAnalyse.textContent = '—';
      wfEmit.textContent = '—';
      wfLink.textContent = '—';
      wfTotal.textContent = '—';
      wfSize.textContent = 'error';
      renderTimeline(null);
      setStage('Error', 'err');
      appendLog(`Compiler worker error: ${msg.message}`, 'error');
    }
  }
};

function triggerCompile(fresh = false) {
  if (!compilerReady || compiling) return;
  compiling = true;
  document.body.dataset.compiling = 'true';
  runBtn.disabled = true;
  cleanBtn.disabled = true;
  runBtnLabel.textContent = fresh ? 'Clean…' : 'Compiling…';
  clearConsole();
  setStage(fresh ? 'Clean rebuild (bypassing cache)…' : 'Scheduling workspace…');
  worker.postMessage({
    type: 'compile',
    crates: workspaceCrates.map((c) => ({
      id: c.id,
      name: c.name,
      kind: c.kind,
      edition: c.edition || '2024',
      root: c.root,
      deps: [...c.deps],
      cfgs: c.cfgs ? [...c.cfgs] : [],
      check_cfgs: c.check_cfgs ? [...c.check_cfgs] : [],
      env: c.env ? c.env.map(([k, v]) => [k, v]) : [],
      codegen_metadata: c.codegen_metadata || '',
      cap_lints_allow: Boolean(c.cap_lints_allow),
      files: { ...c.files },
    })),
    optLevel: optSelect.value,
    strip: stripSelect.value,
    fresh,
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
  if (compilerReady && !compiling) triggerCompile(false);
});
stripSelect.addEventListener('change', () => {
  if (compilerReady && !compiling) triggerCompile(false);
});
workersSelect.addEventListener('change', () => {
  if (!compilerReady || compiling) return;
  const count = Number(workersSelect.value) || 0;
  runBtn.disabled = true;
  cleanBtn.disabled = true;
  setStage(count > 0 ? `Sizing pool to ${count} worker${count === 1 ? '' : 's'}…` : 'Sizing worker pool…');
  worker.postMessage({ type: 'set-workers', count });
});
runBtn.addEventListener('click', () => triggerCompile(false));
cleanBtn.addEventListener('click', () => triggerCompile(true));
bootLoadBtn.addEventListener('click', startCompilerDownload);
clearConsoleBtn.addEventListener('click', clearConsole);
tabConsoleBtn.addEventListener('click', () => setOutputTab('console'));
tabTimelineBtn.addEventListener('click', () => setOutputTab('timeline'));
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
  const crate = getCrate(activeCrateId);
  if (!crate) return;
  const name = prompt(`New file path in crate "${crate.name}" (relative to crate root):`, 'src/helper.rs');
  if (!name) return;
  const cleaned = name.trim().replace(/^\/+/, '');
  if (!cleaned || cleaned in crate.files) return;
  crate.files[cleaned] = `//! ${cleaned}\n\npub fn helper() -> i32 {\n    42\n}\n`;
  selectFile(crate.id, cleaned);
});

playPauseBtn.addEventListener('click', () => {
  animPlaying = !animPlaying;
  playPauseBtn.textContent = animPlaying ? '❚❚ Pause' : '▶ Play';
  lastTickMs = performance.now();
});

resetFrameBtn.addEventListener('click', () => {
  animFrameCount = 0;
  renderGuestFrame(0);
  if (activeGuest && activeGuest.totalFrames === 0) {
    animFrameCount = 1;
  }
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
    triggerCompile(false);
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

function applyTheme(theme) {
  if (theme === 'sumi') {
    document.documentElement.dataset.theme = 'sumi';
    if (themeToggleBtn) themeToggleBtn.textContent = '☀ Washi';
  } else {
    delete document.documentElement.dataset.theme;
    if (themeToggleBtn) themeToggleBtn.textContent = '☾ Sumi';
  }
}

try {
  applyTheme(localStorage.getItem('sabi-theme') || 'washi');
} catch {
  applyTheme('washi');
}

if (themeToggleBtn) {
  themeToggleBtn.addEventListener('click', () => {
    const next = document.documentElement.dataset.theme === 'sumi' ? 'washi' : 'sumi';
    applyTheme(next);
    try {
      localStorage.setItem('sabi-theme', next);
    } catch {
      // Ignore storage errors in private browsing modes.
    }
  });
}

// Initialize default flagship preset and check browser cache before downloading
loadPreset('elementia', false);
worker.postMessage({ type: 'check-cache' });
