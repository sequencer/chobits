//! Self-contained, 100% safe pure-Rust LZ4 block codec (`CBLZ` framing:
//! `b"CBLZ"` + `u32` little-endian uncompressed size + standard LZ4 block).
//!
//! Used to embed `web-prior.bin.lz4` and encode/decode N-gram snapshots without
//! adding C library dependencies or modifying `Cargo.lock`.

use anyhow::{ bail, ensure };

const MAGIC: &[u8; 4] = b"CBLZ";
const MIN_MATCH: usize = 4;
const LAST_LITERALS: usize = 5;
const MFLIMIT: usize = 12;
const HASH_LOG: usize = 16;
const HASH_SIZE: usize = 1 << HASH_LOG;
/// Safety cap on decompressed size (64 MiB) to reject malformed headers.
const MAX_DECOMPRESSED_BYTES: usize = 64 * 1024 * 1024;

#[inline]
fn hash4(seq: u32) -> usize {
    ((seq.wrapping_mul(2_654_435_761)) >> (32 - HASH_LOG)) as usize
}

#[inline]
fn read_u32_le(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]])
}

fn emit_length(out: &mut Vec<u8>, mut rem: usize) {
    while rem >= 255 {
        out.push(255);
        rem -= 255;
    }
    out.push(rem as u8);
}

/// Compress `input` into a `CBLZ`-framed LZ4 block.
pub fn compress(input: &[u8]) -> anyhow::Result<Vec<u8>> {
    ensure!(
        u32::try_from(input.len()).is_ok() && input.len() <= MAX_DECOMPRESSED_BYTES,
        "lz4: input size {} out of range",
        input.len()
    );
    let mut out = Vec::with_capacity(8 + input.len() / 2 + 16);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&(input.len() as u32).to_le_bytes());

    if input.is_empty() {
        return Ok(out);
    }

    if input.len() < MFLIMIT {
        let lit_len = input.len();
        let token = (lit_len.min(15) as u8) << 4;
        out.push(token);
        if lit_len >= 15 {
            emit_length(&mut out, lit_len - 15);
        }
        out.extend_from_slice(input);
        return Ok(out);
    }

    let mut table = vec![0u32; HASH_SIZE];
    let mut anchor = 0usize;
    let mut ip = 1usize;
    let match_limit = input.len() - LAST_LITERALS;
    let mf_limit = input.len() - MFLIMIT;
    table[hash4(read_u32_le(input, 0))] = 0;

    while ip <= mf_limit {
        let h = hash4(read_u32_le(input, ip));
        let ref_pos = table[h] as usize;
        table[h] = ip as u32;

        let offset = ip - ref_pos;
        if offset == 0 || offset > u16::MAX as usize || read_u32_le(input, ref_pos) != read_u32_le(input, ip) {
            ip += 1 + ((ip - anchor) >> 6);
            continue;
        }

        // Extend backward if possible.
        let mut match_ip = ip;
        let mut match_ref = ref_pos;
        while match_ip > anchor && match_ref > 0 && input[match_ip - 1] == input[match_ref - 1] {
            match_ip -= 1;
            match_ref -= 1;
        }

        // Extend forward up to `match_limit`.
        let mut match_len = MIN_MATCH;
        while match_ip + match_len < match_limit
            && input[match_ref + match_len] == input[match_ip + match_len]
        {
            match_len += 1;
        }

        let lit_len = match_ip - anchor;
        let ml_code = match_len - MIN_MATCH;
        let token = ((lit_len.min(15) as u8) << 4) | (ml_code.min(15) as u8);
        out.push(token);
        if lit_len >= 15 {
            emit_length(&mut out, lit_len - 15);
        }
        out.extend_from_slice(&input[anchor..match_ip]);
        out.extend_from_slice(&(offset as u16).to_le_bytes());
        if ml_code >= 15 {
            emit_length(&mut out, ml_code - 15);
        }

        ip = match_ip + match_len;
        anchor = ip;
        if ip <= mf_limit {
            table[hash4(read_u32_le(input, ip - 2))] = (ip - 2) as u32;
        }
    }

    // Emit trailing literals.
    let lit_len = input.len() - anchor;
    let token = (lit_len.min(15) as u8) << 4;
    out.push(token);
    if lit_len >= 15 {
        emit_length(&mut out, lit_len - 15);
    }
    out.extend_from_slice(&input[anchor..]);
    Ok(out)
}

/// Decompress a `CBLZ`-framed LZ4 block.
pub fn decompress(src: &[u8]) -> anyhow::Result<Vec<u8>> {
    ensure!(src.len() >= 8 && &src[..4] == MAGIC, "lz4: bad magic");
    let expected_len = read_u32_le(src, 4) as usize;
    ensure!(
        expected_len <= MAX_DECOMPRESSED_BYTES,
        "lz4: uncompressed size {} exceeds cap",
        expected_len
    );
    let block = &src[8..];
    if expected_len == 0 {
        ensure!(block.is_empty(), "lz4: trailing bytes on empty frame");
        return Ok(Vec::new());
    }

    let mut out = Vec::with_capacity(expected_len);
    let mut at = 0usize;

    while at < block.len() {
        let token = block[at];
        at += 1;

        let mut lit_len = (token >> 4) as usize;
        if lit_len == 15 {
            loop {
                let Some(&b) = block.get(at) else {
                    bail!("lz4: truncated literal length");
                };
                at += 1;
                lit_len = lit_len
                    .checked_add(b as usize)
                    .ok_or_else(|| anyhow::anyhow!("lz4: literal length overflow"))?;
                if b != 255 {
                    break;
                }
            }
        }

        let lit_end = at
            .checked_add(lit_len)
            .filter(|&e| e <= block.len())
            .ok_or_else(|| anyhow::anyhow!("lz4: truncated literals"))?;
        ensure!(
            out.len() + lit_len <= expected_len,
            "lz4: output overflow on literals"
        );
        out.extend_from_slice(&block[at..lit_end]);
        at = lit_end;

        if at == block.len() {
            break;
        }

        let Some(off_bytes) = block.get(at..at + 2) else {
            bail!("lz4: truncated match offset");
        };
        let offset = u16::from_le_bytes([off_bytes[0], off_bytes[1]]) as usize;
        at += 2;
        ensure!(offset > 0 && offset <= out.len(), "lz4: invalid match offset");

        let mut match_len = ((token & 0x0f) as usize) + MIN_MATCH;
        if (token & 0x0f) == 15 {
            loop {
                let Some(&b) = block.get(at) else {
                    bail!("lz4: truncated match length");
                };
                at += 1;
                match_len = match_len
                    .checked_add(b as usize)
                    .ok_or_else(|| anyhow::anyhow!("lz4: match length overflow"))?;
                if b != 255 {
                    break;
                }
            }
        }

        ensure!(
            out.len() + match_len <= expected_len,
            "lz4: output overflow on match"
        );
        let match_start = out.len() - offset;
        if offset >= match_len {
            out.extend_from_within(match_start..match_start + match_len);
        } else {
            for i in 0..match_len {
                let b = out[match_start + i];
                out.push(b);
            }
        }
    }

    ensure!(
        out.len() == expected_len,
        "lz4: length mismatch (got {}, expected {})",
        out.len(),
        expected_len
    );
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_empty_short_repetitive_and_random_inputs() {
        for sample in [
            b"".as_slice(),
            b"short".as_slice(),
            b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".as_slice(),
            b"can you refactor the parser module and check the parser tests please?".repeat(64).as_slice(),
        ] {
            let compressed = compress(sample).unwrap();
            let restored = decompress(&compressed).unwrap();
            assert_eq!(restored, sample);
        }
    }
}
