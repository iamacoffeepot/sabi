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
    title: 'Rust REPL (fn main + println!)',
    badge: 'Console',
    crateName: 'rust_repl',
    root: 'src/main.rs',
    optLevel: '2',
    description: 'Standard idiomatic Rust with fn main(), println!, eprintln!, dbg!, and full std.',
    files: {
      'src/main.rs': `//! Standard \`fn main()\` Rust running 100% client-side in your browser!
//! \`println!\`, \`print!\`, \`eprintln!\`, \`dbg!\`, and panic messages work out of the box.

use std::collections::BTreeMap;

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

fn main() {
    println!("Hello from Rust 1.100.1 compiled 100% inside your browser!");

    let primes = sieve(100);
    println!("Primes <= 100 ({} found): {:?}", primes.len(), &primes[..12]);

    let sum_of_squares: usize = primes.iter().take(5).map(|p| p * p).sum();
    dbg!(sum_of_squares);

    let text = "rust in wasm compiles rust to wasm inside wasm";
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for word in text.split_whitespace() {
        *counts.entry(word).or_insert(0) += 1;
    }

    println!();
    println!("Word frequency table:");
    for (word, count) in counts {
        let bar = "#".repeat(count * 4);
        println!("  {word:<10} | {count} {bar}");
    }
}
`,
    },
  },

  raymarch_sdf: {
    title: '3D Raymarched SDF (Live Lighting)',
    badge: '3D Raymarch',
    crateName: 'raymarch_sdf',
    root: 'src/lib.rs',
    optLevel: '3',
    description: 'Real-time 3D signed-distance-field raymarcher with spinning torus, soft shadows, and Phong shading.',
    files: {
      'src/lib.rs': `//! Real-time 3D SDF raymarcher compiled in-browser with -O3!
//! Try tweaking TORUS_R, ORBIT_SPEED, or the specular shine and press Cmd+Enter!

const WIDTH: usize = 160;
const HEIGHT: usize = 120;
const TORUS_R: f32 = 0.72;
const TORUS_TUBE: f32 = 0.24;
const ORBIT_SPEED: f32 = 0.045;

static mut FRAMEBUFFER: [u8; WIDTH * HEIGHT * 4] = [0; WIDTH * HEIGHT * 4];

#[link(wasm_import_module = "env")]
unsafe extern "C" {
    fn host_log(ptr: *const u8, len: usize);
}

#[derive(Clone, Copy)]
struct Vec3(f32, f32, f32);

impl Vec3 {
    fn add(self, o: Self) -> Self { Self(self.0 + o.0, self.1 + o.1, self.2 + o.2) }
    fn sub(self, o: Self) -> Self { Self(self.0 - o.0, self.1 - o.1, self.2 - o.2) }
    fn scale(self, s: f32) -> Self { Self(self.0 * s, self.1 * s, self.2 * s) }
    fn dot(self, o: Self) -> f32 { self.0 * o.0 + self.1 * o.1 + self.2 * o.2 }
    fn len(self) -> f32 { self.dot(self).sqrt() }
    fn norm(self) -> Self { let l = self.len().max(1e-6); self.scale(1.0 / l) }
}

fn scene_sdf(p: Vec3, t: f32) -> (f32, u8) {
    // Rotate point into spinning torus local space
    let (ca, sa) = (t.cos(), t.sin());
    let (cb, sb) = ((t * 0.63).cos(), (t * 0.63).sin());
    let qx = ca * p.0 - sa * p.2;
    let qz = sa * p.0 + ca * p.2;
    let ry = cb * p.1 - sb * qz;
    let rz = sb * p.1 + cb * qz;
    let q_xz = (qx * qx + rz * rz).sqrt() - TORUS_R;
    let d_torus = (q_xz * q_xz + ry * ry).sqrt() - TORUS_TUBE;

    // Orbiting metallic sphere
    let sp = Vec3((t * 1.4).cos() * 1.25, 0.25 + (t * 2.1).sin() * 0.35, (t * 1.4).sin() * 1.25);
    let d_sphere = p.sub(sp).len() - 0.34;

    // Checkerboard floor
    let d_floor = p.1 + 1.05;

    if d_torus < d_sphere && d_torus < d_floor {
        (d_torus, 1)
    } else if d_sphere < d_floor {
        (d_sphere, 2)
    } else {
        (d_floor, 3)
    }
}

fn estimate_normal(p: Vec3, t: f32) -> Vec3 {
    let e = 0.004;
    Vec3(
        scene_sdf(Vec3(p.0 + e, p.1, p.2), t).0 - scene_sdf(Vec3(p.0 - e, p.1, p.2), t).0,
        scene_sdf(Vec3(p.0, p.1 + e, p.2), t).0 - scene_sdf(Vec3(p.0, p.1 - e, p.2), t).0,
        scene_sdf(Vec3(p.0, p.1, p.2 + e), t).0 - scene_sdf(Vec3(p.0, p.1, p.2 - e), t).0,
    ).norm()
}

fn soft_shadow(ro: Vec3, rd: Vec3, t: f32) -> f32 {
    let mut res = 1.0f32;
    let mut dist = 0.06f32;
    for _ in 0..16 {
        let h = scene_sdf(ro.add(rd.scale(dist)), t).0;
        if h < 0.002 { return 0.18; }
        res = res.min(6.0 * h / dist);
        dist += h.clamp(0.04, 0.35);
        if dist > 6.0 { break; }
    }
    res.clamp(0.18, 1.0)
}

#[unsafe(no_mangle)]
pub extern "C" fn main_run() {
    let msg = "3D SDF raymarcher compiled with -O3! Try changing TORUS_R or ORBIT_SPEED.";
    // SAFETY: valid UTF-8 slice.
    unsafe { host_log(msg.as_ptr(), msg.len()) };
}

#[unsafe(no_mangle)] pub extern "C" fn canvas_width() -> u32 { WIDTH as u32 }
#[unsafe(no_mangle)] pub extern "C" fn canvas_height() -> u32 { HEIGHT as u32 }
#[unsafe(no_mangle)] pub extern "C" fn canvas_ptr() -> *const u8 {
    core::ptr::addr_of!(FRAMEBUFFER) as *const u8
}

#[unsafe(no_mangle)]
pub extern "C" fn render_frame(frame: u32) {
    let t = (frame as f32) * ORBIT_SPEED;
    let ro = Vec3(0.0, 0.35, -3.1);
    let light = Vec3(2.4, 3.8, -2.2).norm();
    // SAFETY: single-threaded WASM execution.
    let buf = unsafe { &mut *core::ptr::addr_of_mut!(FRAMEBUFFER) };

    for y in 0..HEIGHT {
        let v = 1.0 - 2.0 * (y as f32 + 0.5) / (HEIGHT as f32);
        for x in 0..WIDTH {
            let u = (2.0 * (x as f32 + 0.5) / (WIDTH as f32) - 1.0) * (WIDTH as f32 / HEIGHT as f32);
            let rd = Vec3(u, v - 0.12, 1.65).norm();

            let mut dist = 0.0f32;
            let mut hit_mat = 0u8;
            for _ in 0..40 {
                let (d, m) = scene_sdf(ro.add(rd.scale(dist)), t);
                if d < 0.004 { hit_mat = m; break; }
                dist += d;
                if dist > 14.0 { break; }
            }

            let (r, g, b) = if hit_mat == 0 {
                let sky = (0.5 + 0.5 * v).clamp(0.0, 1.0);
                (10.0 + 18.0 * sky, 14.0 + 26.0 * sky, 28.0 + 52.0 * sky)
            } else {
                let pos = ro.add(rd.scale(dist));
                let n = estimate_normal(pos, t);
                let diff = n.dot(light).max(0.0);
                let sh = soft_shadow(pos.add(n.scale(0.02)), light, t);
                let half_v = light.sub(rd).norm();
                let spec = n.dot(half_v).max(0.0).powi(20) * sh;

                let (ar, ag, ab) = match hit_mat {
                    1 => (248.0, 118.0, 48.0),   // Rust orange torus
                    2 => (56.0, 212.0, 248.0),   // Cyan metallic orb
                    _ => {
                        let cx = (pos.0 * 1.6).floor() as i32;
                        let cz = (pos.2 * 1.6).floor() as i32;
                        if (cx + cz) & 1 == 0 { (52.0, 62.0, 82.0) } else { (24.0, 29.0, 42.0) }
                    }
                };
                let lit = 0.16 + 0.84 * diff * sh;
                let fog = (-dist * 0.09).exp();
                let fr = (ar * lit + 220.0 * spec) * fog + 14.0 * (1.0 - fog);
                let fg = (ag * lit + 230.0 * spec) * fog + 20.0 * (1.0 - fog);
                let fb = (ab * lit + 255.0 * spec) * fog + 38.0 * (1.0 - fog);
                (fr, fg, fb)
            };

            let idx = (y * WIDTH + x) * 4;
            buf[idx] = r.clamp(0.0, 255.0) as u8;
            buf[idx + 1] = g.clamp(0.0, 255.0) as u8;
            buf[idx + 2] = b.clamp(0.0, 255.0) as u8;
            buf[idx + 3] = 255;
        }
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
