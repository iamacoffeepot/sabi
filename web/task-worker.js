// Sub-worker in the browser compiler pool.
// Receives pre-compiled WebAssembly.Module handles (structured-cloned once from worker.js)
// and executes analyse.wasm, emit.wasm, or link.wasm tasks in parallel across CPU cores.

import { WasiInstance, WasiExit } from './wasi.js';

const decoder = new TextDecoder();

let workerId = 0;
let modules = null;
const storeMap = new Map(); // hexDigest -> Uint8Array (framed artifact bytes)

function runTask(role, inputBytes) {
  const wasmModule = modules[role];
  if (!wasmModule) {
    throw new Error(`Unknown compiler role: ${role}`);
  }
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

  const staged = [];
  const transfers = [];
  for (const [name, bytes] of wasi.getStagedEntries()) {
    // Keep a local copy for subsequent tasks on this worker and transfer a copy back to the coordinator.
    storeMap.set(name, bytes);
    const copy = bytes.slice();
    staged.push([name, copy]);
    transfers.push(copy.buffer);
  }

  const resultBytes = wasi.getResultBytes();
  if (!resultBytes) {
    const detail = decoder.decode(stderrBytes).trim();
    throw new Error(`${role}.wasm wrote no /out/result${detail ? `: ${detail}` : ''}`);
  }
  const resultCopy = resultBytes.slice();
  transfers.push(resultCopy.buffer);

  return {
    resultBytes: resultCopy,
    staged,
    wallMillis,
    stderrText: decoder.decode(stderrBytes),
    transfers,
  };
}

self.onmessage = (event) => {
  const msg = event.data;
  if (msg.type === 'init') {
    workerId = msg.workerId;
    modules = msg.modules;
    for (const [digest, bytes] of msg.sysrootEntries) {
      storeMap.set(digest, bytes);
    }
    postMessage({ type: 'ready', workerId });
    return;
  }

  if (msg.type === 'run') {
    try {
      if (msg.extraArtifacts) {
        for (const [digest, bytes] of msg.extraArtifacts) {
          storeMap.set(digest, bytes);
        }
      }
      const res = runTask(msg.role, msg.inputBytes);
      postMessage(
        {
          type: 'done',
          jobId: msg.jobId,
          workerId,
          wallMillis: res.wallMillis,
          resultBytes: res.resultBytes,
          staged: res.staged,
          stderrText: res.stderrText,
        },
        res.transfers
      );
    } catch (err) {
      postMessage({
        type: 'error',
        jobId: msg.jobId,
        workerId,
        message: err instanceof Error ? err.message : String(err),
      });
    }
  }
};
