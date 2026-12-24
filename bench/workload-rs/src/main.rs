//! A small, deterministic pipeline (generate -> tokenize -> hash -> sort -> encode) with distinct
//! non-inlined stages, so sampling profiles show a stable call tree with a few hot paths.

use std::hint::black_box;

const HASH_ROUNDS: u32 = if cfg!(feature = "slow10") {
    33
} else if cfg!(feature = "slow3") {
    31
} else {
    30
};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
}

#[inline(never)]
fn generate(rng: &mut Rng, n: usize) -> Vec<u8> {
    let alphabet = b"abcdefghijklmnopqrstuvwxyz     \n";
    (0..n)
        .map(|_| alphabet[(rng.next() % alphabet.len() as u64) as usize])
        .collect()
}

#[inline(never)]
fn tokenize(text: &[u8]) -> Vec<&[u8]> {
    text.split(|b| *b == b' ' || *b == b'\n')
        .filter(|t| !t.is_empty())
        .collect()
}

#[inline(never)]
fn mix(mut h: u64, rounds: u32) -> u64 {
    for _ in 0..rounds {
        h ^= h >> 33;
        h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
        h ^= h >> 29;
    }
    h
}

#[inline(never)]
fn hash_tokens(tokens: &[&[u8]]) -> Vec<u64> {
    tokens
        .iter()
        .map(|t| {
            let mut h = 0xcbf2_9ce4_8422_2325u64;
            for &b in t.iter() {
                h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
            }
            mix(h, black_box(HASH_ROUNDS))
        })
        .collect()
}

#[inline(never)]
fn sort_values(v: &mut [u64]) {
    v.sort_unstable();
}

#[inline(never)]
fn delta_encode(v: &[u64]) -> Vec<u8> {
    let mut out = Vec::with_capacity(v.len() * 2);
    let mut prev = 0u64;
    for &x in v {
        let mut d = x.wrapping_sub(prev);
        prev = x;
        loop {
            let byte = (d & 0x7f) as u8;
            d >>= 7;
            if d == 0 {
                out.push(byte);
                break;
            }
            out.push(byte | 0x80);
        }
    }
    out
}

#[inline(never)]
fn checksum(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .fold(0u64, |acc, &b| acc.rotate_left(5) ^ u64::from(b))
}

#[inline(never)]
fn round(rng: &mut Rng) -> u64 {
    let text = generate(rng, 1 << 16);
    let tokens = tokenize(&text);
    let mut hashes = hash_tokens(&tokens);
    sort_values(&mut hashes);
    let encoded = delta_encode(&hashes);
    checksum(&encoded)
}

fn main() {
    let rounds: u32 = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(200);
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut acc = 0u64;
    for _ in 0..rounds {
        acc ^= round(&mut rng);
    }
    println!("{acc:016x}");
}
