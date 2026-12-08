use base64::Engine as _;
use glam::{Mat4, Quat, Vec3, Vec4};
use memchr::{memchr, memchr2, memchr3, memmem};
use wide::{f32x4, f64x2, i32x4, u8x16};

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn run_wide() -> u64 {
    let mut acc_f32 = f32x4::splat(0.5);
    let step_f32 = f32x4::new([0.125, -0.25, 0.375, -0.5]);
    let mul_f32 = f32x4::new([1.001, 0.999, 1.002, 0.998]);
    let mut acc_i32 = i32x4::new([11, 23, 37, 53]);
    let mut acc_u8 = u8x16::splat(0x5a);

    for i in 0_i32..256 {
        let v = f32x4::splat((i % 17) as f32 * 0.25);
        acc_f32 = (acc_f32 + step_f32).max(f32x4::splat(-4.0)).min(f32x4::splat(4.0));
        acc_f32 = acc_f32 * mul_f32 + v * f32x4::splat(0.0625);

        let lane = i32x4::new([i, i.wrapping_mul(3), i ^ 0x55, i.wrapping_add(19)]);
        acc_i32 = (acc_i32 + lane) ^ (acc_i32 >> 1);

        let mask = u8x16::splat((i as u8).wrapping_mul(13));
        acc_u8 = (acc_u8 + mask) ^ u8x16::splat(0xa5);
    }

    let mut acc_f64 = f64x2::new([1.25, -2.5]);
    for i in 0..128 {
        let d = f64x2::new([f64::from(i) * 0.015_625, -f64::from(i) * 0.007_812_5]);
        acc_f64 = (acc_f64 + d) * f64x2::new([0.996_093_75, 0.998_046_875]);
    }

    let mut raw = Vec::with_capacity(64);
    for x in acc_f32.to_array() {
        raw.extend_from_slice(&(x.round() as i32).to_le_bytes());
    }
    for x in acc_i32.to_array() {
        raw.extend_from_slice(&x.to_le_bytes());
    }
    raw.extend_from_slice(&acc_u8.to_array());
    for x in acc_f64.to_array() {
        raw.extend_from_slice(&((x * 1024.0).round() as i64).to_le_bytes());
    }
    fnv1a(&raw)
}

fn run_glam() -> u64 {
    let mut sum = Vec4::ZERO;
    for i in 0_u32..120 {
        let angle = (i as f32) * 0.05;
        let axis = Vec3::new(1.0, 2.0, 3.0).normalize();
        let rot = Quat::from_axis_angle(axis, angle);
        let tr = Mat4::from_scale_rotation_translation(
            Vec3::new(1.0 + (i % 5) as f32 * 0.1, 0.9, 1.1),
            rot,
            Vec3::new((i % 7) as f32, -((i % 11) as f32), (i % 13) as f32),
        );
        let inv = tr.inverse();
        let p = Vec4::new((i as f32) * 0.25, -1.5, 2.25, 1.0);
        let mapped = tr * p;
        let roundtrip = inv * mapped;
        sum += mapped * 0.01 + roundtrip;
    }
    let q = [
        (sum.x * 100.0).round() as i64,
        (sum.y * 100.0).round() as i64,
        (sum.z * 100.0).round() as i64,
        (sum.w * 100.0).round() as i64,
    ];
    let mut bytes = [0_u8; 32];
    for (idx, v) in q.iter().enumerate() {
        bytes[idx * 8..(idx + 1) * 8].copy_from_slice(&v.to_le_bytes());
    }
    fnv1a(&bytes)
}

fn run_memchr_and_hashes() -> (usize, usize, u32, String) {
    let mut buf = Vec::with_capacity(8192);
    for i in 0_usize..256 {
        let line = format!("row={i:03};key=sabi_simd_lane_{};val={};end\n", i % 19, i * 37);
        buf.extend_from_slice(line.as_bytes());
    }

    let mut semi_count = 0_usize;
    let mut pos = 0;
    while let Some(off) = memchr(b';', &buf[pos..]) {
        semi_count += 1;
        pos += off + 1;
    }

    let first_sep = memchr2(b'=', b';', &buf).unwrap_or(0);
    let first_three = memchr3(b'z', b's', b'e', &buf).unwrap_or(0);
    let finder = memmem::Finder::new(b"sabi_simd_lane_7");
    let pattern_hits = finder.find_iter(&buf).count();

    let crc = crc32fast::hash(&buf);
    let b3 = blake3::hash(&buf);
    let encoded = base64::engine::general_purpose::STANDARD.encode(b3.as_bytes());
    let decoded = base64::engine::general_purpose::STANDARD.decode(&encoded).expect("base64 roundtrip");
    assert_eq!(decoded.as_slice(), b3.as_bytes());

    (semi_count + first_sep + first_three, pattern_hits, crc, encoded)
}

fn main() {
    let wide_hash = run_wide();
    let glam_hash = run_glam();
    let (scan_metric, hits, crc, b3_b64) = run_memchr_and_hashes();
    println!("wide={wide_hash:016x}");
    println!("glam={glam_hash:016x}");
    println!("memchr={scan_metric} hits={hits} crc={crc:08x}");
    println!("blake3_b64={b3_b64}");
}
