//! Four whole chunks at once on wasm32 with simd128: lane `j` of every vector is chunk `j`'s state.
//!
//! The arithmetic is the scalar `compress` of the parent module, word for word, on four independent chunks; only the
//! order in which chunk chaining values are computed changes, and `Hasher::update` adds them to the stack in counter
//! order, so the digest is the same by construction.
use core::arch::wasm32::{
    u32x4, u32x4_add, u32x4_extract_lane, u32x4_shl, u32x4_shr, u32x4_splat, v128, v128_or, v128_xor,
};

use super::{BLOCK_BYTES, CHUNK_BYTES, CHUNK_END, CHUNK_START, IV, MESSAGE_PERMUTATION};

/// The message word order of each of the seven rounds: round `r` reads `block[SCHEDULE[r][i]]` where the scalar code
/// permutes the block in place between rounds.
const SCHEDULE: [[usize; 16]; 7] = {
    let mut schedule = [[0_usize; 16]; 7];
    let mut index = 0;
    while index < 16 {
        schedule[0][index] = index;
        index += 1;
    }
    let mut round = 1;
    while round < 7 {
        let mut index = 0;
        while index < 16 {
            schedule[round][index] = schedule[round - 1][MESSAGE_PERMUTATION[index]];
            index += 1;
        }
        round += 1;
    }
    schedule
};

#[inline(always)]
fn rotate_right<const RIGHT: u32, const LEFT: u32>(value: v128) -> v128 {
    v128_or(u32x4_shr(value, RIGHT), u32x4_shl(value, LEFT))
}

#[inline(always)]
fn quarter(state: &mut [v128; 16], a: usize, b: usize, c: usize, d: usize, first: v128, second: v128) {
    state[a] = u32x4_add(u32x4_add(state[a], state[b]), first);
    state[d] = rotate_right::<16, 16>(v128_xor(state[d], state[a]));
    state[c] = u32x4_add(state[c], state[d]);
    state[b] = rotate_right::<12, 20>(v128_xor(state[b], state[c]));
    state[a] = u32x4_add(u32x4_add(state[a], state[b]), second);
    state[d] = rotate_right::<8, 24>(v128_xor(state[d], state[a]));
    state[c] = u32x4_add(state[c], state[d]);
    state[b] = rotate_right::<7, 25>(v128_xor(state[b], state[c]));
}

#[inline(always)]
fn round(state: &mut [v128; 16], message: &[v128; 16], order: &[usize; 16]) {
    quarter(state, 0, 4, 8, 12, message[order[0]], message[order[1]]);
    quarter(state, 1, 5, 9, 13, message[order[2]], message[order[3]]);
    quarter(state, 2, 6, 10, 14, message[order[4]], message[order[5]]);
    quarter(state, 3, 7, 11, 15, message[order[6]], message[order[7]]);
    quarter(state, 0, 5, 10, 15, message[order[8]], message[order[9]]);
    quarter(state, 1, 6, 11, 12, message[order[10]], message[order[11]]);
    quarter(state, 2, 7, 8, 13, message[order[12]], message[order[13]]);
    quarter(state, 3, 4, 9, 14, message[order[14]], message[order[15]]);
}

/// The message of block `block` of each of the four chunks in `input`, one word of every chunk per vector: lane `j`
/// of vector `i` is word `i` of the block as `words_of` reads it (little-endian).
#[inline(always)]
fn message(input: &[u8], block: usize) -> [v128; 16] {
    let word = |chunk: usize, index: usize| {
        let at = chunk * CHUNK_BYTES + block * BLOCK_BYTES + index * 4;
        u32::from_le_bytes([input[at], input[at + 1], input[at + 2], input[at + 3]])
    };
    core::array::from_fn(|index| u32x4(word(0, index), word(1, index), word(2, index), word(3, index)))
}

/// The chaining values of the four whole chunks `input[..4 * CHUNK_BYTES]`, numbered `counter`..`counter + 3`.
pub(super) fn four_chunks(input: &[u8], counter: u64) -> [[u32; 8]; 4] {
    assert!(input.len() >= 4 * CHUNK_BYTES);
    #[expect(clippy::cast_possible_truncation, reason = "the counter is split into its two halves")]
    let (low, high) = (
        u32x4(counter as u32, (counter + 1) as u32, (counter + 2) as u32, (counter + 3) as u32),
        u32x4(
            (counter >> 32) as u32,
            ((counter + 1) >> 32) as u32,
            ((counter + 2) >> 32) as u32,
            ((counter + 3) >> 32) as u32,
        ),
    );
    let mut chaining = IV.map(|word| u32x4_splat(word));
    let blocks = CHUNK_BYTES / BLOCK_BYTES;
    for block in 0..blocks {
        let start = if block == 0 {
            CHUNK_START
        } else {
            0
        };
        let end = if block == blocks - 1 {
            CHUNK_END
        } else {
            0
        };
        let message = message(input, block);
        let mut state = [
            chaining[0],
            chaining[1],
            chaining[2],
            chaining[3],
            chaining[4],
            chaining[5],
            chaining[6],
            chaining[7],
            u32x4_splat(IV[0]),
            u32x4_splat(IV[1]),
            u32x4_splat(IV[2]),
            u32x4_splat(IV[3]),
            low,
            high,
            u32x4_splat(BLOCK_BYTES as u32),
            u32x4_splat(start | end),
        ];
        for order in &SCHEDULE {
            round(&mut state, &message, order);
        }
        for index in 0..8 {
            chaining[index] = v128_xor(state[index], state[index + 8]);
        }
    }
    let lane = |vector: v128, chunk: usize| match chunk {
        0 => u32x4_extract_lane::<0>(vector),
        1 => u32x4_extract_lane::<1>(vector),
        2 => u32x4_extract_lane::<2>(vector),
        _ => u32x4_extract_lane::<3>(vector),
    };
    core::array::from_fn(|chunk| core::array::from_fn(|word| lane(chaining[word], chunk)))
}
