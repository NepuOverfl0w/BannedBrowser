//! SHA-1 and SHA-2 digest primitives implemented from FIPS PUB 180-4, and Ed25519 signature
//! verification (`ed25519`), without dependencies.
//! These functions do not provide a general-purpose cryptographic protocol API.

pub mod ed25519;

// FIPS 180-4 §4.2.2: first 32 bits of the fractional cube roots of the first
// 64 primes, as specified constants (not implementation code from elsewhere).
const K256: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

// FIPS 180-4 §4.2.3: first 64 bits of fractional cube roots, first 80 primes.
const K512: [u64; 80] = [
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

/// SHA-1 of the supplied bytes (FIPS 180-4 §§5.1.1, 5.3.1, 6.1). SHA-1 is not
/// collision-resistant; callers use it only where a protocol names it (the WebSocket
/// handshake's `Sec-WebSocket-Accept`, RFC 6455 §4.2.2, and Web Crypto's "SHA-1" digest).
pub fn sha1(bytes: &[u8]) -> [u8; 20] {
    let mut state = [0x67452301u32, 0xefcdab89, 0x98badcfe, 0x10325476, 0xc3d2e1f0];
    let mut chunks = bytes.chunks_exact(64);
    for chunk in &mut chunks {
        compress1(&mut state, chunk);
    }
    let rest = chunks.remainder();
    let mut tail = [0u8; 128];
    tail[..rest.len()].copy_from_slice(rest);
    tail[rest.len()] = 0x80;
    let used = if rest.len() < 56 { 64 } else { 128 };
    let bits = ((bytes.len() as u128) * 8) as u64;
    tail[used - 8..used].copy_from_slice(&bits.to_be_bytes());
    for chunk in tail[..used].chunks_exact(64) {
        compress1(&mut state, chunk);
    }
    let mut result = [0u8; 20];
    for (word, out) in state.iter().zip(result.chunks_exact_mut(4)) {
        out.copy_from_slice(&word.to_be_bytes());
    }
    result
}

// FIPS 180-4 §6.1.2: message schedule and 80 rounds with the §4.1.1 functions and
// §4.2.1 constants; all additions modulo 2^32.
fn compress1(state: &mut [u32; 5], block: &[u8]) {
    let mut words = [0u32; 80];
    for (i, chunk) in block.chunks_exact(4).enumerate() {
        words[i] = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
    }
    for i in 16..80 {
        words[i] = (words[i - 3] ^ words[i - 8] ^ words[i - 14] ^ words[i - 16]).rotate_left(1);
    }
    let [mut a, mut b, mut c, mut d, mut e] = *state;
    for (i, word) in words.iter().enumerate() {
        let (f, k) = match i {
            0..=19 => ((b & c) | (!b & d), 0x5a827999),
            20..=39 => (b ^ c ^ d, 0x6ed9eba1),
            40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1bbcdc),
            _ => (b ^ c ^ d, 0xca62c1d6),
        };
        let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(*word);
        e = d;
        d = c;
        c = b.rotate_left(30);
        b = a;
        a = t;
    }
    for (word, value) in state.iter_mut().zip([a, b, c, d, e]) {
        *word = word.wrapping_add(value);
    }
}

/// SHA-256 of the supplied bytes (FIPS 180-4 §§5.1.1, 5.3.3, 6.2).
pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    let mut state =
        [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];
    let mut chunks = bytes.chunks_exact(64);
    for chunk in &mut chunks {
        compress256(&mut state, chunk);
    }
    let rest = chunks.remainder();
    let mut tail = [0u8; 128];
    tail[..rest.len()].copy_from_slice(rest);
    tail[rest.len()] = 0x80;
    let used = if rest.len() < 56 { 64 } else { 128 };
    let bits = ((bytes.len() as u128) * 8) as u64;
    tail[used - 8..used].copy_from_slice(&bits.to_be_bytes());
    for chunk in tail[..used].chunks_exact(64) {
        compress256(&mut state, chunk);
    }
    let mut result = [0u8; 32];
    for (word, out) in state.iter().zip(result.chunks_exact_mut(4)) {
        out.copy_from_slice(&word.to_be_bytes());
    }
    result
}

// FIPS 180-4 §6.2.2: message expansion and 64 rounds; all additions modulo 2^32.
fn compress256(state: &mut [u32; 8], block: &[u8]) {
    let mut words = [0u32; 64];
    for (i, chunk) in block.chunks_exact(4).enumerate() {
        words[i] = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
    }
    for i in 16..64 {
        let x = words[i - 15];
        let y = words[i - 2];
        let small0 = x.rotate_right(7) ^ x.rotate_right(18) ^ (x >> 3);
        let small1 = y.rotate_right(17) ^ y.rotate_right(19) ^ (y >> 10);
        words[i] = words[i - 16].wrapping_add(small0).wrapping_add(words[i - 7]).wrapping_add(small1);
    }
    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for i in 0..64 {
        let large1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let choose = (e & f) ^ (!e & g);
        let t1 = h.wrapping_add(large1).wrapping_add(choose).wrapping_add(K256[i]).wrapping_add(words[i]);
        let large0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let majority = (a & b) ^ (a & c) ^ (b & c);
        let t2 = large0.wrapping_add(majority);
        h = g;
        g = f;
        f = e;
        e = d.wrapping_add(t1);
        d = c;
        c = b;
        b = a;
        a = t1.wrapping_add(t2);
    }
    for (word, value) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
        *word = word.wrapping_add(value);
    }
}

/// SHA-384 of the supplied bytes (FIPS 180-4 §§5.3.4, 6.5).
pub fn sha384(bytes: &[u8]) -> [u8; 48] {
    let state = digest512(
        bytes,
        [
            0xcbbb9d5dc1059ed8,
            0x629a292a367cd507,
            0x9159015a3070dd17,
            0x152fecd8f70e5939,
            0x67332667ffc00b31,
            0x8eb44a8768581511,
            0xdb0c2e0d64f98fa7,
            0x47b5481dbefa4fa4,
        ],
    );
    let mut result = [0u8; 48];
    for (word, out) in state.iter().take(6).zip(result.chunks_exact_mut(8)) {
        out.copy_from_slice(&word.to_be_bytes());
    }
    result
}

/// SHA-512 of the supplied bytes (FIPS 180-4 §§5.3.5, 6.4).
pub fn sha512(bytes: &[u8]) -> [u8; 64] {
    let state = digest512(
        bytes,
        [
            0x6a09e667f3bcc908,
            0xbb67ae8584caa73b,
            0x3c6ef372fe94f82b,
            0xa54ff53a5f1d36f1,
            0x510e527fade682d1,
            0x9b05688c2b3e6c1f,
            0x1f83d9abfb41bd6b,
            0x5be0cd19137e2179,
        ],
    );
    let mut result = [0u8; 64];
    for (word, out) in state.iter().zip(result.chunks_exact_mut(8)) {
        out.copy_from_slice(&word.to_be_bytes());
    }
    result
}

// FIPS 180-4 §§5.1.2, 6.4.2: 1024-bit blocks and a 128-bit length suffix.
fn digest512(bytes: &[u8], mut state: [u64; 8]) -> [u64; 8] {
    let mut chunks = bytes.chunks_exact(128);
    for chunk in &mut chunks {
        compress512(&mut state, chunk);
    }
    let rest = chunks.remainder();
    let mut tail = [0u8; 256];
    tail[..rest.len()].copy_from_slice(rest);
    tail[rest.len()] = 0x80;
    let used = if rest.len() < 112 { 128 } else { 256 };
    let bits = (bytes.len() as u128) * 8;
    tail[used - 16..used].copy_from_slice(&bits.to_be_bytes());
    for chunk in tail[..used].chunks_exact(128) {
        compress512(&mut state, chunk);
    }
    state
}

// FIPS 180-4 §6.4.2: message expansion and 80 rounds; additions modulo 2^64.
fn compress512(state: &mut [u64; 8], block: &[u8]) {
    let mut words = [0u64; 80];
    for (i, chunk) in block.chunks_exact(8).enumerate() {
        words[i] = u64::from_be_bytes([
            chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
        ]);
    }
    for i in 16..80 {
        let x = words[i - 15];
        let y = words[i - 2];
        let small0 = x.rotate_right(1) ^ x.rotate_right(8) ^ (x >> 7);
        let small1 = y.rotate_right(19) ^ y.rotate_right(61) ^ (y >> 6);
        words[i] = words[i - 16].wrapping_add(small0).wrapping_add(words[i - 7]).wrapping_add(small1);
    }
    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for i in 0..80 {
        let large1 = e.rotate_right(14) ^ e.rotate_right(18) ^ e.rotate_right(41);
        let choose = (e & f) ^ (!e & g);
        let t1 = h.wrapping_add(large1).wrapping_add(choose).wrapping_add(K512[i]).wrapping_add(words[i]);
        let large0 = a.rotate_right(28) ^ a.rotate_right(34) ^ a.rotate_right(39);
        let majority = (a & b) ^ (a & c) ^ (b & c);
        let t2 = large0.wrapping_add(majority);
        h = g;
        g = f;
        f = e;
        e = d.wrapping_add(t1);
        d = c;
        c = b;
        b = a;
        a = t1.wrapping_add(t2);
    }
    for (word, value) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
        *word = word.wrapping_add(value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    #[test]
    fn sha1_known_answers() {
        // FIPS 180-2 Appendix A examples, and the RFC 6455 §1.3 handshake example.
        assert_eq!(hex(&sha1(b"")), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(hex(&sha1(b"abc")), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(
            hex(&sha1(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq")),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
        assert_eq!(hex(&sha1(&vec![b'a'; 1_000_000])), "34aa973cd4c4daa4f61eeb2bdbad27316534016f");
        assert_eq!(
            hex(&sha1(b"dGhlIHNhbXBsZSBub25jZQ==258EAFA5-E914-47DA-95CA-C5AB0DC85B11")),
            "b37a4f2cc0624f1690f64606cf385945b2bec4ea"
        );
    }

    #[test]
    fn fips_empty_and_abc_known_answers() {
        for (input, sha256_hex, sha384_hex, sha512_hex) in [
            ("",
             "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
             "38b060a751ac96384cd9327eb1b1e36a21fdb71114be07434c0cc7bf63f6e1da274edebfe76f65fbd51ad2f14898b95b",
             "cf83e1357eefb8bdf1542850d66d8007d620e4050b5715dc83f4a921d36ce9ce47d0d13c5d85f2b0ff8318d2877eec2f63b931bd47417a81a538327af927da3e"),
            ("abc",
             "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
             "cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed8086072ba1e7cc2358baeca134c825a7",
             "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f")
        ] {
            assert_eq!(hex(&sha256(input.as_bytes())),sha256_hex);
            assert_eq!(hex(&sha384(input.as_bytes())),sha384_hex);
            assert_eq!(hex(&sha512(input.as_bytes())),sha512_hex);
        }
    }

    #[test]
    fn fips_multiblock_and_million_a_known_answers() {
        let input = b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq";
        assert_eq!(hex(&sha256(input)), "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1");
        let input = b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu";
        assert_eq!(hex(&sha384(input)),"09330c33f71147e83d192fc782cd1b4753111b173b3b05d22fa08086e3b0f712fcc7c71a557e2db966c3e9fa91746039");
        assert_eq!(hex(&sha512(input)),"8e959b75dae313da8cf4f72814fc143f8f7779c6eb9f7fa17299aeadb6889018501d289e4900f7e4331b99dec4b5433ac7d329eeb6dd26545e96e55b874be909");
        let million = vec![b'a'; 1_000_000];
        assert_eq!(
            hex(&sha256(&million)),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
        assert_eq!(hex(&sha384(&million)),"9d0e1809716474cb086e834e310a4a1ced149e9c00f248527972cec5704c2a5b07b8b3dc38ecc4ebae97ddd87f3d8985");
        assert_eq!(hex(&sha512(&million)),"e718483d0ce769644e2e42c7bc15b4638e1f98b13b2044285632a803afa973ebde0ff244877ea60a4cb0432ce577c31beb009c5c2c49aa2e4eadb217ad8cc09b");
    }

    #[test]
    fn independent_padding_boundary_corpus_known_answer() {
        // An independent hashlib SHA-2 oracle generated this aggregate over
        // SHA-256/384/512 digests of the specified deterministic byte strings.
        // Boundary lengths cover both padding cases and full/multiple blocks.
        let mut corpus = Vec::new();
        for len in [
            0, 1, 2, 3, 55, 56, 57, 63, 64, 65, 111, 112, 113, 127, 128, 129, 255, 256, 257, 1023, 1024, 4095,
        ] {
            let input: Vec<u8> = (0..len).map(|i| ((i * 37 + 11) % 256) as u8).collect();
            corpus.extend(sha256(&input));
            corpus.extend(sha384(&input));
            corpus.extend(sha512(&input));
        }
        assert_eq!(hex(&sha256(&corpus)), "2b9102d8351c969c8ce43e8b7b1e835973650e69ec503d091b964ff944e1e609");
    }

    #[test]
    fn randomized_binary_inputs_never_panic() {
        let mut seed = 0x3f91u64;
        for len in 0..1024 {
            let bytes: Vec<u8> = (0..len)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    seed as u8
                })
                .collect();
            let _ = (sha256(&bytes), sha384(&bytes), sha512(&bytes));
        }
    }
}
