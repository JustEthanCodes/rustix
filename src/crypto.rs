//! Hand-rolled SHA-256 / HMAC / PBKDF2-HMAC-SHA256 primitives.
//!
//! The kernel takes no third-party dependencies, so the credential
//! hashing used by `crate::accounts` lives here as a separate,
//! independently testable module (FIPS/RFC known-answer tests in
//! `accounts`). Constants are derived at runtime from primes rather
//! than transcribed tables.

use crate::accounts::AccountsError;

pub(crate) fn constant_time_eq(left: &[u8; 32], right: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for index in 0..32 {
        diff |= left[index] ^ right[index];
    }
    diff == 0
}

/// Generate a fresh 16-byte salt from the supplied entropy fill function
/// (in production, the kernel CSPRNG). Any fill failure is an error; no
/// predictable fallback salt is ever substituted.
pub fn generate_salt(
    fill: &mut dyn FnMut(&mut [u8; 16]) -> Result<(), AccountsError>,
) -> Result<[u8; 16], AccountsError> {
    let mut salt = [0u8; 16];
    fill(&mut salt)?;
    if salt.iter().all(|byte| *byte == 0) {
        return Err(AccountsError::EntropyUnavailable);
    }
    Ok(salt)
}

pub(crate) fn pbkdf2_hmac_sha256(password: &[u8], salt: &[u8], iterations: u32) -> [u8; 32] {
    debug_assert!(salt.len() <= 28);
    let hmac = HmacSha256::new(password);
    // Single output block (dkLen == hLen == 32): block index 1.
    let mut first_input = [0u8; 32];
    first_input[..salt.len()].copy_from_slice(salt);
    first_input[salt.len()..salt.len() + 4].copy_from_slice(&1u32.to_be_bytes());
    let mut u = hmac.digest(&first_input[..salt.len() + 4]);
    let mut out = u;
    for _ in 1..iterations {
        u = hmac.digest(&u);
        for index in 0..32 {
            out[index] ^= u[index];
        }
    }
    out
}

struct HmacSha256 {
    inner: Sha256,
    outer: Sha256,
}

impl HmacSha256 {
    fn new(key: &[u8]) -> Self {
        let mut key_block = [0u8; 64];
        if key.len() > 64 {
            let hashed = Sha256::digest(key);
            key_block[..32].copy_from_slice(&hashed);
        } else {
            key_block[..key.len()].copy_from_slice(key);
        }
        let mut inner_pad = [0u8; 64];
        let mut outer_pad = [0u8; 64];
        for index in 0..64 {
            inner_pad[index] = key_block[index] ^ 0x36;
            outer_pad[index] = key_block[index] ^ 0x5c;
        }
        let mut inner = Sha256::new();
        inner.update(&inner_pad);
        let mut outer = Sha256::new();
        outer.update(&outer_pad);
        Self { inner, outer }
    }

    pub(crate) fn digest(&self, message: &[u8]) -> [u8; 32] {
        let mut inner = self.inner.clone();
        inner.update(message);
        let inner_hash = inner.finalize();
        let mut outer = self.outer.clone();
        outer.update(&inner_hash);
        outer.finalize()
    }
}

/// Minimal streaming SHA-256 (FIPS 180-4). Round constants and initial
/// state are derived by integer square/cube roots of the first primes, so
/// no memorized tables are trusted; known-answer tests pin the result.
#[derive(Clone)]
pub(crate) struct Sha256 {
    state: [u32; 8],
    constants: [u32; 64],
    buffer: [u8; 64],
    buffer_len: usize,
    total_len: u64,
}

impl Sha256 {
    pub(crate) fn new() -> Self {
        Self {
            state: sha256_initial_state(),
            // Derived once per hasher (HMAC precomputed states clone it);
            // recomputing per block dominated PBKDF2 cost in QEMU.
            constants: sha256_round_constants(),
            buffer: [0; 64],
            buffer_len: 0,
            total_len: 0,
        }
    }

    pub(crate) fn digest(data: &[u8]) -> [u8; 32] {
        let mut hasher = Self::new();
        hasher.update(data);
        hasher.finalize()
    }

    pub(crate) fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buffer_len > 0 {
            let take = (64 - self.buffer_len).min(data.len());
            self.buffer[self.buffer_len..self.buffer_len + take].copy_from_slice(&data[..take]);
            self.buffer_len += take;
            data = &data[take..];
            if self.buffer_len == 64 {
                let block = self.buffer;
                self.compress(&block);
                self.buffer_len = 0;
            }
        }
        while data.len() >= 64 {
            let (block, rest) = data.split_at(64);
            let mut block_array = [0u8; 64];
            block_array.copy_from_slice(block);
            self.compress(&block_array);
            data = rest;
        }
        if !data.is_empty() {
            self.buffer[..data.len()].copy_from_slice(data);
            self.buffer_len = data.len();
        }
    }

    pub(crate) fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total_len.wrapping_mul(8);
        self.update(&[0x80]);
        while self.buffer_len != 56 {
            self.update(&[0]);
        }
        // Append length without counting it in total_len again: feed the
        // 8 length bytes through the buffer machinery directly.
        self.buffer[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buffer;
        self.compress(&block);
        let mut out = [0u8; 32];
        for (index, word) in self.state.iter().enumerate() {
            out[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let constants = self.constants;
        let mut w = [0u32; 64];
        for index in 0..16 {
            w[index] = u32::from_be_bytes([
                block[index * 4],
                block[index * 4 + 1],
                block[index * 4 + 2],
                block[index * 4 + 3],
            ]);
        }
        for index in 16..64 {
            let s0 = w[index - 15].rotate_right(7)
                ^ w[index - 15].rotate_right(18)
                ^ (w[index - 15] >> 3);
            let s1 = w[index - 2].rotate_right(17)
                ^ w[index - 2].rotate_right(19)
                ^ (w[index - 2] >> 10);
            w[index] = w[index - 16]
                .wrapping_add(s0)
                .wrapping_add(w[index - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for index in 0..64 {
            let sum1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(sum1)
                .wrapping_add(ch)
                .wrapping_add(constants[index])
                .wrapping_add(w[index]);
            let sum0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = sum0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }
}

fn first_primes<const N: usize>() -> [u32; N] {
    let mut primes = [0u32; N];
    let mut found = 0usize;
    let mut candidate = 2u32;
    while found < N {
        let mut is_prime = true;
        let mut divisor = 2u32;
        while divisor * divisor <= candidate {
            if candidate.is_multiple_of(divisor) {
                is_prime = false;
                break;
            }
            divisor += 1;
        }
        if is_prime {
            primes[found] = candidate;
            found += 1;
        }
        candidate += 1;
    }
    primes
}

fn integer_sqrt(value: u128) -> u128 {
    let (mut low, mut high) = (0u128, 1u128 << 64);
    while low + 1 < high {
        let mid = (low + high) / 2;
        if mid * mid <= value {
            low = mid;
        } else {
            high = mid;
        }
    }
    low
}

fn integer_cbrt(value: u128) -> u128 {
    let (mut low, mut high) = (0u128, 1u128 << 36);
    while low + 1 < high {
        let mid = (low + high) / 2;
        if mid * mid * mid <= value {
            low = mid;
        } else {
            high = mid;
        }
    }
    low
}

fn sha256_initial_state() -> [u32; 8] {
    let primes = first_primes::<8>();
    let mut state = [0u32; 8];
    for (index, prime) in primes.iter().enumerate() {
        let root = integer_sqrt(u128::from(*prime) << 64);
        state[index] = (root & 0xffff_ffff) as u32;
    }
    state
}

fn sha256_round_constants() -> [u32; 64] {
    let primes = first_primes::<64>();
    let mut constants = [0u32; 64];
    for (index, prime) in primes.iter().enumerate() {
        let root = integer_cbrt(u128::from(*prime) << 96);
        constants[index] = (root & 0xffff_ffff) as u32;
    }
    constants
}
