// PROTOTYPE: two-pass inactivation solve that emits a gather-form symbol schedule.
//
// The constraint matrix (RFC 6330, section 5.3.3.4.2) is never modified. The solve is split into
//  1) ordering:  peeling with inactivation over an immutable CSR/CSC copy of the binary rows
//  2) forward:   y[j] = D[row_j] + sum(y[k]) for earlier pivots k in row_j   (L y = D)
//  3) dense:     the u inactivated symbols are solved from the rows that were not chosen as
//                pivots, plus the HDPC rows (only if the binary rows alone are rank deficient)
//  4) backward:  C[col_j] = D[row_j] + sum of all other intermediate symbols in row_j
//
// Every symbol is produced by one "gather" (dest = XOR of sources) from read-only inputs and
// previously finished symbols. HDPC rows are applied in the factored form MT * GAMMA given in
// section 5.3.3.3, as suggested by the last paragraph of section 5.4.2.2.

#[cfg(feature = "std")]
use std::{cmp::Reverse, collections::BinaryHeap, vec::Vec};

#[cfg(not(feature = "std"))]
use alloc::{collections::BinaryHeap, vec::Vec};
#[cfg(not(feature = "std"))]
use core::cmp::Reverse;

use crate::base::intermediate_tuple;
use crate::constraint_matrix::enc_indices;
use crate::graph::ConnectedComponentGraph;
use crate::octet::Octet;
use crate::octets::{add_assign, fused_addassign_mul_scalar, mulassign_scalar};
use crate::rng::rand;
use crate::systematic_constants::{
    calculate_p1, extended_source_block_symbols, num_hdpc_symbols, num_intermediate_symbols,
    num_ldpc_symbols, num_lt_symbols, num_pi_symbols, systematic_index,
};
#[cfg(feature = "serde_support")]
use serde::{Deserialize, Serialize};

pub const NONE: u32 = u32::MAX;
const INACTIVE: u32 = 1 << 31;

// dest += scalar * src
#[inline]
fn fma(dest: &mut [u8], src: &[u8], scalar: u8) {
    if scalar == 1 {
        add_assign(dest, src);
    } else {
        fused_addassign_mul_scalar(dest, src, &Octet::new(scalar));
    }
}

// Compressed sparse rows of a binary matrix
struct Csr {
    start: Vec<u32>,
    index: Vec<u32>,
}

impl Csr {
    fn rows(&self) -> usize {
        self.start.len() - 1
    }

    #[inline(always)]
    fn row(&self, i: usize) -> &[u32] {
        &self.index[self.start[i] as usize..self.start[i + 1] as usize]
    }

    fn transpose(&self, width: usize) -> Csr {
        let mut start = vec![0u32; width + 1];
        for &j in self.index.iter() {
            start[j as usize + 1] += 1;
        }
        for j in 0..width {
            start[j + 1] += start[j];
        }
        let mut next = start.clone();
        let mut index = vec![0u32; self.index.len()];
        for i in 0..self.rows() {
            for &j in self.row(i) {
                index[next[j as usize] as usize] = i as u32;
                next[j as usize] += 1;
            }
        }
        Csr { start, index }
    }
}

// The binary rows of the constraint matrix: S LDPC rows followed by one row per encoding symbol
#[allow(non_snake_case)]
fn binary_rows(source_symbols: u32, isis: &[u32]) -> Csr {
    let S = num_ldpc_symbols(source_symbols) as usize;
    let W = num_lt_symbols(source_symbols) as usize;
    let P = num_pi_symbols(source_symbols) as usize;
    let B = W - S;

    let mut ldpc: Vec<Vec<u32>> = vec![Vec::new(); S];
    for i in 0..B {
        let a = 1 + i / S;
        let b0 = i % S;
        let b1 = (b0 + a) % S;
        let b2 = (b1 + a) % S;
        debug_assert!(b0 != b1 && b1 != b2 && b0 != b2);
        ldpc[b0].push(i as u32);
        ldpc[b1].push(i as u32);
        ldpc[b2].push(i as u32);
    }
    for (i, row) in ldpc.iter_mut().enumerate() {
        row.push((B + i) as u32);
        row.push((W + i % P) as u32);
        row.push((W + (i + 1) % P) as u32);
    }

    let mut start = Vec::with_capacity(S + isis.len() + 1);
    let mut index = Vec::with_capacity(3 * B + 3 * S + 8 * isis.len());
    start.push(0);
    for row in ldpc.iter() {
        index.extend_from_slice(row);
        start.push(index.len() as u32);
    }

    let lt_symbols = W as u32;
    let pi_symbols = P as u32;
    let sys_index = systematic_index(source_symbols);
    let p1 = calculate_p1(source_symbols);
    for &isi in isis {
        let tuple = intermediate_tuple(isi, lt_symbols, sys_index, p1);
        enc_indices(tuple, lt_symbols, pi_symbols, p1, |j| index.push(j as u32));
        start.push(index.len() as u32);
    }

    Csr { start, index }
}

struct Ordering {
    // (row, column) of each pivot, in elimination order
    pivots: Vec<(u32, u32)>,
    // Per column: pivot index, or INACTIVE | index into `inactive`
    col_state: Vec<u32>,
    // Per row: pivot index, or NONE
    row_pivot: Vec<u32>,
    // Columns that are solved by the dense system
    inactive: Vec<u32>,
}

// First phase of section 5.4.2.2, but only the choices are made: no row is modified, because
// eliminating a pivot never creates a new nonzero in V.
fn order(rows: &Csr, cols: &Csr, lt_symbols: usize, intermediate_symbols: usize) -> Ordering {
    let num_rows = rows.rows();
    let mut col_state = vec![NONE; intermediate_symbols];
    let mut inactive = Vec::new();
    for (c, state) in col_state.iter_mut().enumerate().skip(lt_symbols) {
        *state = INACTIVE | inactive.len() as u32;
        inactive.push(c as u32);
    }

    // Number of ones each row has in V
    let mut v_degree: Vec<u32> = (0..num_rows)
        .map(|r| {
            rows.row(r)
                .iter()
                .filter(|&&c| (c as usize) < lt_symbols)
                .count() as u32
        })
        .collect();
    let original_degree = v_degree.clone();
    let max_degree = v_degree.iter().copied().max().unwrap_or(0) as usize;
    let mut histogram = vec![0u32; max_degree + 1];
    let mut degree_one = BinaryHeap::new();
    let mut graph = ConnectedComponentGraph::new(lt_symbols);
    for r in 0..num_rows {
        histogram[v_degree[r] as usize] += 1;
        if v_degree[r] == 1 {
            degree_one.push(Reverse((original_degree[r], r as u32)));
        } else if v_degree[r] == 2 {
            let row = rows.row(r);
            let mut ones = row.iter().filter(|&&c| (c as usize) < lt_symbols);
            let a = *ones.next().unwrap();
            let b = *ones.next().unwrap();
            graph.add_edge(a as usize, b as usize);
        }
    }

    let mut row_pivot = vec![NONE; num_rows];
    let mut pivots = Vec::with_capacity(lt_symbols);
    let mut active = lt_symbols;
    let mut leaving: Vec<u32> = Vec::new();
    let mut became_two: Vec<u32> = Vec::new();
    while active > 0 {
        let Some(r) = (1..=max_degree).find(|&d| histogram[d] > 0) else {
            // No binary row can eliminate the remaining columns. Leave them to the dense solve.
            for (c, state) in col_state.iter_mut().enumerate().take(lt_symbols) {
                if *state == NONE {
                    *state = INACTIVE | inactive.len() as u32;
                    inactive.push(c as u32);
                }
            }
            break;
        };

        let chosen = if r == 1 {
            loop {
                let Reverse((_, row)) = degree_one.pop().unwrap();
                if row_pivot[row as usize] == NONE && v_degree[row as usize] == 1 {
                    break row as usize;
                }
            }
        } else if r == 2 {
            let node = graph.get_node_in_largest_connected_component(0, lt_symbols);
            *cols
                .row(node)
                .iter()
                .find(|&&row| row_pivot[row as usize] == NONE && v_degree[row as usize] == 2)
                .unwrap() as usize
        } else {
            let mut best = NONE;
            let mut best_degree = u32::MAX;
            for row in 0..num_rows {
                if row_pivot[row] == NONE
                    && v_degree[row] as usize == r
                    && original_degree[row] < best_degree
                {
                    best = row as u32;
                    best_degree = original_degree[row];
                }
            }
            best as usize
        };

        let pivot = pivots.len() as u32;
        row_pivot[chosen] = pivot;
        histogram[r] -= 1;
        leaving.clear();
        leaving.extend(
            rows.row(chosen)
                .iter()
                .filter(|&&c| col_state[c as usize] == NONE),
        );
        debug_assert_eq!(leaving.len(), r);
        pivots.push((chosen as u32, leaving[0]));
        col_state[leaving[0] as usize] = pivot;
        for &c in leaving.iter().skip(1) {
            col_state[c as usize] = INACTIVE | inactive.len() as u32;
            inactive.push(c);
        }

        became_two.clear();
        for &c in leaving.iter() {
            active -= 1;
            graph.remove_node(c as usize);
            for &row in cols.row(c as usize) {
                let row = row as usize;
                if row_pivot[row] != NONE {
                    continue;
                }
                let degree = v_degree[row] as usize;
                histogram[degree] -= 1;
                histogram[degree - 1] += 1;
                v_degree[row] = degree as u32 - 1;
                if degree == 2 {
                    degree_one.push(Reverse((original_degree[row], row as u32)));
                } else if degree == 3 {
                    became_two.push(row as u32);
                }
            }
        }
        for &row in became_two.iter() {
            if v_degree[row as usize] == 2 {
                let mut ones = rows
                    .row(row as usize)
                    .iter()
                    .filter(|&&c| col_state[c as usize] == NONE);
                let a = *ones.next().unwrap();
                let b = *ones.next().unwrap();
                graph.add_edge(a as usize, b as usize);
            }
        }
    }

    Ordering {
        pivots,
        col_state,
        row_pivot,
        inactive,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde_support", derive(Serialize, Deserialize))]
enum Step {
    // symbol[dest] = sum of sources (zero if there are none)
    Gather { dest: u32, start: u32, len: u32 },
    // symbol[dest] += sum of sources
    Accumulate { dest: u32, start: u32, len: u32 },
    // symbol[dest] += scalar * symbol[src]
    Fma { dest: u32, src: u32, scalar: u8 },
    // symbol[dest] *= scalar
    Mul { dest: u32, scalar: u8 },
}

// A straight-line program computing the intermediate symbols from the received symbols.
// Symbol indices below `slots` refer to the working slab (intermediate symbols, followed by one
// scratch symbol). Larger indices refer to input symbol (index - slots).
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde_support", derive(Serialize, Deserialize))]
pub struct Schedule {
    steps: Vec<Step>,
    sources: Vec<u32>,
    intermediate_symbols: u32,
    slots: u32,
}

struct Builder {
    steps: Vec<Step>,
    sources: Vec<u32>,
    open: u32,
}

impl Builder {
    fn begin(&mut self) {
        self.open = self.sources.len() as u32;
    }

    fn source(&mut self, index: u32) {
        self.sources.push(index);
    }

    fn end_gather(&mut self, dest: u32) {
        self.steps.push(Step::Gather {
            dest,
            start: self.open,
            len: self.sources.len() as u32 - self.open,
        });
    }

    fn end_accumulate(&mut self, dest: u32) {
        let len = self.sources.len() as u32 - self.open;
        if len > 0 {
            self.steps.push(Step::Accumulate {
                dest,
                start: self.open,
                len,
            });
        }
    }
}

// A row of the dense system that was kept as the pivot for inactive column `column`
struct DenseRow {
    coefficients: Vec<u8>,
    // Binary constraint row, or NONE for an HDPC row
    row: u32,
    hdpc: u32,
    // (kept row, scalar) reductions that were applied before the row was scaled
    reductions: Vec<(u32, u8)>,
    scale: u8,
    column: u32,
}

struct DenseSystem {
    size: usize,
    kept: Vec<DenseRow>,
    pivot_of_column: Vec<u32>,
}

impl DenseSystem {
    // Reduces the row against the rows kept so far. Returns false if it is linearly dependent.
    fn add(&mut self, mut coefficients: Vec<u8>, row: u32, hdpc: u32) -> bool {
        let mut reductions = Vec::new();
        let mut column = 0;
        loop {
            while column < self.size && coefficients[column] == 0 {
                column += 1;
            }
            if column == self.size {
                return false;
            }
            let pivot = self.pivot_of_column[column];
            if pivot == NONE {
                break;
            }
            let scalar = coefficients[column];
            let other = &self.kept[pivot as usize].coefficients;
            fma(&mut coefficients, other, scalar);
            reductions.push((pivot, scalar));
        }
        let mut scale = 1;
        if coefficients[column] != 1 {
            let inverse = Octet::one() / Octet::new(coefficients[column]);
            mulassign_scalar(&mut coefficients, &inverse);
            scale = inverse.byte();
        }
        self.pivot_of_column[column] = self.kept.len() as u32;
        self.kept.push(DenseRow {
            coefficients,
            row,
            hdpc,
            reductions,
            scale,
            column: column as u32,
        });
        true
    }
}

fn set_bits(words: &[u64], mut f: impl FnMut(usize)) {
    for (i, &word) in words.iter().enumerate() {
        let mut word = word;
        while word != 0 {
            f(i * 64 + word.trailing_zeros() as usize);
            word &= word - 1;
        }
    }
}

impl Schedule {
    // `isis` are the internal symbol ids of the encoding symbols, and inputs[i] is the index of
    // the input symbol holding the value of isis[i], or NONE if that value is zero (padding).
    // Returns None if the intermediate symbols can't be recovered from these encoding symbols.
    #[allow(non_snake_case)]
    pub fn build(source_symbols: u32, isis: &[u32], inputs: &[u32]) -> Option<Schedule> {
        assert_eq!(isis.len(), inputs.len());
        let Kprime = extended_source_block_symbols(source_symbols) as usize;
        let S = num_ldpc_symbols(source_symbols) as usize;
        let H = num_hdpc_symbols(source_symbols) as usize;
        let W = num_lt_symbols(source_symbols) as usize;
        let L = num_intermediate_symbols(source_symbols) as usize;

        let rows = binary_rows(source_symbols, isis);
        let cols = rows.transpose(L);
        let Ordering {
            pivots,
            col_state,
            row_pivot,
            inactive,
        } = order(&rows, &cols, W, L);
        drop(cols);
        let u = inactive.len();
        let words = u.div_ceil(64);

        // Forward substitution on the coefficients: intermediate symbol col_j is
        // y[j] + coefficient[j] * (inactive symbols)
        let mut coefficient = vec![0u64; pivots.len() * words];
        for (j, &(row, _)) in pivots.iter().enumerate() {
            let (done, rest) = coefficient.split_at_mut(j * words);
            let current = &mut rest[..words];
            for &c in rows.row(row as usize) {
                let state = col_state[c as usize];
                if state & INACTIVE != 0 {
                    let bit = (state & !INACTIVE) as usize;
                    current[bit / 64] ^= 1 << (bit % 64);
                } else if state as usize != j {
                    let k = state as usize;
                    for (x, y) in current.iter_mut().zip(&done[k * words..(k + 1) * words]) {
                        *x ^= y;
                    }
                }
            }
        }

        // Dense system for the inactive symbols, from the binary rows that are not pivots
        let mut dense = DenseSystem {
            size: u,
            kept: Vec::with_capacity(u),
            pivot_of_column: vec![NONE; u],
        };
        let mut bits = vec![0u64; words];
        for row in 0..rows.rows() {
            if row_pivot[row] != NONE {
                continue;
            }
            if dense.kept.len() == u {
                break;
            }
            bits.fill(0);
            for &c in rows.row(row) {
                let state = col_state[c as usize];
                if state & INACTIVE != 0 {
                    let bit = (state & !INACTIVE) as usize;
                    bits[bit / 64] ^= 1 << (bit % 64);
                } else {
                    let k = state as usize;
                    for (x, y) in bits
                        .iter_mut()
                        .zip(&coefficient[k * words..(k + 1) * words])
                    {
                        *x ^= y;
                    }
                }
            }
            let mut octets = vec![0u8; u];
            set_bits(&bits, |bit| octets[bit] = 1);
            dense.add(octets, row as u32, NONE);
        }

        // The HDPC rows are only needed if the binary rows don't determine the inactive symbols
        let mut hdpc_used = vec![false; H];
        if dense.kept.len() < u {
            let alpha = Octet::alpha(1);
            let mut z = vec![0u8; u];
            let mut accumulators = vec![vec![0u8; u]; H];
            for c in 0..(Kprime + S) {
                mulassign_scalar(&mut z, &alpha);
                let state = col_state[c];
                if state & INACTIVE != 0 {
                    z[(state & !INACTIVE) as usize] ^= 1;
                } else {
                    let k = state as usize;
                    set_bits(&coefficient[k * words..(k + 1) * words], |bit| z[bit] ^= 1);
                }
                if c < Kprime + S - 1 {
                    let (h1, h2) = hdpc_rows_of_column(c, H);
                    add_assign(&mut accumulators[h1], &z);
                    add_assign(&mut accumulators[h2], &z);
                } else {
                    for (h, accumulator) in accumulators.iter_mut().enumerate() {
                        fma(accumulator, &z, Octet::alpha(h).byte());
                    }
                }
            }
            for (h, mut accumulator) in accumulators.into_iter().enumerate() {
                accumulator[(col_state[Kprime + S + h] & !INACTIVE) as usize] ^= 1;
                hdpc_used[h] = dense.add(accumulator, NONE, h as u32);
            }
            if dense.kept.len() < u {
                return None;
            }
        }
        drop(coefficient);

        // Emit the schedule
        let slots = L as u32 + 1;
        let scratch = L as u32;
        let input = |row: usize| -> Option<u32> {
            if row < S {
                return None;
            }
            let index = inputs[row - S];
            (index != NONE).then(|| slots + index)
        };
        let mut b = Builder {
            steps: Vec::with_capacity(2 * L),
            sources: Vec::with_capacity(2 * rows.index.len()),
            open: 0,
        };

        // Forward: y[j] is stored in the slot of the pivot column
        for (j, &(row, col)) in pivots.iter().enumerate() {
            b.begin();
            if let Some(index) = input(row as usize) {
                b.source(index);
            }
            for &c in rows.row(row as usize) {
                let state = col_state[c as usize];
                if state & INACTIVE == 0 && state as usize != j {
                    b.source(c);
                }
            }
            b.end_gather(col);
        }

        // Right hand side of each kept binary row, stored in the slot of the inactive symbol it
        // will solve, and reduced by the rows kept before it
        let slot_of = |kept: u32| inactive[dense.kept[kept as usize].column as usize];
        for kept in dense.kept.iter().filter(|kept| kept.row != NONE) {
            b.begin();
            if let Some(index) = input(kept.row as usize) {
                b.source(index);
            }
            for &c in rows.row(kept.row as usize) {
                if col_state[c as usize] & INACTIVE == 0 {
                    b.source(c);
                }
            }
            for &(other, _) in kept.reductions.iter() {
                b.source(slot_of(other));
            }
            b.end_gather(inactive[kept.column as usize]);
        }

        // Right hand side of the HDPC rows: MT * GAMMA * y, see section 5.3.3.3
        if hdpc_used.iter().any(|&used| used) {
            let mut slot_of_hdpc = vec![NONE; H];
            for kept in dense.kept.iter().filter(|kept| kept.hdpc != NONE) {
                slot_of_hdpc[kept.hdpc as usize] = inactive[kept.column as usize];
            }
            let alpha = Octet::alpha(1).byte();
            b.begin();
            b.end_gather(scratch);
            for &slot in slot_of_hdpc.iter().filter(|&&slot| slot != NONE) {
                b.begin();
                b.end_gather(slot);
            }
            for c in 0..(Kprime + S) {
                b.steps.push(Step::Mul {
                    dest: scratch,
                    scalar: alpha,
                });
                if col_state[c] & INACTIVE == 0 {
                    b.begin();
                    b.source(c as u32);
                    b.end_accumulate(scratch);
                }
                if c < Kprime + S - 1 {
                    let (h1, h2) = hdpc_rows_of_column(c, H);
                    for h in [h1, h2] {
                        if slot_of_hdpc[h] != NONE {
                            b.begin();
                            b.source(scratch);
                            b.end_accumulate(slot_of_hdpc[h]);
                        }
                    }
                } else {
                    for (h, &slot) in slot_of_hdpc.iter().enumerate() {
                        if slot != NONE {
                            b.steps.push(Step::Fma {
                                dest: slot,
                                src: scratch,
                                scalar: Octet::alpha(h).byte(),
                            });
                        }
                    }
                }
            }
            for kept in dense.kept.iter().filter(|kept| kept.hdpc != NONE) {
                let dest = inactive[kept.column as usize];
                for &(other, scalar) in kept.reductions.iter() {
                    b.steps.push(Step::Fma {
                        dest,
                        src: slot_of(other),
                        scalar,
                    });
                }
                if kept.scale != 1 {
                    b.steps.push(Step::Mul {
                        dest,
                        scalar: kept.scale,
                    });
                }
            }
        }

        // Back substitution of the dense system
        for column in (0..u).rev() {
            let kept = &dense.kept[dense.pivot_of_column[column] as usize];
            let dest = inactive[column];
            b.begin();
            for other in (column + 1)..u {
                if kept.coefficients[other] == 1 {
                    b.source(inactive[other]);
                }
            }
            b.end_accumulate(dest);
            for other in (column + 1)..u {
                if kept.coefficients[other] > 1 {
                    b.steps.push(Step::Fma {
                        dest,
                        src: inactive[other],
                        scalar: kept.coefficients[other],
                    });
                }
            }
        }

        // Backward: every other symbol in the pivot row is now known
        for &(row, col) in pivots.iter() {
            b.begin();
            if let Some(index) = input(row as usize) {
                b.source(index);
            }
            for &c in rows.row(row as usize) {
                if c != col {
                    b.source(c);
                }
            }
            b.end_gather(col);
        }

        Some(Schedule {
            steps: b.steps,
            sources: b.sources,
            intermediate_symbols: L as u32,
            slots,
        })
    }

    // (gathers, gather sources, accumulate sources, fmas, muls), for comparing schedules
    #[allow(dead_code)]
    pub fn stats(&self) -> (usize, usize, usize, usize, usize) {
        let mut stats = (0, 0, 0, 0, 0);
        for step in self.steps.iter() {
            match step {
                Step::Gather { len, .. } => {
                    stats.0 += 1;
                    stats.1 += *len as usize;
                }
                Step::Accumulate { len, .. } => stats.2 += *len as usize,
                Step::Fma { .. } => stats.3 += 1,
                Step::Mul { .. } => stats.4 += 1,
            }
        }
        stats
    }

    // Computes the intermediate symbols. Each input must be symbol_size bytes.
    pub fn execute(&self, inputs: &[&[u8]], symbol_size: usize) -> Vec<u8> {
        for input in inputs {
            assert_eq!(input.len(), symbol_size);
        }
        let slots = self.slots as usize;
        let mut slab = vec![0u8; slots * symbol_size];
        let base = slab.as_mut_ptr();
        // SAFETY: indices were generated by build(): every index below `slots` is a symbol of
        // the slab, and the rest are checked against `inputs`. The destination of a step is
        // never one of its sources.
        let pointer = |index: u32| -> *const u8 {
            let index = index as usize;
            if index < slots {
                unsafe { base.add(index * symbol_size) as *const u8 }
            } else {
                inputs[index - slots].as_ptr()
            }
        };
        let source = |index: u32| -> &[u8] {
            unsafe { core::slice::from_raw_parts(pointer(index), symbol_size) }
        };
        let dest_of = |index: u32| -> &mut [u8] {
            let index = index as usize;
            assert!(index < slots);
            unsafe { core::slice::from_raw_parts_mut(base.add(index * symbol_size), symbol_size) }
        };
        let mut pointers = [core::ptr::null::<u8>(); MAX_STREAMS];
        // dest = (dest if accumulate) + sum of sources[start..start + len]
        let mut sum = |dest: u32, start: u32, len: u32, mut accumulate: bool| {
            let dest = dest_of(dest).as_mut_ptr();
            let mut position = start as usize;
            let end = position + len as usize;
            if position == end && !accumulate {
                unsafe { xor_sources(dest, &[], symbol_size, false) };
            }
            while position < end {
                let count = (end - position).min(MAX_STREAMS);
                for (i, slot) in pointers[..count].iter_mut().enumerate() {
                    *slot = pointer(self.sources[position + i]);
                }
                unsafe { xor_sources(dest, &pointers[..count], symbol_size, accumulate) };
                accumulate = true;
                position += count;
            }
        };
        for step in self.steps.iter() {
            match *step {
                Step::Gather { dest, start, len } => sum(dest, start, len, false),
                Step::Accumulate { dest, start, len } => sum(dest, start, len, true),
                Step::Fma { dest, src, scalar } => {
                    fma(dest_of(dest), source(src), scalar);
                }
                Step::Mul { dest, scalar } => {
                    mulassign_scalar(dest_of(dest), &Octet::new(scalar));
                }
            }
        }
        slab.truncate(self.intermediate_symbols as usize * symbol_size);
        slab
    }
}

// Number of sources that are summed in one pass over the destination
const MAX_STREAMS: usize = 8;

// dest = (dest if accumulate) + sum of sources, over `len` bytes.
// SAFETY: dest and every source must be valid for `len` bytes, and dest must not overlap a source
unsafe fn xor_sources(dest: *mut u8, sources: &[*const u8], len: usize, accumulate: bool) {
    #[cfg(all(target_arch = "x86_64", feature = "std"))]
    {
        if is_x86_feature_detected!("avx512f") {
            return unsafe { xor_sources_avx512(dest, sources, len, accumulate) };
        }
        if is_x86_feature_detected!("avx2") {
            return unsafe { xor_sources_avx2(dest, sources, len, accumulate) };
        }
    }
    unsafe { xor_sources_tail(dest, sources, 0, len, accumulate) }
}

#[inline(always)]
unsafe fn xor_sources_tail(
    dest: *mut u8,
    sources: &[*const u8],
    start: usize,
    len: usize,
    accumulate: bool,
) {
    unsafe {
        let mut offset = start;
        while offset + 8 <= len {
            let mut value = if accumulate {
                (dest.add(offset) as *const u64).read_unaligned()
            } else {
                0
            };
            for &source in sources {
                value ^= (source.add(offset) as *const u64).read_unaligned();
            }
            (dest.add(offset) as *mut u64).write_unaligned(value);
            offset += 8;
        }
        while offset < len {
            let mut value = if accumulate { *dest.add(offset) } else { 0 };
            for &source in sources {
                value ^= *source.add(offset);
            }
            *dest.add(offset) = value;
            offset += 1;
        }
    }
}

#[cfg(all(target_arch = "x86_64", feature = "std"))]
#[target_feature(enable = "avx512f")]
unsafe fn xor_sources_avx512(dest: *mut u8, sources: &[*const u8], len: usize, accumulate: bool) {
    use core::arch::x86_64::*;
    unsafe {
        let mut offset = 0;
        while offset + 128 <= len {
            let (mut a, mut b) = if accumulate {
                (
                    _mm512_loadu_si512(dest.add(offset) as *const _),
                    _mm512_loadu_si512(dest.add(offset + 64) as *const _),
                )
            } else {
                (_mm512_setzero_si512(), _mm512_setzero_si512())
            };
            for &source in sources {
                a = _mm512_xor_si512(a, _mm512_loadu_si512(source.add(offset) as *const _));
                b = _mm512_xor_si512(b, _mm512_loadu_si512(source.add(offset + 64) as *const _));
            }
            _mm512_storeu_si512(dest.add(offset) as *mut _, a);
            _mm512_storeu_si512(dest.add(offset + 64) as *mut _, b);
            offset += 128;
        }
        while offset + 64 <= len {
            let mut a = if accumulate {
                _mm512_loadu_si512(dest.add(offset) as *const _)
            } else {
                _mm512_setzero_si512()
            };
            for &source in sources {
                a = _mm512_xor_si512(a, _mm512_loadu_si512(source.add(offset) as *const _));
            }
            _mm512_storeu_si512(dest.add(offset) as *mut _, a);
            offset += 64;
        }
        xor_sources_tail(dest, sources, offset, len, accumulate);
    }
}

#[cfg(all(target_arch = "x86_64", feature = "std"))]
#[target_feature(enable = "avx2")]
unsafe fn xor_sources_avx2(dest: *mut u8, sources: &[*const u8], len: usize, accumulate: bool) {
    use core::arch::x86_64::*;
    unsafe {
        let mut offset = 0;
        while offset + 64 <= len {
            let (mut a, mut b) = if accumulate {
                (
                    _mm256_loadu_si256(dest.add(offset) as *const _),
                    _mm256_loadu_si256(dest.add(offset + 32) as *const _),
                )
            } else {
                (_mm256_setzero_si256(), _mm256_setzero_si256())
            };
            for &source in sources {
                a = _mm256_xor_si256(a, _mm256_loadu_si256(source.add(offset) as *const _));
                b = _mm256_xor_si256(b, _mm256_loadu_si256(source.add(offset + 32) as *const _));
            }
            _mm256_storeu_si256(dest.add(offset) as *mut _, a);
            _mm256_storeu_si256(dest.add(offset + 32) as *mut _, b);
            offset += 64;
        }
        xor_sources_tail(dest, sources, offset, len, accumulate);
    }
}

// The two rows of MT that are one in the given column. See section 5.3.3.3
fn hdpc_rows_of_column(column: usize, hdpc_symbols: usize) -> (usize, usize) {
    let h1 = rand((column + 1) as u32, 6u32, hdpc_symbols as u32) as usize;
    let h2 = (h1 + rand((column + 1) as u32, 7u32, (hdpc_symbols - 1) as u32) as usize + 1)
        % hdpc_symbols;
    (h1, h2)
}

#[cfg(feature = "std")]
#[cfg(test)]
mod tests {
    use super::*;
    use crate::constraint_matrix::generate_constraint_matrix;
    use crate::matrix::DenseBinaryMatrix;
    use crate::pi_solver::fused_inverse_mul_symbols;
    use crate::symbol_slab::SymbolSlab;
    use rand::RngExt;

    // The schedule must compute exactly the intermediate symbols the RFC's five phases do
    #[test]
    fn matches_reference_solver() {
        let symbol_size = 8;
        for k in (1u32..150).chain([250, 500, 1000, 2000]) {
            let kprime = extended_source_block_symbols(k);
            let s = num_ldpc_symbols(k) as usize;
            let h = num_hdpc_symbols(k) as usize;
            let l = num_intermediate_symbols(k) as usize;
            let mut data = vec![0u8; k as usize * symbol_size];
            for byte in data.iter_mut() {
                *byte = rand::rng().random();
            }

            let isis: Vec<u32> = (0..kprime).collect();
            let inputs: Vec<u32> = isis.iter().map(|&i| if i < k { i } else { NONE }).collect();
            let schedule = Schedule::build(k, &isis, &inputs).unwrap();
            let symbols: Vec<&[u8]> = data.chunks(symbol_size).collect();
            let result = schedule.execute(&symbols, symbol_size);

            let mut d = SymbolSlab::with_zeros(l, symbol_size);
            d.copy_block_from(s + h, &data);
            let (a, hdpc) = generate_constraint_matrix::<DenseBinaryMatrix>(k, &isis);
            let (expected, _) = fused_inverse_mul_symbols(a, hdpc, d, k);
            let expected = expected.unwrap();
            for i in 0..l {
                assert_eq!(
                    expected.get(i),
                    &result[i * symbol_size..(i + 1) * symbol_size],
                    "k={k} i={i}"
                );
            }
        }
    }
}
