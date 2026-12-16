// Runs one compiled program, apart from the page: whatever the program does, the page stays live and can end it by
// terminating this worker. One worker runs one program.

// What a program may print before the page stops showing it. A loop that prints forever would otherwise fill the
// page's memory, which is the freeze this worker is here to prevent.
const OUTPUT_LIMIT_CHARS = 1_000_000;
const OUTPUT_LIMIT_LINES = 10_000;

const decoder = new TextDecoder();

let exports = null;
let canvas = null;
let outputChars = 0;
let outputLines = 0;
let outputEnded = false;

function write(stream, text) {
  if (outputEnded) return;
  outputChars += text.length;
  outputLines += text.split('\n').length - 1;
  if (outputChars > OUTPUT_LIMIT_CHARS || outputLines > OUTPUT_LIMIT_LINES) {
    outputEnded = true;
    postMessage({ type: 'output-limit' });
    return;
  }
  postMessage({ type: 'output', stream, text });
}

const textAt = (ptr, len) => decoder.decode(new Uint8Array(exports.memory.buffer, ptr, len));

const imports = {
  env: {
    host_log: (ptr, len) => write(0, `${textAt(ptr, len)}\n`),
    host_write: (stream, ptr, len) => write(stream === 1 || stream === 2 ? stream : 0, textAt(ptr, len)),
  },
};

async function loadVideo() {
  const response = await fetch('assets/bad_apple.rle.gz');
  if (!response.ok) throw new Error(`Failed to fetch assets/bad_apple.rle.gz: HTTP ${response.status}`);
  const unpacked = response.body.pipeThrough(new DecompressionStream('gzip'));
  const bytes = new Uint8Array(await new Response(unpacked).arrayBuffer());
  const ptr = exports.alloc(bytes.length);
  new Uint8Array(exports.memory.buffer, ptr, bytes.length).set(bytes);
  exports.load_video(ptr, bytes.length);
}

function canvasOf() {
  const isFunction = (name) => typeof exports[name] === 'function';
  if (!isFunction('render_frame') || !isFunction('canvas_ptr')) return null;
  return {
    width: isFunction('canvas_width') ? exports.canvas_width() : 160,
    height: isFunction('canvas_height') ? exports.canvas_height() : 120,
    targetFps: isFunction('video_fps') ? exports.video_fps() : 0,
    totalFrames: isFunction('video_frame_count') ? exports.video_frame_count() : 0,
    takesPointer: isFunction('on_pointer'),
  };
}

async function start(wasmBytes) {
  const { instance } = await WebAssembly.instantiate(wasmBytes, imports);
  exports = instance.exports;

  if (typeof exports.load_video === 'function' && typeof exports.alloc === 'function') await loadVideo();
  const main = exports.__pg_main ?? exports.main_run;
  if (typeof main === 'function') main();

  canvas = canvasOf();
  postMessage({ type: 'main-ended', canvas });
}

function renderFrame(frame) {
  exports.render_frame(frame);
  const pixels = new Uint8ClampedArray(exports.memory.buffer, exports.canvas_ptr(), canvas.width * canvas.height * 4);
  const copy = pixels.slice();
  postMessage({ type: 'frame', frame, pixels: copy }, [copy.buffer]);
}

self.onmessage = async ({ data }) => {
  try {
    if (data.type === 'start') await start(data.wasmBytes);
    else if (data.type === 'frame') renderFrame(data.frame);
    else if (data.type === 'pointer') exports.on_pointer(data.x, data.y, data.down, data.tool);
  } catch (error) {
    postMessage({ type: 'failed', message: error instanceof Error ? error.message : String(error) });
  }
};
