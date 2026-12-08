// Parallel browser build coordinator for sabi.
// Orchestrates a Web Worker pool running analyse.wasm, emit.wasm, and link.wasm with:
// - Multi-crate DAG scheduling & priority ordering (link > analyse > emit, critical-path first)
// - Tier 1 .rmeta pipelining (dependents start analyse as soon as upstream analyse finishes)
// - Parallel emit.wasm CGU fan-out across Web Workers
// - Content-addressed memoization across incremental rebuilds

import { WasiInstance, WasiExit } from './wasi.js';

const CACHE_NAME = 'sabi-assets-v1';
const LEGACY_CACHE_NAMES = ['wasm-rustc-assets-v1', 'wasm-rustc-assets-v2', 'wasm-rustc-assets-v3'];

function assetCacheKey(asset) {
  return asset.digest ? `${asset.path}?d=${asset.digest}` : asset.path;
}

const encoder = new TextEncoder();
const decoder = new TextDecoder();

let manifest = null;
let codec = null;
let analyseModule = null;
let emitModule = null;
let linkModule = null;
let librarySetDigestHex = null;
let librarySetDigestBytes = null;
let sysrootDigests = new Set();

const storeMap = new Map(); // hexDigest -> Uint8Array (framed artifact bytes)
const memoMap = new Map(); // `${role}:${inputDigestHex}` -> { resultDigest, resultBytes }

// Worker pool state
let poolWorkers = []; // { id, worker, busy, knownDigests: Set<string> }
let activeWorkerLimit = 1;
let defaultWorkerCount = 4;
let nextJobId = 1;
const activeJobs = new Map(); // jobId -> { resolve, reject, workerSlot }
const readyQueue = []; // { priority, seq, role, inputDigestHex, neededDigests, resolve, reject }
let queueSeq = 0;

function supportsWasmExceptions() {
  const probe = new Uint8Array([
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00,
    0x01, 0x04, 0x01, 0x60, 0x00, 0x00,
    0x0d, 0x03, 0x01, 0x00, 0x00,
  ]);
  return WebAssembly.validate(probe);
}

function bytesToHex(bytes) {
  let out = '';
  for (let i = 0; i < bytes.length; i++) {
    out += bytes[i].toString(16).padStart(2, '0');
  }
  return out;
}

function hexToBytes(hex) {
  const out = new Uint8Array(hex.length / 2);
  for (let i = 0; i < out.length; i++) {
    out[i] = parseInt(hex.slice(i * 2, i * 2 + 2), 16);
  }
  return out;
}

async function fetchManifest() {
  if (manifest) return manifest;
  const mRes = await fetch('assets/manifest.json', { cache: 'no-cache' });
  if (!mRes.ok) throw new Error(`Failed to fetch manifest.json: HTTP ${mRes.status}`);
  manifest = await mRes.json();
  return manifest;
}

async function checkCacheStatus() {
  if (!supportsWasmExceptions()) {
    postMessage({
      type: 'error',
      fatal: true,
      message:
        'This browser does not support WebAssembly Exception Handling (exnref / try_table), required by analyse.wasm. Please use Chrome/Edge 137+, Firefox 131+, or Safari 18.4+.',
    });
    return;
  }
  const m = await fetchManifest();
  let allCached = false;
  try {
    const cache = await caches.open(CACHE_NAME);
    const urls = [
      assetCacheKey(m.assets.sysroot),
      assetCacheKey(m.assets.emit),
      assetCacheKey(m.assets.link),
      assetCacheKey(m.assets.analyse),
    ];
    const matches = await Promise.all(urls.map((u) => cache.match(u)));
    allCached = matches.every(Boolean);
  } catch {
    allCached = false;
  }
  postMessage({
    type: 'cache-status',
    cached: allCached,
    manifest: m,
    hardwareConcurrency: navigator.hardwareConcurrency || 4,
  });
}

async function pruneStaleAssetCaches(currentKeys) {
  try {
    await Promise.all(LEGACY_CACHE_NAMES.map((name) => caches.delete(name)));
    const cache = await caches.open(CACHE_NAME);
    const keep = new Set(currentKeys.map((k) => new URL(k, self.location.href).href));
    const existing = await cache.keys();
    await Promise.all(existing.filter((req) => !keep.has(req.url)).map((req) => cache.delete(req)));
  } catch {
    // Ignore cache API unavailability.
  }
}

async function fetchCachedBytes(asset, label, onProgress) {
  const url = asset.path;
  const cacheKey = assetCacheKey(asset);
  let cache = null;
  try {
    cache = await caches.open(CACHE_NAME);
  } catch {
    cache = null;
  }

  const response = cache ? await cache.match(cacheKey) : null;
  const fromCache = Boolean(response);

  if (!response) {
    const partUrls = Array.isArray(asset.parts) && asset.parts.length > 0 ? asset.parts : [url];
    const total = asset.gzip_bytes || 0;
    const chunks = [];
    let received = 0;
    for (const partUrl of partUrls) {
      const fetched = await fetch(partUrl, { cache: 'no-cache' });
      if (!fetched.ok) {
        throw new Error(`Failed to fetch ${partUrl}: HTTP ${fetched.status}`);
      }
      const expectedTotal = total || Number(fetched.headers.get('content-length')) || 0;
      const reader = fetched.body.getReader();
      while (true) {
        const { done, value } = await reader.read();
        if (done) break;
        chunks.push(value);
        received += value.length;
        if (onProgress) onProgress(label, received, expectedTotal, false);
      }
    }
    const blob = new Blob(chunks, { type: 'application/octet-stream' });
    if (cache) {
      try {
        await cache.put(cacheKey, new Response(blob));
      } catch {
        // Ignore quota errors; keep running in memory.
      }
    }
    const raw = new Uint8Array(await blob.arrayBuffer());
    return { bytes: raw, fromCache: false };
  }

  const raw = new Uint8Array(await response.arrayBuffer());
  if (onProgress) onProgress(label, raw.length, raw.length, true);
  return { bytes: raw, fromCache };
}

async function gunzip(bytes) {
  const ds = new DecompressionStream('gzip');
  const stream = new Blob([bytes]).stream().pipeThrough(ds);
  return new Uint8Array(await new Response(stream).arrayBuffer());
}

function callCodec(fnName, inputBytes) {
  const { alloc, dealloc, result_ptr, result_len, memory } = codec.exports;
  const ptr = alloc(inputBytes.length);
  new Uint8Array(memory.buffer, ptr, inputBytes.length).set(inputBytes);
  const rc = codec.exports[fnName](ptr, inputBytes.length);
  dealloc(ptr, inputBytes.length);
  const rPtr = result_ptr();
  const rLen = result_len();
  const out = new Uint8Array(memory.buffer, rPtr, rLen).slice();
  if (rc !== 0) {
    throw new Error(`codec.${fnName} failed: ${decoder.decode(out)}`);
  }
  return out;
}

function codecHashHex(bytes) {
  return decoder.decode(callCodec('hash_blake3', bytes));
}

function encodeBinStr(parts, str) {
  const bytes = encoder.encode(str);
  const hdr = new Uint8Array(4);
  new DataView(hdr.buffer).setUint32(0, bytes.length, true);
  parts.push(hdr, bytes);
}

function encodeBinBytes(parts, bytes) {
  const hdr = new Uint8Array(4);
  new DataView(hdr.buffer).setUint32(0, bytes.length, true);
  parts.push(hdr, bytes);
}

function encodeBinU32(parts, value) {
  const hdr = new Uint8Array(4);
  new DataView(hdr.buffer).setUint32(0, value >>> 0, true);
  parts.push(hdr);
}

function concatUint8(parts) {
  let len = 0;
  for (const p of parts) len += p.length;
  const out = new Uint8Array(len);
  let off = 0;
  for (const p of parts) {
    out.set(p, off);
    off += p.length;
  }
  return out;
}

function ingestPackedArtifacts(buf, offset) {
  const dv = new DataView(buf.buffer, buf.byteOffset, buf.byteLength);
  const count = dv.getUint32(offset, true);
  let cursor = offset + 4;
  const digests = [];
  for (let i = 0; i < count; i++) {
    const digestHex = bytesToHex(buf.subarray(cursor, cursor + 32));
    cursor += 32;
    const len = dv.getUint32(cursor, true);
    cursor += 4;
    const framed = buf.slice(cursor, cursor + len);
    cursor += len;
    storeMap.set(digestHex, framed);
    digests.push(digestHex);
  }
  return digests;
}

function unpackSysrootBundle(bundleBytes) {
  const magic = decoder.decode(bundleBytes.subarray(0, 4));
  if (magic !== 'WRB1') {
    throw new Error(`Invalid sysroot bundle magic: ${magic}`);
  }
  librarySetDigestBytes = bundleBytes.slice(4, 36);
  librarySetDigestHex = bytesToHex(librarySetDigestBytes);
  const digests = ingestPackedArtifacts(bundleBytes, 36);
  sysrootDigests = new Set(digests);
}

// Fallback single-threaded runner if nested Web Workers are unavailable.
function runLocalProgram(role, inputBytes) {
  const wasmModule = role === 'analyse' ? analyseModule : role === 'emit' ? emitModule : linkModule;
  const wasi = new WasiInstance({ inputBytes, storeMap });
  const instance = new WebAssembly.Instance(wasmModule, wasi.imports());
  wasi.attachMemory(instance.exports.memory);

  let exitCode = 0;
  const t0 = performance.now();
  try {
    instance.exports._start();
  } catch (err) {
    if (err instanceof WasiExit) {
      exitCode = err.code;
    } else {
      const stderrText = decoder.decode(wasi.getStderr());
      throw new Error(`${err.message}${stderrText ? `\n${stderrText}` : ''}`);
    }
  }
  const wallMillis = Math.max(1, Math.round(performance.now() - t0));
  const stderrBytes = wasi.getStderr();
  if (exitCode !== 0) {
    const detail = decoder.decode(stderrBytes).trim();
    throw new Error(`${role}.wasm exited with status ${exitCode}${detail ? `: ${detail}` : ''}`);
  }

  for (const [name, bytes] of wasi.getStagedEntries()) {
    storeMap.set(name, bytes);
  }
  const resultBytes = wasi.getResultBytes();
  if (!resultBytes) {
    const detail = decoder.decode(stderrBytes).trim();
    throw new Error(`${role}.wasm wrote no /out/result${detail ? `: ${detail}` : ''}`);
  }
  const resultDigest = codecHashHex(resultBytes);
  storeMap.set(resultDigest, resultBytes);

  return {
    resultDigest,
    resultBytes,
    wallMillis,
    workerId: 0,
    stderrText: decoder.decode(stderrBytes),
  };
}

async function ensureWorkerPoolSize(targetCount) {
  if (typeof Worker === 'undefined' || targetCount <= 0) {
    return;
  }
  if (poolWorkers.length >= targetCount) {
    return;
  }
  const sysrootEntries = [];
  for (const digest of sysrootDigests) {
    const bytes = storeMap.get(digest);
    if (bytes) sysrootEntries.push([digest, bytes]);
  }
  const modules = { analyse: analyseModule, emit: emitModule, link: linkModule };
  const readyPromises = [];
  const newSlots = [];

  for (let i = poolWorkers.length; i < targetCount; i++) {
    const worker = new Worker(new URL('./task-worker.js', import.meta.url), { type: 'module' });
    const slot = {
      id: i,
      worker,
      busy: false,
      knownDigests: new Set(sysrootDigests),
    };
    newSlots.push(slot);

    const readyPromise = new Promise((resolve, reject) => {
      const onInitMsg = (event) => {
        if (event.data && event.data.type === 'ready') {
          worker.removeEventListener('message', onInitMsg);
          worker.removeEventListener('error', onInitErr);
          worker.addEventListener('message', (e) => handleSubWorkerMessage(slot, e.data));
          worker.addEventListener('error', (err) => handleSubWorkerCrash(slot, err));
          resolve();
        }
      };
      const onInitErr = (err) => {
        worker.removeEventListener('message', onInitMsg);
        reject(new Error(err.message || 'Sub-worker init failed'));
      };
      worker.addEventListener('message', onInitMsg);
      worker.addEventListener('error', onInitErr);
    });
    readyPromises.push(readyPromise);
    worker.postMessage({ type: 'init', workerId: i, modules, sysrootEntries });
  }

  await Promise.all(readyPromises);
  poolWorkers = poolWorkers.concat(newSlots);
}

function handleSubWorkerCrash(slot, err) {
  slot.busy = false;
  for (const [jobId, pending] of activeJobs.entries()) {
    if (pending.workerSlot === slot) {
      activeJobs.delete(jobId);
      pending.reject(new Error(err.message || `Sub-worker ${slot.id} crashed`));
    }
  }
  pumpReadyQueue();
}

function handleSubWorkerMessage(slot, msg) {
  const pending = activeJobs.get(msg.jobId);
  if (!pending) return;
  activeJobs.delete(msg.jobId);
  slot.busy = false;

  if (msg.type === 'done') {
    for (const [name, bytes] of msg.staged) {
      storeMap.set(name, bytes);
      slot.knownDigests.add(name);
    }
    const resultDigest = codecHashHex(msg.resultBytes);
    storeMap.set(resultDigest, msg.resultBytes);
    slot.knownDigests.add(resultDigest);
    pending.resolve({
      resultDigest,
      resultBytes: msg.resultBytes,
      wallMillis: msg.wallMillis,
      workerId: slot.id,
      stderrText: msg.stderrText,
    });
  } else {
    pending.reject(new Error(msg.message || `Sub-worker ${slot.id} failed`));
  }

  pumpReadyQueue();
}

function pumpReadyQueue() {
  if (readyQueue.length === 0 || poolWorkers.length === 0) return;

  // Priority descending, then FIFO sequence ascending.
  readyQueue.sort((a, b) => b.priority - a.priority || a.seq - b.seq);

  const limit = Math.min(Math.max(1, activeWorkerLimit), poolWorkers.length);
  for (let i = 0; i < limit; i++) {
    const slot = poolWorkers[i];
    if (slot.busy || readyQueue.length === 0) continue;
    const job = readyQueue.shift();
    slot.busy = true;

    const inputBytes = storeMap.get(job.inputDigestHex);
    if (!inputBytes) {
      slot.busy = false;
      job.reject(new Error(`Missing artifact ${job.inputDigestHex} for ${job.role}`));
      continue;
    }

    const extraArtifacts = [];
    for (const digest of job.neededDigests) {
      if (!slot.knownDigests.has(digest)) {
        const bytes = storeMap.get(digest);
        if (bytes) {
          extraArtifacts.push([digest, bytes]);
          slot.knownDigests.add(digest);
        }
      }
    }

    const jobId = nextJobId++;
    activeJobs.set(jobId, {
      resolve: job.resolve,
      reject: job.reject,
      workerSlot: slot,
    });

    slot.worker.postMessage({
      type: 'run',
      jobId,
      role: job.role,
      inputBytes,
      extraArtifacts,
    });
  }
}

function scheduleProgram(role, inputDigestHex, neededDigests, priority, fresh) {
  const memoKey = `${role}:${inputDigestHex}`;
  if (!fresh && memoMap.has(memoKey)) {
    const hit = memoMap.get(memoKey);
    if (storeMap.has(hit.resultDigest)) {
      return Promise.resolve({
        resultDigest: hit.resultDigest,
        resultBytes: hit.resultBytes,
        wallMillis: 0,
        workerId: -1,
        cached: true,
        stderrText: '',
      });
    }
  }

  if (poolWorkers.length === 0) {
    return Promise.resolve().then(() => {
      const res = runLocalProgram(role, storeMap.get(inputDigestHex));
      memoMap.set(memoKey, { resultDigest: res.resultDigest, resultBytes: res.resultBytes });
      return { ...res, cached: false };
    });
  }

  return new Promise((resolve, reject) => {
    readyQueue.push({
      priority,
      seq: queueSeq++,
      role,
      inputDigestHex,
      neededDigests,
      resolve: (res) => {
        memoMap.set(memoKey, { resultDigest: res.resultDigest, resultBytes: res.resultBytes });
        resolve({ ...res, cached: false });
      },
      reject,
    });
    pumpReadyQueue();
  });
}

async function init() {
  if (!supportsWasmExceptions()) {
    postMessage({
      type: 'error',
      fatal: true,
      message:
        'This browser does not support WebAssembly Exception Handling (exnref / try_table), required by analyse.wasm. Please use Chrome/Edge 137+, Firefox 131+, or Safari 18.4+.',
    });
    return;
  }

  postMessage({ type: 'status', stage: 'manifest', text: 'Loading compiler manifest…' });
  const m = await fetchManifest();

  const onProgress = (label, loaded, total, cached) => {
    postMessage({ type: 'progress', label, loaded, total, cached });
  };

  // Fetch tiny codec.wasm fresh so codec ABI stays in sync with worker.js.
  const codecFetched = await fetch(`${m.assets.codec.path}?v=3`, { cache: 'no-cache' });
  if (!codecFetched.ok) {
    throw new Error(`Failed to fetch ${m.assets.codec.path}: HTTP ${codecFetched.status}`);
  }
  const codecBytes = new Uint8Array(await codecFetched.arrayBuffer());
  onProgress('codec.wasm', codecBytes.length, codecBytes.length, false);
  const instantiatedCodec = await WebAssembly.instantiate(codecBytes);
  codec = instantiatedCodec.instance;

  await pruneStaleAssetCaches([
    assetCacheKey(m.assets.sysroot),
    assetCacheKey(m.assets.emit),
    assetCacheKey(m.assets.link),
    assetCacheKey(m.assets.analyse),
  ]);

  const [sysrootGz, emitGz, linkGz, analyseGz] = await Promise.all([
    fetchCachedBytes(m.assets.sysroot, 'sysroot (std)', onProgress),
    fetchCachedBytes(m.assets.emit, 'emit.wasm', onProgress),
    fetchCachedBytes(m.assets.link, 'link.wasm', onProgress),
    fetchCachedBytes(m.assets.analyse, 'analyse.wasm', onProgress),
  ]);

  postMessage({ type: 'status', stage: 'compile', text: 'Decompressing & compiling WebAssembly modules…' });

  const [sysrootRaw, emitRaw, linkRaw, analyseRaw] = await Promise.all([
    gunzip(sysrootGz.bytes),
    gunzip(emitGz.bytes),
    gunzip(linkGz.bytes),
    gunzip(analyseGz.bytes),
  ]);

  unpackSysrootBundle(sysrootRaw);

  [emitModule, linkModule, analyseModule] = await Promise.all([
    WebAssembly.compile(emitRaw),
    WebAssembly.compile(linkRaw),
    WebAssembly.compile(analyseRaw),
  ]);

  const cores = navigator.hardwareConcurrency || 4;
  defaultWorkerCount = Math.min(Math.max(cores, 2), 8);
  activeWorkerLimit = defaultWorkerCount;
  postMessage({ type: 'status', stage: 'pool', text: `Starting ${activeWorkerLimit} parallel Web Workers…` });
  try {
    await ensureWorkerPoolSize(activeWorkerLimit);
  } catch {
    poolWorkers = [];
    activeWorkerLimit = 1;
  }

  const allCached = sysrootGz.fromCache && emitGz.fromCache && linkGz.fromCache && analyseGz.fromCache;
  postMessage({
    type: 'ready',
    rustVersion: m.rust_version,
    rustCommit: m.rust_commit,
    sysrootArtifacts: m.sysroot_artifacts,
    fromCache: allCached,
    workerCount: Math.max(1, Math.min(activeWorkerLimit, poolWorkers.length || 1)),
    defaultWorkerCount,
    hardwareConcurrency: cores,
  });
}

// Runtime prelude injected transparently when a single-crate REPL defines `fn main()`.
function buildPlaygroundRuntimeSource(rootFile, injectedLine) {
  return `#![allow(dead_code, unused_macros)]

#[link(wasm_import_module = "env")]
unsafe extern "C" {
    fn host_write(stream: u32, ptr: *const u8, len: usize);
}

pub fn __write(stream: u32, text: &str) {
    // SAFETY: host_write reads valid UTF-8 from WASM linear memory synchronously.
    unsafe { host_write(stream, text.as_ptr(), text.len()) };
}

pub fn __adjust_line(file: &str, line: u32) -> u32 {
    if file == ${JSON.stringify(rootFile)} && line > ${injectedLine} {
        line - 1
    } else {
        line
    }
}

pub fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let msg = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "explicit panic".to_string()
        };
        if let Some(loc) = info.location() {
            let line = __adjust_line(loc.file(), loc.line());
            __write(2, &format!("panicked at {}:{}:{}: {msg}\\n", loc.file(), line, loc.column()));
        } else {
            __write(2, &format!("panicked: {msg}\\n"));
        }
    }));
}

macro_rules! print {
    ($($arg:tt)*) => { $crate::__pg_rt::__write(0, &format!($($arg)*)) };
}

macro_rules! println {
    () => { $crate::__pg_rt::__write(0, "\\n") };
    ($($arg:tt)*) => { $crate::__pg_rt::__write(0, &format!("{}\\n", format_args!($($arg)*))) };
}

macro_rules! eprint {
    ($($arg:tt)*) => { $crate::__pg_rt::__write(1, &format!($($arg)*)) };
}

macro_rules! eprintln {
    () => { $crate::__pg_rt::__write(1, "\\n") };
    ($($arg:tt)*) => { $crate::__pg_rt::__write(1, &format!("{}\\n", format_args!($($arg)*))) };
}

macro_rules! dbg {
    () => {{
        let line = $crate::__pg_rt::__adjust_line(file!(), line!());
        $crate::__pg_rt::__write(1, &format!("[{}:{}:{}]\\n", file!(), line, column!()));
    }};
    ($val:expr $(,)?) => {
        match $val {
            tmp => {
                let line = $crate::__pg_rt::__adjust_line(file!(), line!());
                $crate::__pg_rt::__write(
                    1,
                    &format!("[{}:{}:{}] {} = {:#?}\\n", file!(), line, column!(), stringify!($val), &tmp),
                );
                tmp
            }
        }
    };
    ($($val:expr),+ $(,)?) => {
        ($(dbg!($val)),+,)
    };
}

#[unsafe(no_mangle)]
pub extern "C" fn __pg_main() {
    install_panic_hook();
    crate::main();
}
`;
}

function findPreludeInsertLine(source) {
  const lines = source.split('\n');
  let i = 0;
  let inBlockComment = false;
  while (i < lines.length) {
    const trimmed = lines[i].trim();
    if (inBlockComment) {
      if (trimmed.includes('*/')) inBlockComment = false;
      i += 1;
      continue;
    }
    if (trimmed === '' || trimmed.startsWith('//!')) {
      i += 1;
      continue;
    }
    if (trimmed.startsWith('/*')) {
      if (!trimmed.includes('*/')) inBlockComment = true;
      i += 1;
      continue;
    }
    if (trimmed.startsWith('#![')) {
      let depth = 0;
      while (i < lines.length) {
        for (const ch of lines[i]) {
          if (ch === '[') depth += 1;
          else if (ch === ']') depth -= 1;
        }
        i += 1;
        if (depth <= 0) break;
      }
      continue;
    }
    break;
  }
  return i;
}

function prepareMainWrapper(files, root, crateType) {
  if (crateType !== 'cdylib') return { files, injectedLine: null };
  const rootSrc = files[root];
  if (typeof rootSrc !== 'string') return { files, injectedLine: null };
  const hasMain = /(?:^|\n)\s*(?:pub\s+)?fn\s+main\s*\(/.test(rootSrc);
  const hasCustomExports = /\bextern\s+"C"\s+fn\s+(?:main_run|render_frame|__pg_main)\b/.test(rootSrc);
  if (!hasMain || hasCustomExports) return { files, injectedLine: null };

  const insertIdx = findPreludeInsertLine(rootSrc);
  const injectedLine = insertIdx + 1;
  const lines = rootSrc.split('\n');
  lines.splice(insertIdx, 0, '#[macro_use] mod __pg_rt;');

  const dir = root.includes('/') ? root.slice(0, root.lastIndexOf('/') + 1) : '';
  const rtPath = `${dir}__pg_rt.rs`;

  return {
    files: {
      ...files,
      [root]: lines.join('\n'),
      [rtPath]: buildPlaygroundRuntimeSource(root, injectedLine),
    },
    injectedLine,
  };
}

function adjustDiagnosticLines(diagnostics, root, injectedLine, filePrefix = '') {
  const adjustSpan = (span) => {
    if (!span) return span;
    const next = { ...span };
    if (injectedLine && next.file_name === root) {
      if (next.line_start > injectedLine) next.line_start -= 1;
      if (next.line_end > injectedLine) next.line_end -= 1;
    }
    if (filePrefix && next.file_name && !next.file_name.startsWith(filePrefix)) {
      next.file_name = `${filePrefix}${next.file_name}`;
    }
    return next;
  };
  return diagnostics.map((diag) => ({
    ...diag,
    spans: (diag.spans || []).map(adjustSpan),
    children: diag.children ? adjustDiagnosticLines(diag.children, root, injectedLine, filePrefix) : diag.children,
  }));
}

function readDiagnostics(digestHex) {
  const framed = storeMap.get(digestHex);
  if (!framed) return [];
  const raw = decoder.decode(callCodec('unpack_diagnostics', framed));
  if (!raw.trim()) return [];
  return raw
    .split('\n')
    .filter((line) => line.trim().length > 0)
    .map((line) => {
      try {
        return JSON.parse(line);
      } catch {
        return { level: 'error', message: line, rendered: line, spans: [] };
      }
    });
}

function buildLibrarySetArtifact(addedLibs) {
  if (addedLibs.length === 0) {
    return {
      digestHex: librarySetDigestHex,
      digestBytes: librarySetDigestBytes,
      createdDigests: [],
    };
  }
  const parts = [];
  encodeBinBytes(parts, storeMap.get(librarySetDigestHex));
  encodeBinU32(parts, addedLibs.length);
  for (const lib of addedLibs) {
    encodeBinStr(parts, lib.crateName);
    encodeBinStr(parts, lib.externName || '');
    parts.push(hexToBytes(lib.metadataDigestHex));
    const objs = lib.objectDigests || [];
    encodeBinU32(parts, objs.length);
    for (const objHex of objs) {
      parts.push(hexToBytes(objHex));
    }
  }
  const packed = callCodec('pack_library_set', concatUint8(parts));
  const digestBytes = packed.slice(0, 32);
  const digestHex = bytesToHex(digestBytes);
  const createdDigests = ingestPackedArtifacts(packed, 32);
  return { digestHex, digestBytes, createdDigests };
}

function depIdOf(dep) {
  return typeof dep === 'string' ? dep : dep.id;
}

function depExternNameOf(dep, depCrate) {
  if (typeof dep === 'object' && dep.extern_name) return dep.extern_name;
  return depCrate ? depCrate.name : depIdOf(dep);
}

function crateSourceBytes(crate) {
  let total = 0;
  for (const content of Object.values(crate.files || {})) {
    total += content.length;
  }
  return total;
}

function computeCriticalPriorities(crates) {
  const byId = new Map(crates.map((c) => [c.id, c]));
  const dependents = new Map(crates.map((c) => [c.id, []]));
  const sizeWeight = new Map();
  for (const c of crates) {
    sizeWeight.set(c.id, Math.max(1, Math.ceil(crateSourceBytes(c) / 16384)));
    for (const dep of c.deps || []) {
      const depId = depIdOf(dep);
      if (dependents.has(depId)) dependents.get(depId).push(c.id);
    }
  }
  const memo = new Map();
  const weight = (id) => {
    if (memo.has(id)) return memo.get(id);
    const own = sizeWeight.get(id) || 1;
    let bestChild = 0;
    for (const dep of dependents.get(id) || []) {
      bestChild = Math.max(bestChild, weight(dep));
    }
    const score = own + bestChild;
    memo.set(id, score);
    return score;
  };
  const out = new Map();
  for (const c of crates) {
    out.set(c.id, weight(c.id));
  }
  const transitive = new Map();
  const collect = (id, acc) => {
    const c = byId.get(id);
    if (!c) return;
    for (const dep of c.deps || []) {
      const depId = depIdOf(dep);
      if (!acc.has(depId)) {
        acc.add(depId);
        collect(depId, acc);
      }
    }
  };
  for (const c of crates) {
    const set = new Set();
    collect(c.id, set);
    transitive.set(c.id, Array.from(set));
  }
  return { priorities: out, transitive };
}

async function compileWorkspace({ crates, optLevel, strip, fresh }) {
  const tStart = performance.now();
  const { priorities, transitive } = computeCriticalPriorities(crates);
  const byId = new Map(crates.map((c) => [c.id, c]));
  const rootCrate = crates.find((c) => c.kind === 'cdylib') || crates[crates.length - 1];
  const isMultiCrate = crates.length > 1;

  const events = [];
  const allDiagnostics = [];
  const crateState = new Map();
  let cacheHits = 0;
  let totalTasks = 0;
  let totalUnits = 0;
  let analyseCpuMillis = 0;
  let emitCpuMillis = 0;
  let linkCpuMillis = 0;
  let failedStage = null;

  for (const c of crates) {
    let resolveMeta;
    let rejectMeta;
    let resolveObjs;
    let rejectObjs;
    const metaReady = new Promise((res, rej) => {
      resolveMeta = res;
      rejectMeta = rej;
    });
    const objectsReady = new Promise((res, rej) => {
      resolveObjs = res;
      rejectObjs = rej;
    });
    // Prevent unhandled rejection noise if an upstream crate fails.
    metaReady.catch(() => {});
    objectsReady.catch(() => {});
    crateState.set(c.id, {
      spec: c,
      metaReady,
      resolveMeta,
      rejectMeta,
      objectsReady,
      resolveObjs,
      rejectObjs,
      metadataDigestHex: null,
      analyseResultBytes: null,
      optionsDigestBytes: null,
      objectDigests: [],
      pipelined: false,
    });
  }

  const reportCrateStatus = (crateId, status, detail = '') => {
    postMessage({ type: 'crate-status', crateId, status, detail });
  };

  for (const c of crates) {
    reportCrateStatus(c.id, (c.deps || []).length === 0 ? 'queued' : 'waiting');
  }

  // Launch every crate asynchronously; dependencies synchronize on `metaReady` (Tier 1 .rmeta pipelining!).
  const effectiveWorkers = Math.max(1, Math.min(activeWorkerLimit, poolWorkers.length || 1));

  const cratePromises = crates.map(async (c) => {
    const st = crateState.get(c.id);
    const transDeps = transitive.get(c.id) || [];
    const directExterns = new Map();
    for (const dep of c.deps || []) {
      const depId = depIdOf(dep);
      directExterns.set(depId, depExternNameOf(dep, byId.get(depId)));
    }

    // Wait ONLY for upstream `.rmeta` (NOT upstream emit objects!).
    if (transDeps.length > 0) {
      await Promise.all(transDeps.map((depId) => crateState.get(depId).metaReady));
    }

    // Check if any upstream emit is still in flight (to tag pipelining in the Gantt timeline!).
    const pipelined = transDeps.some((depId) => crateState.get(depId).objectDigests.length === 0);
    st.pipelined = pipelined;

    const addedForAnalyse = transDeps.map((depId) => {
      const depSt = crateState.get(depId);
      return {
        crateName: depSt.spec.name,
        externName: directExterns.get(depId) || '',
        metadataDigestHex: depSt.metadataDigestHex,
        objectDigests: [], // Empty objects -> Tier 1 .rmeta pipelining!
      };
    });
    const analyseLibSet = buildLibrarySetArtifact(addedForAnalyse);

    const { files: effectiveFiles, injectedLine } = prepareMainWrapper(c.files, c.root, c.kind);
    const parts = [];
    encodeBinStr(parts, c.root);
    encodeBinStr(parts, c.name);
    encodeBinStr(parts, c.kind);
    encodeBinStr(parts, c.edition || '2024');
    encodeBinStr(parts, optLevel);
    parts.push(analyseLibSet.digestBytes);
    const entries = Object.entries(effectiveFiles).sort((a, b) => (a[0] < b[0] ? -1 : 1));
    encodeBinU32(parts, entries.length);
    let sourceBytes = 0;
    for (const [path, fileText] of entries) {
      sourceBytes += fileText.length;
      encodeBinStr(parts, path);
      encodeBinBytes(parts, encoder.encode(fileText));
    }
    const extraCodegen = [];
    if (c.codegen_metadata) {
      extraCodegen.push(`metadata=${c.codegen_metadata}`);
    }
    if (c.kind === 'cdylib' && strip && strip !== 'none') {
      extraCodegen.push(`strip=${strip}`);
    }
    if (effectiveWorkers > 1 && (!isMultiCrate || sourceBytes >= 250000)) {
      // Fan out CGUs across Web Workers on single-crate presets and large crates in workspaces.
      extraCodegen.push(`codegen-units=${Math.min(4, effectiveWorkers)}`);
    }
    encodeBinU32(parts, extraCodegen.length);
    for (const flag of extraCodegen) {
      encodeBinStr(parts, flag);
    }

    const cfgs = c.cfgs || [];
    const checkCfgs = c.check_cfgs || [];
    const envVars = c.env || [];
    const capLints = c.cap_lints_allow ? 1 : 0;
    if (cfgs.length > 0 || checkCfgs.length > 0 || envVars.length > 0 || capLints > 0) {
      encodeBinU32(parts, cfgs.length);
      for (const cfg of cfgs) encodeBinStr(parts, cfg);
      encodeBinU32(parts, checkCfgs.length);
      for (const chk of checkCfgs) encodeBinStr(parts, chk);
      encodeBinU32(parts, envVars.length);
      for (const [k, v] of envVars) {
        encodeBinStr(parts, k);
        encodeBinStr(parts, v);
      }
      encodeBinU32(parts, capLints);
    }

    const packed = callCodec('pack_analyse_input', concatUint8(parts));
    const analyseInputDigestHex = bytesToHex(packed.subarray(0, 32));
    st.optionsDigestBytes = packed.slice(32, 64);
    const packedDigests = ingestPackedArtifacts(packed, 64);

    // Collect all non-sysroot artifacts needed by analyse.wasm for this crate.
    const neededForAnalyse = [...packedDigests, ...analyseLibSet.createdDigests];
    for (const depId of transDeps) {
      neededForAnalyse.push(crateState.get(depId).metadataDigestHex);
    }

    reportCrateStatus(c.id, 'analysing');
    postMessage({
      type: 'compile-stage',
      stage: 'analyse',
      text: isMultiCrate
        ? `Analysing ${c.name}${pipelined ? ' (.rmeta pipelined)' : ''}…`
        : 'Running analyse.wasm (rustc 1.100.1)…',
    });

    const analyseStart = Math.round(performance.now() - tStart);
    const analysePriority = 200 + (priorities.get(c.id) || 1);
    totalTasks += 1;
    const analyseRun = await scheduleProgram('analyse', analyseInputDigestHex, neededForAnalyse, analysePriority, fresh);
    const analyseEnd = Math.round(performance.now() - tStart);
    if (analyseRun.cached) cacheHits += 1;
    analyseCpuMillis += analyseRun.wallMillis;

    events.push({
      crateId: c.id,
      crateName: c.name,
      role: 'analyse',
      label: `${c.name} analyse`,
      workerId: analyseRun.workerId,
      startMillis: analyseStart,
      endMillis: Math.max(analyseStart + 1, analyseEnd),
      wallMillis: analyseRun.wallMillis,
      cached: analyseRun.cached,
      pipelined,
    });

    const analyseJson = JSON.parse(decoder.decode(callCodec('unpack_analyse_result', analyseRun.resultBytes)));
    const filePrefix = isMultiCrate ? `${c.id}/` : '';
    const diags = adjustDiagnosticLines(readDiagnostics(analyseJson.diagnostics), c.root, injectedLine, filePrefix);
    for (const d of diags) allDiagnostics.push(d);

    if (analyseJson.outcome !== 'compiled') {
      failedStage = 'analyse';
      reportCrateStatus(c.id, 'error');
      const err = new Error(`analyse failed for ${c.name}`);
      st.rejectMeta(err);
      st.rejectObjs(err);
      throw err;
    }

    st.metadataDigestHex = analyseJson.metadata;
    st.analyseResultBytes = analyseRun.resultBytes;

    // TIER 1 .RMETA PIPELINING: unblock all dependents IMMEDIATELY before running emit.wasm!
    st.resolveMeta(st.metadataDigestHex);

    const unitDigests = analyseJson.units || [];
    totalUnits += unitDigests.length;
    reportCrateStatus(c.id, analyseRun.cached ? 'cached' : 'emitting', `${unitDigests.length} CGU`);
    postMessage({
      type: 'compile-stage',
      stage: 'emit',
      text: `Emitting ${c.name} (${unitDigests.length} CGU${unitDigests.length === 1 ? '' : 's'})…`,
    });

    const emitPriority = 100 + (priorities.get(c.id) || 1);
    const emitPromises = unitDigests.map(async (unitDigest, idx) => {
      const emitStart = Math.round(performance.now() - tStart);
      totalTasks += 1;
      const emitRun = await scheduleProgram('emit', unitDigest, [unitDigest], emitPriority, fresh);
      const emitEnd = Math.round(performance.now() - tStart);
      if (emitRun.cached) cacheHits += 1;
      emitCpuMillis += emitRun.wallMillis;

      events.push({
        crateId: c.id,
        crateName: c.name,
        role: 'emit',
        label: unitDigests.length > 1 ? `${c.name} cgu.${idx}` : `${c.name} emit`,
        workerId: emitRun.workerId,
        startMillis: emitStart,
        endMillis: Math.max(emitStart + 1, emitEnd),
        wallMillis: emitRun.wallMillis,
        cached: emitRun.cached,
        pipelined: false,
      });

      const emitJson = JSON.parse(decoder.decode(callCodec('unpack_emit_result', emitRun.resultBytes)));
      if (emitJson.outcome !== 'emitted') {
        failedStage = 'emit';
        throw new Error(`emit.wasm refused ${c.name} unit ${idx}: ${(emitJson.refusals || []).join('; ')}`);
      }
      return emitJson.object;
    });

    const objHexes = await Promise.all(emitPromises);
    st.objectDigests = objHexes;
    st.resolveObjs(objHexes);
    reportCrateStatus(c.id, analyseRun.cached ? 'cached' : 'done');
  });

  try {
    await Promise.all(cratePromises);
  } catch (err) {
    if (failedStage === 'analyse') {
      postMessage({
        type: 'compile-result',
        ok: false,
        stage: 'analyse',
        diagnostics: allDiagnostics,
        timings: {
          analyseMillis: analyseCpuMillis,
          emitMillis: emitCpuMillis,
          linkMillis: 0,
          totalMillis: Math.round(performance.now() - tStart),
          units: totalUnits,
          crates: crates.length,
        },
        timeline: {
          totalMillis: Math.max(1, Math.round(performance.now() - tStart)),
          cpuMillis: analyseCpuMillis + emitCpuMillis,
          workers: effectiveWorkers,
          cacheHits,
          totalTasks,
          events,
        },
      });
      return;
    }
    throw err;
  }

  // Link the root cdylib crate with all transitive library objects.
  const rootSt = crateState.get(rootCrate.id);
  const rootTransDeps = transitive.get(rootCrate.id) || [];
  const rootDirectExterns = new Map();
  for (const dep of rootCrate.deps || []) {
    const depId = depIdOf(dep);
    rootDirectExterns.set(depId, depExternNameOf(dep, byId.get(depId)));
  }

  const addedForLink = rootTransDeps.map((depId) => {
    const depSt = crateState.get(depId);
    return {
      crateName: depSt.spec.name,
      externName: rootDirectExterns.get(depId) || '',
      metadataDigestHex: depSt.metadataDigestHex,
      objectDigests: depSt.objectDigests,
    };
  });
  const linkLibSet = buildLibrarySetArtifact(addedForLink);

  postMessage({ type: 'compile-stage', stage: 'link', text: `Linking ${rootCrate.name}.wasm (libwild)…` });
  const linkParts = [];
  encodeBinBytes(linkParts, rootSt.analyseResultBytes);
  linkParts.push(rootSt.optionsDigestBytes);
  encodeBinBytes(linkParts, storeMap.get(linkLibSet.digestHex));
  encodeBinU32(linkParts, rootSt.objectDigests.length);
  for (const objHex of rootSt.objectDigests) {
    linkParts.push(hexToBytes(objHex));
  }
  const linkPacked = callCodec('pack_link_input', concatUint8(linkParts));
  const linkInputDigestHex = bytesToHex(linkPacked.subarray(0, 32));
  const linkPackedDigests = ingestPackedArtifacts(linkPacked, 32);

  // Gather all non-sysroot objects + link directives + options needed by link.wasm.
  const neededForLink = [
    ...linkPackedDigests,
    ...linkLibSet.createdDigests,
    bytesToHex(rootSt.optionsDigestBytes),
    ...rootSt.objectDigests,
  ];
  // Include link directives ref staged by analyse + all transitive objects.
  for (const depId of rootTransDeps) {
    const depSt = crateState.get(depId);
    neededForLink.push(depSt.metadataDigestHex);
    for (const objHex of depSt.objectDigests) neededForLink.push(objHex);
  }
  // Ensure every recently staged non-sysroot artifact (including LinkDirectives) is synced to the chosen worker.
  for (const digest of storeMap.keys()) {
    if (!sysrootDigests.has(digest)) {
      neededForLink.push(digest);
    }
  }

  const linkStart = Math.round(performance.now() - tStart);
  totalTasks += 1;
  const linkRun = await scheduleProgram('link', linkInputDigestHex, neededForLink, 300, fresh);
  const linkEnd = Math.round(performance.now() - tStart);
  if (linkRun.cached) cacheHits += 1;
  linkCpuMillis += linkRun.wallMillis;

  events.push({
    crateId: rootCrate.id,
    crateName: rootCrate.name,
    role: 'link',
    label: `${rootCrate.name} link`,
    workerId: linkRun.workerId,
    startMillis: linkStart,
    endMillis: Math.max(linkStart + 1, linkEnd),
    wallMillis: linkRun.wallMillis,
    cached: linkRun.cached,
    pipelined: false,
  });

  const linkJson = JSON.parse(decoder.decode(callCodec('unpack_link_result', linkRun.resultBytes)));
  const linkDiagnostics = readDiagnostics(linkJson.diagnostics);
  for (const d of linkDiagnostics) allDiagnostics.push(d);

  const totalMillis = Math.max(1, Math.round(performance.now() - tStart));
  const cpuMillis = analyseCpuMillis + emitCpuMillis + linkCpuMillis;

  if (linkJson.outcome !== 'linked') {
    postMessage({
      type: 'compile-result',
      ok: false,
      stage: 'link',
      diagnostics: allDiagnostics,
      timings: {
        analyseMillis: analyseCpuMillis,
        emitMillis: emitCpuMillis,
        linkMillis: linkCpuMillis,
        totalMillis,
        units: totalUnits,
        crates: crates.length,
      },
      timeline: {
        totalMillis,
        cpuMillis,
        workers: effectiveWorkers,
        cacheHits,
        totalTasks,
        events,
      },
    });
    return;
  }

  const moduleFramed = storeMap.get(linkJson.module);
  if (!moduleFramed) {
    throw new Error(`Missing linked Module artifact ${linkJson.module}`);
  }
  const wasmBytes = callCodec('unpack_leaf', moduleFramed);

  postMessage(
    {
      type: 'compile-result',
      ok: true,
      wasmBytes: wasmBytes.buffer,
      wasmSizeBytes: wasmBytes.length,
      diagnostics: allDiagnostics,
      timings: {
        analyseMillis: analyseCpuMillis,
        emitMillis: emitCpuMillis,
        linkMillis: linkCpuMillis,
        totalMillis,
        units: totalUnits,
        crates: crates.length,
      },
      timeline: {
        totalMillis,
        cpuMillis,
        workers: effectiveWorkers,
        cacheHits,
        totalTasks,
        events,
      },
    },
    [wasmBytes.buffer]
  );
}

self.onmessage = async (event) => {
  const msg = event.data;
  try {
    if (msg.type === 'check-cache') {
      await checkCacheStatus();
    } else if (msg.type === 'init') {
      await init();
    } else if (msg.type === 'set-workers') {
      const requested = Number(msg.count) || 0;
      const nextLimit = requested > 0 ? Math.min(Math.max(requested, 1), 16) : defaultWorkerCount;
      await ensureWorkerPoolSize(nextLimit);
      activeWorkerLimit = Math.min(nextLimit, poolWorkers.length || 1);
      postMessage({
        type: 'workers-updated',
        workers: activeWorkerLimit,
        defaultWorkerCount,
        hardwareConcurrency: navigator.hardwareConcurrency || 4,
      });
    } else if (msg.type === 'compile') {
      const crates = msg.crates
        ? msg.crates
        : [
            {
              id: msg.crateName,
              name: msg.crateName,
              kind: 'cdylib',
              root: msg.root,
              deps: [],
              files: msg.files,
            },
          ];
      await compileWorkspace({
        crates,
        optLevel: msg.optLevel,
        strip: msg.strip,
        fresh: Boolean(msg.fresh),
      });
    }
  } catch (err) {
    postMessage({
      type: 'error',
      fatal: msg.type === 'init' || msg.type === 'check-cache',
      message: err instanceof Error ? err.message : String(err),
    });
  }
};
