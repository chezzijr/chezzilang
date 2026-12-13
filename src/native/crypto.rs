//! `std.crypto` — digests, HMAC, password hashing / KDF, AEAD, constant-time compare.
//!
//! `sha256`/`sha1`/`sha512`/`md5` hash the UTF-8 bytes of a `str`; their `_bytes` twins hash raw
//! `bytes`. All return the lowercase-hex digest as a `str` (always valid UTF-8, so infallible — no
//! `Result`). SHA-256/SHA-1/SHA-512 follow FIPS 180-4; MD5 follows RFC 1321. `hmac_sha256(key, msg)`
//! is HMAC-SHA-256 (RFC 2104) over two `bytes` args.
//!
//! P2 (Unit 3) adds the password-hashing / KDF / AEAD surface on the owner-approved RustCrypto crates:
//! `ct_eq` (subtle), `pbkdf2_sha256` (pbkdf2 + hmac + sha2), `argon2id`/`argon2id_verify` (argon2),
//! and `aead_seal`/`aead_open` (chacha20poly1305). The digests and HMAC above stay hand-rolled;
//! those four crates are the only new dependency.
//!
//! NOT for security: MD5 and SHA-1 are cryptographically broken — kept for checksums / git object
//! ids / legacy interop only.
//!
//! ponytail: only `hmac_sha256` ships — it's the most-used HMAC and reuses the SHA-256 primitive
//! directly. `hmac_sha1`/`hmac_sha512` would need a block-size param (64 vs 128) + `&[u8]` adapters
//! over the fixed-size digest arrays; add them here if a caller actually needs them.
//!
//! All are pure CPU transforms (no I/O) → [`super::Kind::Inline`] on their registry entry; they run
//! inline, by construction at the NativeFn seam.

use super::{Host, HostError, Kind, NativeFn, NativeRet, expect_args, result_of};
use chacha20poly1305::KeyInit as _;
use subtle::ConstantTimeEq as _;

// ---- SHA-256 (FIPS 180-4) ----

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

fn sha256_digest(msg: &[u8]) -> [u8; 32] {
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    // Padding: append 0x80, then 0x00s until len%64==56, then 64-bit big-endian bit length.
    let bit_len = (msg.len() as u64).wrapping_mul(8);
    let mut data = msg.to_vec();
    data.push(0x80);
    while data.len() % 64 != 56 {
        data.push(0);
    }
    data.extend_from_slice(&bit_len.to_be_bytes());

    for block in data.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (i, word) in w.iter_mut().take(16).enumerate() {
            *word = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
            (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);

        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

// ---- SHA-1 (FIPS 180-4) ----
//
// SHA-1 is cryptographically broken (SHAttered, 2017 — practical collisions). Kept for git object
// ids, legacy protocol interop, and non-security checksums; do NOT use it for signatures/integrity
// against an adversary. Same 64-byte block + 64/56/8 big-endian pad as SHA-256, 80-round schedule.

fn sha1_digest(msg: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];

    let bit_len = (msg.len() as u64).wrapping_mul(8);
    let mut data = msg.to_vec();
    data.push(0x80);
    while data.len() % 64 != 56 {
        data.push(0);
    }
    data.extend_from_slice(&bit_len.to_be_bytes());

    for block in data.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for (i, word) in w.iter_mut().take(16).enumerate() {
            *word = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }

        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let tmp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = tmp;
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }

    let mut out = [0u8; 20];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

// ---- SHA-512 (FIPS 180-4) ----
//
// 8×u64 state, 80 u64 round constants, 128-BYTE block. Pad differs from SHA-256: append 0x80, zero to
// len%128==112, then the 128-bit (16-byte) big-endian bit length. u64 rotate_right / shifts.

const SHA512_K: [u64; 80] = [
    0x428a2f98d728ae22,
    0x7137449123ef65cd,
    0xb5c0fbcfec4d3b2f,
    0xe9b5dba58189dbbc,
    0x3956c25bf348b538,
    0x59f111f1b605d019,
    0x923f82a4af194f9b,
    0xab1c5ed5da6d8118,
    0xd807aa98a3030242,
    0x12835b0145706fbe,
    0x243185be4ee4b28c,
    0x550c7dc3d5ffb4e2,
    0x72be5d74f27b896f,
    0x80deb1fe3b1696b1,
    0x9bdc06a725c71235,
    0xc19bf174cf692694,
    0xe49b69c19ef14ad2,
    0xefbe4786384f25e3,
    0x0fc19dc68b8cd5b5,
    0x240ca1cc77ac9c65,
    0x2de92c6f592b0275,
    0x4a7484aa6ea6e483,
    0x5cb0a9dcbd41fbd4,
    0x76f988da831153b5,
    0x983e5152ee66dfab,
    0xa831c66d2db43210,
    0xb00327c898fb213f,
    0xbf597fc7beef0ee4,
    0xc6e00bf33da88fc2,
    0xd5a79147930aa725,
    0x06ca6351e003826f,
    0x142929670a0e6e70,
    0x27b70a8546d22ffc,
    0x2e1b21385c26c926,
    0x4d2c6dfc5ac42aed,
    0x53380d139d95b3df,
    0x650a73548baf63de,
    0x766a0abb3c77b2a8,
    0x81c2c92e47edaee6,
    0x92722c851482353b,
    0xa2bfe8a14cf10364,
    0xa81a664bbc423001,
    0xc24b8b70d0f89791,
    0xc76c51a30654be30,
    0xd192e819d6ef5218,
    0xd69906245565a910,
    0xf40e35855771202a,
    0x106aa07032bbd1b8,
    0x19a4c116b8d2d0c8,
    0x1e376c085141ab53,
    0x2748774cdf8eeb99,
    0x34b0bcb5e19b48a8,
    0x391c0cb3c5c95a63,
    0x4ed8aa4ae3418acb,
    0x5b9cca4f7763e373,
    0x682e6ff3d6b2b8a3,
    0x748f82ee5defb2fc,
    0x78a5636f43172f60,
    0x84c87814a1f0ab72,
    0x8cc702081a6439ec,
    0x90befffa23631e28,
    0xa4506cebde82bde9,
    0xbef9a3f7b2c67915,
    0xc67178f2e372532b,
    0xca273eceea26619c,
    0xd186b8c721c0c207,
    0xeada7dd6cde0eb1e,
    0xf57d4f7fee6ed178,
    0x06f067aa72176fba,
    0x0a637dc5a2c898a6,
    0x113f9804bef90dae,
    0x1b710b35131c471b,
    0x28db77f523047d84,
    0x32caab7b40c72493,
    0x3c9ebe0a15c9bebc,
    0x431d67c49c100d4c,
    0x4cc5d4becb3e42b6,
    0x597f299cfc657e2a,
    0x5fcb6fab3ad6faec,
    0x6c44198c4a475817,
];

fn sha512_digest(msg: &[u8]) -> [u8; 64] {
    let mut h: [u64; 8] = [
        0x6a09e667f3bcc908,
        0xbb67ae8584caa73b,
        0x3c6ef372fe94f82b,
        0xa54ff53a5f1d36f1,
        0x510e527fade682d1,
        0x9b05688c2b3e6c1f,
        0x1f83d9abfb41bd6b,
        0x5be0cd19137e2179,
    ];

    // Padding: append 0x80, zero to len%128==112, then 128-bit big-endian bit length.
    let bit_len = (msg.len() as u128).wrapping_mul(8);
    let mut data = msg.to_vec();
    data.push(0x80);
    while data.len() % 128 != 112 {
        data.push(0);
    }
    data.extend_from_slice(&bit_len.to_be_bytes());

    for block in data.as_chunks::<128>().0 {
        let mut w = [0u64; 80];
        for (i, word) in w.iter_mut().take(16).enumerate() {
            *word = u64::from_be_bytes([
                block[i * 8],
                block[i * 8 + 1],
                block[i * 8 + 2],
                block[i * 8 + 3],
                block[i * 8 + 4],
                block[i * 8 + 5],
                block[i * 8 + 6],
                block[i * 8 + 7],
            ]);
        }
        for i in 16..80 {
            let s0 = w[i - 15].rotate_right(1) ^ w[i - 15].rotate_right(8) ^ (w[i - 15] >> 7);
            let s1 = w[i - 2].rotate_right(19) ^ w[i - 2].rotate_right(61) ^ (w[i - 2] >> 6);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
            (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);

        for i in 0..80 {
            let s1 = e.rotate_right(14) ^ e.rotate_right(18) ^ e.rotate_right(41);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA512_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(28) ^ a.rotate_right(34) ^ a.rotate_right(39);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 64];
    for (i, word) in h.iter().enumerate() {
        out[i * 8..i * 8 + 8].copy_from_slice(&word.to_be_bytes());
    }
    out
}

// ---- MD5 (RFC 1321) ----

const MD5_S: [u32; 64] = [
    7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9,
    14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10, 15,
    21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
];

const MD5_K: [u32; 64] = [
    0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
    0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
    0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
    0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
    0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
    0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
    0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
    0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
];

fn md5_digest(msg: &[u8]) -> [u8; 16] {
    let (mut a0, mut b0, mut c0, mut d0): (u32, u32, u32, u32) =
        (0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476);

    // Padding: append 0x80, then 0x00s until len%64==56, then 64-bit little-endian bit length.
    let bit_len = (msg.len() as u64).wrapping_mul(8);
    let mut data = msg.to_vec();
    data.push(0x80);
    while data.len() % 64 != 56 {
        data.push(0);
    }
    data.extend_from_slice(&bit_len.to_le_bytes());

    for block in data.as_chunks::<64>().0 {
        let mut m = [0u32; 16];
        for (i, word) in m.iter_mut().enumerate() {
            *word = u32::from_le_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }

        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let f = f.wrapping_add(a).wrapping_add(MD5_K[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f.rotate_left(MD5_S[i]));
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..16].copy_from_slice(&d0.to_le_bytes());
    out
}

// ---- HMAC-SHA-256 (RFC 2104) ----
//
// H(K XOR opad || H(K XOR ipad || msg)), SHA-256 block size 64. A key longer than the block is
// hashed first (RFC 2104 §2).
fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut k = [0u8; BLOCK];
    if key.len() > BLOCK {
        k[..32].copy_from_slice(&sha256_digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }

    let mut inner = Vec::with_capacity(BLOCK + msg.len());
    inner.extend(k.iter().map(|b| b ^ 0x36));
    inner.extend_from_slice(msg);
    let inner_hash = sha256_digest(&inner);

    let mut outer = Vec::with_capacity(BLOCK + 32);
    outer.extend(k.iter().map(|b| b ^ 0x5c));
    outer.extend_from_slice(&inner_hash);
    sha256_digest(&outer)
}

fn to_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

fn sha256(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "sha256", 1)?;
    let s = h.arg_str(0)?;
    Ok(NativeRet::Str(to_hex(&sha256_digest(s.as_bytes()))))
}

/// R1 — SHA-256 of raw `bytes`: hashing binary data (a file read through
/// `io.read_bytes`, a socket payload) without a lossy UTF-8 detour.
fn sha256_bytes(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "sha256_bytes", 1)?;
    let b = h.arg_bytes(0)?;
    Ok(NativeRet::Str(to_hex(&sha256_digest(&b))))
}

fn sha1(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "sha1", 1)?;
    let s = h.arg_str(0)?;
    Ok(NativeRet::Str(to_hex(&sha1_digest(s.as_bytes()))))
}

fn sha1_bytes(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "sha1_bytes", 1)?;
    let b = h.arg_bytes(0)?;
    Ok(NativeRet::Str(to_hex(&sha1_digest(&b))))
}

fn sha512(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "sha512", 1)?;
    let s = h.arg_str(0)?;
    Ok(NativeRet::Str(to_hex(&sha512_digest(s.as_bytes()))))
}

fn sha512_bytes(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "sha512_bytes", 1)?;
    let b = h.arg_bytes(0)?;
    Ok(NativeRet::Str(to_hex(&sha512_digest(&b))))
}

fn md5(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "md5", 1)?;
    let s = h.arg_str(0)?;
    Ok(NativeRet::Str(to_hex(&md5_digest(s.as_bytes()))))
}

/// HMAC-SHA-256 (RFC 2104) of `msg` under `key`, both raw `bytes` → lowercase-hex `str`.
fn hmac_sha256_fn(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "hmac_sha256", 2)?;
    let key = h.arg_bytes(0)?;
    let msg = h.arg_bytes(1)?;
    Ok(NativeRet::Str(to_hex(&hmac_sha256(&key, &msg))))
}

// ---- CSPRNG (secrets.token_bytes / token_hex) ----
//
// Fills exactly `n` bytes from the OS entropy source, FAILING CLOSED: there is NO weak `SystemTime`
// fallback anywhere on this path — if the OS can't give us entropy we return a recoverable
// `HostError` rather than degraded bytes. A CSPRNG that silently weakens is a security bug.
// THE crypto module's per-call byte cap: one `secure_bytes`/`token_hex` draw or one KDF output.
// Checked before any allocation, so an absurd size is a fault/`!e`, never an OOM.
const MAX_CRYPTO_BYTES: usize = 1 << 20;

/// Fill `buf` from the OS CSPRNG. THE one entropy source for the whole runtime — `rand::auto_seed`
/// and `uuid::v4` call it too, so there is a single copy of the OS-specific code.
///
/// Returns the error MESSAGE TAIL only; each caller prefixes its own name (`secure_bytes: {tail}`).
///
/// Arms: Linux `getrandom(2)`, then `/dev/urandom` on any unix (macOS/BSD/Android/iOS — and Linux
/// itself when `getrandom` fails, which is what CPython's `os.urandom` and Go's `crypto/rand` both
/// do). Non-unix has no wired source → fail closed (never weaken).
pub(crate) fn os_entropy(buf: &mut [u8]) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        if getrandom_fill(buf) {
            return Ok(());
        }
        // getrandom unavailable (pre-3.17 kernel / seccomp) — fall through to /dev/urandom, the same
        // CSPRNG, rather than failing while a working source is right there.
    }
    #[cfg(unix)]
    {
        read_entropy_from("/dev/urandom", buf)
    }
    #[cfg(not(unix))]
    {
        let _ = buf;
        Err("no secure entropy source on this platform".into())
    }
}

/// Loop `getrandom(2)` to fill the whole buffer, retrying the remainder on short reads and `EINTR`
/// (large / signal-interrupted draws). `false` on any hard error or a `0` return (source exhausted) —
/// the caller then tries `/dev/urandom`.
#[cfg(target_os = "linux")]
fn getrandom_fill(buf: &mut [u8]) -> bool {
    let n = buf.len();
    let mut filled = 0usize;
    while filled < n {
        // SAFETY: writing into our own buffer at `filled`, at most `n - filled` bytes; flags=0.
        let r = unsafe {
            libc::getrandom(
                buf.as_mut_ptr().add(filled) as *mut libc::c_void,
                n - filled,
                0,
            )
        };
        if r < 0 {
            if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue; // interrupted before reading any bytes — retry the remainder.
            }
            return false;
        }
        if r == 0 {
            return false; // returned nothing — don't spin, let the caller fall back.
        }
        filled += r as usize;
    }
    true
}

/// Read the whole buffer from `path` (production: `/dev/urandom`) — the same kernel CSPRNG
/// `getentropy(3)` wraps, needing no new dependency. `read_exact` retries on `EINTR` and errors on a
/// short read, so a partial fill can never be mistaken for success.
///
/// The opened fd MUST be a character device: in a chroot or mount namespace `/dev/urandom` can be an
/// ordinary file an attacker planted, and reading it would hand back CHOSEN bytes labelled as OS
/// entropy — the opposite of failing closed. `path` is a parameter so the check is testable against a
/// regular file (the only entropy arm we can exercise negatively).
///
/// This is deliberately STRICTER than the ancestors, not a copy of them — do not "restore parity" by
/// deleting it. Measured on CPython 3.14.6: `strings` over `libpython3.14.so` carries no
/// not-a-character-device diagnostic for the `/dev/urandom` fallback (the only `S_IFCHR` hit is the
/// `stat` module's docstring), so it reads whatever the path resolves to. The check still only
/// narrows what counts as entropy, so a device swap (`/dev/zero`) remains out of its reach.
#[cfg(unix)]
fn read_entropy_from(path: &str, buf: &mut [u8]) -> Result<(), String> {
    use std::io::Read as _;
    use std::os::unix::fs::FileTypeExt as _;
    let mut f = std::fs::File::open(path).map_err(|e| format!("{path} open failed: {e}"))?;
    let ft = f
        .metadata()
        .map_err(|e| format!("{path} stat failed: {e}"))?
        .file_type();
    if !ft.is_char_device() {
        return Err(format!("{path} is not a character device"));
    }
    f.read_exact(buf)
        .map_err(|e| format!("{path} read failed: {e}"))
}

/// Draw exactly `n` cryptographically-secure random bytes, or fault (never weaken).
fn secure_random_bytes(n: usize) -> Result<Vec<u8>, HostError> {
    let mut buf = vec![0u8; n];
    os_entropy(&mut buf).map_err(|tail| HostError {
        message: format!("secure_bytes: {tail}"),
    })?;
    Ok(buf)
}

/// Guard `n`: reject negative (fail closed) and oversized (no OOM) before allocating.
fn secure_len(h: &mut dyn Host, name: &str) -> Result<usize, HostError> {
    expect_args(h, name, 1)?;
    let n = h.arg_int(0)?;
    if n < 0 {
        return Err(HostError {
            message: format!("{name}: n must be >= 0, got {n}"),
        });
    }
    if n as u64 > MAX_CRYPTO_BYTES as u64 {
        return Err(HostError {
            message: format!("{name}: n exceeds the {MAX_CRYPTO_BYTES}-byte cap, got {n}"),
        });
    }
    Ok(n as usize)
}

/// `secure_bytes(n)` — `n` cryptographically-secure random bytes (Python `secrets.token_bytes`).
fn secure_bytes(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    let n = secure_len(h, "secure_bytes")?;
    Ok(NativeRet::Bytes(secure_random_bytes(n)?))
}

/// `token_hex(n)` — `n` secure random bytes as a `2n`-char lowercase-hex `str` (Python
/// `secrets.token_hex`).
fn token_hex(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    let n = secure_len(h, "token_hex")?;
    Ok(NativeRet::Str(to_hex(&secure_random_bytes(n)?)))
}

// ---- P2 Unit 3: constant-time compare, PBKDF2, Argon2id, ChaCha20-Poly1305 ----
//
// The primitives come from the owner-approved RustCrypto crates (pinned in
// `crates/chezzi-native/Cargo.toml`). All bounds below are checked BEFORE a crate allocates or
// loops, so a hostile argument is a `!e` value, never an OOM or an unbounded native call.
//
// A declared `T!E` native must hand back `NativeRet::Ok`/`NativeRet::Err`: the VM lowers those to
// the built-in Result value the caller matches on. (`HostError` is the OTHER channel — a hard,
// `recover:`-only fault — and is used here only for a checker-prevented argument-shape error.)

const PBKDF2_MAX_ITERATIONS: u32 = 10_000_000;
/// Total PBKDF2 work: `iterations × ceil(length / 32)` HMAC-SHA-256 rounds. Bounding the two
/// arguments separately still allowed days of work (`10M × 1 MiB` output = 3.28e11 rounds), and an
/// inline native has no cancellation point. 2M rounds is <1 s optimized.
const PBKDF2_MAX_WORK: u64 = 2_000_000;
const ARGON2_OUT_LEN: usize = 32;
const ARGON2_MAX_M_COST: u32 = 256 * 1024; // KiB ⇒ 256 MiB of working memory (4× the RFC 9106 size).
const ARGON2_MAX_T_COST: u32 = 1024;
const ARGON2_MAX_P_COST: u32 = 256;
/// Total Argon2 work: `m_cost × t_cost`, in KiB-iterations. The legal maxima multiplied out to
/// ~1 TiB of block passes; this bounds one call to 1 GiB of traffic (~1 s optimized, ~15 s debug).
const ARGON2_MAX_WORK: u64 = 1 << 20;
const AEAD_KEY_LEN: usize = 32;
const AEAD_NONCE_LEN: usize = 12;

/// Check an `int` argument against `min..=max` before narrowing it to `u32`. Over the cap is a
/// recoverable error: PBKDF2 iterations / Argon2 cost factors are CPU and memory the caller must
/// not hand the runtime without a limit (there is no cancellation inside a native call).
fn bounded_u32(field: &str, raw: i64, min: u32, max: u32) -> Result<u32, String> {
    if raw < i64::from(min) {
        return Err(format!("{field} must be >= {min}, got {raw}"));
    }
    if raw > i64::from(max) {
        return Err(format!("{field} exceeds the {max} cap, got {raw}"));
    }
    Ok(raw as u32)
}

/// `ct_eq(a, b)` — constant-time equality of two `bytes` (Python `hmac.compare_digest`). The
/// LENGTH is not a secret (and a different length is immediately false); equal-length contents are
/// compared without an early exit, so a timing attacker learns nothing beyond "same length".
fn ct_eq(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "ct_eq", 2)?;
    let a = h.arg_bytes(0)?;
    let b = h.arg_bytes(1)?;
    Ok(NativeRet::Bool(bool::from(a.ct_eq(&b))))
}

/// Pure PBKDF2-HMAC-SHA-256 (RFC 8018 §5.2, RFC 7914 §11 vectors) → `length` raw key bytes.
/// `iterations < 1` is an error (RFC requires `c > 0`); the caps keep a hostile argument from
/// pinning a worker or allocating without bound.
fn pbkdf2_sha256_impl(
    password: &[u8],
    salt: &[u8],
    iterations: i64,
    length: i64,
) -> Result<Vec<u8>, String> {
    let iterations = bounded_u32("iterations", iterations, 1, PBKDF2_MAX_ITERATIONS)?;
    let length = bounded_u32("length", length, 0, MAX_CRYPTO_BYTES as u32)? as usize;
    let work = u64::from(iterations) * (length.div_ceil(32) as u64);
    if work > PBKDF2_MAX_WORK {
        return Err(format!(
            "total work (iterations * output blocks) exceeds the {PBKDF2_MAX_WORK} cap, got {work}"
        ));
    }
    let mut out = vec![0u8; length];
    pbkdf2::pbkdf2_hmac::<pbkdf2::sha2::Sha256>(password, salt, iterations, &mut out);
    Ok(out)
}

fn pbkdf2_sha256(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "pbkdf2_sha256", 4)?;
    let password = h.arg_bytes(0)?;
    let salt = h.arg_bytes(1)?;
    let iterations = h.arg_int(2)?;
    let length = h.arg_int(3)?;
    Ok(result_of(
        pbkdf2_sha256_impl(&password, &salt, iterations, length)
            .map_err(|m| format!("pbkdf2_sha256: {m}")),
        NativeRet::Bytes,
    ))
}

/// Read the three shared Argon2 cost arguments starting at `first`, validated to the bounds the
/// crate accepts and to the runtime caps. Both `argon2id` and `argon2id_verify` use this.
fn argon2_costs(
    name: &str,
    m_cost: i64,
    t_cost: i64,
    parallelism: i64,
) -> Result<(u32, u32, u32), String> {
    let m_cost = bounded_u32(
        "m_cost",
        m_cost,
        argon2::Params::MIN_M_COST,
        ARGON2_MAX_M_COST,
    )
    .map_err(|m| format!("{name}: {m}"))?;
    let t_cost = bounded_u32(
        "t_cost",
        t_cost,
        argon2::Params::MIN_T_COST,
        ARGON2_MAX_T_COST,
    )
    .map_err(|m| format!("{name}: {m}"))?;
    let parallelism = bounded_u32(
        "parallelism",
        parallelism,
        argon2::Params::MIN_P_COST,
        ARGON2_MAX_P_COST,
    )
    .map_err(|m| format!("{name}: {m}"))?;
    let work = u64::from(m_cost) * u64::from(t_cost);
    if work > ARGON2_MAX_WORK {
        return Err(format!(
            "{name}: m_cost * t_cost exceeds the {ARGON2_MAX_WORK} cap, got {work}"
        ));
    }
    Ok((m_cost, t_cost, parallelism))
}

/// Derive one 32-byte Argon2id tag (RFC 9106 §3.1, version 0x13). A crate-level parameter error
/// (salt shorter than 8 bytes, memory below `8 * p_cost`, …) keeps the crate's reason under our
/// function name.
fn argon2id_derive(
    name: &str,
    password: &[u8],
    salt: &[u8],
    m_cost: u32,
    t_cost: u32,
    parallelism: u32,
) -> Result<[u8; ARGON2_OUT_LEN], String> {
    let params = argon2::Params::new(m_cost, t_cost, parallelism, Some(ARGON2_OUT_LEN))
        .map_err(|e| format!("{name}: {e}"))?;
    let mut out = [0u8; ARGON2_OUT_LEN];
    argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params)
        .hash_password_into(password, salt, &mut out)
        .map_err(|e| format!("{name}: {e}"))?;
    Ok(out)
}

/// `argon2id(password, salt, m_cost, t_cost, parallelism)` — one 32-byte Argon2id tag. This is the
/// raw-key shape (Go `argon2.IDKey`, not a PHC password-storage string), so the caller keeps the
/// salt and cost parameters; `argon2id_verify` re-derives and compares.
fn argon2id(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "argon2id", 5)?;
    let password = h.arg_bytes(0)?;
    let salt = h.arg_bytes(1)?;
    let m_cost = h.arg_int(2)?;
    let t_cost = h.arg_int(3)?;
    let parallelism = h.arg_int(4)?;
    let derived = argon2_costs("argon2id", m_cost, t_cost, parallelism)
        .and_then(|(m, t, p)| argon2id_derive("argon2id", &password, &salt, m, t, p));
    Ok(result_of(derived.map(|tag| tag.to_vec()), NativeRet::Bytes))
}

/// `argon2id_verify(password, salt, expected, m_cost, t_cost, parallelism)` — re-derive the tag with
/// the caller's parameters and compare it to `expected` in constant time. A wrong password, wrong
/// parameter or wrong-length `expected` is `false`, never an error; only an invalid parameter is
/// `!e` (same rules as `argon2id`).
fn argon2id_verify(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "argon2id_verify", 6)?;
    let password = h.arg_bytes(0)?;
    let salt = h.arg_bytes(1)?;
    let expected = h.arg_bytes(2)?;
    let m_cost = h.arg_int(3)?;
    let t_cost = h.arg_int(4)?;
    let parallelism = h.arg_int(5)?;
    let verified = argon2_costs("argon2id_verify", m_cost, t_cost, parallelism)
        .and_then(|(m, t, p)| argon2id_derive("argon2id_verify", &password, &salt, m, t, p))
        .map(|tag| bool::from(tag.ct_eq(expected.as_slice())));
    Ok(result_of(verified, NativeRet::Bool))
}

/// Convert the fixed AEAD sizes: ChaCha20-Poly1305 takes a 32-byte key and a 12-byte nonce. The
/// conversion IS the check, so no later call can fail on a size (one error path, not three).
fn aead_inputs(
    name: &str,
    key: &[u8],
    nonce: &[u8],
) -> Result<(chacha20poly1305::Key, chacha20poly1305::Nonce), String> {
    let key: [u8; AEAD_KEY_LEN] = key.try_into().map_err(|_| {
        format!(
            "{name}: key must be {AEAD_KEY_LEN} bytes, got {}",
            key.len()
        )
    })?;
    let nonce: [u8; AEAD_NONCE_LEN] = nonce.try_into().map_err(|_| {
        format!(
            "{name}: nonce must be {AEAD_NONCE_LEN} bytes, got {}",
            nonce.len()
        )
    })?;
    Ok((
        chacha20poly1305::Key::from(key),
        chacha20poly1305::Nonce::from(nonce),
    ))
}

/// `aead_seal(key, nonce, plaintext, aad)` — ChaCha20-Poly1305 (RFC 8439 §2.8) encryption of
/// `plaintext` with `aad` as associated data. Returns `ciphertext || 16-byte tag`. A wrong key or
/// nonce size is an error (the crate would otherwise drop bytes silently).
fn aead_seal(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "aead_seal", 4)?;
    let key = h.arg_bytes(0)?;
    let nonce = h.arg_bytes(1)?;
    let plaintext = h.arg_bytes(2)?;
    let aad = h.arg_bytes(3)?;
    let sealed = aead_inputs("aead_seal", &key, &nonce).and_then(|(key, nonce)| {
        let cipher = chacha20poly1305::ChaCha20Poly1305::new(&key);
        chacha20poly1305::aead::Aead::encrypt(
            &cipher,
            &nonce,
            chacha20poly1305::aead::Payload {
                msg: &plaintext,
                aad: &aad,
            },
        )
        .map_err(|_| "aead_seal: encryption failed".to_string())
    });
    Ok(result_of(sealed, NativeRet::Bytes))
}

/// `aead_open(key, nonce, ciphertext, aad)` — verify and decrypt a `ciphertext || tag` from
/// `aead_seal`. Any tamper (ciphertext, tag, key, nonce or `aad`) fails authentication and is a
/// `!e`; the plaintext is never returned unverified.
fn aead_open(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "aead_open", 4)?;
    let key = h.arg_bytes(0)?;
    let nonce = h.arg_bytes(1)?;
    let ciphertext = h.arg_bytes(2)?;
    let aad = h.arg_bytes(3)?;
    let plaintext = aead_inputs("aead_open", &key, &nonce).and_then(|(key, nonce)| {
        let cipher = chacha20poly1305::ChaCha20Poly1305::new(&key);
        chacha20poly1305::aead::Aead::decrypt(
            &cipher,
            &nonce,
            chacha20poly1305::aead::Payload {
                msg: &ciphertext,
                aad: &aad,
            },
        )
        .map_err(|_| "aead_open: authentication failed".to_string())
    });
    Ok(result_of(plaintext, NativeRet::Bytes))
}

/// Callable members. `(name, fn, kind)`.
pub const MEMBERS: &[(&str, NativeFn, Kind)] = &[
    ("sha256", sha256, Kind::Inline),
    ("sha256_bytes", sha256_bytes, Kind::Inline),
    ("sha1", sha1, Kind::Inline),
    ("sha1_bytes", sha1_bytes, Kind::Inline),
    ("sha512", sha512, Kind::Inline),
    ("sha512_bytes", sha512_bytes, Kind::Inline),
    ("md5", md5, Kind::Inline),
    ("hmac_sha256", hmac_sha256_fn, Kind::Inline),
    ("secure_bytes", secure_bytes, Kind::Inline),
    ("token_hex", token_hex, Kind::Inline),
    ("ct_eq", ct_eq, Kind::Inline),
    ("pbkdf2_sha256", pbkdf2_sha256, Kind::Inline),
    ("argon2id", argon2id, Kind::Inline),
    ("argon2id_verify", argon2id_verify, Kind::Inline),
    ("aead_seal", aead_seal, Kind::Inline),
    ("aead_open", aead_open, Kind::Inline),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct StrHost {
        strs: Vec<String>,
    }
    impl Host for StrHost {
        fn arg_count(&self) -> usize {
            self.strs.len()
        }
        fn arg_int(&mut self, _i: usize) -> Result<i64, HostError> {
            Err(HostError {
                message: "no int args".into(),
            })
        }
        fn arg_float(&mut self, _i: usize) -> Result<f64, HostError> {
            Err(HostError {
                message: "no float args".into(),
            })
        }
        fn arg_is_int(&self, _i: usize) -> bool {
            false
        }
        fn arg_str(&mut self, i: usize) -> Result<String, HostError> {
            self.strs.get(i).cloned().ok_or(HostError {
                message: "missing arg".into(),
            })
        }
        fn arg_str_map(&mut self, _i: usize) -> Result<Vec<(String, String)>, HostError> {
            Err(HostError {
                message: "no map args".into(),
            })
        }
        fn write_stdout(&mut self, _s: &str) {}
        fn write_stderr(&mut self, _s: &str) {}
        fn read_line(&mut self) -> Result<Option<String>, HostError> {
            Ok(None)
        }
        fn os_args(&self) -> Vec<String> {
            vec![]
        }
        fn os_env(&self, _key: &str) -> Option<String> {
            None
        }
        fn os_getcwd(&self) -> Result<Vec<u8>, HostError> {
            Ok(b"/".to_vec())
        }
    }

    fn digest(f: NativeFn, s: &str) -> String {
        let mut h = StrHost {
            strs: vec![s.to_string()],
        };
        match f(&mut h).unwrap() {
            NativeRet::Str(out) => out,
            other => panic!("expected Str, got {other:?}"),
        }
    }

    /// FIPS 180-4 / NIST SHA-256 test vectors.
    #[test]
    fn sha256_fips180_vectors() {
        assert_eq!(
            digest(sha256, ""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            digest(sha256, "abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // Multi-block (56 bytes → two 64-byte blocks after padding).
        assert_eq!(
            digest(
                sha256,
                "abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            ),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    /// FIPS 180-4 SHA-1 test vectors. SHA-1 is NOT collision-resistant (kept for git/legacy interop).
    #[test]
    fn sha1_fips180_vectors() {
        assert_eq!(
            to_hex(&sha1_digest(b"")),
            "da39a3ee5e6b4b0d3255bfef95601890afd80709"
        );
        assert_eq!(
            digest(sha1, "abc"),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        // Multi-block (56 bytes → two 64-byte blocks after padding).
        assert_eq!(
            digest(
                sha1,
                "abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            ),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
    }

    /// FIPS 180-4 SHA-512 test vectors. Multi-block vector guards the 128/112/16 pad against a
    /// mis-copied SHA-256 64/56/8.
    #[test]
    fn sha512_fips180_vectors() {
        assert_eq!(
            to_hex(&sha512_digest(b"")),
            "cf83e1357eefb8bdf1542850d66d8007d620e4050b5715dc83f4a921d36ce9ce\
             47d0d13c5d85f2b0ff8318d2877eec2f63b931bd47417a81a538327af927da3e"
        );
        assert_eq!(
            digest(sha512, "abc"),
            "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a\
             2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
        );
        // 112 bytes → two 128-byte blocks after padding (the FIPS 180-4 multi-block example).
        assert_eq!(
            digest(
                sha512,
                "abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu"
            ),
            "8e959b75dae313da8cf4f72814fc143f8f7779c6eb9f7fa17299aeadb6889018\
             501d289e4900f7e4331b99dec4b5433ac7d329eeb6dd26545e96e55b874be909"
        );
    }

    /// RFC 4231 HMAC-SHA-256 test vectors. TC6 (131-byte key) is the ONLY coverage of the
    /// key.len() > 64 hash-first branch — pin its published hex, don't invent it.
    #[test]
    fn hmac_sha256_rfc4231_vectors() {
        // TC1: key = 0x0b × 20, data = "Hi There".
        assert_eq!(
            to_hex(&hmac_sha256(&[0x0b; 20], b"Hi There")),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
        // TC2: key = "Jefe", data = "what do ya want for nothing?".
        assert_eq!(
            to_hex(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        // TC6: 131-byte key (> 64 → hashed first), data = long "Test Using Larger Than Block-Size…".
        assert_eq!(
            to_hex(&hmac_sha256(
                &[0xaa; 131],
                b"Test Using Larger Than Block-Size Key - Hash Key First"
            )),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }

    #[derive(Default)]
    struct IntHost {
        ints: Vec<i64>,
    }
    impl Host for IntHost {
        fn arg_count(&self) -> usize {
            self.ints.len()
        }
        fn arg_int(&mut self, i: usize) -> Result<i64, HostError> {
            self.ints.get(i).copied().ok_or(HostError {
                message: "missing arg".into(),
            })
        }
        fn arg_float(&mut self, i: usize) -> Result<f64, HostError> {
            Ok(self.arg_int(i)? as f64)
        }
        fn arg_is_int(&self, i: usize) -> bool {
            i < self.ints.len()
        }
        fn arg_str(&mut self, _i: usize) -> Result<String, HostError> {
            Err(HostError {
                message: "no str args".into(),
            })
        }
        fn arg_str_map(&mut self, _i: usize) -> Result<Vec<(String, String)>, HostError> {
            Err(HostError {
                message: "no map args".into(),
            })
        }
        fn write_stdout(&mut self, _s: &str) {}
        fn write_stderr(&mut self, _s: &str) {}
        fn read_line(&mut self) -> Result<Option<String>, HostError> {
            Ok(None)
        }
        fn os_args(&self) -> Vec<String> {
            vec![]
        }
        fn os_env(&self, _key: &str) -> Option<String> {
            None
        }
        fn os_getcwd(&self) -> Result<Vec<u8>, HostError> {
            Ok(b"/".to_vec())
        }
    }

    /// CSPRNG members are non-deterministic BY DESIGN, so no fixed vector — assert PROPERTIES only:
    /// length, uniqueness across draws, hex alphabet, empty-on-0, and the fail-closed error path for a
    /// negative / oversized `n`.
    #[test]
    fn secure_random_props() {
        // secure_bytes(32): exactly 32 bytes.
        let b32 = match secure_bytes(&mut IntHost { ints: vec![32] }).unwrap() {
            NativeRet::Bytes(v) => v,
            other => panic!("expected Bytes, got {other:?}"),
        };
        assert_eq!(b32.len(), 32);

        // Two successive draws differ (overwhelming probability).
        let b32b = match secure_bytes(&mut IntHost { ints: vec![32] }).unwrap() {
            NativeRet::Bytes(v) => v,
            other => panic!("expected Bytes, got {other:?}"),
        };
        assert_ne!(b32, b32b, "two CSPRNG draws must differ");

        // secure_bytes(0) → empty.
        match secure_bytes(&mut IntHost { ints: vec![0] }).unwrap() {
            NativeRet::Bytes(v) => assert!(v.is_empty()),
            other => panic!("expected empty Bytes, got {other:?}"),
        }

        // Fail closed: n < 0 → Err.
        assert!(secure_bytes(&mut IntHost { ints: vec![-1] }).is_err());
        // Fail closed: oversized n → Err (no OOM).
        assert!(
            secure_bytes(&mut IntHost {
                ints: vec![(1 << 20) + 1]
            })
            .is_err()
        );

        // token_hex(16) → 32 lowercase-hex chars.
        let tok = match token_hex(&mut IntHost { ints: vec![16] }).unwrap() {
            NativeRet::Str(s) => s,
            other => panic!("expected Str, got {other:?}"),
        };
        assert_eq!(tok.len(), 32);
        assert!(
            tok.chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
            "token_hex must be lowercase hex: {tok}"
        );
        // token_hex(-1) → Err.
        assert!(token_hex(&mut IntHost { ints: vec![-1] }).is_err());
    }

    /// The `/dev/urandom` arm is what every non-Linux unix (macOS, the BSDs, Android, iOS) takes, and
    /// it is unreachable through `os_entropy` here because Linux's `getrandom(2)` arm succeeds first —
    /// so call it DIRECTLY. This is the only verification that arm gets on this box / in CI.
    #[test]
    fn urandom_arm_fills_and_differs() {
        let mut a = [0u8; 32];
        let mut b = [0u8; 32];
        read_entropy_from("/dev/urandom", &mut a).expect("/dev/urandom must be readable");
        read_entropy_from("/dev/urandom", &mut b).expect("/dev/urandom must be readable");
        assert_ne!(a, b, "two /dev/urandom draws must differ");
        assert!(a.iter().any(|&x| x != 0), "buffer left unfilled: {a:?}");
        // A zero-length draw is a no-op success (matches `secure_bytes(0)`).
        read_entropy_from("/dev/urandom", &mut []).expect("empty draw must succeed");
    }

    /// A REGULAR file where the character device should be (a chroot / mount namespace an attacker
    /// controls) must be REFUSED, not read as entropy — otherwise chosen bytes come back labelled as
    /// OS entropy. Stricter than CPython 3.14, which ships no such check (see `read_entropy_from`).
    #[test]
    fn entropy_source_must_be_a_char_device() {
        let p = std::env::temp_dir().join(format!("chezzi_fake_urandom_{}", std::process::id()));
        std::fs::write(&p, [0xABu8; 64]).unwrap();
        let mut buf = [0u8; 32];
        let r = read_entropy_from(p.to_str().unwrap(), &mut buf);
        let _ = std::fs::remove_file(&p);

        let err = r.expect_err("a regular file must be refused as an entropy source");
        assert!(err.contains("is not a character device"), "{err}");
        assert!(
            buf.iter().all(|&x| x == 0),
            "the buffer must be left unwritten on refusal: {buf:?}"
        );
    }

    /// RFC 1321 §A.5 MD5 test suite.
    #[test]
    fn md5_rfc1321_vectors() {
        assert_eq!(digest(md5, ""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(digest(md5, "a"), "0cc175b9c0f1b6a831c399e269772661");
        assert_eq!(digest(md5, "abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            digest(md5, "message digest"),
            "f96b697d7cb7938d525a2f31aaf161d0"
        );
        assert_eq!(
            digest(md5, "abcdefghijklmnopqrstuvwxyz"),
            "c3fcd3d76192e4007dfb496cca67e13b"
        );
    }

    // ---- P2 Unit 3: ct_eq / PBKDF2 / Argon2id / ChaCha20-Poly1305 ----

    /// An argument fixture that holds ints and bytes in any slot, so a multi-arg KDF call can be
    /// driven exactly as the VM passes it.
    #[derive(Clone)]
    enum Arg {
        Int(i64),
        Bytes(Vec<u8>),
    }

    #[derive(Default)]
    struct MixedHost {
        args: Vec<Arg>,
    }

    impl Host for MixedHost {
        fn arg_count(&self) -> usize {
            self.args.len()
        }
        fn arg_int(&mut self, i: usize) -> Result<i64, HostError> {
            match self.args.get(i) {
                Some(Arg::Int(v)) => Ok(*v),
                _ => Err(HostError {
                    message: "missing int arg".into(),
                }),
            }
        }
        fn arg_float(&mut self, i: usize) -> Result<f64, HostError> {
            Ok(self.arg_int(i)? as f64)
        }
        fn arg_is_int(&self, i: usize) -> bool {
            matches!(self.args.get(i), Some(Arg::Int(_)))
        }
        fn arg_str(&mut self, _i: usize) -> Result<String, HostError> {
            Err(HostError {
                message: "no str args".into(),
            })
        }
        fn arg_bytes(&mut self, i: usize) -> Result<Vec<u8>, HostError> {
            match self.args.get(i) {
                Some(Arg::Bytes(v)) => Ok(v.clone()),
                _ => Err(HostError {
                    message: "missing bytes arg".into(),
                }),
            }
        }
        fn arg_str_map(&mut self, _i: usize) -> Result<Vec<(String, String)>, HostError> {
            Err(HostError {
                message: "no map args".into(),
            })
        }
        fn write_stdout(&mut self, _s: &str) {}
        fn write_stderr(&mut self, _s: &str) {}
        fn read_line(&mut self) -> Result<Option<String>, HostError> {
            Ok(None)
        }
        fn os_args(&self) -> Vec<String> {
            vec![]
        }
        fn os_env(&self, _key: &str) -> Option<String> {
            None
        }
        fn os_getcwd(&self) -> Result<Vec<u8>, HostError> {
            Ok(b"/".to_vec())
        }
    }

    fn call(f: NativeFn, args: Vec<Arg>) -> Result<NativeRet, HostError> {
        f(&mut MixedHost { args })
    }

    /// Unwrap a fallible native's `Ok(inner)`, or hand back its `!e` text.
    fn call_result(f: NativeFn, args: Vec<Arg>) -> Result<NativeRet, String> {
        match call(f, args) {
            Ok(NativeRet::Ok(inner)) => Ok(*inner),
            Ok(NativeRet::Err(msg)) => Err(msg),
            Ok(other) => panic!("expected a Result, got {other:?}"),
            Err(e) => panic!("argument error: {}", e.message),
        }
    }

    fn call_bytes(f: NativeFn, args: Vec<Arg>) -> Result<Vec<u8>, String> {
        match call_result(f, args)? {
            NativeRet::Bytes(b) => Ok(b),
            other => panic!("expected Bytes, got {other:?}"),
        }
    }

    fn call_bool(f: NativeFn, args: Vec<Arg>) -> Result<bool, String> {
        match call_result(f, args)? {
            NativeRet::Bool(b) => Ok(b),
            other => panic!("expected Bool, got {other:?}"),
        }
    }

    /// `ct_eq` is deliberately infallible, so it returns a bare `Bool`.
    fn plain_bool(f: NativeFn, args: Vec<Arg>) -> bool {
        match call(f, args).unwrap() {
            NativeRet::Bool(b) => b,
            other => panic!("expected Bool, got {other:?}"),
        }
    }

    fn unhex(s: &str) -> Vec<u8> {
        assert!(s.len().is_multiple_of(2), "odd hex length");
        s.as_bytes()
            .chunks(2)
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
            .collect()
    }

    fn bytes_arg(v: &[u8]) -> Arg {
        Arg::Bytes(v.to_vec())
    }

    fn int_arg(v: i64) -> Arg {
        Arg::Int(v)
    }

    /// subtle compares equal-length contents without an early exit; a different length is false.
    #[test]
    fn ct_eq_equal_and_different() {
        assert!(plain_bool(
            ct_eq,
            vec![bytes_arg(b"abc"), bytes_arg(b"abc")]
        ));
        assert!(!plain_bool(
            ct_eq,
            vec![bytes_arg(b"abc"), bytes_arg(b"abd")]
        ));
        // Every differing byte position must be observed.
        assert!(!plain_bool(
            ct_eq,
            vec![bytes_arg(b"\x00\x00"), bytes_arg(b"\x00\x01")]
        ));
        // A length mismatch is false (not an error, not a panic).
        assert!(!plain_bool(
            ct_eq,
            vec![bytes_arg(b"ab"), bytes_arg(b"abc")]
        ));
        assert!(plain_bool(ct_eq, vec![bytes_arg(b""), bytes_arg(b"")]));
    }

    /// RFC 7914 §11 PBKDF2-HMAC-SHA-256 vectors. The 80 000-round case is the only one that
    /// exercises a multi-block output (dkLen 64 = two SHA-256 blocks) and many rounds.
    #[test]
    fn pbkdf2_sha256_rfc7914_vectors() {
        let one = call_bytes(
            pbkdf2_sha256,
            vec![
                bytes_arg(b"passwd"),
                bytes_arg(b"salt"),
                int_arg(1),
                int_arg(64),
            ],
        )
        .unwrap();
        assert_eq!(
            to_hex(&one),
            "55ac046e56e3089fec1691c22544b605f94185216dde0465e68b9d57c20dacbc\
             49ca9cccf179b645991664b39d77ef317c71b845b1e30bd509112041d3a19783"
        );

        let many = call_bytes(
            pbkdf2_sha256,
            vec![
                bytes_arg(b"Password"),
                bytes_arg(b"NaCl"),
                int_arg(80_000),
                int_arg(64),
            ],
        )
        .unwrap();
        assert_eq!(
            to_hex(&many),
            "4ddcd8f60b98be21830cee5ef22701f9641a4418d04c0414aeff08876b34ab56\
             a1d425a1225833549adb841b51c9b3176a272bdebba1d078478f62b397f33c8d"
        );
    }

    #[test]
    fn pbkdf2_bounds_fault() {
        // c = 0 is not PBKDF2 (RFC 8018 requires c > 0); a negative length cannot allocate.
        let zero_rounds = call_bytes(
            pbkdf2_sha256,
            vec![bytes_arg(b"p"), bytes_arg(b"s"), int_arg(0), int_arg(16)],
        );
        assert_eq!(
            zero_rounds.unwrap_err(),
            "pbkdf2_sha256: iterations must be >= 1, got 0"
        );
        let neg_len = call_bytes(
            pbkdf2_sha256,
            vec![bytes_arg(b"p"), bytes_arg(b"s"), int_arg(1), int_arg(-1)],
        );
        assert_eq!(
            neg_len.unwrap_err(),
            "pbkdf2_sha256: length must be >= 0, got -1"
        );
        // A zero-length output is legal and returns no bytes.
        let empty = call_bytes(
            pbkdf2_sha256,
            vec![bytes_arg(b"p"), bytes_arg(b"s"), int_arg(1), int_arg(0)],
        )
        .unwrap();
        assert!(empty.is_empty());
        // The output cap is checked before allocation.
        let too_long = call_bytes(
            pbkdf2_sha256,
            vec![
                bytes_arg(b"p"),
                bytes_arg(b"s"),
                int_arg(1),
                int_arg((1 << 20) + 1),
            ],
        );
        assert_eq!(
            too_long.unwrap_err(),
            "pbkdf2_sha256: length exceeds the 1048576 cap, got 1048577"
        );
        // The two per-argument caps are not enough: their product is the work that matters.
        let too_much_work = call_bytes(
            pbkdf2_sha256,
            vec![
                bytes_arg(b"p"),
                bytes_arg(b"s"),
                int_arg(2_000_001),
                int_arg(32),
            ],
        );
        assert_eq!(
            too_much_work.unwrap_err(),
            "pbkdf2_sha256: total work (iterations * output blocks) exceeds the 2000000 cap, got 2000001"
        );
    }

    /// The reference implementation's `argon2id` KATs (`phc-winner-argon2/src/test.c`), the
    /// 256 KiB cases so the debug test stays fast. Password "password", salt "somesalt", t=2.
    #[test]
    fn argon2id_reference_kat() {
        let p1 = call_bytes(
            argon2id,
            vec![
                bytes_arg(b"password"),
                bytes_arg(b"somesalt"),
                int_arg(256),
                int_arg(2),
                int_arg(1),
            ],
        )
        .unwrap();
        assert_eq!(
            to_hex(&p1),
            "9dfeb910e80bad0311fee20f9c0e2b12c17987b4cac90c2ef54d5b3021c68bfe"
        );

        let p2 = call_bytes(
            argon2id,
            vec![
                bytes_arg(b"password"),
                bytes_arg(b"somesalt"),
                int_arg(256),
                int_arg(2),
                int_arg(2),
            ],
        )
        .unwrap();
        assert_eq!(
            to_hex(&p2),
            "6d093c501fd5999645e0ea3bf620d7b8be7fd2db59c20d9fff9539da2bf57037"
        );
    }

    /// RFC 9106 §5.3 Argon2id vector, including the 8-byte secret and 12-byte associated data.
    /// Those two inputs are not part of this module's 5-argument surface (it exposes a raw key, not
    /// a PHC string), so the test calls the pinned crate directly: it is the proof that the version
    /// we shipped is RFC-conformant. The wrapper itself is pinned by `argon2id_reference_kat`.
    #[test]
    fn argon2id_rfc9106_vector() {
        use argon2::{Algorithm, Argon2, AssociatedData, ParamsBuilder, Version};

        let params = ParamsBuilder::new()
            .m_cost(32)
            .t_cost(3)
            .p_cost(4)
            .data(AssociatedData::new(&[0x04; 12]).unwrap())
            .build()
            .unwrap();
        let ctx = Argon2::new_with_secret(&[0x03; 8], Algorithm::Argon2id, Version::V0x13, params)
            .unwrap();
        let mut out = [0u8; 32];
        ctx.hash_password_into(&[0x01; 32], &[0x02; 16], &mut out)
            .unwrap();
        assert_eq!(
            to_hex(&out),
            "0d640df58d78766c08c037a34a8b53c9d01ef0452d75b65eb52520e96b01e659"
        );
    }

    #[test]
    fn argon2id_verify_accepts_only_the_derived_tag() {
        let password = b"correct horse battery staple".to_vec();
        let salt = b"12345678".to_vec();
        let tag = call_bytes(
            argon2id,
            vec![
                bytes_arg(&password),
                bytes_arg(&salt),
                int_arg(256),
                int_arg(2),
                int_arg(1),
            ],
        )
        .unwrap();

        let verify = |pw: &[u8], expected: &[u8], m: i64| {
            call_bool(
                argon2id_verify,
                vec![
                    bytes_arg(pw),
                    bytes_arg(&salt),
                    bytes_arg(expected),
                    int_arg(m),
                    int_arg(2),
                    int_arg(1),
                ],
            )
        };

        assert!(verify(&password, &tag, 256).unwrap());
        assert!(!verify(b"wrong password", &tag, 256).unwrap());
        // Same password, different cost ⇒ a different tag ⇒ false.
        assert!(!verify(&password, &tag, 512).unwrap());
        // A truncated tag cannot match, and is not a fault.
        assert!(!verify(&password, &tag[..16], 256).unwrap());
    }

    #[test]
    fn argon2_bounds_and_crate_errors_fault() {
        // m_cost below the crate's 8-block minimum.
        let low_m = call_bytes(
            argon2id,
            vec![
                bytes_arg(b"p"),
                bytes_arg(b"12345678"),
                int_arg(0),
                int_arg(1),
                int_arg(1),
            ],
        );
        assert_eq!(low_m.unwrap_err(), "argon2id: m_cost must be >= 8, got 0");
        // A salt shorter than 8 bytes is the crate's own error, kept under our name.
        let short_salt = call_bytes(
            argon2id,
            vec![
                bytes_arg(b"p"),
                bytes_arg(b"short"),
                int_arg(256),
                int_arg(1),
                int_arg(1),
            ],
        );
        assert_eq!(short_salt.unwrap_err(), "argon2id: salt is too short");
        // The parallelism cap is checked before the crate spends memory.
        let too_parallel = call_bool(
            argon2id_verify,
            vec![
                bytes_arg(b"p"),
                bytes_arg(b"12345678"),
                bytes_arg(&[0u8; 32]),
                int_arg(256),
                int_arg(1),
                int_arg(257),
            ],
        );
        assert_eq!(
            too_parallel.unwrap_err(),
            "argon2id_verify: parallelism exceeds the 256 cap, got 257"
        );
        // The memory cap and the m*t work cap are checked before any allocation.
        let too_much_mem = call_bytes(
            argon2id,
            vec![
                bytes_arg(b"p"),
                bytes_arg(b"12345678"),
                int_arg(262_145),
                int_arg(1),
                int_arg(1),
            ],
        );
        assert_eq!(
            too_much_mem.unwrap_err(),
            "argon2id: m_cost exceeds the 262144 cap, got 262145"
        );
        let too_much_work = call_bytes(
            argon2id,
            vec![
                bytes_arg(b"p"),
                bytes_arg(b"12345678"),
                int_arg(262_144),
                int_arg(5),
                int_arg(1),
            ],
        );
        assert_eq!(
            too_much_work.unwrap_err(),
            "argon2id: m_cost * t_cost exceeds the 1048576 cap, got 1310720"
        );
    }

    /// RFC 8439 §2.8.2 ChaCha20-Poly1305 AEAD vector (ciphertext, then the 16-byte tag).
    #[test]
    fn aead_rfc8439_vector() {
        let key = unhex("808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9f");
        let nonce = unhex("070000004041424344454647");
        let aad = unhex("50515253c0c1c2c3c4c5c6c7");
        let plaintext = b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.";

        let sealed = call_bytes(
            aead_seal,
            vec![
                bytes_arg(&key),
                bytes_arg(&nonce),
                bytes_arg(plaintext),
                bytes_arg(&aad),
            ],
        )
        .unwrap();
        assert_eq!(
            to_hex(&sealed),
            "d31a8d34648e60db7b86afbc53ef7ec2a4aded51296e08fea9e2b5a736ee62d6\
             3dbea45e8ca9671282fafb69da92728b1a71de0a9e060b2905d6a5b67ecd3b36\
             92ddbd7f2d778b8c9803aee328091b58fab324e4fad675945585808b4831d7bc\
             3ff4def08e4b7a9de576d26586cec64b6116\
             1ae10b594f09e26a7e902ecbd0600691"
        );

        let opened = call_bytes(
            aead_open,
            vec![
                bytes_arg(&key),
                bytes_arg(&nonce),
                bytes_arg(&sealed),
                bytes_arg(&aad),
            ],
        )
        .unwrap();
        assert_eq!(opened, plaintext);
    }

    #[test]
    fn aead_rejects_tamper_and_wrong_inputs() {
        let key = [7u8; 32];
        let nonce = [9u8; 12];
        let sealed = call_bytes(
            aead_seal,
            vec![
                bytes_arg(&key),
                bytes_arg(&nonce),
                bytes_arg(b"secret"),
                bytes_arg(b"header"),
            ],
        )
        .unwrap();

        // Flip one ciphertext bit: authentication must fail, never yield plaintext.
        let mut tampered = sealed.clone();
        tampered[0] ^= 1;
        let err = call_bytes(
            aead_open,
            vec![
                bytes_arg(&key),
                bytes_arg(&nonce),
                bytes_arg(&tampered),
                bytes_arg(b"header"),
            ],
        )
        .unwrap_err();
        assert_eq!(err, "aead_open: authentication failed");

        // The tag is part of the input: a short ciphertext is also a failure.
        let short = call_bytes(
            aead_open,
            vec![
                bytes_arg(&key),
                bytes_arg(&nonce),
                bytes_arg(&sealed[..sealed.len() - 1]),
                bytes_arg(b"header"),
            ],
        );
        assert_eq!(short.unwrap_err(), "aead_open: authentication failed");

        // Wrong AAD, key and nonce each fail the same way.
        for (k, n, aad) in [
            (key, nonce, &b"other"[..]),
            ([8u8; 32], nonce, &b"header"[..]),
            (key, [10u8; 12], &b"header"[..]),
        ] {
            let r = call_bytes(
                aead_open,
                vec![
                    bytes_arg(&k),
                    bytes_arg(&n),
                    bytes_arg(&sealed),
                    bytes_arg(aad),
                ],
            );
            assert_eq!(r.unwrap_err(), "aead_open: authentication failed");
        }
    }

    #[test]
    fn aead_sizes_fault() {
        let key = [0u8; 32];
        let nonce = [0u8; 12];
        let bad_key = call_bytes(
            aead_seal,
            vec![
                bytes_arg(&key[..31]),
                bytes_arg(&nonce),
                bytes_arg(b""),
                bytes_arg(b""),
            ],
        );
        assert_eq!(
            bad_key.unwrap_err(),
            "aead_seal: key must be 32 bytes, got 31"
        );
        let bad_nonce = call_bytes(
            aead_open,
            vec![
                bytes_arg(&key),
                bytes_arg(&nonce[..8]),
                bytes_arg(b""),
                bytes_arg(b""),
            ],
        );
        assert_eq!(
            bad_nonce.unwrap_err(),
            "aead_open: nonce must be 12 bytes, got 8"
        );
    }
}
