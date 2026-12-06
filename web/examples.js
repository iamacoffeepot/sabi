// Multi-file Rust playground presets compiled live in-browser via analyse.wasm -> emit.wasm -> link.wasm.

export const PRESETS = {
  bad_apple: {
    title: 'Bad Apple!! (Real 3,286 Frames)',
    badge: 'Video 15fps',
    crateName: 'bad_apple',
    root: 'src/lib.rs',
    optLevel: '2',
    description: 'Real Bad Apple!! video (160x120, 3,286 RLE frames) decoded & shaded live by Rust compiled in your browser.',
    files: {
      'src/lib.rs': `//! Bad Apple!! — real 3,286-frame video decoded & shaded in pure Rust!
//! Edit the live shader or palette in \`src/effects.rs\` and press Cmd+Enter!

mod effects;

use std::sync::OnceLock;

const WIDTH: usize = 160;
const HEIGHT: usize = 120;

static VIDEO: OnceLock<Vec<u8>> = OnceLock::new();
static mut MASK: [u8; WIDTH * HEIGHT] = [0; WIDTH * HEIGHT];
static mut FRAMEBUFFER: [u8; WIDTH * HEIGHT * 4] = [0; WIDTH * HEIGHT * 4];

#[link(wasm_import_module = "env")]
unsafe extern "C" {
    fn host_log(ptr: *const u8, len: usize);
}

fn log(msg: &str) {
    // SAFETY: host_log reads valid UTF-8 from linear memory synchronously.
    unsafe { host_log(msg.as_ptr(), msg.len()) };
}

#[unsafe(no_mangle)]
pub extern "C" fn alloc(len: usize) -> *mut u8 {
    let mut buf = Vec::<u8>::with_capacity(len);
    let ptr = buf.as_mut_ptr();
    std::mem::forget(buf);
    ptr
}

/// Called once by the browser host with the decompressed BAP1 RLE video stream.
#[unsafe(no_mangle)]
pub extern "C" fn load_video(ptr: *mut u8, len: usize) {
    // SAFETY: host allocated \`ptr\` via \`alloc(len)\` and filled all \`len\` bytes.
    let data = unsafe { Vec::from_raw_parts(ptr, len, len) };
    let _ = VIDEO.set(data);
}

#[unsafe(no_mangle)]
pub extern "C" fn main_run() {
    let frames = video_frame_count();
    let fps = video_fps();
    log(&format!(
        "Bad Apple!! loaded: {frames} real frames ({WIDTH}x{HEIGHT} @ {fps}fps), decoded by rustc 1.100.1 WASM!"
    ));
    log("Try changing STYLE in src/effects.rs (Classic, NeonEdge, MatrixCrt, Vaporwave) and press Cmd+Enter!");
}

#[unsafe(no_mangle)]
pub extern "C" fn canvas_width() -> u32 {
    WIDTH as u32
}

#[unsafe(no_mangle)]
pub extern "C" fn canvas_height() -> u32 {
    HEIGHT as u32
}

#[unsafe(no_mangle)]
pub extern "C" fn video_fps() -> u32 {
    let Some(data) = VIDEO.get() else { return 15 };
    if data.len() < 16 { return 15; }
    u16::from_le_bytes([data[8], data[9]]) as u32
}

#[unsafe(no_mangle)]
pub extern "C" fn video_frame_count() -> u32 {
    let Some(data) = VIDEO.get() else { return 1 };
    if data.len() < 16 { return 1; }
    u32::from_le_bytes([data[12], data[13], data[14], data[15]])
}

#[unsafe(no_mangle)]
pub extern "C" fn canvas_ptr() -> *const u8 {
    core::ptr::addr_of!(FRAMEBUFFER) as *const u8
}

/// Decodes one BAP1 RLE-compressed frame into \`mask\` (0 = dark, 1 = light).
fn decode_bap1_frame(data: &[u8], frame_idx: usize, mask: &mut [u8]) {
    if data.len() < 16 || &data[0..4] != b"BAP1" {
        return;
    }
    let count = u32::from_le_bytes([data[12], data[13], data[14], data[15]]) as usize;
    if count == 0 {
        return;
    }
    let f = frame_idx % count;
    let off_pos = 16 + f * 4;
    let mut pos = u32::from_le_bytes([
        data[off_pos],
        data[off_pos + 1],
        data[off_pos + 2],
        data[off_pos + 3],
    ]) as usize;

    let mut color = data[pos];
    pos += 1;
    let mut px = 0usize;
    while px < mask.len() && pos < data.len() {
        let b = data[pos];
        pos += 1;
        let run = if b == 255 {
            let v = u16::from_le_bytes([data[pos], data[pos + 1]]) as usize;
            pos += 2;
            v
        } else {
            b as usize
        };
        let end = (px + run).min(mask.len());
        mask[px..end].fill(color);
        px = end;
        color ^= 1;
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn render_frame(frame: u32) {
    let Some(data) = VIDEO.get() else { return };
    // SAFETY: single-threaded WASM execution; host reads framebuffer after return.
    let mask = unsafe { &mut *core::ptr::addr_of_mut!(MASK) };
    let buf = unsafe { &mut *core::ptr::addr_of_mut!(FRAMEBUFFER) };

    decode_bap1_frame(data, frame as usize, mask);
    effects::shade_frame(mask, buf, WIDTH, HEIGHT, frame);
}
`,
      'src/effects.rs': `//! Live-editable pixel shader for Bad Apple!!
//! Change \`STYLE\` below (or write your own RGB formula!) and press Cmd+Enter!

#[allow(dead_code)]
#[derive(Clone, Copy)]
pub enum Style {
    /// Crisp original monochrome shadow art
    Classic,
    /// Glowing cyan/magenta edge-detection outline
    NeonEdge,
    /// Retro green phosphor CRT with scanlines
    MatrixCrt,
    /// Animated synthwave gradient over silhouettes
    Vaporwave,
}

// Try changing this to Style::NeonEdge, Style::MatrixCrt, or Style::Vaporwave!
const STYLE: Style = Style::Classic;

pub fn shade_frame(mask: &[u8], out_rgba: &mut [u8], w: usize, h: usize, frame: u32) {
    let t = (frame as f32) * 0.05;

    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            let lit = mask[i] != 0;

            let (r, g, b) = match STYLE {
                Style::Classic => {
                    if lit { (246, 248, 252) } else { (10, 11, 16) }
                }
                Style::NeonEdge => {
                    let left = if x > 0 { mask[i - 1] } else { mask[i] };
                    let up = if y > 0 { mask[i - w] } else { mask[i] };
                    let is_edge = (mask[i] != left) || (mask[i] != up);
                    if is_edge {
                        (56, 232, 255)
                    } else if lit {
                        (42, 18, 68)
                    } else {
                        (8, 10, 18)
                    }
                }
                Style::MatrixCrt => {
                    let scan = if y % 2 == 0 { 1.0 } else { 0.65 };
                    if lit {
                        ((32.0 * scan) as u8, (245.0 * scan) as u8, (110.0 * scan) as u8)
                    } else {
                        (4, (18.0 * scan) as u8, 8)
                    }
                }
                Style::Vaporwave => {
                    let gx = x as f32 / w as f32;
                    let gy = y as f32 / h as f32;
                    if lit {
                        let r = (180.0 + 75.0 * (gx * 3.0 + t).sin()) as u8;
                        let g = (70.0 + 90.0 * (gy * 3.0 - t).cos()) as u8;
                        let b = (210.0 + 45.0 * ((gx + gy) * 2.0 + t).sin()) as u8;
                        (r, g, b)
                    } else {
                        (14, 10, 28)
                    }
                }
            };

            let o = i * 4;
            out_rgba[o] = r;
            out_rgba[o + 1] = g;
            out_rgba[o + 2] = b;
            out_rgba[o + 3] = 255;
        }
    }
}
`,
    },
  },

  repl_console: {
    title: 'Rust REPL (std::Vec & BTreeMap)',
    badge: 'Console',
    crateName: 'rust_repl',
    root: 'src/lib.rs',
    optLevel: '2',
    description: 'Standard library Rust with Vec, BTreeMap, iterators, and formatted console output.',
    files: {
      'src/lib.rs': `//! Full \`std\` Rust running purely in-browser via wasm-rustc!
//! Uses Vec, BTreeMap, String, format!, and iterators.

use std::collections::BTreeMap;

#[link(wasm_import_module = "env")]
unsafe extern "C" {
    fn host_log(ptr: *const u8, len: usize);
}

fn println_host(line: &str) {
    // SAFETY: host_log reads valid UTF-8 from WASM memory.
    unsafe { host_log(line.as_ptr(), line.len()) };
}

fn sieve(limit: usize) -> Vec<usize> {
    let mut is_prime = vec![true; limit + 1];
    is_prime[0] = false;
    if limit >= 1 {
        is_prime[1] = false;
    }
    let mut p = 2;
    while p * p <= limit {
        if is_prime[p] {
            let mut m = p * p;
            while m <= limit {
                is_prime[m] = false;
                m += p;
            }
        }
        p += 1;
    }
    is_prime
        .into_iter()
        .enumerate()
        .filter_map(|(n, ok)| ok.then_some(n))
        .collect()
}

#[unsafe(no_mangle)]
pub extern "C" fn main_run() {
    println_host("Hello from Rust 1.100.1 compiled 100% inside your browser!");

    let primes = sieve(100);
    println_host(&format!(
        "Primes <= 100 ({} found): {:?}",
        primes.len(),
        &primes[..12]
    ));

    let text = "rust in wasm compiles rust to wasm inside wasm";
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for word in text.split_whitespace() {
        *counts.entry(word).or_insert(0) += 1;
    }

    println_host("");
    println_host("Word frequency table:");
    for (word, count) in counts {
        let bar = "#".repeat(count * 4);
        println_host(&format!("  {word:<10} | {count} {bar}"));
    }
}
`,
    },
  },

  plasma_shader: {
    title: 'Neon Plasma Shader (60fps Canvas)',
    badge: 'Canvas 60fps',
    crateName: 'plasma_shader',
    root: 'src/lib.rs',
    optLevel: '3',
    description: 'Smooth 60fps RGB plasma interference shader compiled with -O3 in-browser.',
    files: {
      'src/lib.rs': `//! Real-time RGB plasma shader compiled in your browser with -O3!

const WIDTH: usize = 160;
const HEIGHT: usize = 120;

static mut FRAMEBUFFER: [u8; WIDTH * HEIGHT * 4] = [0; WIDTH * HEIGHT * 4];

#[link(wasm_import_module = "env")]
unsafe extern "C" {
    fn host_log(ptr: *const u8, len: usize);
}

#[unsafe(no_mangle)]
pub extern "C" fn main_run() {
    let msg = "Plasma shader compiled with -O3! Try changing the wave frequencies.";
    // SAFETY: valid UTF-8 slice.
    unsafe { host_log(msg.as_ptr(), msg.len()) };
}

#[unsafe(no_mangle)]
pub extern "C" fn canvas_width() -> u32 {
    WIDTH as u32
}

#[unsafe(no_mangle)]
pub extern "C" fn canvas_height() -> u32 {
    HEIGHT as u32
}

#[unsafe(no_mangle)]
pub extern "C" fn canvas_ptr() -> *const u8 {
    core::ptr::addr_of!(FRAMEBUFFER) as *const u8
}

#[unsafe(no_mangle)]
pub extern "C" fn render_frame(frame: u32) {
    let t = (frame as f32) * 0.04;
    // SAFETY: single-threaded WASM execution.
    let buf = unsafe { &mut *core::ptr::addr_of_mut!(FRAMEBUFFER) };

    for y in 0..HEIGHT {
        let fy = (y as f32) * 0.075;
        for x in 0..WIDTH {
            let fx = (x as f32) * 0.075;
            let v1 = (fx + t).sin();
            let v2 = (fy * 0.9 - t * 0.8).cos();
            let v3 = ((fx + fy) * 0.7 + t * 0.6).sin();
            let dx = fx - 6.0 + (t * 0.7).sin() * 3.0;
            let dy = fy - 4.5 + (t * 0.9).cos() * 2.5;
            let v4 = (dx * dx + dy * dy).sqrt().sin();
            let v = (v1 + v2 + v3 + v4) * 0.25;

            let r = ((v * 3.14159 + t).sin() * 127.0 + 128.0) as u8;
            let g = ((v * 3.14159 + t + 2.094).sin() * 127.0 + 128.0) as u8;
            let b = ((v * 3.14159 + t + 4.188).sin() * 127.0 + 128.0) as u8;

            let idx = (y * WIDTH + x) * 4;
            buf[idx] = r;
            buf[idx + 1] = g;
            buf[idx + 2] = b;
            buf[idx + 3] = 255;
        }
    }
}
`,
    },
  },

  borrow_checker: {
    title: 'Borrow Checker & Diagnostics',
    badge: 'rustc Errors',
    crateName: 'diagnostics_demo',
    root: 'src/lib.rs',
    optLevel: '0',
    description: 'Real rustc 1.100.1 borrow checker, lifetime, and type diagnostics rendered live.',
    files: {
      'src/lib.rs': `//! Real rustc 1.100.1 diagnostics running client-side!
//! Fix the errors below and press Cmd+Enter to make it compile cleanly.

pub fn demo_errors() -> usize {
    let mut scores = vec![10, 20, 30];
    let first = &scores[0];
    scores.push(40); // E0502: mutable borrow while immutable borrow is active
    let total: &str = *first; // E0308: mismatched types
    total.len()
}
`,
    },
  },
};
