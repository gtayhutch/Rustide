//! Fixed HPACK prefix tree. Each input bit costs one edge traversal.
use super::{Failure, INVALID, tables::WIDTHS};

const LEAF: u16 = 256;
static EDGES: [[u16; 2]; 256] = tree();

// Canonical codes in order of increasing length, then symbol. The full
// binary tree for 257 leaves has exactly 256 internal nodes.
const fn tree() -> [[u16; 2]; 256] {
    let mut edges = [[0; 2]; 256];
    let mut next = 1;
    let mut code = 0u32;
    let mut width = 1;
    while width <= 30 {
        code *= 2;
        let mut symbol = 0;
        while symbol < WIDTHS.len() {
            if WIDTHS[symbol] == width {
                let mut node = 0;
                let mut bits = width;
                while bits > 0 {
                    bits -= 1;
                    let bit = ((code >> bits) & 1) as usize;
                    if bits == 0 {
                        assert!(edges[node][bit] == 0);
                        edges[node][bit] = LEAF + symbol as u16;
                    } else {
                        if edges[node][bit] == 0 {
                            edges[node][bit] = next;
                            next += 1;
                        }
                        node = edges[node][bit] as usize;
                    }
                }
                code += 1;
            }
            symbol += 1;
        }
        width += 1;
    }
    assert!(next == LEAF && code == 1 << 30);
    edges
}

pub(super) fn decode(
    input: &[u8],
    output: &mut [u8],
    mut check: impl FnMut() -> Result<(), Failure>,
) -> Result<usize, Failure> {
    let mut node = 0;
    let mut used = 0;
    let mut trailing = 0;
    let mut ones = true;
    for chunk in input.chunks(64) {
        check()?;
        for byte in chunk {
            for shift in (0..8).rev() {
                let bit = (byte >> shift) & 1;
                trailing += 1;
                ones &= bit == 1;
                let edge = EDGES[node][bit as usize];
                if edge < LEAF {
                    node = edge as usize;
                    continue;
                }
                // The reserved EOS symbol (256) cannot appear in a string.
                let symbol = u8::try_from(edge - LEAF).map_err(|_| INVALID)?;
                *output.get_mut(used).ok_or(INVALID)? = symbol;
                used += 1;
                node = 0;
                trailing = 0;
                ones = true;
            }
        }
    }
    check()?;
    if trailing > 7 || !ones {
        return Err(INVALID);
    }
    Ok(used)
}
