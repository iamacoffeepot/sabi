//! Prints what `rp_simd_macro::lanes!()` expanded to.

rp_simd_macro::lanes!();

fn main() {
    println!("lanes={LANES:?}");
    println!("float_bits={FLOAT_BITS:x?}");
    println!("relaxed={RELAXED:08x?}");
    println!("chars={CHARS:?}");
}
