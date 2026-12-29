//! Pure-Rust ISO 18004 QR Code encoder (Byte mode, Versions 1–6, Error Correction Level M).
//!
//! Zero external crate dependencies; supports up to 106 UTF-8 bytes (more than enough for
//! local Phone Link URLs such as `https://192.168.100.250:8765` or `http://127.0.0.1:8765`).

use anyhow::{Result, bail};

/// Square boolean matrix representing a QR code (without quiet zone; callers add a 4-module
/// light border around the matrix when rendering).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QrMatrix {
    pub size: usize,
    pub modules: Vec<bool>,
}

impl QrMatrix {
    pub fn get(&self, x: usize, y: usize) -> bool {
        self.modules[y * self.size + x]
    }

    pub fn encode(text: &str) -> Result<Self> {
        encode_bytes(text.as_bytes())
    }
}

#[derive(Clone, Copy)]
struct VersionSpec {
    version: usize,
    size: usize,
    data_codewords: usize,
    ecc_per_block: usize,
    num_blocks: usize,
    alignment: &'static [usize],
}

// ISO 18004 Table 9 — Error Correction Level M, Versions 1–6
const SPECS_M: &[VersionSpec] = &[
    VersionSpec {
        version: 1,
        size: 21,
        data_codewords: 16,
        ecc_per_block: 10,
        num_blocks: 1,
        alignment: &[],
    },
    VersionSpec {
        version: 2,
        size: 25,
        data_codewords: 28,
        ecc_per_block: 16,
        num_blocks: 1,
        alignment: &[6, 18],
    },
    VersionSpec {
        version: 3,
        size: 29,
        data_codewords: 44,
        ecc_per_block: 26,
        num_blocks: 1,
        alignment: &[6, 22],
    },
    VersionSpec {
        version: 4,
        size: 33,
        data_codewords: 64,
        ecc_per_block: 18,
        num_blocks: 2,
        alignment: &[6, 26],
    },
    VersionSpec {
        version: 5,
        size: 37,
        data_codewords: 86,
        ecc_per_block: 24,
        num_blocks: 2,
        alignment: &[6, 30],
    },
    VersionSpec {
        version: 6,
        size: 41,
        data_codewords: 108,
        ecc_per_block: 16,
        num_blocks: 4,
        alignment: &[6, 34],
    },
];

pub fn encode_bytes(input: &[u8]) -> Result<QrMatrix> {
    // Byte mode header: 4-bit mode (0100) + 8-bit length (versions 1..=9) = 12 bits = 1.5 bytes
    let needed_bits = 4 + 8 + input.len() * 8;
    let Some(spec) = SPECS_M
        .iter()
        .copied()
        .find(|s| needed_bits <= s.data_codewords * 8)
    else {
        bail!("QR payload too long ({} bytes, max 106 bytes)", input.len());
    };

    // 1. Build bit stream
    let mut bits: Vec<bool> = Vec::with_capacity(spec.data_codewords * 8);
    push_bits(&mut bits, 0b0100, 4); // Byte mode
    push_bits(&mut bits, input.len() as u32, 8);
    for &b in input {
        push_bits(&mut bits, b as u32, 8);
    }
    // Terminator (up to 4 zero bits)
    let cap_bits = spec.data_codewords * 8;
    bits.extend(std::iter::repeat_n(false, 4.min(cap_bits - bits.len())));
    // Align to byte boundary
    while !bits.len().is_multiple_of(8) {
        bits.push(false);
    }

    let mut data_cw: Vec<u8> = bits
        .as_chunks::<8>()
        .0
        .iter()
        .map(|chunk| {
            chunk
                .iter()
                .fold(0u8, |acc, &bit| (acc << 1) | u8::from(bit))
        })
        .collect();

    // Pad alternating 0xEC, 0x11
    let mut pad_toggle = false;
    while data_cw.len() < spec.data_codewords {
        data_cw.push(if pad_toggle { 0x11 } else { 0xEC });
        pad_toggle = !pad_toggle;
    }

    // 2. Split into blocks, compute Reed-Solomon ECC, and interleave
    let block_data_len = spec.data_codewords / spec.num_blocks;
    debug_assert_eq!(block_data_len * spec.num_blocks, spec.data_codewords);

    let mut data_blocks: Vec<&[u8]> = Vec::with_capacity(spec.num_blocks);
    let mut ecc_blocks: Vec<Vec<u8>> = Vec::with_capacity(spec.num_blocks);
    let rs_gen = rs_generator_poly(spec.ecc_per_block);

    for b in 0..spec.num_blocks {
        let slice = &data_cw[b * block_data_len..(b + 1) * block_data_len];
        data_blocks.push(slice);
        ecc_blocks.push(rs_remainder(slice, &rs_gen));
    }

    let mut final_cw =
        Vec::with_capacity(spec.data_codewords + spec.num_blocks * spec.ecc_per_block);
    for i in 0..block_data_len {
        for blk in &data_blocks {
            final_cw.push(blk[i]);
        }
    }
    for i in 0..spec.ecc_per_block {
        for ecc in &ecc_blocks {
            final_cw.push(ecc[i]);
        }
    }

    // 3. Draw function patterns onto base grid
    let size = spec.size;
    let mut base = vec![false; size * size];
    let mut is_func = vec![false; size * size];

    draw_function_patterns(&spec, &mut base, &mut is_func);
    place_codewords(size, &final_cw, &mut base, &is_func);

    // 4. Evaluate all 8 masks and pick the lowest-penalty mask
    let mut best_mask = 0u8;
    let mut best_score = u32::MAX;
    let mut best_modules = Vec::new();

    for mask in 0..8u8 {
        let mut candidate = base.clone();
        apply_mask(size, mask, &mut candidate, &is_func);
        draw_format_bits(size, mask, &mut candidate);
        let score = penalty_score(size, &candidate);
        if score < best_score {
            best_score = score;
            best_mask = mask;
            best_modules = candidate;
        }
    }
    let _ = best_mask;

    Ok(QrMatrix {
        size,
        modules: best_modules,
    })
}

fn push_bits(out: &mut Vec<bool>, val: u32, len: u32) {
    for i in (0..len).rev() {
        out.push(((val >> i) & 1) != 0);
    }
}

fn gf_mul(mut x: u8, mut y: u8) -> u8 {
    let mut z = 0u8;
    for _ in 0..8 {
        if (y & 1) != 0 {
            z ^= x;
        }
        let carry = (x & 0x80) != 0;
        x <<= 1;
        if carry {
            x ^= 0x1D; // 0x11D mod 256
        }
        y >>= 1;
    }
    z
}

fn rs_generator_poly(degree: usize) -> Vec<u8> {
    let mut poly = vec![0u8; degree];
    poly[degree - 1] = 1;
    let mut root = 1u8;
    for _ in 0..degree {
        for j in 0..degree {
            poly[j] = gf_mul(poly[j], root);
            if j + 1 < degree {
                poly[j] ^= poly[j + 1];
            }
        }
        root = gf_mul(root, 0x02);
    }
    poly
}

fn rs_remainder(data: &[u8], divisor: &[u8]) -> Vec<u8> {
    let mut rem = vec![0u8; divisor.len()];
    for &b in data {
        let factor = b ^ rem[0];
        rem.rotate_left(1);
        *rem.last_mut().unwrap() = 0;
        for (r, &g) in rem.iter_mut().zip(divisor.iter()) {
            *r ^= gf_mul(g, factor);
        }
    }
    rem
}

fn set_func(size: usize, x: usize, y: usize, dark: bool, grid: &mut [bool], is_func: &mut [bool]) {
    let idx = y * size + x;
    grid[idx] = dark;
    is_func[idx] = true;
}

fn draw_finder(size: usize, cx: isize, cy: isize, grid: &mut [bool], is_func: &mut [bool]) {
    for dy in -4..=4 {
        for dx in -4..=4 {
            let x = cx + dx;
            let y = cy + dy;
            if x < 0 || y < 0 || x >= size as isize || y >= size as isize {
                continue;
            }
            let dist = dx.abs().max(dy.abs());
            let dark = dist != 2 && dist != 4;
            set_func(size, x as usize, y as usize, dark, grid, is_func);
        }
    }
}

fn draw_alignment(size: usize, cx: usize, cy: usize, grid: &mut [bool], is_func: &mut [bool]) {
    for dy in -2isize..=2 {
        for dx in -2isize..=2 {
            let x = (cx as isize + dx) as usize;
            let y = (cy as isize + dy) as usize;
            let dist = dx.abs().max(dy.abs());
            let dark = dist != 1;
            set_func(size, x, y, dark, grid, is_func);
        }
    }
}

fn draw_function_patterns(spec: &VersionSpec, grid: &mut [bool], is_func: &mut [bool]) {
    let size = spec.size;

    // Timing patterns
    for i in 0..size {
        let dark = i % 2 == 0;
        set_func(size, 6, i, dark, grid, is_func);
        set_func(size, i, 6, dark, grid, is_func);
    }

    // 3 Finder patterns + separators
    draw_finder(size, 3, 3, grid, is_func);
    draw_finder(size, (size - 4) as isize, 3, grid, is_func);
    draw_finder(size, 3, (size - 4) as isize, grid, is_func);

    // Alignment patterns
    let coords = spec.alignment;
    for (i, &cy) in coords.iter().enumerate() {
        for (j, &cx) in coords.iter().enumerate() {
            let on_finder = (i == 0 && j == 0)
                || (i == 0 && j == coords.len() - 1)
                || (i == coords.len() - 1 && j == 0);
            if !on_finder {
                draw_alignment(size, cx, cy, grid, is_func);
            }
        }
    }

    // Reserve format information strips + dark module
    for i in 0..=8 {
        if i != 6 {
            set_func(size, 8, i, false, grid, is_func);
            set_func(size, i, 8, false, grid, is_func);
        }
    }
    for i in 0..8 {
        set_func(size, size - 1 - i, 8, false, grid, is_func);
        set_func(size, 8, size - 1 - i, false, grid, is_func);
    }
    // Always-dark module at (8, 4 * version + 9)
    set_func(size, 8, 4 * spec.version + 9, true, grid, is_func);
}

fn place_codewords(size: usize, codewords: &[u8], grid: &mut [bool], is_func: &[bool]) {
    let mut bit_idx = 0usize;
    let total_bits = codewords.len() * 8;
    let mut right = (size as isize) - 1;
    let mut upward = true;

    while right >= 1 {
        if right == 6 {
            right -= 1;
        }
        for step in 0..size {
            let y = if upward { size - 1 - step } else { step };
            for dx in 0..2 {
                let x = (right - dx) as usize;
                let idx = y * size + x;
                if !is_func[idx] {
                    let dark = if bit_idx < total_bits {
                        let byte = codewords[bit_idx / 8];
                        ((byte >> (7 - (bit_idx % 8))) & 1) != 0
                    } else {
                        false
                    };
                    grid[idx] = dark;
                    bit_idx += 1;
                }
            }
        }
        right -= 2;
        upward = !upward;
    }
}

fn apply_mask(size: usize, mask: u8, grid: &mut [bool], is_func: &[bool]) {
    for y in 0..size {
        for x in 0..size {
            let idx = y * size + x;
            if is_func[idx] {
                continue;
            }
            let invert = match mask {
                0 => (x + y).is_multiple_of(2),
                1 => y.is_multiple_of(2),
                2 => x.is_multiple_of(3),
                3 => (x + y).is_multiple_of(3),
                4 => ((y / 2) + (x / 3)).is_multiple_of(2),
                5 => ((x * y) % 2) + ((x * y) % 3) == 0,
                6 => (((x * y) % 2) + ((x * y) % 3)).is_multiple_of(2),
                7 => (((x + y) % 2) + ((x * y) % 3)).is_multiple_of(2),
                _ => false,
            };
            if invert {
                grid[idx] = !grid[idx];
            }
        }
    }
}

/// Computes the 15-bit ISO 18004 format information word for EC Level M (`00`) and `mask` (`0..8`).
fn format_bits_level_m(mask: u8) -> u16 {
    let data = u16::from(mask & 0x07); // EC Level M format indicator bits = 00
    let mut rem = data << 10;
    for i in (0..5).rev() {
        if (rem & (1 << (i + 10))) != 0 {
            rem ^= 0x537 << i;
        }
    }
    ((data << 10) | rem) ^ 0x5412
}

fn draw_format_bits(size: usize, mask: u8, grid: &mut [bool]) {
    let bits = format_bits_level_m(mask);
    let bit = |i: usize| ((bits >> i) & 1) != 0;

    // Top-left copy (LSB at (8, 0) .. MSB at (0, 8))
    for i in 0..6 {
        grid[i * size + 8] = bit(i);
    }
    grid[7 * size + 8] = bit(6);
    grid[8 * size + 8] = bit(7);
    grid[8 * size + 7] = bit(8);
    for i in 9..15 {
        grid[8 * size + (14 - i)] = bit(i);
    }

    // Bottom-left + top-right copy
    for i in 0..8 {
        grid[8 * size + (size - 1 - i)] = bit(i);
    }
    for i in 8..15 {
        grid[(size - 15 + i) * size + 8] = bit(i);
    }
}

fn penalty_score(size: usize, grid: &[bool]) -> u32 {
    let mut score = 0u32;

    // Rule 1: Adjacent runs of 5+ same-color modules in rows and columns
    for y in 0..size {
        let mut run_color = grid[y * size];
        let mut run_len = 1u32;
        for x in 1..size {
            let c = grid[y * size + x];
            if c == run_color {
                run_len += 1;
                if run_len == 5 {
                    score += 3;
                } else if run_len > 5 {
                    score += 1;
                }
            } else {
                run_color = c;
                run_len = 1;
            }
        }
    }
    for x in 0..size {
        let mut run_color = grid[x];
        let mut run_len = 1u32;
        for y in 1..size {
            let c = grid[y * size + x];
            if c == run_color {
                run_len += 1;
                if run_len == 5 {
                    score += 3;
                } else if run_len > 5 {
                    score += 1;
                }
            } else {
                run_color = c;
                run_len = 1;
            }
        }
    }

    // Rule 2: 2x2 same-color blocks
    for y in 0..size - 1 {
        for x in 0..size - 1 {
            let c = grid[y * size + x];
            if c == grid[y * size + x + 1]
                && c == grid[(y + 1) * size + x]
                && c == grid[(y + 1) * size + x + 1]
            {
                score += 3;
            }
        }
    }

    // Rule 4: Dark/light balance deviation from 50%
    let dark = grid.iter().filter(|&&b| b).count() as i32;
    let total = (size * size) as i32;
    let k = ((dark * 20 - total * 10).abs() + total - 1) / total - 1;
    score += (k.max(0) as u32) * 10;

    score
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_bits_match_iso_18004_level_m() {
        // EC Level M (00), Mask 0 -> 00000_0000000000 XOR 101010000010010 = 0x5412
        assert_eq!(format_bits_level_m(0), 0x5412);
        // EC Level M (00), Mask 1 -> 0x5125
        assert_eq!(format_bits_level_m(1), 0x5125);
    }

    #[test]
    fn encodes_phone_link_urls_with_valid_finders_and_dimensions() {
        let qr_usb = QrMatrix::encode("http://127.0.0.1:8765").expect("encode usb url");
        assert_eq!(qr_usb.size, 25); // Version 2-M (21 bytes -> fits 26 max)
        assert_eq!(qr_usb.modules.len(), 25 * 25);

        let qr_lan = QrMatrix::encode("https://192.168.100.250:8765").expect("encode lan url");
        assert_eq!(qr_lan.size, 29); // Version 3-M (28 bytes -> fits 42 max)

        // Verify top-left, top-right, bottom-left 7x7 finder corners & center
        for qr in [&qr_usb, &qr_lan] {
            let s = qr.size;
            assert!(qr.get(0, 0) && qr.get(3, 3) && !qr.get(1, 1));
            assert!(qr.get(s - 1, 0) && qr.get(s - 4, 3) && !qr.get(s - 2, 1));
            assert!(qr.get(0, s - 1) && qr.get(3, s - 4) && !qr.get(1, s - 2));
        }
    }
}
