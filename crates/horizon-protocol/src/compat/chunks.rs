//! Normalize section palettes on the network thread. Indexed sections only
//! translate the short palette. Packed indices are copied without unpacking.
use super::*;
use crate::{
    buf::List,
    chunk::{BlockEntityInfo, ChunkData, Heightmaps, LightData, storage_get, storage_len},
};

// Through 1.21.11 java.util.BitSet is serialized as a long array.
// Each network-order long contains 64 bits starting with its least significant.
pub(super) fn light(r: &mut Reader) -> Result<LightData> {
    fn mask(r: &mut Reader) -> Result<Vec<u8>> {
        let n = r.count(5)?; // 256 sections plus both adjacent light layers
        let mut bytes = Vec::with_capacity(n * 8);
        for _ in 0..n {
            bytes.extend_from_slice(&r.i64()?.to_le_bytes());
        }
        Ok(bytes)
    }
    fn layers(r: &mut Reader) -> Result<Vec<Vec<u8>>> {
        let n = r.count(258)?;
        (0..n)
            .map(|_| {
                if r.count(2048)? != 2048 {
                    return Err(Error::new("invalid 1.21 light layer"));
                }
                Ok(r.bytes(2048)?.to_vec())
            })
            .collect()
    }
    Ok(LightData {
        sky_mask: mask(r)?,
        block_mask: mask(r)?,
        empty_sky_mask: mask(r)?,
        empty_block_mask: mask(r)?,
        sky: layers(r)?,
        block: layers(r)?,
    })
}

impl Version {
    fn palette(self, r: &mut Reader, w: &mut Writer, blocks: bool) -> Result<usize> {
        let bits = r.u8()?;
        let size = if blocks { 4096 } else { 64 };
        let direct = bits > if blocks { 8 } else { 3 };
        if bits > 16 || (blocks && (1..4).contains(&bits)) {
            return Err(Error::new("invalid 1.21 palette width"));
        }
        w.u8(if direct && blocks { 16 } else { bits });
        let translate = |v| {
            if blocks {
                self.maps().states.map(v)
            } else {
                Ok(v)
            }
        };
        if bits == 0 {
            w.varint(translate(r.varint()?)?);
        } else if !direct {
            let count = r.count(1 << bits)?;
            if count == 0 {
                return Err(Error::new("empty indirect palette"));
            }
            w.varint(count as i32);
            for _ in 0..count {
                w.varint(translate(r.varint()?)?);
            }
        }
        let words = storage_len(bits, size);
        if self.0 <= 769 && r.count(words)? != words {
            return Err(Error::new("1.21 palette word count mismatch"));
        }
        if blocks && direct {
            let source = r.fixed_longs(words)?;
            for start in (0..4096).step_by(4) {
                let mut packed = 0u64;
                for j in 0..4 {
                    let state = translate(storage_get(&source, bits, start + j) as i32)?;
                    packed |= (state as u64) << (j * 16);
                }
                w.i64(packed as i64);
            }
        } else {
            w.bytes(r.bytes(words * 8)?);
        }
        Ok(words)
    }

    pub(super) fn sections(
        self,
        data: &[u8],
        blocks: bool,
        expected: Option<usize>,
    ) -> Result<Vec<u8>> {
        let mut r = Reader::new(data);
        let mut w = Writer::new();
        w.data.reserve(data.len());
        let mut count = 0;
        let mut padding = 0;
        while r.remaining() > 0 && Some(count) != expected {
            count += 1;
            if count > 256 {
                return Err(Error::new("too many sections in 1.21 column"));
            }
            if blocks {
                w.i16(r.i16()?);
                // Old sections contain no separate count of fluid cells.
                w.i16(0);
                let words = self.palette(&mut r, &mut w, true)?;
                padding += crate::buf::varint_size(words as i32);
            }
            let words = self.palette(&mut r, &mut w, false)?;
            padding += crate::buf::varint_size(words as i32);
        }
        if expected.is_some_and(|n| n != count || n == 0) {
            return Err(Error::new("incomplete 1.21 column"));
        }
        // Vanilla 1.21.5 sizes the column with the former VarInt word counts
        // but no longer writes them. The unused tail is zero-filled. Accept
        // only that exact tail after every section of the dimension was read.
        if r.remaining() != 0
            && (self.0 != 770
                || r.remaining() != padding
                || r.bytes(padding)?.iter().any(|&b| b != 0))
        {
            return Err(Error::new("unexpected trailing data in 1.21 column"));
        }
        Ok(w.data)
    }

    pub(super) fn column(
        self,
        r: &mut Reader,
        expected: Option<usize>,
    ) -> Result<play::LevelChunkWithLight> {
        let (x, z) = (r.i32()?, r.i32()?);
        let heightmaps = if self.0 <= 769 {
            // The client reconstructs height information from the block data.
            r.nbt()?;
            Vec::new()
        } else {
            Heightmaps::read(r)?
        };
        let n = r.count(2 << 20)?;
        let buffer = self.sections(r.bytes(n)?, true, expected)?;
        let mut block_entities = List::<BlockEntityInfo>::read(r)?;
        block_entities.retain_mut(|e| {
            let Some(kind) = self.maps().block_entity_type.get(e.kind) else {
                return false;
            };
            e.kind = kind;
            true
        });
        let light = light(r)?;
        Ok(play::LevelChunkWithLight {
            x,
            z,
            chunk: ChunkData {
                heightmaps,
                buffer,
                block_entities,
            },
            light,
        })
    }
}
