//@ expect: returns
//! `core::fmt`: `write!` into a fixed buffer with integers, floats, padding, hex and `Debug`.
#![no_std]

mod support;
use core::fmt::{self, Write};
use support::{opaque, out_bool, out_bytes, out_u32};

struct Buffer {
    bytes: [u8; 256],
    len: usize,
}

impl Write for Buffer {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let end = self.len + text.len();
        if end > self.bytes.len() {
            return Err(fmt::Error);
        }
        self.bytes[self.len..end].copy_from_slice(text.as_bytes());
        self.len = end;
        Ok(())
    }
}

#[derive(Debug)]
struct Reading {
    label: &'static str,
    value: Option<i16>,
    samples: [u8; 3],
}

struct Celsius(f32);

impl fmt::Display for Celsius {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{:.1} C", self.0)
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let mut buffer = Buffer { bytes: [0; 256], len: 0 };
    let reading = Reading { label: "probe", value: opaque(Some(-12)), samples: [1, 20, 255] };
    let written = write!(
        buffer,
        "{}|{:>6}|{:<4}|{:#06x}|{:b}|{:e}|{}|{:?}|{}|{:+}|{:?}",
        opaque(-1234567890123i64),
        opaque(42u8),
        opaque('z'),
        opaque(255u16),
        opaque(10u8),
        opaque(1500.0f64),
        opaque(0.1f64) + opaque(0.2),
        reading,
        Celsius(opaque(21.46)),
        opaque(7i8),
        opaque(u128::MAX),
    );
    out_bool(written.is_ok());
    out_u32(buffer.len as u32);
    out_bytes(&buffer.bytes[..buffer.len]);

    let mut small = Buffer { bytes: [0; 256], len: 250 };
    out_bool(write!(small, "{}", opaque(123456789u32)).is_err());
    buffer.len as i64 + reading.label.len() as i64 + reading.value.unwrap_or(0) as i64 + reading.samples[2] as i64
}
