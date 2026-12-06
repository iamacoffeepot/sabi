//@ expect: returns
//! Two small whole algorithms: a table-driven CRC-32 over generated data, and an xorshift generator.
#![no_std]

mod support;
use support::{opaque, out_u32, out_u64};

const fn crc_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut index = 0;
    while index < 256 {
        let mut value = index as u32;
        let mut bit = 0;
        while bit < 8 {
            value = if value & 1 == 1 { (value >> 1) ^ 0xedb8_8320 } else { value >> 1 };
            bit += 1;
        }
        table[index] = value;
        index += 1;
    }
    table
}

static CRC_TABLE: [u32; 256] = crc_table();

fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(!0u32, |state, byte| CRC_TABLE[((state ^ *byte as u32) & 0xff) as usize] ^ (state >> 8))
}

struct Xorshift(u64);

impl Xorshift {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    out_u32(crc32(opaque(b"123456789")));
    let mut generator = Xorshift(opaque(0x2545_f491_4f6c_dd1d));
    let mut data = [0u8; 1024];
    for chunk in data.chunks_mut(8) {
        chunk.copy_from_slice(&generator.next().to_le_bytes());
    }
    out_u32(crc32(&data));
    let mut histogram = [0u32; 16];
    for byte in data {
        histogram[(byte >> 4) as usize] += 1;
    }
    out_u32(*histogram.iter().max().unwrap() * 1000 + *histogram.iter().min().unwrap());
    let last = generator.next();
    out_u64(last);
    (last >> 1) as i64
}
