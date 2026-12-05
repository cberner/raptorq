#[cfg(feature = "std")]
use std::vec::Vec;

#[cfg(not(feature = "std"))]
use alloc::vec::Vec;

use crate::octet::Octet;
use crate::octets::{add_assign, fused_addassign_mul_scalar, mulassign_scalar};
use crate::symbol::Symbol;
#[cfg(feature = "serde_support")]
use serde::{Deserialize, Serialize};

// Alignment of the first symbol of a slab allocated by `AlignedBytes::zeroed`. This is the size of
// a cache line, and of the widest vectors used by the routines in `octets.rs`.
const SLAB_ALIGNMENT: usize = 64;

/// Byte buffer which, when created with `zeroed()`, starts on a `SLAB_ALIGNMENT` boundary.
///
/// The symbol operations of the PI solver read and write whole vector registers (up to 64 bytes)
/// at a time. The allocator only guarantees 16 byte alignment for a `Vec<u8>`, in which case
/// most of those loads and stores straddle two cache lines.
///
/// The alignment is obtained without `unsafe`, by over-allocating and skipping the first few
/// bytes. Everything other than the alignment (equality, ordering, hashing, serialization)
/// behaves exactly like the logical byte slice.
pub(crate) struct AlignedBytes {
    buffer: Vec<u8>,
    // The logical content is buffer[start..start + len]
    start: usize,
    len: usize,
}

impl AlignedBytes {
    pub(crate) fn zeroed(len: usize) -> Self {
        let buffer = vec![0u8; len + SLAB_ALIGNMENT - 1];
        let start = buffer.as_ptr().align_offset(SLAB_ALIGNMENT);
        // align_offset() is allowed to fail, in which case the buffer is simply left unaligned
        let start = if start < SLAB_ALIGNMENT { start } else { 0 };
        AlignedBytes { buffer, start, len }
    }
}

impl AlignedBytes {
    pub(crate) fn truncate(&mut self, len: usize) {
        assert!(len <= self.len);
        self.len = len;
    }
}

// Takes ownership of the bytes without copying them. The result is not necessarily aligned.
impl From<Vec<u8>> for AlignedBytes {
    fn from(buffer: Vec<u8>) -> Self {
        AlignedBytes {
            start: 0,
            len: buffer.len(),
            buffer,
        }
    }
}

impl core::ops::Deref for AlignedBytes {
    type Target = [u8];

    #[inline(always)]
    fn deref(&self) -> &[u8] {
        &self.buffer[self.start..self.start + self.len]
    }
}

impl core::ops::DerefMut for AlignedBytes {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut [u8] {
        &mut self.buffer[self.start..self.start + self.len]
    }
}

impl Clone for AlignedBytes {
    fn clone(&self) -> Self {
        // The clone is a new allocation, so it has to be aligned again
        let mut result = AlignedBytes::zeroed(self.len);
        result.copy_from_slice(self);
        result
    }
}

impl core::fmt::Debug for AlignedBytes {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::fmt::Debug::fmt(&**self, f)
    }
}

impl PartialEq for AlignedBytes {
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}

impl Eq for AlignedBytes {}

impl PartialOrd for AlignedBytes {
    fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for AlignedBytes {
    fn cmp(&self, other: &Self) -> core::cmp::Ordering {
        (**self).cmp(&**other)
    }
}

impl core::hash::Hash for AlignedBytes {
    fn hash<H: core::hash::Hasher>(&self, state: &mut H) {
        (**self).hash(state);
    }
}

// Serialized exactly like the `Vec<u8>` that it replaces
#[cfg(feature = "serde_support")]
impl Serialize for AlignedBytes {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        (**self).serialize(serializer)
    }
}

#[cfg(feature = "serde_support")]
impl<'de> Deserialize<'de> for AlignedBytes {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Vec::<u8>::deserialize(deserializer).map(AlignedBytes::from)
    }
}

/// Contiguous slab storage for symbols.
///
/// Instead of `Vec<Symbol>` (one heap allocation per symbol), this stores all
/// symbol data in a single buffer. Symbol `i` occupies bytes
/// `[i * symbol_size .. (i+1) * symbol_size]`.
///
/// This gives much better spatial locality for the row operations in the PI
/// solver, where `AddAssign` / `FMA` ops touch pairs of symbols millions of
/// times.
#[derive(Clone, Debug, PartialEq, PartialOrd, Eq, Ord, Hash)]
#[cfg_attr(feature = "serde_support", derive(Serialize, Deserialize))]
pub struct SymbolSlab {
    data: AlignedBytes,
    count: usize,
    symbol_size: usize,
    mapping: Option<Vec<usize>>,
}

impl SymbolSlab {
    /// Create a slab with `count` symbols, all zeroed.
    pub fn with_zeros(count: usize, symbol_size: usize) -> Self {
        SymbolSlab {
            data: AlignedBytes::zeroed(count * symbol_size),
            count,
            symbol_size,
            mapping: None,
        }
    }

    /// Create a slab from already-contiguous symbol bytes.
    pub(crate) fn from_bytes(data: Vec<u8>, symbol_size: usize) -> Self {
        assert!(symbol_size > 0, "symbol_size must be non-zero");
        assert_eq!(
            data.len() % symbol_size,
            0,
            "symbol data length mismatch in SymbolSlab::from_bytes"
        );
        SymbolSlab {
            count: data.len() / symbol_size,
            data: data.into(),
            symbol_size,
            mapping: None,
        }
    }

    /// Convert a `Vec<Symbol>` into a contiguous slab.
    /// All symbols must have the same length.
    #[allow(dead_code)]
    pub fn from_symbols(symbols: Vec<Symbol>, symbol_size: usize) -> Self {
        let count = symbols.len();
        let mut data = Vec::with_capacity(count * symbol_size);
        for symbol in symbols {
            let bytes = symbol.into_bytes();
            assert_eq!(
                bytes.len(),
                symbol_size,
                "symbol length mismatch in SymbolSlab::from_symbols"
            );
            data.extend_from_slice(&bytes);
        }
        SymbolSlab::from_bytes(data, symbol_size)
    }

    /// Convert back to individual `Symbol`s (allocates one `Vec<u8>` per symbol).
    #[allow(dead_code)]
    pub fn into_symbols(self) -> Vec<Symbol> {
        if let Some(ref mapping) = self.mapping {
            mapping
                .iter()
                .map(|&phys| {
                    let start = phys * self.symbol_size;
                    Symbol::new(self.data[start..start + self.symbol_size].to_vec())
                })
                .collect()
        } else {
            self.data
                .chunks_exact(self.symbol_size)
                .map(|chunk| Symbol::new(chunk.to_vec()))
                .collect()
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.count
    }

    #[inline]
    pub fn symbol_size(&self) -> usize {
        self.symbol_size
    }

    #[inline]
    pub(crate) fn as_bytes(&self) -> &[u8] {
        assert!(
            self.mapping.is_none(),
            "as_bytes called with active mapping"
        );
        &self.data
    }

    #[inline]
    pub(crate) fn as_bytes_mut(&mut self) -> &mut [u8] {
        assert!(
            self.mapping.is_none(),
            "as_bytes_mut called with active mapping"
        );
        &mut self.data
    }

    /// Drops all but the first `count` symbols.
    pub(crate) fn truncate(&mut self, count: usize) {
        assert!(
            self.mapping.is_none(),
            "truncate called with active mapping"
        );
        assert!(count <= self.count);
        self.data.truncate(count * self.symbol_size);
        self.count = count;
    }

    #[inline(always)]
    fn physical_index(&self, i: usize) -> usize {
        self.mapping.as_ref().map_or(i, |m| m[i])
    }

    /// Borrow symbol `i` as a byte slice.
    #[inline(always)]
    pub fn get(&self, i: usize) -> &[u8] {
        let i = self.physical_index(i);
        let start = i * self.symbol_size;
        &self.data[start..start + self.symbol_size]
    }

    /// Mutably borrow symbol `i` as a byte slice.
    #[inline(always)]
    pub fn get_mut(&mut self, i: usize) -> &mut [u8] {
        let i = self.physical_index(i);
        let start = i * self.symbol_size;
        &mut self.data[start..start + self.symbol_size]
    }

    /// Get mutable access to `dest` and shared access to `src` simultaneously.
    /// Panics if `dest == src`.
    #[inline(always)]
    pub fn get_pair_mut(&mut self, dest: usize, src: usize) -> (&mut [u8], &[u8]) {
        let dest = self.physical_index(dest);
        let src = self.physical_index(src);
        assert_ne!(dest, src, "dest and src must differ");
        assert!(dest < self.count, "dest out of range");
        assert!(src < self.count, "src out of range");

        let ss = self.symbol_size;
        let dest_start = dest * ss;
        let src_start = src * ss;

        // SAFETY:
        // - dest/src are in-bounds (asserts above), so both ranges are within self.data.
        // - dest != src, and every symbol range has length `ss`, so ranges do not overlap.
        // - we only create one mutable slice (dest) and one shared slice (src).
        unsafe {
            let ptr = self.data.as_mut_ptr();
            let dest_slice = core::slice::from_raw_parts_mut(ptr.add(dest_start), ss);
            let src_slice = core::slice::from_raw_parts(ptr.add(src_start), ss);
            (dest_slice, src_slice)
        }
    }

    /// `dest[i] += src[i]` (GF(2) XOR)
    #[inline]
    pub fn add_assign(&mut self, dest: usize, src: usize) {
        let (d, s) = self.get_pair_mut(dest, src);
        add_assign(d, s);
    }

    /// `dest[i] *= scalar` (GF(256) multiply)
    #[inline]
    pub fn mulassign_scalar(&mut self, dest: usize, scalar: &Octet) {
        let d = self.get_mut(dest);
        mulassign_scalar(d, scalar);
    }

    /// `dest[i] += src[i] * scalar` (GF(256) fused multiply-add)
    #[inline]
    pub fn fma(&mut self, dest: usize, src: usize, scalar: &Octet) {
        let (d, s) = self.get_pair_mut(dest, src);
        fused_addassign_mul_scalar(d, s, scalar);
    }

    /// Set a virtual reorder mapping: logical index `i` maps to physical index `order[i]`.
    pub fn set_reorder(&mut self, order: Vec<usize>) {
        self.mapping = Some(order);
    }

    /// Bulk copy from a contiguous source block into the slab at the given offset.
    /// `source` must be `count * symbol_size` bytes.
    #[allow(dead_code)]
    pub fn copy_block_from(&mut self, dest_symbol_start: usize, source: &[u8]) {
        assert!(
            self.mapping.is_none(),
            "copy_block_from called with active mapping"
        );
        assert_eq!(source.len() % self.symbol_size, 0);
        let start = dest_symbol_start * self.symbol_size;
        self.data[start..start + source.len()].copy_from_slice(source);
    }

    /// Create a new slab by gathering symbols at the given indices from self.
    /// The new slab has `indices.len()` symbols.
    #[allow(dead_code)]
    pub fn gather(&self, indices: &[usize]) -> Self {
        assert!(self.mapping.is_none(), "gather called with active mapping");
        let ss = self.symbol_size;
        let new_count = indices.len();
        let mut data = AlignedBytes::zeroed(new_count * ss);
        for (new_pos, &old_pos) in indices.iter().enumerate() {
            data[new_pos * ss..(new_pos + 1) * ss]
                .copy_from_slice(&self.data[old_pos * ss..(old_pos + 1) * ss]);
        }
        SymbolSlab {
            data,
            count: new_count,
            symbol_size: ss,
            mapping: None,
        }
    }
}

#[cfg(feature = "std")]
#[cfg(test)]
mod tests {
    use super::*;
    use crate::octet::Octet;

    #[test]
    fn roundtrip_from_into_symbols() {
        let symbols = vec![
            Symbol::new(vec![1, 2, 3, 4]),
            Symbol::new(vec![5, 6, 7, 8]),
            Symbol::new(vec![9, 10, 11, 12]),
        ];
        let slab = SymbolSlab::from_symbols(symbols.clone(), 4);
        assert_eq!(slab.len(), 3);
        assert_eq!(slab.symbol_size(), 4);
        assert_eq!(slab.get(0), &[1, 2, 3, 4]);
        assert_eq!(slab.get(1), &[5, 6, 7, 8]);
        assert_eq!(slab.get(2), &[9, 10, 11, 12]);
        let back = slab.into_symbols();
        assert_eq!(back, symbols);
    }

    #[test]
    fn zeroed_is_aligned() {
        for len in [0, 1, 63, 64, 65, 1280, 100_000] {
            let bytes = AlignedBytes::zeroed(len);
            assert_eq!(bytes.len(), len);
            assert_eq!(bytes.as_ptr() as usize % SLAB_ALIGNMENT, 0);
            assert!(bytes.iter().all(|x| *x == 0));

            let slab = SymbolSlab::with_zeros(len + 1, 3);
            assert_eq!(slab.get(0).as_ptr() as usize % SLAB_ALIGNMENT, 0);
            assert_eq!(slab.clone().get(0).as_ptr() as usize % SLAB_ALIGNMENT, 0);
        }
    }

    #[test]
    fn alignment_does_not_affect_comparisons() {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};

        let symbols: Vec<u8> = (0..200).map(|x| x as u8).collect();
        let unaligned = SymbolSlab::from_bytes(symbols.clone(), 4);
        let mut aligned = SymbolSlab::with_zeros(50, 4);
        assert_ne!(aligned, unaligned);
        assert!(aligned < unaligned);
        aligned.copy_block_from(0, &symbols);
        assert_eq!(aligned.as_bytes(), &symbols[..]);
        assert_eq!(aligned, unaligned);
        assert_eq!(aligned.clone(), unaligned);
        assert_eq!(aligned.cmp(&unaligned), core::cmp::Ordering::Equal);
        assert_eq!(format!("{aligned:?}"), format!("{unaligned:?}"));

        let mut aligned_hasher = DefaultHasher::new();
        aligned.hash(&mut aligned_hasher);
        let mut unaligned_hasher = DefaultHasher::new();
        unaligned.hash(&mut unaligned_hasher);
        assert_eq!(aligned_hasher.finish(), unaligned_hasher.finish());
    }

    #[test]
    fn add_assign_xor() {
        let mut slab = SymbolSlab::from_symbols(
            vec![Symbol::new(vec![0xFF, 0x00]), Symbol::new(vec![0x0F, 0xF0])],
            2,
        );
        slab.add_assign(0, 1);
        assert_eq!(slab.get(0), &[0xF0, 0xF0]);
        assert_eq!(slab.get(1), &[0x0F, 0xF0]); // src unchanged
    }

    #[test]
    fn reorder_symbols() {
        let mut slab = SymbolSlab::from_symbols(
            vec![
                Symbol::new(vec![0]),
                Symbol::new(vec![1]),
                Symbol::new(vec![2]),
            ],
            1,
        );
        slab.set_reorder(vec![2, 0, 1]);
        assert_eq!(slab.get(0), &[2]);
        assert_eq!(slab.get(1), &[0]);
        assert_eq!(slab.get(2), &[1]);
    }

    #[test]
    fn fma_operation() {
        let mut slab =
            SymbolSlab::from_symbols(vec![Symbol::new(vec![0x01]), Symbol::new(vec![0x02])], 1);
        let scalar = Octet::new(3);
        slab.fma(0, 1, &scalar);
        // GF(256): 0x01 ^ (0x02 * 3) = 0x01 ^ 0x06 = 0x07
        assert_eq!(slab.get(0), &[0x07]);
    }
}
