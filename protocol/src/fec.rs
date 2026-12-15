//! Reed–Solomon forward error correction (GF(2^8), via `reed-solomon-erasure`, MIT).
//!
//! A frame of `k` data shards and `m` parity shards is split round-robin into
//! `n = ceil((k + m) / 253)` independent RS blocks, so every block stays ≤ 255 shards and
//! keyframes of any size are protected. Both sides derive the layout from `(k, m)` alone.
//!
//! In FEC mode the data stream is `u32 BE frame_len ‖ frame`, so a reconstructed (zero-padded)
//! last shard can be trimmed exactly. All shards are logically `shard_size` long; only the
//! last data shard may be shorter on the wire and is zero-padded for the math.

use reed_solomon_erasure::galois_8::ReedSolomon;
use std::collections::HashMap;

const MAX_BLOCK: usize = 253;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    pub data: usize,
    pub parity: usize,
    pub blocks: usize,
}

impl Layout {
    pub fn new(data: usize, parity: usize) -> Self {
        let blocks = if parity == 0 { 1 } else { (data + parity).div_ceil(MAX_BLOCK).max(1) };
        Layout { data, parity, blocks }
    }

    /// Block a shard belongs to (index over the frame's data-then-parity order).
    #[inline]
    pub fn block_of(&self, shard: usize) -> usize {
        if shard < self.data { shard % self.blocks } else { (shard - self.data) % self.blocks }
    }

    /// (data, parity) shard counts in block `b`.
    pub fn block_shape(&self, b: usize) -> (usize, usize) {
        let count = |n: usize| n / self.blocks + usize::from(b < n % self.blocks);
        (count(self.data), count(self.parity))
    }

    /// Frame-level shard indices of block `b`: data first, then parity.
    pub fn block_members(&self, b: usize) -> impl Iterator<Item = usize> + '_ {
        let d = (b..self.data).step_by(self.blocks);
        let p = (b..self.parity).step_by(self.blocks).map(move |j| self.data + j);
        d.chain(p)
    }
}

/// Parity shard count for `data` shards at `percent` overhead (0 → no FEC), never fewer than
/// `min_parity`. The floor matters for bursty (Wi-Fi) loss: a small P-frame of 3 shards at 20%
/// would get 1 parity shard and die to any 2-packet burst; a floor sized to the burst length
/// protects it for a few KB.
pub fn parity_for(data: usize, percent: u8, min_parity: usize) -> usize {
    if percent == 0 { 0 } else { (data * percent as usize).div_ceil(100).max(min_parity).max(1) }
}

#[derive(Default)]
pub struct Codec {
    cache: HashMap<(usize, usize), ReedSolomon>,
}

impl Codec {
    fn rs(&mut self, k: usize, m: usize) -> &ReedSolomon {
        self.cache.entry((k, m)).or_insert_with(|| ReedSolomon::new(k, m).expect("valid RS shape"))
    }

    /// Fill parity shards. `shards` = all frame shards (data then parity), each `shard_size` long.
    pub fn encode(&mut self, layout: Layout, shards: &mut [Vec<u8>]) {
        if layout.parity == 0 {
            return;
        }
        for b in 0..layout.blocks {
            let (k, m) = layout.block_shape(b);
            if m == 0 {
                continue;
            }
            let members: Vec<usize> = layout.block_members(b).collect();
            let mut block: Vec<Vec<u8>> = members.iter().map(|&i| std::mem::take(&mut shards[i])).collect();
            self.rs(k, m).encode(&mut block).expect("equal shard sizes");
            for (i, s) in members.into_iter().zip(block) {
                shards[i] = s;
            }
        }
    }

    /// Reconstruct missing data shards in place. Present shards must already be padded to
    /// `shard_size`. Returns false if some block has too few shards.
    pub fn reconstruct(&mut self, layout: Layout, shards: &mut [Option<Vec<u8>>]) -> bool {
        for b in 0..layout.blocks {
            let members: Vec<usize> = layout.block_members(b).collect();
            let (k, m) = layout.block_shape(b);
            if members[..k].iter().all(|&i| shards[i].is_some()) {
                continue;
            }
            if m == 0 {
                return false;
            }
            let mut block: Vec<Option<Vec<u8>>> = members.iter().map(|&i| shards[i].take()).collect();
            let ok = self.rs(k, m).reconstruct_data(&mut block).is_ok();
            for (i, s) in members.into_iter().zip(block) {
                shards[i] = s;
            }
            if !ok {
                return false;
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_blocks_fit_gf8() {
        for (k, m) in [(1, 1), (10, 2), (253, 0), (300, 30), (1000, 200), (5000, 500)] {
            let l = Layout::new(k, m);
            let (mut dk, mut dm) = (0, 0);
            for b in 0..l.blocks {
                let (bk, bm) = l.block_shape(b);
                assert!(bk + bm <= 255, "block too big for {k},{m}");
                assert_eq!(l.block_members(b).count(), bk + bm);
                for i in l.block_members(b) {
                    assert_eq!(l.block_of(i), b);
                }
                dk += bk;
                dm += bm;
            }
            assert_eq!((dk, dm), (k, m));
        }
    }

    #[test]
    fn recovers_lost_data() {
        let l = Layout::new(300, 30);
        let mut c = Codec::default();
        let mut shards: Vec<Vec<u8>> = (0..330).map(|i| if i < 300 { vec![i as u8; 64] } else { vec![0; 64] }).collect();
        c.encode(l, &mut shards);
        let mut rx: Vec<Option<Vec<u8>>> = shards.iter().cloned().map(Some).collect();
        // lose one data shard in each of the two blocks
        rx[0] = None;
        rx[1] = None;
        assert!(c.reconstruct(l, &mut rx));
        assert_eq!(rx[0].as_deref(), Some(&shards[0][..]));
        assert_eq!(rx[1].as_deref(), Some(&shards[1][..]));
    }
}
