// Multi-file Rust playground presets compiled live in-browser via analyse.wasm -> emit.wasm -> link.wasm.

export const PRESETS = {
  elementia: {
    title: 'Elementia — 4-Crate Physics Sandbox',
    badge: '4 Crates · Interactive',
    crateName: 'elementia',
    optLevel: '2',
    description:
      '4-crate Rust workspace (palette + sim -> render -> elementia) compiled in parallel with .rmeta pipelining. Drag on the canvas to pour Lava, Water, Fire, Gunpowder, Acid, or Sand!',
    controls: [
      { id: 1, label: 'Sand', color: '#eab308' },
      { id: 2, label: 'Water', color: '#38bdf8' },
      { id: 6, label: 'Lava', color: '#f97316' },
      { id: 5, label: 'Fire', color: '#ef4444' },
      { id: 8, label: 'Gunpowder', color: '#94a3b8' },
      { id: 7, label: 'Acid', color: '#84cc16' },
      { id: 9, label: 'Plant', color: '#22c55e' },
      { id: 4, label: 'Wood', color: '#a16207' },
      { id: 3, label: 'Stone', color: '#64748b' },
      { id: 0, label: 'Erase', color: '#334155' },
    ],
    defaultTool: 6,
    crates: [
      {
        id: 'palette',
        name: 'palette',
        kind: 'lib',
        root: 'src/lib.rs',
        deps: [],
        files: {
          'src/lib.rs': `//! Color ramps, procedural grain noise, and additive glow blending.
//! Compiles in parallel with \`sim\` on a separate Web Worker!

pub const EMPTY: u8 = 0;
pub const SAND: u8 = 1;
pub const WATER: u8 = 2;
pub const STONE: u8 = 3;
pub const WOOD: u8 = 4;
pub const FIRE: u8 = 5;
pub const LAVA: u8 = 6;
pub const ACID: u8 = 7;
pub const GUNPOWDER: u8 = 8;
pub const PLANT: u8 = 9;
pub const STEAM: u8 = 10;

#[inline]
pub fn hash32(mut x: u32) -> u32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^ (x >> 16)
}

#[inline]
pub fn add_glow(base: [u8; 4], r: u16, g: u16, b: u16) -> [u8; 4] {
    [
        (base[0] as u16 + r).min(255) as u8,
        (base[1] as u16 + g).min(255) as u8,
        (base[2] as u16 + b).min(255) as u8,
        255,
    ]
}

/// Computes the RGBA color for one simulation cell.
/// Try tweaking these RGB palettes and pressing Cmd+Enter — \`sim\` stays cached (0 ms)!
#[inline]
pub fn element_color(kind: u8, variant: u8, life: u8, frame: u32, y_frac: u8) -> [u8; 4] {
    let v = variant as i16 - 128;
    match kind {
        SAND => [
            (226 + (v >> 3)).clamp(180, 252) as u8,
            (184 + (v >> 3)).clamp(140, 224) as u8,
            (92 + (v >> 4)).clamp(60, 140) as u8,
            255,
        ],
        WATER => {
            let shimmer = ((frame.wrapping_mul(3) + variant as u32) & 31) as u8;
            let boost = if shimmer < 6 { 28 } else { 0 };
            [
                (26 + (boost >> 1)) as u8,
                (132 + (v >> 4) + boost as i16).clamp(95, 220) as u8,
                (232 + (v >> 4)).clamp(195, 255) as u8,
                255,
            ]
        }
        STONE => {
            let shade = (92 + (v >> 3)).clamp(62, 126) as u8;
            [shade, shade.saturating_add(4), shade.saturating_add(14), 255]
        }
        WOOD => [
            (132 + (v >> 3)).clamp(94, 162) as u8,
            (84 + (v >> 4)).clamp(58, 110) as u8,
            (46 + (v >> 4)).clamp(30, 68) as u8,
            255,
        ],
        FIRE => {
            let hot = life.min(64) as u16;
            let r = (225 + (hot >> 1)).min(255) as u8;
            let g = (72 + hot * 3).min(248) as u8;
            let b = if hot > 42 { ((hot - 42) * 8).min(190) as u8 } else { 14 };
            [r, g, b, 255]
        }
        LAVA => {
            let pulse = (((frame >> 1) + variant as u32) & 31) as u8;
            let wave = if pulse < 16 { pulse } else { 31 - pulse };
            [
                255,
                (76 + wave * 6 + (variant & 15)).min(230),
                (12 + wave * 2).min(90),
                255,
            ]
        }
        ACID => {
            let fizz = ((frame.wrapping_mul(5) + variant as u32) & 15) as u8;
            [(132 + fizz * 4).min(220), (235 + (fizz >> 1)).min(255), 34, 255]
        }
        GUNPOWDER => {
            let g = (58 + (v >> 4)).clamp(40, 82) as u8;
            [g.saturating_add(6), g.saturating_add(4), g.saturating_add(10), 255]
        }
        PLANT => [
            (42 + (v >> 4)).clamp(24, 70) as u8,
            (176 + (v >> 3)).clamp(128, 224) as u8,
            (72 + (v >> 4)).clamp(42, 108) as u8,
            255,
        ],
        STEAM => {
            let alpha = (110 + (life as u16 * 2)).min(210) as u8;
            let bg_r = 12u16 + (y_frac as u16 >> 4);
            let bg_g = 17u16 + (y_frac as u16 >> 3);
            let bg_b = 30u16 + (y_frac as u16 >> 2);
            let a = alpha as u16;
            [
                ((bg_r * (255 - a) + 218 * a) >> 8) as u8,
                ((bg_g * (255 - a) + 228 * a) >> 8) as u8,
                ((bg_b * (255 - a) + 245 * a) >> 8) as u8,
                255,
            ]
        }
        _ => [
            10 + (y_frac >> 4),
            14 + (y_frac >> 3),
            24 + (y_frac >> 2),
            255,
        ],
    }
}
`,
        },
      },
      {
        id: 'sim',
        name: 'sim',
        kind: 'lib',
        root: 'src/lib.rs',
        deps: [],
        files: {
          'src/lib.rs': `//! Cellular-automata falling-element & chemical reaction engine.
//! Zero dependencies — compiles in parallel with \`palette\` across Web Workers!

pub const WIDTH: usize = 192;
pub const HEIGHT: usize = 128;

pub const EMPTY: u8 = 0;
pub const SAND: u8 = 1;
pub const WATER: u8 = 2;
pub const STONE: u8 = 3;
pub const WOOD: u8 = 4;
pub const FIRE: u8 = 5;
pub const LAVA: u8 = 6;
pub const ACID: u8 = 7;
pub const GUNPOWDER: u8 = 8;
pub const PLANT: u8 = 9;
pub const STEAM: u8 = 10;

#[derive(Clone, Copy)]
pub struct Cell {
    pub kind: u8,
    pub variant: u8,
    pub life: u8,
    pub stamp: u8,
}

impl Cell {
    pub const fn empty() -> Self {
        Self { kind: EMPTY, variant: 0, life: 0, stamp: 0 }
    }
}

pub struct World {
    pub cells: Vec<Cell>,
    pub tick: u32,
    pub rng: u32,
}

impl World {
    pub fn new() -> Self {
        let mut world = Self {
            cells: vec![Cell::empty(); WIDTH * HEIGHT],
            tick: 0,
            rng: 0x1337_BEEF,
        };
        world.seed_scene();
        world
    }

    #[inline]
    fn next_rand(&mut self) -> u32 {
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.rng = x;
        x
    }

    #[inline]
    fn make_cell(&mut self, kind: u8) -> Cell {
        let r = self.next_rand();
        let life = match kind {
            FIRE => 26 + (r & 31) as u8,
            STEAM => 36 + (r & 31) as u8,
            _ => 0,
        };
        Cell { kind, variant: (r >> 8) as u8, life, stamp: (self.tick & 1) as u8 }
    }

    #[inline]
    pub fn idx(x: usize, y: usize) -> usize {
        y * WIDTH + x
    }

    /// Seeds a live volcano + waterfall + wooden bridge + gunpowder valley!
    pub fn seed_scene(&mut self) {
        for cell in &mut self.cells {
            *cell = Cell::empty();
        }
        // Floor basin
        for y in (HEIGHT - 10)..HEIGHT {
            for x in 0..WIDTH {
                let c = self.make_cell(STONE);
                self.cells[Self::idx(x, y)] = c;
            }
        }
        // Left volcanic slope
        for y in 36..(HEIGHT - 10) {
            let max_x = 18 + (y - 36) / 2;
            for x in 0..max_x.min(62) {
                let c = self.make_cell(STONE);
                self.cells[Self::idx(x, y)] = c;
            }
        }
        // Volcanic magma pocket
        for y in 24..44 {
            for x in 6..26 {
                let c = self.make_cell(LAVA);
                self.cells[Self::idx(x, y)] = c;
            }
        }
        // Right waterfall ledges
        for x in 134..186 {
            for y in 42..48 {
                let c = self.make_cell(STONE);
                self.cells[Self::idx(x, y)] = c;
            }
        }
        for x in 112..152 {
            for y in 74..80 {
                let c = self.make_cell(STONE);
                self.cells[Self::idx(x, y)] = c;
            }
        }
        // Center wooden bridge + living plants + gunpowder pile
        for x in 68..114 {
            for y in 86..90 {
                let c = self.make_cell(WOOD);
                self.cells[Self::idx(x, y)] = c;
            }
        }
        for x in 76..106 {
            for y in 78..86 {
                if (x + y) % 3 != 0 {
                    let c = self.make_cell(PLANT);
                    self.cells[Self::idx(x, y)] = c;
                }
            }
        }
        for y in (HEIGHT - 22)..(HEIGHT - 10) {
            for x in 74..108 {
                let c = self.make_cell(SAND);
                self.cells[Self::idx(x, y)] = c;
            }
        }
        for y in 18..40 {
            for x in 148..178 {
                let c = self.make_cell(WATER);
                self.cells[Self::idx(x, y)] = c;
            }
        }
        for y in 79..86 {
            for x in 69..75 {
                let c = self.make_cell(GUNPOWDER);
                self.cells[Self::idx(x, y)] = c;
            }
        }
    }

    /// Paints a circular brush at (cx, cy).
    pub fn paint(&mut self, cx: i32, cy: i32, radius: i32, kind: u8) {
        let r2 = radius * radius;
        for dy in -radius..=radius {
            let y = cy + dy;
            if y < 1 || y >= (HEIGHT as i32 - 1) {
                continue;
            }
            for dx in -radius..=radius {
                if dx * dx + dy * dy > r2 {
                    continue;
                }
                let x = cx + dx;
                if x < 1 || x >= (WIDTH as i32 - 1) {
                    continue;
                }
                if kind != EMPTY && kind != STONE && kind != WOOD && (self.next_rand() & 3) == 0 {
                    continue;
                }
                let idx = Self::idx(x as usize, y as usize);
                if kind == EMPTY || self.cells[idx].kind == EMPTY || kind == FIRE || kind == LAVA || kind == ACID {
                    self.cells[idx] = if kind == EMPTY { Cell::empty() } else { self.make_cell(kind) };
                }
            }
        }
    }

    fn explode(&mut self, cx: usize, cy: usize, radius: i32) {
        let r2 = radius * radius;
        for dy in -radius..=radius {
            let y = cy as i32 + dy;
            if y < 1 || y >= HEIGHT as i32 - 1 {
                continue;
            }
            for dx in -radius..=radius {
                let dist2 = dx * dx + dy * dy;
                if dist2 > r2 {
                    continue;
                }
                let x = cx as i32 + dx;
                if x < 1 || x >= WIDTH as i32 - 1 {
                    continue;
                }
                let idx = Self::idx(x as usize, y as usize);
                if self.cells[idx].kind == STONE && dist2 > (r2 / 3) {
                    continue;
                }
                self.cells[idx] = if (self.next_rand() & 3) == 0 {
                    self.make_cell(STEAM)
                } else {
                    self.make_cell(FIRE)
                };
            }
        }
    }

    pub fn step(&mut self) {
        self.tick = self.tick.wrapping_add(1);
        let stamp = (self.tick & 1) as u8;

        // Gentle continuous volcano drip & waterfall trickle to keep the scene alive.
        if (self.tick % 9) == 0 {
            let lx = 14 + (self.next_rand() as usize % 6);
            if self.cells[Self::idx(lx, 22)].kind == EMPTY {
                self.cells[Self::idx(lx, 22)] = self.make_cell(LAVA);
            }
        }
        if (self.tick % 4) == 0 {
            let wx = 158 + (self.next_rand() as usize % 12);
            if self.cells[Self::idx(wx, 14)].kind == EMPTY {
                self.cells[Self::idx(wx, 14)] = self.make_cell(WATER);
            }
        }

        for y in (1..(HEIGHT - 1)).rev() {
            let left_to_right = ((y as u32 + self.tick) & 1) == 0;
            for step_x in 1..(WIDTH - 1) {
                let x = if left_to_right { step_x } else { WIDTH - 1 - step_x };
                let idx = Self::idx(x, y);
                let cell = self.cells[idx];
                if cell.kind == EMPTY || cell.kind == STONE || cell.kind == WOOD || cell.stamp == stamp {
                    continue;
                }
                self.cells[idx].stamp = stamp;

                match cell.kind {
                    SAND | GUNPOWDER => self.step_powder(x, y, idx, stamp),
                    WATER => self.step_water(x, y, idx, stamp),
                    LAVA => self.step_lava(x, y, idx, stamp),
                    ACID => self.step_acid(x, y, idx, stamp),
                    FIRE => self.step_fire(x, y, idx, stamp),
                    STEAM => self.step_steam(x, y, idx, stamp),
                    PLANT => self.step_plant(x, y, stamp),
                    _ => {}
                }
            }
        }
    }

    fn try_swap(&mut self, a: usize, b: usize, stamp: u8) {
        self.cells.swap(a, b);
        self.cells[b].stamp = stamp;
    }

    fn step_powder(&mut self, x: usize, y: usize, idx: usize, stamp: u8) {
        let down = Self::idx(x, y + 1);
        let dk = self.cells[down].kind;
        if dk == EMPTY || dk == WATER || dk == ACID || dk == STEAM {
            self.try_swap(idx, down, stamp);
            return;
        }
        let dir: isize = if (self.next_rand() & 1) == 0 { -1 } else { 1 };
        for d in [dir, -dir] {
            let nx = (x as isize + d) as usize;
            let diag = Self::idx(nx, y + 1);
            let k = self.cells[diag].kind;
            if k == EMPTY || k == WATER || k == STEAM {
                self.try_swap(idx, diag, stamp);
                return;
            }
        }
    }

    fn step_water(&mut self, x: usize, y: usize, idx: usize, stamp: u8) {
        let down = Self::idx(x, y + 1);
        if self.cells[down].kind == EMPTY || self.cells[down].kind == STEAM {
            self.try_swap(idx, down, stamp);
            return;
        }
        if self.cells[down].kind == FIRE {
            self.cells[down] = self.make_cell(STEAM);
            return;
        }
        let dir: isize = if (self.next_rand() & 1) == 0 { -1 } else { 1 };
        for d in [dir, -dir] {
            let nx = (x as isize + d) as usize;
            let diag = Self::idx(nx, y + 1);
            if self.cells[diag].kind == EMPTY {
                self.try_swap(idx, diag, stamp);
                return;
            }
        }
        for step in 1..=3isize {
            let nx = x as isize + dir * step;
            if nx <= 0 || nx >= (WIDTH as isize - 1) {
                break;
            }
            let side = Self::idx(nx as usize, y);
            if self.cells[side].kind == EMPTY {
                self.try_swap(idx, side, stamp);
                return;
            }
            if self.cells[side].kind != WATER {
                break;
            }
        }
    }

    fn step_lava(&mut self, x: usize, y: usize, idx: usize, stamp: u8) {
        // React with neighbors (water -> stone + steam, gunpowder -> boom, wood/plant -> fire).
        for (ox, oy) in [(0isize, 1isize), (0, -1), (1, 0), (-1, 0)] {
            let nx = (x as isize + ox) as usize;
            let ny = (y as isize + oy) as usize;
            let nidx = Self::idx(nx, ny);
            let nkind = self.cells[nidx].kind;
            match nkind {
                WATER => {
                    self.cells[idx] = self.make_cell(STONE);
                    self.cells[nidx] = self.make_cell(STEAM);
                    return;
                }
                GUNPOWDER => {
                    self.explode(nx, ny, 10);
                    return;
                }
                WOOD | PLANT if (self.next_rand() & 7) == 0 => {
                    self.cells[nidx] = self.make_cell(FIRE);
                }
                _ => {}
            }
        }
        if (self.next_rand() & 1) == 0 {
            return;
        }
        let down = Self::idx(x, y + 1);
        if self.cells[down].kind == EMPTY || self.cells[down].kind == FIRE || self.cells[down].kind == STEAM {
            self.try_swap(idx, down, stamp);
            return;
        }
        let dir: isize = if (self.next_rand() & 1) == 0 { -1 } else { 1 };
        let side = Self::idx((x as isize + dir) as usize, y);
        if self.cells[side].kind == EMPTY {
            self.try_swap(idx, side, stamp);
        }
    }

    fn step_acid(&mut self, x: usize, y: usize, idx: usize, stamp: u8) {
        let down = Self::idx(x, y + 1);
        let dk = self.cells[down].kind;
        if dk == EMPTY {
            self.try_swap(idx, down, stamp);
            return;
        }
        if (dk == STONE || dk == WOOD || dk == SAND || dk == PLANT) && (self.next_rand() & 7) == 0 {
            self.cells[down] = self.make_cell(STEAM);
            self.cells[idx] = Cell::empty();
            return;
        }
        let dir: isize = if (self.next_rand() & 1) == 0 { -1 } else { 1 };
        let side = Self::idx((x as isize + dir) as usize, y);
        if self.cells[side].kind == EMPTY {
            self.try_swap(idx, side, stamp);
        }
    }

    fn step_fire(&mut self, x: usize, y: usize, idx: usize, stamp: u8) {
        let life = self.cells[idx].life;
        if life <= 2 {
            self.cells[idx] = if (self.next_rand() & 3) == 0 { self.make_cell(STEAM) } else { Cell::empty() };
            return;
        }
        self.cells[idx].life = life.saturating_sub(1 + (self.next_rand() & 1) as u8);

        for (ox, oy) in [(0isize, -1isize), (1, 0), (-1, 0), (0, 1)] {
            let nx = (x as isize + ox) as usize;
            let ny = (y as isize + oy) as usize;
            let nidx = Self::idx(nx, ny);
            let nkind = self.cells[nidx].kind;
            match nkind {
                GUNPOWDER => {
                    self.explode(nx, ny, 11);
                    return;
                }
                WOOD | PLANT if (self.next_rand() & 15) == 0 => {
                    self.cells[nidx] = self.make_cell(FIRE);
                }
                WATER => {
                    self.cells[idx] = self.make_cell(STEAM);
                    return;
                }
                _ => {}
            }
        }
        let drift = (self.next_rand() % 3) as isize - 1;
        let up = Self::idx((x as isize + drift).clamp(1, WIDTH as isize - 2) as usize, y - 1);
        if self.cells[up].kind == EMPTY {
            self.try_swap(idx, up, stamp);
        }
    }

    fn step_steam(&mut self, x: usize, y: usize, idx: usize, stamp: u8) {
        let life = self.cells[idx].life;
        if life <= 1 || y <= 2 {
            self.cells[idx] = Cell::empty();
            return;
        }
        if (self.next_rand() & 3) == 0 {
            self.cells[idx].life = life - 1;
        }
        let drift = (self.next_rand() % 3) as isize - 1;
        let up = Self::idx((x as isize + drift).clamp(1, WIDTH as isize - 2) as usize, y - 1);
        if self.cells[up].kind == EMPTY || self.cells[up].kind == WATER {
            self.try_swap(idx, up, stamp);
        }
    }

    fn step_plant(&mut self, x: usize, y: usize, _stamp: u8) {
        if (self.next_rand() & 31) != 0 {
            return;
        }
        for (ox, oy) in [(0isize, -1isize), (1, 0), (-1, 0), (0, 1)] {
            let nx = (x as isize + ox) as usize;
            let ny = (y as isize + oy) as usize;
            let nidx = Self::idx(nx, ny);
            if self.cells[nidx].kind == WATER {
                self.cells[nidx] = self.make_cell(PLANT);
                return;
            }
        }
    }

    pub fn active_particles(&self) -> usize {
        self.cells.iter().filter(|c| c.kind != EMPTY).count()
    }
}
`,
        },
      },
      {
        id: 'render',
        name: 'render',
        kind: 'lib',
        root: 'src/lib.rs',
        deps: ['palette', 'sim'],
        files: {
          'src/lib.rs': `//! Real-time framebuffer shader & dynamic lava/fire bloom renderer.
//! Depends on \`palette\` and \`sim\` — starts compiling immediately via .rmeta pipelining!

use sim::{FIRE, HEIGHT, LAVA, WIDTH, World};

/// Renders the world into \`rgba\` (WIDTH * HEIGHT * 4) with additive emissive glow.
pub fn draw_world(world: &World, rgba: &mut [u8], frame: u32) {
    let mut glow = [0u16; WIDTH * HEIGHT];

    for y in 0..HEIGHT {
        let y_frac = ((y * 255) / HEIGHT) as u8;
        for x in 0..WIDTH {
            let idx = y * WIDTH + x;
            let cell = world.cells[idx];
            let color = palette::element_color(cell.kind, cell.variant, cell.life, frame, y_frac);
            let off = idx * 4;
            rgba[off..off + 4].copy_from_slice(&color);

            if cell.kind == LAVA || cell.kind == FIRE {
                let strength: u16 = if cell.kind == LAVA { 48 } else { 32 };
                let y0 = y.saturating_sub(3);
                let y1 = (y + 3).min(HEIGHT - 1);
                let x0 = x.saturating_sub(3);
                let x1 = (x + 3).min(WIDTH - 1);
                for gy in y0..=y1 {
                    let dy = gy.abs_diff(y) as u16;
                    for gx in x0..=x1 {
                        let dist = dy + gx.abs_diff(x) as u16;
                        if dist > 0 && dist <= 4 {
                            let add = strength / (dist + 1);
                            let gidx = gy * WIDTH + gx;
                            glow[gidx] = glow[gidx].saturating_add(add).min(160);
                        }
                    }
                }
            }
        }
    }

    // Apply warm emissive glow halo around magma and flames.
    for (idx, &g) in glow.iter().enumerate() {
        if g > 0 {
            let off = idx * 4;
            let base = [rgba[off], rgba[off + 1], rgba[off + 2], 255];
            let lit = palette::add_glow(base, g, (g * 2) / 5, g / 10);
            rgba[off..off + 4].copy_from_slice(&lit);
        }
    }
}
`,
        },
      },
      {
        id: 'elementia',
        name: 'elementia',
        kind: 'cdylib',
        root: 'src/lib.rs',
        deps: ['sim', 'render'],
        files: {
          'src/lib.rs': `//! Elementia — 4-Crate Interactive Falling-Element Physics Sandbox!
//! Try editing BRUSH_RADIUS or colors in \`palette/src/lib.rs\` and press Cmd+Enter!
//! Unchanged upstream crates hit the browser's content-addressed cache in 0 ms.

use std::sync::{Mutex, OnceLock};
use sim::{HEIGHT, WIDTH, World};

const BRUSH_RADIUS: i32 = 4;

struct App {
    world: World,
    framebuffer: Box<[u8; WIDTH * HEIGHT * 4]>,
}

static APP: OnceLock<Mutex<App>> = OnceLock::new();

#[link(wasm_import_module = "env")]
unsafe extern "C" {
    fn host_log(ptr: *const u8, len: usize);
}

fn log(msg: &str) {
    // SAFETY: host_log reads valid UTF-8 from WASM linear memory synchronously.
    unsafe { host_log(msg.as_ptr(), msg.len()) };
}

fn app() -> &'static Mutex<App> {
    APP.get_or_init(|| {
        Mutex::new(App {
            world: World::new(),
            framebuffer: vec![0u8; WIDTH * HEIGHT * 4].into_boxed_slice().try_into().unwrap(),
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn main_run() {
    let count = app().lock().unwrap().world.active_particles();
    log(&format!(
        "Elementia ready ({WIDTH}x{HEIGHT}, {count} initial particles) — 4 crates linked by libwild!"
    ));
    log("Drag on the canvas to pour Lava, Water, Gunpowder, Fire, Acid, or Sand. Check the BUILD TIMELINE tab!");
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
    let guard = app().lock().unwrap();
    guard.framebuffer.as_ptr()
}

#[unsafe(no_mangle)]
pub extern "C" fn on_pointer(x: f32, y: f32, down: u32, tool: u32) {
    if down == 0 {
        return;
    }
    let mut guard = app().lock().unwrap();
    guard.world.paint(x as i32, y as i32, BRUSH_RADIUS, tool as u8);
}

#[unsafe(no_mangle)]
pub extern "C" fn render_frame(frame: u32) {
    let mut guard = app().lock().unwrap();
    let app = &mut *guard;
    if frame == 0 {
        app.world.seed_scene();
    }
    app.world.step();
    render::draw_world(&app.world, &mut app.framebuffer[..], frame);
}
`,
        },
      },
    ],
  },

  corpus_tree: {
    title: 'Real Crates — 15-Crate Tree',
    badge: '15 Crates · 8-Way Parallel',
    crateName: 'log_analyzer',
    optLevel: '2',
    description:
      'Compiles 14 real crates.io crates from our differential test corpus (memchr, regex-syntax, regex-automata, regex, aho-corasick, hashbrown, foldhash, allocator-api2, equivalent, serde_core, serde, serde_json, itoa, ryu) + this app — 350 Rust files, 8.6 MB source, all 4 Rust editions — in parallel across your Web Workers!',
    bundleUrl: 'assets/corpus-tree.json.gz',
    appCrate: {
      id: 'log_analyzer',
      name: 'log_analyzer',
      kind: 'cdylib',
      edition: '2024',
      root: 'src/main.rs',
      deps: ['aho_corasick', 'hashbrown', 'memchr', 'regex', 'serde', 'serde_json'],
      files: {
        'src/main.rs': String.raw`//! Real-world 15-crate differential corpus workload compiled 100% in your browser!
//!
//! Dependencies compiled from raw crates.io source across parallel Web Workers:
//!   memchr, aho-corasick, regex-syntax, regex-automata, regex,
//!   allocator-api2, equivalent, foldhash, hashbrown,
//!   itoa, ryu, serde_core, serde, serde_json
//!
//! Try editing LOG_LINES or the RegexSet patterns below and hit Run (Cmd/Ctrl+Enter):
//! all 14 crates.io crates hit the content-addressed cache (0 ms) and only this app recompiles!

use std::collections::BTreeMap;

use aho_corasick::AhoCorasick;
use hashbrown::{HashMap, HashSet};
use regex::{Regex, RegexSet};
use serde::ser::SerializeStruct;
use serde::{Serialize, Serializer};
use serde_json::{Value, json};

const LOG_LINES: usize = 400;
const SEED: u64 = 0x5eed;

const MODULES: [&str; 6] = [
    "net::tcp",
    "net::udp",
    "store::disk",
    "store::cache",
    "app::http",
    "app::auth",
];
const LEVELS: [&str; 4] = ["DEBUG", "INFO", "WARN", "ERROR"];
const VERBS: [&str; 8] = [
    "sent",
    "received",
    "dropped",
    "opened",
    "closed",
    "rejected",
    "accepted",
    "retried",
];
const TAGS: [&str; 5] = ["hot", "cold", "retry", "slow", "bulk"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Level {
    Debug,
    Info,
    Warn,
    Error,
}

impl Level {
    fn as_str(self) -> &'static str {
        match self {
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
        }
    }
}

impl Serialize for Level {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Entry {
    line: usize,
    at: String,
    level: Level,
    module: String,
    verb: String,
    bytes: u64,
    peer: Option<String>,
    millis: f64,
    tags: Vec<String>,
}

impl Serialize for Entry {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let field_count = if self.peer.is_some() { 9 } else { 8 };
        let mut st = serializer.serialize_struct("Entry", field_count)?;
        st.serialize_field("line", &self.line)?;
        st.serialize_field("at", &self.at)?;
        st.serialize_field("level", &self.level)?;
        st.serialize_field("module", &self.module)?;
        st.serialize_field("verb", &self.verb)?;
        st.serialize_field("bytes", &self.bytes)?;
        if let Some(ref peer) = self.peer {
            st.serialize_field("peer", peer)?;
        }
        st.serialize_field("millis", &self.millis)?;
        st.serialize_field("tags", &self.tags)?;
        st.end()
    }
}

/// Deterministic LCG matching corpus/tree/large.
struct Sequence(u64);

impl Sequence {
    fn next(&mut self, bound: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) % bound
    }
}

fn log_text(lines: usize, seed: u64) -> String {
    let mut seq = Sequence(seed);
    let mut text = String::new();
    for line in 0..lines {
        let level = LEVELS[seq.next(4) as usize];
        let module = MODULES[seq.next(6) as usize];
        let verb = VERBS[seq.next(8) as usize];
        let bytes = seq.next(100_000);
        let millis = seq.next(50_000) as f64 / 7.0;
        let (hours, minutes, seconds) = (line / 3600 % 24, line / 60 % 60, line % 60);
        let peer = match seq.next(3) {
            0 => String::new(),
            _ => format!(" peer=10.{}.{}.{}", seq.next(3), seq.next(256), seq.next(256)),
        };
        let tags: Vec<String> =
            (0..seq.next(4)).map(|_| format!("#{}", TAGS[seq.next(5) as usize])).collect();
        text.push_str(&format!(
            "2026-12-05T{hours:02}:{minutes:02}:{seconds:02}Z {level:5} {module}: {verb} {bytes} bytes in {millis:.3}ms{peer} {}\n",
            tags.join(" ")
        ));
        if seq.next(10) == 0 {
            text.push_str("   continuation: ünïcödé payload λ → ∞ \u{1F600} error-free\n");
        }
    }
    text
}

fn level_of(word: &str) -> Level {
    match word {
        "DEBUG" => Level::Debug,
        "INFO" => Level::Info,
        "WARN" => Level::Warn,
        _ => Level::Error,
    }
}

fn fnv1a(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .fold(0xcbf2_9ce4_8422_2325, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
}

fn main() {
    let text = log_text(LOG_LINES, SEED);

    // 1. Split lines with memchr
    let mut lines = Vec::new();
    let mut start = 0usize;
    for end in memchr::memchr_iter(b'\n', text.as_bytes()) {
        lines.push(&text[start..end]);
        start = end + 1;
    }

    // 2. Parse structured log lines with named-group regex
    let line_re = Regex::new(
        r"^(?P<at>\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z)\s+(?P<level>DEBUG|INFO|WARN|ERROR)\s+(?P<module>[a-z]+::[a-z]+):\s+(?P<verb>[a-z]+)\s+(?P<bytes>\d+)\s+bytes\s+in\s+(?P<millis>\d+\.\d+)ms(?:\s+peer=(?P<peer>\d+\.\d+\.\d+\.\d+))?(?P<rest>.*)$",
    )
    .expect("valid line regex");
    let tag_re = Regex::new(r"#([a-z]+)").expect("valid tag regex");

    // 3. Multi-pattern Unicode RegexSet + Aho-Corasick verb scanner + byte regex
    let pattern_set = RegexSet::new([
        r"\bERROR\b",
        r"\bpeer=10\.0\.",
        r"#retry\b",
        r"\p{Greek}",
        r"(?i)error-free",
    ])
    .expect("valid RegexSet");
    let verb_ac = AhoCorasick::new(VERBS).expect("valid AhoCorasick");
    let lambda_re = regex::bytes::Regex::new("\u{03bb}").expect("valid bytes regex");

    let mut entries = Vec::with_capacity(lines.len());
    let mut unparsed = 0usize;
    let mut set_counts = [0usize; 5];
    let mut verb_counts = [0usize; 8];
    let mut bytes_by_module: HashMap<String, u64> = HashMap::new();
    let mut levels: BTreeMap<String, usize> = BTreeMap::new();
    let mut tags_seen: HashSet<String> = HashSet::new();
    let mut slowest: Option<(usize, f64)> = None;

    for (idx, line) in lines.iter().enumerate() {
        for m in pattern_set.matches(line) {
            set_counts[m] += 1;
        }
        for m in verb_ac.find_iter(line) {
            verb_counts[m.pattern().as_usize()] += 1;
        }
        if let Some(caps) = line_re.captures(line) {
            let level = level_of(&caps["level"]);
            let module = caps["module"].to_owned();
            let bytes: u64 = caps["bytes"].parse().unwrap_or(0);
            let millis: f64 = caps["millis"].parse().unwrap_or(0.0);
            let tags: Vec<String> = tag_re
                .captures_iter(&caps["rest"])
                .map(|c| {
                    let tag = c[1].to_owned();
                    tags_seen.insert(tag.clone());
                    tag
                })
                .collect();

            *bytes_by_module.entry(module.clone()).or_insert(0) += bytes;
            *levels.entry(level.as_str().to_owned()).or_insert(0) += 1;
            if slowest.is_none_or(|(_, best)| millis > best) {
                slowest = Some((idx + 1, millis));
            }

            entries.push(Entry {
                line: idx + 1,
                at: caps["at"].to_owned(),
                level,
                module,
                verb: caps["verb"].to_owned(),
                bytes,
                peer: caps.name("peer").map(|m| m.as_str().to_owned()),
                millis,
                tags,
            });
        } else {
            unparsed += 1;
        }
    }

    // 4. Redact IPv4 peers with Regex::replace_all & count UTF-8 lambdas with regex::bytes
    let ip_re = Regex::new(r"10\.\d+\.\d+\.\d+").expect("valid ip regex");
    let redacted = ip_re.replace_all(&text, "10.x.x.x");
    let lambdas = lambda_re.find_iter(text.as_bytes()).count();

    // 5. Serialize entries with serde + serde_json and round-trip walk via serde_json::Value
    let json_payload = serde_json::to_string(&entries).expect("serialize entries");
    let parsed: Value = serde_json::from_str(&json_payload).expect("parse entries JSON");
    let bytes_in_value: u64 = parsed
        .as_array()
        .expect("JSON array")
        .iter()
        .map(|item| item["bytes"].as_u64().unwrap_or(0))
        .sum();

    let (busiest_mod, busiest_bytes) = bytes_by_module
        .iter()
        .max_by_key(|&(_, total)| *total)
        .map(|(m, &b)| (m.clone(), b))
        .unwrap_or_default();
    let (slow_line, slow_millis) = slowest.unwrap_or((0, 0.0));

    let mut tag_list: Vec<_> = tags_seen.into_iter().collect();
    tag_list.sort();

    let summary = serde_json::to_string_pretty(&json!({
        "busiest_module": busiest_mod,
        "busiest_bytes": busiest_bytes,
        "slowest_entry": { "line": slow_line, "millis": (slow_millis * 1000.0).round() / 1000.0 },
        "avg_bytes_per_entry": (bytes_in_value as f64 / entries.len().max(1) as f64).round(),
        "levels": levels,
        "tags": tag_list,
    }))
    .expect("pretty summary");

    println!("=== Real 15-Crate Differential Corpus Benchmark (pure browser WASM) ===");
    println!(
        "lines={}  parsed={}  continuations={}  greek_lambdas={}",
        lines.len(),
        entries.len(),
        unparsed,
        lambdas
    );
    println!("RegexSet hits      = {set_counts:?}");
    println!("AhoCorasick verbs  = {verb_counts:?}");
    println!(
        "Redacted log       = {} bytes (fnv1a={:016x})",
        redacted.len(),
        fnv1a(redacted.as_bytes())
    );
    println!(
        "serde_json payload = {} bytes (fnv1a={:016x}, verified_bytes={bytes_in_value})",
        json_payload.len(),
        fnv1a(json_payload.as_bytes())
    );
    println!("\n{summary}");
}
`,
      },
    },
  },

  prism3d: {
    title: 'Prism3D — 4-Crate Reflective Raytracer',
    badge: '4 Crates · 3D Orbit',
    crateName: 'prism3d',
    optLevel: '3',
    description:
      '4-crate multi-bounce reflective raytracer (math3d -> materials -> tracer -> prism3d). Drag on the canvas to orbit the camera around chrome & glossy spheres!',
    controls: [
      { id: 0, label: 'Studio', color: '#38bdf8' },
      { id: 1, label: 'Sunset', color: '#f97316' },
      { id: 2, label: 'Cyber', color: '#c084fc' },
      { id: 3, label: 'Emerald', color: '#10b981' },
    ],
    defaultTool: 0,
    crates: [
      {
        id: 'math3d',
        name: 'math3d',
        kind: 'lib',
        root: 'src/lib.rs',
        deps: [],
        files: {
          'src/lib.rs': `//! Lightweight 3D vector & ray math crate.

#[derive(Clone, Copy)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Vec3 {
    #[inline]
    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    #[inline]
    pub fn add(self, o: Self) -> Self {
        Self::new(self.x + o.x, self.y + o.y, self.z + o.z)
    }

    #[inline]
    pub fn sub(self, o: Self) -> Self {
        Self::new(self.x - o.x, self.y - o.y, self.z - o.z)
    }

    #[inline]
    pub fn scale(self, s: f32) -> Self {
        Self::new(self.x * s, self.y * s, self.z * s)
    }

    #[inline]
    pub fn mul(self, o: Self) -> Self {
        Self::new(self.x * o.x, self.y * o.y, self.z * o.z)
    }

    #[inline]
    pub fn dot(self, o: Self) -> f32 {
        self.x * o.x + self.y * o.y + self.z * o.z
    }

    #[inline]
    pub fn cross(self, o: Self) -> Self {
        Self::new(
            self.y * o.z - self.z * o.y,
            self.z * o.x - self.x * o.z,
            self.x * o.y - self.y * o.x,
        )
    }

    #[inline]
    pub fn norm(self) -> Self {
        let len = self.dot(self).sqrt();
        if len > 1e-6 { self.scale(1.0 / len) } else { self }
    }

    #[inline]
    pub fn reflect(self, n: Self) -> Self {
        self.sub(n.scale(2.0 * self.dot(n)))
    }

    #[inline]
    pub fn lerp(self, o: Self, t: f32) -> Self {
        self.scale(1.0 - t).add(o.scale(t))
    }
}

#[derive(Clone, Copy)]
pub struct Ray {
    pub origin: Vec3,
    pub dir: Vec3,
}
`,
        },
      },
      {
        id: 'materials',
        name: 'materials',
        kind: 'lib',
        root: 'src/lib.rs',
        deps: ['math3d'],
        files: {
          'src/lib.rs': `//! Sky domes, lighting themes, procedural checkerboard floor, and ACES tone mapping.

use math3d::Vec3;

#[derive(Clone, Copy)]
pub struct Material {
    pub albedo: Vec3,
    pub reflectivity: f32,
    pub spec_power: f32,
}

#[derive(Clone, Copy)]
pub struct Theme {
    pub sun_dir: Vec3,
    pub sun_color: Vec3,
    pub sky_horizon: Vec3,
    pub sky_zenith: Vec3,
    pub floor_a: Vec3,
    pub floor_b: Vec3,
}

pub fn theme(id: u32) -> Theme {
    match id {
        1 => Theme {
            sun_dir: Vec3::new(-0.7, 0.35, -0.6).norm(),
            sun_color: Vec3::new(1.5, 0.85, 0.45),
            sky_horizon: Vec3::new(0.95, 0.42, 0.22),
            sky_zenith: Vec3::new(0.12, 0.10, 0.28),
            floor_a: Vec3::new(0.24, 0.16, 0.18),
            floor_b: Vec3::new(0.08, 0.06, 0.10),
        },
        2 => Theme {
            sun_dir: Vec3::new(0.5, 0.65, -0.55).norm(),
            sun_color: Vec3::new(0.85, 0.55, 1.55),
            sky_horizon: Vec3::new(0.32, 0.08, 0.42),
            sky_zenith: Vec3::new(0.04, 0.04, 0.12),
            floor_a: Vec3::new(0.16, 0.10, 0.28),
            floor_b: Vec3::new(0.04, 0.18, 0.24),
        },
        3 => Theme {
            sun_dir: Vec3::new(0.4, 0.8, 0.4).norm(),
            sun_color: Vec3::new(0.85, 1.35, 1.05),
            sky_horizon: Vec3::new(0.16, 0.48, 0.42),
            sky_zenith: Vec3::new(0.04, 0.12, 0.16),
            floor_a: Vec3::new(0.18, 0.26, 0.24),
            floor_b: Vec3::new(0.06, 0.10, 0.10),
        },
        _ => Theme {
            sun_dir: Vec3::new(0.6, 0.72, -0.35).norm(),
            sun_color: Vec3::new(1.25, 1.18, 1.05),
            sky_horizon: Vec3::new(0.62, 0.78, 0.96),
            sky_zenith: Vec3::new(0.10, 0.24, 0.52),
            floor_a: Vec3::new(0.72, 0.75, 0.80),
            floor_b: Vec3::new(0.14, 0.17, 0.22),
        },
    }
}

pub fn sample_sky(dir: Vec3, th: Theme) -> Vec3 {
    let t = dir.y.clamp(0.0, 1.0).powf(0.55);
    let mut col = th.sky_horizon.lerp(th.sky_zenith, t);
    let sun_amt = dir.dot(th.sun_dir).max(0.0);
    col = col.add(th.sun_color.scale(sun_amt.powf(48.0) * 1.4 + sun_amt.powf(6.0) * 0.18));
    col
}

pub fn floor_material(p: Vec3, th: Theme) -> Material {
    let cx = p.x.floor() as i32;
    let cz = p.z.floor() as i32;
    let even = ((cx + cz) & 1) == 0;
    Material {
        albedo: if even { th.floor_a } else { th.floor_b },
        reflectivity: if even { 0.32 } else { 0.18 },
        spec_power: 32.0,
    }
}

#[inline]
pub fn tonemap_aces(c: Vec3) -> [u8; 4] {
    let map = |v: f32| -> u8 {
        let x = v.max(0.0);
        let mapped = (x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14);
        let gamma = mapped.clamp(0.0, 1.0).powf(1.0 / 2.2);
        (gamma * 255.0) as u8
    };
    [map(c.x), map(c.y), map(c.z), 255]
}
`,
        },
      },
      {
        id: 'tracer',
        name: 'tracer',
        kind: 'lib',
        root: 'src/lib.rs',
        deps: ['math3d', 'materials'],
        files: {
          'src/lib.rs': `//! Multi-bounce recursive reflective raytracer.
//! Starts compiling as soon as \`materials\` finishes analysis (.rmeta pipelining)!

use materials::{Material, Theme, floor_material, sample_sky, tonemap_aces};
use math3d::{Ray, Vec3};

#[derive(Clone, Copy)]
pub struct Sphere {
    pub center: Vec3,
    pub radius: f32,
    pub mat: Material,
}

pub fn build_scene(time: f32) -> [Sphere; 4] {
    let a = time * 0.9;
    [
        // Central mirror chrome sphere
        Sphere {
            center: Vec3::new(0.0, 1.05 + (time * 1.4).sin() * 0.12, 0.0),
            radius: 1.05,
            mat: Material { albedo: Vec3::new(0.94, 0.96, 1.0), reflectivity: 0.86, spec_power: 96.0 },
        },
        // Orbiting ruby sphere
        Sphere {
            center: Vec3::new(a.cos() * 2.35, 0.62, a.sin() * 2.35),
            radius: 0.62,
            mat: Material { albedo: Vec3::new(0.95, 0.22, 0.30), reflectivity: 0.42, spec_power: 64.0 },
        },
        // Orbiting gold sphere
        Sphere {
            center: Vec3::new((a + 2.094).cos() * 2.35, 0.55, (a + 2.094).sin() * 2.35),
            radius: 0.55,
            mat: Material { albedo: Vec3::new(0.98, 0.76, 0.24), reflectivity: 0.65, spec_power: 72.0 },
        },
        // Orbiting cyan glass-like sphere
        Sphere {
            center: Vec3::new((a + 4.188).cos() * 2.35, 0.58, (a + 4.188).sin() * 2.35),
            radius: 0.58,
            mat: Material { albedo: Vec3::new(0.18, 0.86, 0.95), reflectivity: 0.58, spec_power: 84.0 },
        },
    ]
}

fn intersect(ray: Ray, spheres: &[Sphere; 4], th: Theme) -> Option<(f32, Vec3, Vec3, Material)> {
    let mut best_t = 1e9f32;
    let mut hit: Option<(Vec3, Material)> = None;

    for s in spheres {
        let oc = ray.origin.sub(s.center);
        let b = oc.dot(ray.dir);
        let c = oc.dot(oc) - s.radius * s.radius;
        let disc = b * b - c;
        if disc > 0.0 {
            let t = -b - disc.sqrt();
            if t > 0.002 && t < best_t {
                best_t = t;
                let p = ray.origin.add(ray.dir.scale(t));
                hit = Some((p.sub(s.center).scale(1.0 / s.radius), s.mat));
            }
        }
    }

    if ray.dir.y < -1e-4 {
        let t = -ray.origin.y / ray.dir.y;
        if t > 0.002 && t < best_t && t < 48.0 {
            best_t = t;
            let p = ray.origin.add(ray.dir.scale(t));
            hit = Some((Vec3::new(0.0, 1.0, 0.0), floor_material(p, th)));
        }
    }

    hit.map(|(n, mat)| (best_t, ray.origin.add(ray.dir.scale(best_t)), n, mat))
}

fn in_shadow(origin: Vec3, sun_dir: Vec3, spheres: &[Sphere; 4]) -> bool {
    for s in spheres {
        let oc = origin.sub(s.center);
        let b = oc.dot(sun_dir);
        let c = oc.dot(oc) - s.radius * s.radius;
        let disc = b * b - c;
        if disc > 0.0 && (-b - disc.sqrt()) > 0.004 {
            return true;
        }
    }
    false
}

fn trace(mut ray: Ray, spheres: &[Sphere; 4], th: Theme) -> Vec3 {
    let mut color = Vec3::new(0.0, 0.0, 0.0);
    let mut throughput = Vec3::new(1.0, 1.0, 1.0);

    for _bounce in 0..3 {
        let Some((t, pos, normal, mat)) = intersect(ray, spheres, th) else {
            color = color.add(throughput.mul(sample_sky(ray.dir, th)));
            break;
        };

        let shadowed = in_shadow(pos.add(normal.scale(0.005)), th.sun_dir, spheres);
        let ndl = normal.dot(th.sun_dir).max(0.0);
        let ambient = th.sky_horizon.scale(0.22);
        let direct = if shadowed {
            Vec3::new(0.0, 0.0, 0.0)
        } else {
            let half = th.sun_dir.sub(ray.dir).norm();
            let spec = normal.dot(half).max(0.0).powf(mat.spec_power);
            th.sun_color.scale(ndl * 0.92).add(th.sun_color.scale(spec * 0.65))
        };

        let local = mat.albedo.mul(ambient.add(direct));
        let fog = (1.0 - (t * 0.025).min(0.65)).max(0.35);
        let shaded = local.lerp(th.sky_horizon, 1.0 - fog);

        // Fresnel boost at grazing angles
        let ndv = (-ray.dir.dot(normal)).clamp(0.0, 1.0);
        let fresnel = mat.reflectivity + (1.0 - mat.reflectivity) * (1.0 - ndv).powf(4.0) * 0.55;

        color = color.add(throughput.mul(shaded.scale(1.0 - fresnel)));
        throughput = throughput.mul(mat.albedo.lerp(Vec3::new(1.0, 1.0, 1.0), 0.55).scale(fresnel));
        if throughput.x.max(throughput.y).max(throughput.z) < 0.03 {
            break;
        }
        ray = Ray { origin: pos.add(normal.scale(0.004)), dir: ray.dir.reflect(normal).norm() };
    }
    color
}

pub fn render_scene(rgba: &mut [u8], width: usize, height: usize, yaw: f32, pitch: f32, time: f32, theme_id: u32) {
    let th = materials::theme(theme_id);
    let spheres = build_scene(time);

    let dist = 5.4f32;
    let cam_pos = Vec3::new(
        yaw.cos() * pitch.cos() * dist,
        (pitch.sin() * dist + 1.2).max(0.45),
        yaw.sin() * pitch.cos() * dist,
    );
    let target = Vec3::new(0.0, 0.85, 0.0);
    let forward = target.sub(cam_pos).norm();
    let right = forward.cross(Vec3::new(0.0, 1.0, 0.0)).norm();
    let up = right.cross(forward);

    let aspect = width as f32 / height as f32;
    for y in 0..height {
        let v = 1.0 - 2.0 * ((y as f32 + 0.5) / height as f32);
        for x in 0..width {
            let u = (2.0 * ((x as f32 + 0.5) / width as f32) - 1.0) * aspect;
            let dir = forward.add(right.scale(u * 0.55)).add(up.scale(v * 0.55)).norm();
            let col = trace(Ray { origin: cam_pos, dir }, &spheres, th);
            let off = (y * width + x) * 4;
            rgba[off..off + 4].copy_from_slice(&tonemap_aces(col));
        }
    }
}
`,
        },
      },
      {
        id: 'prism3d',
        name: 'prism3d',
        kind: 'cdylib',
        root: 'src/lib.rs',
        deps: ['math3d', 'materials', 'tracer'],
        files: {
          'src/lib.rs': `//! Prism3D — 4-Crate Interactive Reflective Raytracer!
//! Drag on the canvas to orbit the camera; switch lighting themes above the canvas.

use std::sync::{Mutex, OnceLock};

const WIDTH: usize = 160;
const HEIGHT: usize = 120;

struct State {
    yaw: f32,
    pitch: f32,
    theme: u32,
    user_orbit: bool,
    framebuffer: Box<[u8; WIDTH * HEIGHT * 4]>,
}

static STATE: OnceLock<Mutex<State>> = OnceLock::new();

#[link(wasm_import_module = "env")]
unsafe extern "C" {
    fn host_log(ptr: *const u8, len: usize);
}

fn log(msg: &str) {
    // SAFETY: host_log reads valid UTF-8 from WASM linear memory synchronously.
    unsafe { host_log(msg.as_ptr(), msg.len()) };
}

fn state() -> &'static Mutex<State> {
    STATE.get_or_init(|| {
        Mutex::new(State {
            yaw: 0.65,
            pitch: 0.24,
            theme: 0,
            user_orbit: false,
            framebuffer: vec![0u8; WIDTH * HEIGHT * 4].into_boxed_slice().try_into().unwrap(),
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn main_run() {
    log("Prism3D ready — 4-crate reflective raytracer (3 bounces + shadows + ACES tonemap)!");
    log("Drag on the canvas to orbit the camera, or switch Studio / Sunset / Cyber / Emerald themes!");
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
    state().lock().unwrap().framebuffer.as_ptr()
}

#[unsafe(no_mangle)]
pub extern "C" fn on_pointer(x: f32, y: f32, down: u32, tool: u32) {
    let mut guard = state().lock().unwrap();
    guard.theme = tool;
    if down != 0 {
        guard.user_orbit = true;
        guard.yaw = (x / WIDTH as f32) * core::f32::consts::TAU;
        guard.pitch = ((0.5 - y / HEIGHT as f32) * 1.1).clamp(-0.05, 0.95);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn render_frame(frame: u32) {
    let mut guard = state().lock().unwrap();
    let st = &mut *guard;
    if !st.user_orbit {
        st.yaw = 0.65 + frame as f32 * 0.014;
    }
    let time = frame as f32 * 0.032;
    let yaw = st.yaw;
    let pitch = st.pitch;
    let theme = st.theme;
    tracer::render_scene(&mut st.framebuffer[..], WIDTH, HEIGHT, yaw, pitch, time, theme);
}
`,
        },
      },
    ],
  },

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
