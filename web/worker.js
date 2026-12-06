// Web Worker hosting the full three-stage wasm-rustc compiler pipeline:
// analyse.wasm -> emit.wasm (per CGU) -> link.wasm, 100% client-side in-browser.

import { WasiInstance, WasiExit } from './wasi.js';

const CACHE_NAME = 'wasm-rustc-assets-v2';
const LEGACY_CACHE_NAMES = ['wasm-rustc-assets-v1'];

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
const storeMap = new Map(); // hexDigest -> Uint8Array (framed artifact bytes)

// Feature-detect modern WebAssembly Exception Handling (exnref / try_table).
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
  postMessage({ type: 'cache-status', cached: allCached });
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
    const fetched = await fetch(url, { cache: 'no-cache' });
    if (!fetched.ok) {
      throw new Error(`Failed to fetch ${url}: HTTP ${fetched.status}`);
    }
    const total = Number(fetched.headers.get('content-length')) || asset.gzip_bytes || 0;
    const reader = fetched.body.getReader();
    const chunks = [];
    let received = 0;
    while (true) {
      const { done, value } = await reader.read();
      if (done) break;
      chunks.push(value);
      received += value.length;
      if (onProgress) onProgress(label, received, total, false);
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
  for (let i = 0; i < count; i++) {
    const digestHex = bytesToHex(buf.subarray(cursor, cursor + 32));
    cursor += 32;
    const len = dv.getUint32(cursor, true);
    cursor += 4;
    const framed = buf.slice(cursor, cursor + len);
    cursor += len;
    storeMap.set(digestHex, framed);
  }
}

function unpackSysrootBundle(bundleBytes) {
  const magic = decoder.decode(bundleBytes.subarray(0, 4));
  if (magic !== 'WRB1') {
    throw new Error(`Invalid sysroot bundle magic: ${magic}`);
  }
  librarySetDigestBytes = bundleBytes.slice(4, 36);
  librarySetDigestHex = bytesToHex(librarySetDigestBytes);
  ingestPackedArtifacts(bundleBytes, 36);
}

function runProgram(wasmModule, inputBytes) {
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
  const wallMillis = Math.round(performance.now() - t0);
  const stderrBytes = wasi.getStderr();
  if (exitCode !== 0) {
    const detail = decoder.decode(stderrBytes).trim();
    throw new Error(`WASM program exited with status ${exitCode}${detail ? `: ${detail}` : ''}`);
  }

  for (const [name, bytes] of wasi.getStagedEntries()) {
    storeMap.set(name, bytes);
  }
  const resultBytes = wasi.getResultBytes();
  if (!resultBytes) {
    const detail = decoder.decode(stderrBytes).trim();
    throw new Error(`WASM program wrote no /out/result${detail ? `: ${detail}` : ''}`);
  }
  const resultDigest = codecHashHex(resultBytes);
  storeMap.set(resultDigest, resultBytes);

  return {
    resultDigest,
    resultBytes,
    wallMillis,
    stderrText: decoder.decode(stderrBytes),
  };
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

  // Always fetch the tiny codec.wasm fresh so codec ABI stays in sync with worker.js
  // without invalidating the 62 MB cached compiler & sysroot assets.
  const codecFetched = await fetch(`${m.assets.codec.path}?v=2`, { cache: 'no-cache' });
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

  const allCached = sysrootGz.fromCache && emitGz.fromCache && linkGz.fromCache && analyseGz.fromCache;
  postMessage({
    type: 'ready',
    rustVersion: m.rust_version,
    rustCommit: m.rust_commit,
    sysrootArtifacts: m.sysroot_artifacts,
    fromCache: allCached,
  });
}

// Runtime prelude injected transparently when a crate defines `fn main()` without custom exports.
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

function prepareMainWrapper(files, root) {
  const rootSrc = files[root];
  if (typeof rootSrc !== 'string') return { files, injectedLine: null };
  const hasMain = /(?:^|\n)\s*(?:pub\s+)?fn\s+main\s*\(/.test(rootSrc);
  const hasCustomExports = /\bextern\s+"C"\s+fn\s+(?:main_run|render_frame|__pg_main)\b/.test(rootSrc);
  if (!hasMain || hasCustomExports) return { files, injectedLine: null };

  const insertIdx = findPreludeInsertLine(rootSrc);
  const injectedLine = insertIdx + 1; // 1-based line number of the inserted directive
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

function adjustDiagnosticLines(diagnostics, root, injectedLine) {
  if (!injectedLine) return diagnostics;
  const adjustSpan = (span) => {
    if (!span || span.file_name !== root) return span;
    const next = { ...span };
    if (next.line_start > injectedLine) next.line_start -= 1;
    if (next.line_end > injectedLine) next.line_end -= 1;
    return next;
  };
  return diagnostics.map((diag) => ({
    ...diag,
    spans: (diag.spans || []).map(adjustSpan),
    children: diag.children ? adjustDiagnosticLines(diag.children, root, injectedLine) : diag.children,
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

function compileProject({ files, root, crateName, optLevel, strip }) {
  const tStart = performance.now();
  const { files: effectiveFiles, injectedLine } = prepareMainWrapper(files, root);

  const parts = [];
  encodeBinStr(parts, root);
  encodeBinStr(parts, crateName);
  encodeBinStr(parts, 'cdylib');
  encodeBinStr(parts, '2024');
  encodeBinStr(parts, optLevel);
  parts.push(librarySetDigestBytes);
  const entries = Object.entries(effectiveFiles).sort((a, b) => (a[0] < b[0] ? -1 : 1));
  encodeBinU32(parts, entries.length);
  for (const [path, text] of entries) {
    encodeBinStr(parts, path);
    encodeBinBytes(parts, encoder.encode(text));
  }
  const extraCodegen = [];
  if (strip && strip !== 'none') {
    extraCodegen.push(`strip=${strip}`);
  }
  encodeBinU32(parts, extraCodegen.length);
  for (const flag of extraCodegen) {
    encodeBinStr(parts, flag);
  }

  const packed = callCodec('pack_analyse_input', concatUint8(parts));
  const analyseInputDigestHex = bytesToHex(packed.subarray(0, 32));
  const optionsDigestBytes = packed.slice(32, 64);
  ingestPackedArtifacts(packed, 64);

  postMessage({ type: 'compile-stage', stage: 'analyse', text: 'Running analyse.wasm (rustc 1.100.1)…' });
  const analyseRun = runProgram(analyseModule, storeMap.get(analyseInputDigestHex));
  const analyseJson = JSON.parse(decoder.decode(callCodec('unpack_analyse_result', analyseRun.resultBytes)));
  const analyseDiagnostics = adjustDiagnosticLines(readDiagnostics(analyseJson.diagnostics), root, injectedLine);

  if (analyseJson.outcome !== 'compiled') {
    postMessage({
      type: 'compile-result',
      ok: false,
      stage: 'analyse',
      diagnostics: analyseDiagnostics,
      timings: {
        analyseMillis: analyseRun.wallMillis,
        emitMillis: 0,
        linkMillis: 0,
        totalMillis: Math.round(performance.now() - tStart),
        units: 0,
      },
    });
    return;
  }

  const unitDigests = analyseJson.units || [];
  postMessage({
    type: 'compile-stage',
    stage: 'emit',
    text: `Running emit.wasm across ${unitDigests.length} codegen unit(s)…`,
  });

  const objectDigestBytesList = [];
  let emitMillisTotal = 0;
  for (let i = 0; i < unitDigests.length; i++) {
    const unitBytes = storeMap.get(unitDigests[i]);
    if (!unitBytes) {
      throw new Error(`Missing UnitIr ${unitDigests[i]} in store`);
    }
    const emitRun = runProgram(emitModule, unitBytes);
    emitMillisTotal += emitRun.wallMillis;
    const emitJson = JSON.parse(decoder.decode(callCodec('unpack_emit_result', emitRun.resultBytes)));
    if (emitJson.outcome !== 'emitted') {
      throw new Error(`emit.wasm refused unit ${i}: ${(emitJson.refusals || []).join('; ')}`);
    }
    objectDigestBytesList.push(hexToBytes(emitJson.object));
  }

  postMessage({ type: 'compile-stage', stage: 'link', text: 'Running link.wasm (libwild)…' });
  const linkParts = [];
  encodeBinBytes(linkParts, analyseRun.resultBytes);
  linkParts.push(optionsDigestBytes);
  encodeBinBytes(linkParts, storeMap.get(librarySetDigestHex));
  encodeBinU32(linkParts, objectDigestBytesList.length);
  for (const objBytes of objectDigestBytesList) {
    linkParts.push(objBytes);
  }
  const linkPacked = callCodec('pack_link_input', concatUint8(linkParts));
  const linkInputDigestHex = bytesToHex(linkPacked.subarray(0, 32));
  ingestPackedArtifacts(linkPacked, 32);

  const linkRun = runProgram(linkModule, storeMap.get(linkInputDigestHex));
  const linkJson = JSON.parse(decoder.decode(callCodec('unpack_link_result', linkRun.resultBytes)));
  const linkDiagnostics = readDiagnostics(linkJson.diagnostics);
  const allDiagnostics = [...analyseDiagnostics, ...linkDiagnostics];

  if (linkJson.outcome !== 'linked') {
    postMessage({
      type: 'compile-result',
      ok: false,
      stage: 'link',
      diagnostics: allDiagnostics,
      timings: {
        analyseMillis: analyseRun.wallMillis,
        emitMillis: emitMillisTotal,
        linkMillis: linkRun.wallMillis,
        totalMillis: Math.round(performance.now() - tStart),
        units: unitDigests.length,
      },
    });
    return;
  }

  const moduleFramed = storeMap.get(linkJson.module);
  const wasmBytes = callCodec('unpack_leaf', moduleFramed);

  postMessage(
    {
      type: 'compile-result',
      ok: true,
      wasmBytes: wasmBytes.buffer,
      wasmSizeBytes: wasmBytes.length,
      diagnostics: allDiagnostics,
      timings: {
        analyseMillis: analyseRun.wallMillis,
        emitMillis: emitMillisTotal,
        linkMillis: linkRun.wallMillis,
        totalMillis: Math.round(performance.now() - tStart),
        units: unitDigests.length,
      },
    },
    [wasmBytes.buffer]
  );
}

function hexToBytes(hex) {
  const out = new Uint8Array(hex.length / 2);
  for (let i = 0; i < out.length; i++) {
    out[i] = parseInt(hex.slice(i * 2, i * 2 + 2), 16);
  }
  return out;
}

self.onmessage = async (event) => {
  const msg = event.data;
  try {
    if (msg.type === 'check-cache') {
      await checkCacheStatus();
    } else if (msg.type === 'init') {
      await init();
    } else if (msg.type === 'compile') {
      compileProject(msg);
    }
  } catch (err) {
    postMessage({
      type: 'error',
      fatal: msg.type === 'init' || msg.type === 'check-cache',
      message: err instanceof Error ? err.message : String(err),
    });
  }
};
