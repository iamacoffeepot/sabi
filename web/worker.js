// Web Worker hosting the full three-stage wasm-rustc compiler pipeline:
// analyse.wasm -> emit.wasm (per CGU) -> link.wasm, 100% client-side in-browser.

import { WasiInstance, WasiExit } from './wasi.js';

const CACHE_NAME = 'wasm-rustc-assets-v1';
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
  // Minimal valid module with a tag section (id=13): 1 tag, attr 0, type 0.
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

async function fetchCachedBytes(url, expectedGzipBytes, label, onProgress) {
  let cache = null;
  try {
    cache = await caches.open(CACHE_NAME);
  } catch {
    cache = null;
  }

  let response = cache ? await cache.match(url) : null;
  let fromCache = Boolean(response);

  if (!response) {
    const fetched = await fetch(url);
    if (!fetched.ok) {
      throw new Error(`Failed to fetch ${url}: HTTP ${fetched.status}`);
    }
    const total = Number(fetched.headers.get('content-length')) || expectedGzipBytes || 0;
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
        await cache.put(url, new Response(blob));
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

  // Ingest staged artifacts and root result into storeMap.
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
  const mRes = await fetch('assets/manifest.json');
  if (!mRes.ok) throw new Error(`Failed to fetch manifest.json: HTTP ${mRes.status}`);
  manifest = await mRes.json();

  const onProgress = (label, loaded, total, cached) => {
    postMessage({ type: 'progress', label, loaded, total, cached });
  };

  // 1. Load codec.wasm (~50 KB)
  const codecRes = await fetchCachedBytes(
    manifest.assets.codec.path,
    manifest.assets.codec.gzip_bytes,
    'codec.wasm',
    onProgress
  );
  const instantiatedCodec = await WebAssembly.instantiate(codecRes.bytes);
  codec = instantiatedCodec.instance;

  // 2. Load & decompress sysroot + emit + link + analyse (parallel fetches!)
  const [sysrootGz, emitGz, linkGz, analyseGz] = await Promise.all([
    fetchCachedBytes(manifest.assets.sysroot.path, manifest.assets.sysroot.gzip_bytes, 'sysroot (std)', onProgress),
    fetchCachedBytes(manifest.assets.emit.path, manifest.assets.emit.gzip_bytes, 'emit.wasm', onProgress),
    fetchCachedBytes(manifest.assets.link.path, manifest.assets.link.gzip_bytes, 'link.wasm', onProgress),
    fetchCachedBytes(manifest.assets.analyse.path, manifest.assets.analyse.gzip_bytes, 'analyse.wasm', onProgress),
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
    rustVersion: manifest.rust_version,
    rustCommit: manifest.rust_commit,
    sysrootArtifacts: manifest.sysroot_artifacts,
    fromCache: allCached,
  });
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

function compileProject({ files, root, crateName, optLevel }) {
  const tStart = performance.now();

  // 1. Pack AnalyseInput
  const parts = [];
  encodeBinStr(parts, root);
  encodeBinStr(parts, crateName);
  encodeBinStr(parts, 'cdylib');
  encodeBinStr(parts, '2024');
  encodeBinStr(parts, optLevel);
  parts.push(librarySetDigestBytes);
  const entries = Object.entries(files).sort((a, b) => (a[0] < b[0] ? -1 : 1));
  encodeBinU32(parts, entries.length);
  for (const [path, text] of entries) {
    encodeBinStr(parts, path);
    encodeBinBytes(parts, encoder.encode(text));
  }

  const packed = callCodec('pack_analyse_input', concatUint8(parts));
  const analyseInputDigestHex = bytesToHex(packed.subarray(0, 32));
  const optionsDigestBytes = packed.slice(32, 64);
  ingestPackedArtifacts(packed, 64);

  // 2. Run analyse.wasm
  postMessage({ type: 'compile-stage', stage: 'analyse', text: 'Running analyse.wasm (rustc 1.100.1)…' });
  const analyseRun = runProgram(analyseModule, storeMap.get(analyseInputDigestHex));
  const analyseJson = JSON.parse(decoder.decode(callCodec('unpack_analyse_result', analyseRun.resultBytes)));
  const analyseDiagnostics = readDiagnostics(analyseJson.diagnostics);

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

  // 3. Run emit.wasm on each UnitIr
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

  // 4. Pack LinkInput and run link.wasm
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
    if (msg.type === 'init') {
      await init();
    } else if (msg.type === 'compile') {
      compileProject(msg);
    }
  } catch (err) {
    postMessage({
      type: 'error',
      fatal: msg.type === 'init',
      message: err instanceof Error ? err.message : String(err),
    });
  }
};
