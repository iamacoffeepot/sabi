//! BLAKE3's default hash mode: input is cut into 1024-byte chunks, each chunk is a chain of 64-byte blocks, and chunk
//! values are joined pairwise into a binary tree whose root is the digest.

use crate::{DIGEST_BYTES, Digest};

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
mod simd;

const BLOCK_BYTES: usize = 64;
const CHUNK_BYTES: usize = 1024;

const CHUNK_START: u32 = 1 << 0;
const CHUNK_END: u32 = 1 << 1;
const PARENT: u32 = 1 << 2;
const ROOT: u32 = 1 << 3;

const IV: [u32; 8] =
    [0x6A09_E667, 0xBB67_AE85, 0x3C6E_F372, 0xA54F_F53A, 0x510E_527F, 0x9B05_688C, 0x1F83_D9AB, 0x5BE0_CD19];

const MESSAGE_PERMUTATION: [usize; 16] = [2, 6, 3, 10, 7, 0, 4, 13, 1, 11, 12, 5, 9, 14, 15, 8];

/// The deepest the tree gets: 2^54 chunks is more input than a 64-bit byte count holds.
const MOST_STACKED: usize = 54;

fn quarter(state: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize, first: u32, second: u32) {
    state[a] = state[a].wrapping_add(state[b]).wrapping_add(first);
    state[d] = (state[d] ^ state[a]).rotate_right(16);
    state[c] = state[c].wrapping_add(state[d]);
    state[b] = (state[b] ^ state[c]).rotate_right(12);
    state[a] = state[a].wrapping_add(state[b]).wrapping_add(second);
    state[d] = (state[d] ^ state[a]).rotate_right(8);
    state[c] = state[c].wrapping_add(state[d]);
    state[b] = (state[b] ^ state[c]).rotate_right(7);
}

fn round(state: &mut [u32; 16], message: &[u32; 16]) {
    quarter(state, 0, 4, 8, 12, message[0], message[1]);
    quarter(state, 1, 5, 9, 13, message[2], message[3]);
    quarter(state, 2, 6, 10, 14, message[4], message[5]);
    quarter(state, 3, 7, 11, 15, message[6], message[7]);

    quarter(state, 0, 5, 10, 15, message[8], message[9]);
    quarter(state, 1, 6, 11, 12, message[10], message[11]);
    quarter(state, 2, 7, 8, 13, message[12], message[13]);
    quarter(state, 3, 4, 9, 14, message[14], message[15]);
}

fn permute(message: &mut [u32; 16]) {
    let mut permuted = [0_u32; 16];
    for (index, word) in permuted.iter_mut().enumerate() {
        *word = message[MESSAGE_PERMUTATION[index]];
    }
    *message = permuted;
}

fn compress(chaining: &[u32; 8], block: &[u32; 16], counter: u64, block_bytes: u32, flags: u32) -> [u32; 16] {
    #[expect(clippy::cast_possible_truncation, reason = "the counter is split into its two halves")]
    let mut state = [
        chaining[0],
        chaining[1],
        chaining[2],
        chaining[3],
        chaining[4],
        chaining[5],
        chaining[6],
        chaining[7],
        IV[0],
        IV[1],
        IV[2],
        IV[3],
        counter as u32,
        (counter >> 32) as u32,
        block_bytes,
        flags,
    ];
    let mut message = *block;

    for step in 0..7 {
        round(&mut state, &message);
        if step < 6 {
            permute(&mut message);
        }
    }

    for index in 0..8 {
        state[index] ^= state[index + 8];
        state[index + 8] ^= chaining[index];
    }
    state
}

fn first_half(words: [u32; 16]) -> [u32; 8] {
    [words[0], words[1], words[2], words[3], words[4], words[5], words[6], words[7]]
}

fn words_of(block: &[u8; BLOCK_BYTES]) -> [u32; 16] {
    let mut words = [0_u32; 16];
    let (chunks, _) = block.as_chunks::<4>();
    for (word, bytes) in words.iter_mut().zip(chunks) {
        *word = u32::from_le_bytes(*bytes);
    }
    words
}

/// A compression not yet done, so that whichever one turns out to be the last can be done with the root flag.
struct Output {
    chaining: [u32; 8],
    block: [u32; 16],
    counter: u64,
    block_bytes: u32,
    flags: u32,
}

impl Output {
    fn chaining_value(&self) -> [u32; 8] {
        first_half(compress(&self.chaining, &self.block, self.counter, self.block_bytes, self.flags))
    }

    fn root_digest(&self) -> Digest {
        let words = compress(&self.chaining, &self.block, 0, self.block_bytes, self.flags | ROOT);
        let mut bytes = [0_u8; DIGEST_BYTES];
        for (index, word) in words.iter().take(8).enumerate() {
            bytes[index * 4..index * 4 + 4].copy_from_slice(&word.to_le_bytes());
        }
        Digest::from_bytes(bytes)
    }
}

fn parent(left: &[u32; 8], right: &[u32; 8]) -> Output {
    let mut block = [0_u32; 16];
    block[..8].copy_from_slice(left);
    block[8..].copy_from_slice(right);
    Output { chaining: IV, block, counter: 0, block_bytes: 64, flags: PARENT }
}

/// One chunk being filled: its chain so far, and the block that has not been compressed yet.
struct Chunk {
    chaining: [u32; 8],
    counter: u64,
    block: [u8; BLOCK_BYTES],
    block_filled: usize,
    blocks_compressed: usize,
}

impl Chunk {
    fn new(counter: u64) -> Self {
        Self { chaining: IV, counter, block: [0; BLOCK_BYTES], block_filled: 0, blocks_compressed: 0 }
    }

    fn filled(&self) -> usize {
        self.blocks_compressed * BLOCK_BYTES + self.block_filled
    }

    fn start_flag(&self) -> u32 {
        if self.blocks_compressed == 0 {
            CHUNK_START
        } else {
            0
        }
    }

    fn update(&mut self, mut input: &[u8]) {
        while !input.is_empty() {
            // A full block is compressed only once more input arrives, so the chunk's last block stays in hand.
            if self.block_filled == BLOCK_BYTES {
                let words = words_of(&self.block);
                let flags = self.start_flag();
                self.chaining = first_half(compress(&self.chaining, &words, self.counter, 64, flags));
                self.blocks_compressed += 1;
                self.block = [0; BLOCK_BYTES];
                self.block_filled = 0;
            }

            let take = (BLOCK_BYTES - self.block_filled).min(input.len());
            self.block[self.block_filled..self.block_filled + take].copy_from_slice(&input[..take]);
            self.block_filled += take;
            input = &input[take..];
        }
    }

    fn output(&self) -> Output {
        #[expect(clippy::cast_possible_truncation, reason = "a block holds at most 64 bytes")]
        let block_bytes = self.block_filled as u32;
        Output {
            chaining: self.chaining,
            block: words_of(&self.block),
            counter: self.counter,
            block_bytes,
            flags: self.start_flag() | CHUNK_END,
        }
    }
}

/// A BLAKE3 hash in progress, fed in pieces.
pub struct Hasher {
    chunk: Chunk,
    stack: [[u32; 8]; MOST_STACKED],
    stacked: usize,
}

impl Default for Hasher {
    fn default() -> Self {
        Self::new()
    }
}

impl Hasher {
    /// A hash of no bytes yet.
    #[must_use]
    pub fn new() -> Self {
        Self { chunk: Chunk::new(0), stack: [[0; 8]; MOST_STACKED], stacked: 0 }
    }

    /// Joins a finished chunk into the tree: one merge for each completed pair of subtrees its arrival closes.
    fn add_chunk(&mut self, mut value: [u32; 8], mut chunks_so_far: u64) {
        while chunks_so_far & 1 == 0 {
            self.stacked -= 1;
            value = parent(&self.stack[self.stacked], &value).chaining_value();
            chunks_so_far >>= 1;
        }
        self.stack[self.stacked] = value;
        self.stacked += 1;
    }

    /// Feeds more bytes.
    pub fn update(&mut self, mut input: &[u8]) {
        while !input.is_empty() {
            // A full chunk is finished only once more input arrives, so the last chunk stays in hand for the root.
            if self.chunk.filled() == CHUNK_BYTES {
                let value = self.chunk.output().chaining_value();
                let chunks_so_far = self.chunk.counter + 1;
                self.add_chunk(value, chunks_so_far);
                self.chunk = Chunk::new(chunks_so_far);
            }

            // Four whole chunks at once, when more input follows them (the last chunk is finished only by `finish`).
            #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
            if self.chunk.filled() == 0 && input.len() > 4 * CHUNK_BYTES {
                let counter = self.chunk.counter;
                for (offset, value) in (0_u64..).zip(simd::four_chunks(input, counter)) {
                    self.add_chunk(value, counter + offset + 1);
                }
                self.chunk = Chunk::new(counter + 4);
                input = &input[4 * CHUNK_BYTES..];
                continue;
            }
            let take = (CHUNK_BYTES - self.chunk.filled()).min(input.len());
            self.chunk.update(&input[..take]);
            input = &input[take..];
        }
    }

    /// The digest of everything fed.
    #[must_use]
    pub fn finish(&self) -> Digest {
        let mut output = self.chunk.output();
        let mut remaining = self.stacked;
        while remaining > 0 {
            remaining -= 1;
            output = parent(&self.stack[remaining], &output.chaining_value());
        }
        output.root_digest()
    }
}
