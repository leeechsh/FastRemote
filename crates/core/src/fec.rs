//! Repair packets sent along with a frame on a far link, where asking for a lost one again takes a
//! whole round trip: any `e` lost fragments of a block come back from any `e` of its repair packets
//! (Reed-Solomon over GF(256) with a Cauchy matrix).
//!
//! Fragment `i` of a frame is in block `i % blocks`, repair packet `j` in block `j % blocks` (its row
//! `j / blocks`), so that packets lost one after another hit different blocks.

/// Fragments and repair packets of one block: their numbers must stay apart in GF(256).
pub const MAX_BLOCK: usize = 128;
pub const MAX_ROWS: usize = 64;

const EXP: [u8; 512] = tables().0;
const LOG: [u8; 256] = tables().1;

const fn tables() -> ([u8; 512], [u8; 256]) {
    let (mut exp, mut log) = ([0u8; 512], [0u8; 256]);
    let (mut x, mut i) = (1u16, 0);
    while i < 255 {
        exp[i] = x as u8;
        exp[i + 255] = x as u8;
        log[x as usize] = i as u8;
        x <<= 1;
        if x & 0x100 != 0 {
            x ^= 0x11D;
        }
        i += 1;
    }
    (exp, log)
}

fn mul(a: u8, b: u8) -> u8 {
    if a == 0 || b == 0 { 0 } else { EXP[LOG[a as usize] as usize + LOG[b as usize] as usize] }
}

fn inv(a: u8) -> u8 {
    EXP[255 - LOG[a as usize] as usize]
}

/// What fragment `k` of a block counts for in its repair packet `row`.
fn weight(row: usize, k: usize) -> u8 {
    inv((255 - row) as u8 ^ k as u8)
}

/// `to` += `from` * `c`.
fn add(to: &mut [u8], from: &[u8], c: u8) {
    if c == 0 {
        return;
    }
    let (mut lo, mut hi) = ([0u8; 16], [0u8; 16]);
    for i in 0..16 {
        lo[i] = mul(c, i as u8);
        hi[i] = mul(c, (i as u8) << 4);
    }
    for (t, f) in to.iter_mut().zip(from) {
        *t ^= lo[(f & 15) as usize] ^ hi[(f >> 4) as usize];
    }
}

/// How many blocks a frame of `count` fragments is cut into.
pub fn blocks(count: usize) -> usize {
    count.div_ceil(MAX_BLOCK)
}

/// The repair packets of a frame: `rows` for each block. As long as a fragment (the whole frame, if
/// that is shorter).
pub fn repair(data: &[u8], unit: usize, rows: usize) -> Vec<Vec<u8>> {
    let blocks = blocks(data.len().div_ceil(unit).max(1));
    let mut out = vec![vec![0u8; data.len().min(unit)]; blocks * rows];
    for (i, fragment) in data.chunks(unit).enumerate() {
        for row in 0..rows {
            add(&mut out[row * blocks + i % blocks], fragment, weight(row, i / blocks));
        }
    }
    out
}

/// Gets the lost fragments of block `b` back into `data` (all fragments `unit` long, what isn't
/// there 0) with `repair`: packets of that block and their rows. False: too few of them.
pub fn recover(data: &mut [u8], unit: usize, have: &[bool], blocks: usize, b: usize, repair: &[(usize, &[u8])]) -> bool {
    let lost: Vec<usize> = (b..have.len()).step_by(blocks).filter(|&i| !have[i]).collect();
    let n = lost.len();
    if n == 0 || repair.len() < n || have.len().div_ceil(blocks) > MAX_BLOCK || repair.iter().any(|(r, _)| *r >= MAX_ROWS) {
        return n == 0;
    }
    // What the lost ones add up to in each repair packet.
    let mut sums: Vec<Vec<u8>> = repair[..n]
        .iter()
        .map(|&(row, p)| {
            let mut s = vec![0u8; unit];
            s[..p.len().min(unit)].copy_from_slice(&p[..p.len().min(unit)]);
            for i in (b..have.len()).step_by(blocks).filter(|&i| have[i]) {
                add(&mut s, &data[i * unit..(i + 1) * unit], weight(row, i / blocks));
            }
            s
        })
        .collect();
    // Solved for each of them (Gauss-Jordan; every square part of a Cauchy matrix can be).
    let mut m: Vec<Vec<u8>> = repair[..n].iter().map(|&(row, _)| lost.iter().map(|&i| weight(row, i / blocks)).collect()).collect();
    for c in 0..n {
        let Some(p) = (c..n).find(|&r| m[r][c] != 0) else { return false };
        m.swap(c, p);
        sums.swap(c, p);
        let k = inv(m[c][c]);
        m[c].iter_mut().for_each(|x| *x = mul(*x, k));
        let mut scaled = vec![0u8; unit];
        add(&mut scaled, &sums[c], k);
        sums[c] = scaled;
        let (row, sum) = (m[c].clone(), sums[c].clone());
        for r in (0..n).filter(|&r| r != c) {
            let k = m[r][c];
            add(&mut m[r], &row, k);
            add(&mut sums[r], &sum, k);
        }
    }
    for (i, s) in lost.iter().zip(sums) {
        data[i * unit..(i + 1) * unit].copy_from_slice(&s);
    }
    true
}

/// The most that repairing may take: half as much as the picture, and three quarters on a link that
/// loses really many. Where that isn't enough, more of it would only leave less for the picture.
pub fn most_rows(k: usize, loss: f64) -> usize {
    let most = if loss > 0.08 { (3 * k).div_ceil(4) } else { k.div_ceil(2) };
    most.clamp(1, MAX_ROWS)
}

/// How much a round trip for a lost packet hurts, next to one of 50 ms.
pub fn trips(rtt_us: u64) -> f64 {
    (rtt_us as f64 / 50_000.0).clamp(1.0, 4.0)
}

/// Repair packets for a block of `k` fragments on a link that loses `loss` (0..1) of them, so that
/// about one frame in 100 still needs more; one in 1000 for a keyframe (`key`), and the fewer the
/// longer the round trip is that each of them takes. At least one, at most [`most_rows`].
pub fn rows_for(k: usize, loss: f64, key: bool, rtt_us: u64) -> usize {
    // Losses come in bunches, and the measure lags behind.
    let p = (loss * 1.5).clamp(0.005, 0.25);
    let enough = 1.0 - (0.01 / trips(rtt_us).powi(2)).min(if key { 0.001 } else { 0.01 });
    let most = most_rows(k, loss);
    (1..most).find(|&rows| {
        let n = (k + rows) as f64;
        // P(at most `rows` of n lost)
        let mut term = (1.0 - p).powf(n);
        let mut sum = term;
        for i in 0..rows {
            term *= (n - i as f64) / (i as f64 + 1.0) * p / (1.0 - p);
            sum += term;
        }
        sum >= enough
    })
    .unwrap_or(most)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn any_loss_up_to_the_repair_packets_comes_back() {
        let mut rng = 0x1234_5678_9ABC_DEFFu64;
        let mut next = |n: usize| {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            (rng >> 8) as usize % n
        };
        for (len, unit, rows) in [(1usize, 1176usize, 1usize), (900, 1376, 1), (1376, 1376, 1), (20_000, 1376, 3), (176_128, 1376, 9), (400_001, 1176, 20)] {
            let data: Vec<u8> = (0..len).map(|_| next(256) as u8).collect();
            let count = len.div_ceil(unit);
            let blocks = blocks(count);
            let packets = repair(&data, unit, rows);
            assert_eq!(packets.len(), blocks * rows);
            for _ in 0..20 {
                let mut have = vec![true; count];
                let mut got = data.clone();
                got.resize(count * unit, 0);
                let mut kept: Vec<usize> = (0..packets.len()).collect();
                // As many lost as can be, fragments and repair packets.
                for b in 0..blocks {
                    let members: Vec<usize> = (b..count).step_by(blocks).collect();
                    let mut gone = 0;
                    while gone < rows {
                        if next(3) == 0 {
                            let j = next(rows) * blocks + b;
                            if kept.contains(&j) {
                                kept.retain(|x| *x != j);
                                gone += 1;
                            }
                        } else if members.iter().any(|&i| have[i]) {
                            let i = members[next(members.len())];
                            if std::mem::take(&mut have[i]) {
                                got[i * unit..(i + 1) * unit].fill(0);
                                gone += 1;
                            }
                        } else {
                            break;
                        }
                    }
                }
                for b in 0..blocks {
                    let of_block: Vec<(usize, &[u8])> =
                        kept.iter().filter(|j| **j % blocks == b).map(|&j| (j / blocks, &packets[j][..])).collect();
                    assert!(recover(&mut got, unit, &have, blocks, b, &of_block));
                }
                assert!(got[..len] == data[..], "{len} bytes");
            }
        }
        // One more than that: not made up.
        let packets = repair(&[7; 3000], 1000, 1);
        assert!(!recover(&mut [0; 3000], 1000, &[false, false, true], 1, 0, &[(0, &packets[0])]));
    }

    #[test]
    fn more_loss_more_repair_packets() {
        assert_eq!([1, 2, 14, 60].map(|k| rows_for(k, 0.0, false, 50_000)), [1, 1, 1, 2]);
        let at = |loss| rows_for(14, loss, false, 50_000);
        assert!(at(0.01) == 2 && (2..=3).contains(&at(0.03)) && at(0.05) > at(0.02) && at(0.08) <= 7 && at(0.3) == 11, "{:?}", [0.01, 0.02, 0.03, 0.05].map(at));
        assert!(rows_for(100, 0.02, true, 0) > rows_for(100, 0.02, false, 0));
        assert!(rows_for(20, 0.02, false, 200_000) > rows_for(20, 0.02, false, 60_000));
    }

    /// What it costs, `cargo test --release -p uulan-core fec_speed -- --ignored --nocapture`.
    #[test]
    #[ignore = "a measurement"]
    fn fec_speed() {
        let data = vec![7u8; 40_000];
        let t = std::time::Instant::now();
        for _ in 0..1000 {
            std::hint::black_box(repair(&data, 1376, 3));
        }
        println!("a frame of 40 KB with 3 repair packets: {:.0} us", t.elapsed().as_micros() as f64 / 1000.0);
    }
}
