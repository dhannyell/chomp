//! On-demand decoding of one frame from an animation sequence.
use super::{Animation, Reader};

/// Components of a track. A missing component is represented by `None`.
#[derive(Clone, Debug)]
pub struct Frame {
    pub values: Vec<[Option<f32>; 4]>,
}

fn bits(data: &[u8], start: usize, count: usize) -> Result<u32, String> {
    if count > 31
        || start.checked_add(count).ok_or("bit offset overflow")? > data.len().saturating_mul(8)
    {
        return Err("truncated bit stream".into());
    }
    let mut value = 0u32;
    for i in 0..count {
        value |= (((data[(start + i) / 8] >> ((start + i) % 8)) & 1) as u32) << i;
    }
    Ok(value)
}
fn finite(v: f32) -> Result<f32, String> {
    if v.is_finite() {
        Ok(v)
    } else {
        Err("non-finite channel".into())
    }
}

/// Decode one frame. The animation must come from `dictionary` on these bytes.
/// The supported channel types are 0, 1, 2, 4, 5, 7, 8 and 10; other types return an error.
pub fn frame(bytes: &[u8], animation: &Animation, frame: usize) -> Result<Frame, String> {
    if frame >= animation.frames as usize || animation.tracks.len() > 8192 {
        return Err("frame or track count out of range".into());
    }
    let mut local = frame;
    let mut chosen = None;
    for (i, &n) in animation.sequence_frames.iter().enumerate() {
        if local < n as usize {
            chosen = Some((i, local));
            break;
        }
        local = local
            .checked_sub((n as usize).checked_sub(1).ok_or("empty sequence")?)
            .ok_or("invalid sequence")?;
    }
    let (which, local) = chosen.ok_or("frame not in a sequence")?;
    let seq = *animation
        .sequence_offsets
        .get(which)
        .ok_or("missing sequence")?;
    let r = Reader(bytes);
    r.bytes(seq, 32)?;
    let data = seq.checked_add(32).ok_or("sequence offset overflow")?;
    let frame_off = r.u32(seq + 12)? as usize;
    let root_off = r.u32(seq + 16)? as usize;
    let nframes = r.u16(seq + 22)? as usize;
    let frame_len = r.u16(seq + 24)? as usize;
    if nframes != animation.sequence_frames[which] as usize || local >= nframes {
        return Err("sequence frame count changed".into());
    }
    let frame_start = data.checked_add(frame_off).ok_or("frame offset overflow")?;
    let frame_bytes = nframes
        .checked_mul(frame_len)
        .ok_or("frame size overflow")?;
    let list = frame_start
        .checked_add(frame_bytes)
        .ok_or("channel offset overflow")?;
    let end = seq.checked_add(root_off).ok_or("root offset overflow")?;
    if list > end || end > bytes.len() {
        return Err("invalid channel bounds".into());
    }
    r.bytes(frame_start, frame_bytes)?;
    r.bytes(list, 22)?;
    let mut cursor = list + 22;
    let mut lists: Vec<Vec<(usize, usize)>> = Vec::with_capacity(11);
    for kind in 0..11 {
        let count = r.u16(list + 2 * kind)? as usize;
        if count > animation.tracks.len().saturating_mul(4) {
            return Err("too many channels".into());
        }
        let padded = count.checked_add(3).ok_or("channel count overflow")? / 4 * 8;
        r.bytes(cursor, padded)?;
        let mut row = Vec::with_capacity(count);
        for i in 0..count {
            let entry = r.u16(cursor + 2 * i)? as usize;
            let track = entry >> 2;
            let component = entry & 3;
            if track >= animation.tracks.len() {
                return Err("channel track out of range".into());
            }
            row.push((track, component));
        }
        lists.push(row);
        cursor = cursor.checked_add(padded).ok_or("channel list overflow")?;
    }
    if cursor != end {
        return Err("channel list size mismatch".into());
    }
    for k in [3usize, 6, 9] {
        if !lists[k].is_empty() {
            return Err(format!("unsupported channel type {k}"));
        }
    }
    let mut values = vec![[None; 4]; animation.tracks.len()];
    let mut static_at = data;
    for kind in [0usize, 1] {
        for &(track, _) in &lists[kind] {
            if static_at.checked_add(12).ok_or("static overflow")? > frame_start {
                return Err("truncated static vector".into());
            }
            let v = [
                finite(r.f32(static_at)?)?,
                finite(r.f32(static_at + 4)?)?,
                finite(r.f32(static_at + 8)?)?,
            ];
            static_at += 12;
            for i in 0..3 {
                values[track][i] = Some(v[i]);
            }
            if kind == 0 {
                let rest = 1.0 - v.iter().map(|x| x * x).sum::<f32>();
                if rest < -0.001 {
                    return Err("invalid static quaternion".into());
                }
                values[track][3] = Some(rest.max(0.0).sqrt());
            }
        }
    }
    for &(track, component) in &lists[2] {
        if static_at.checked_add(4).ok_or("static overflow")? > frame_start {
            return Err("truncated static float".into());
        }
        values[track][component] = Some(finite(r.f32(static_at)?)?);
        static_at += 4;
    }
    let frame_begin = frame_start
        .checked_add(local.checked_mul(frame_len).ok_or("frame overflow")?)
        .ok_or("frame overflow")?;
    let frame_data = r.bytes(frame_begin, frame_len)?;
    let mut frame_bit = 0usize;
    for &(track, component) in &lists[4] {
        if static_at.checked_add(12).ok_or("static overflow")? > frame_start {
            return Err("truncated quantization data".into());
        }
        let n = r.u32(static_at)? as usize;
        let scale = finite(r.f32(static_at + 4)?)?;
        let base = finite(r.f32(static_at + 8)?)?;
        static_at += 12;
        if n == 0 || n > 24 {
            return Err("invalid quantization width".into());
        }
        let value = bits(frame_data, frame_bit, n)?;
        frame_bit += n;
        values[track][component] = Some(finite(value as f32 * scale + base)?);
    }
    for &(track, component) in &lists[5] {
        if static_at.checked_add(20).ok_or("static overflow")? > frame_start {
            return Err("truncated indirect quantization data".into());
        }
        let index_bits = r.u32(static_at)? as usize;
        let value_bits = r.u32(static_at + 4)? as usize;
        let ints = r.u32(static_at + 8)? as usize;
        let scale = finite(r.f32(static_at + 12)?)?;
        let base = finite(r.f32(static_at + 16)?)?;
        if index_bits == 0 || index_bits > 24 || value_bits == 0 || value_bits > 24 {
            return Err("invalid indirect quantization width".into());
        }
        let table_bytes = ints.checked_mul(4).ok_or("indirect table overflow")?;
        let table_at = static_at.checked_add(20).ok_or("indirect table overflow")?;
        let end = table_at
            .checked_add(table_bytes)
            .ok_or("indirect table overflow")?;
        if end > frame_start {
            return Err("truncated indirect table".into());
        }
        let index = bits(frame_data, frame_bit, index_bits)? as usize;
        frame_bit = frame_bit
            .checked_add(index_bits)
            .ok_or("frame bit overflow")?;
        let value_at = index
            .checked_mul(value_bits)
            .ok_or("indirect index overflow")?;
        let value = bits(r.bytes(table_at, table_bytes)?, value_at, value_bits)?;
        values[track][component] = Some(finite(value as f32 * scale + base)?);
        static_at = end;
    }
    for &(track, component) in &lists[10] {
        if static_at.checked_add(16).ok_or("static overflow")? > frame_start {
            return Err("truncated incremental header".into());
        }
        let size = (r.u32(static_at)? as usize)
            .checked_mul(4)
            .ok_or("incremental size overflow")?;
        let end_static = static_at
            .checked_add(size)
            .ok_or("incremental size overflow")?;
        if size < 16 || end_static > frame_start {
            return Err("invalid incremental block".into());
        }
        let packing = r.u32(static_at + 4)?;
        let scale = finite(r.f32(static_at + 8)?)?;
        let base = finite(r.f32(static_at + 12)?)?;
        let source = r.bytes(static_at + 16, size - 16)?;
        let offset_bits = (packing & 255) as usize;
        let value_bits = ((packing >> 8) & 255) as usize;
        if offset_bits > 24 || value_bits > 24 {
            return Err("invalid incremental widths".into());
        }
        let chunks = (nframes + 63) / 64;
        let mut pos = 0usize;
        let mut offsets = Vec::with_capacity(chunks);
        let mut starts = Vec::with_capacity(chunks);
        for _ in 0..chunks {
            offsets.push(bits(source, pos, offset_bits)? as usize);
            pos += offset_bits;
        }
        for _ in 0..chunks {
            starts.push(bits(source, pos, value_bits)? as i64);
            pos += value_bits;
        }
        let mut widths = Vec::with_capacity(chunks);
        for chunk in 0..chunks {
            let nf = (nframes - chunk * 64).min(64);
            // Full chunks include the transition to the next chunk's start;
            // the last chunk only stores differences for its remaining frames.
            let groups = if chunk + 1 == chunks {
                (nf - 1 + 7) / 8
            } else {
                8
            };
            let mut row = Vec::with_capacity(groups);
            for _ in 0..groups {
                let mut width = 0usize;
                while bits(source, pos, 1)? == 0 {
                    pos += 1;
                    width += 1;
                    if width > 31 {
                        return Err("invalid unary width".into());
                    }
                }
                pos += 1;
                row.push(width);
            }
            widths.push(row);
        }
        for i in 1..chunks {
            if offsets[i] != offsets[i - 1] + widths[i - 1].iter().sum::<usize>() {
                return Err("incremental offsets do not match".into());
            }
        }
        let lane_start = pos.checked_add(31).ok_or("lane offset overflow")? / 32 * 4;
        let widths_total = widths.iter().flatten().sum::<usize>();
        let lane_size = widths_total.checked_add(31).ok_or("lane size overflow")? / 32 * 32;
        if source.len().checked_sub(lane_start) != Some(lane_size) {
            return Err("incremental lane size mismatch".into());
        }
        let chunk = local / 64;
        let frame_in_chunk = local % 64;
        let mut v = starts[chunk];
        let mut velocity = 0i64;
        let mut positions = [offsets[chunk]; 8];
        for f in 1..=frame_in_chunk {
            let lane = (f - 1) % 8;
            let width = widths[chunk][(f - 1) / 8];
            let mut raw = 0u32;
            for k in 0..width {
                let bit = positions[lane] + k;
                let byte = lane_start
                    .checked_add((bit / 32).checked_mul(32).ok_or("lane overflow")?)
                    .and_then(|a| a.checked_add(lane * 4 + (bit % 32) / 8))
                    .ok_or("lane overflow")?;
                let b = *source.get(byte).ok_or("truncated lane")?;
                raw |= (((b >> (bit % 8)) & 1) as u32) << k;
            }
            positions[lane] += width;
            let delta = if raw & 1 == 1 {
                -((raw as i64 + 1) / 2)
            } else {
                (raw / 2) as i64
            };
            velocity = velocity.checked_add(delta).ok_or("incremental overflow")?;
            v = v.checked_add(velocity).ok_or("incremental overflow")?;
        }
        values[track][component] = Some(finite(v as f32 * scale + base)?);
        static_at = end_static;
    }
    if static_at != frame_start {
        return Err("static channel size mismatch".into());
    }
    for &(track, missing) in &lists[7] {
        let a = values[track];
        let vals = [
            a[0].ok_or("missing quaternion component")?,
            a[1].ok_or("missing quaternion component")?,
            a[2].ok_or("missing quaternion component")?,
        ];
        let rem = 1.0 - vals.iter().map(|x| x * x).sum::<f32>();
        if rem < -0.01 {
            return Err("invalid quaternion".into());
        }
        let mut q = [0.0; 4];
        let mut k = 0;
        for (i, v) in q.iter_mut().enumerate() {
            if i == missing {
                *v = rem.max(0.0).sqrt();
            } else {
                *v = vals[k];
                k += 1;
            }
        }
        if rem < 0.0 {
            let norm = q.iter().map(|x| x * x).sum::<f32>().sqrt();
            for v in &mut q {
                *v /= norm;
            }
        }
        values[track] = q.map(Some);
    }
    for &(track, _) in &lists[8] {
        let q = values[track];
        let v = [
            q[0].ok_or("missing quaternion")?,
            q[1].ok_or("missing quaternion")?,
            q[2].ok_or("missing quaternion")?,
            q[3].ok_or("missing quaternion")?,
        ];
        let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        if !norm.is_finite() || norm < 1e-12 {
            return Err("invalid quaternion".into());
        }
        values[track] = v.map(|x| Some(x / norm));
    }
    Ok(Frame { values })
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::animation::Track;
    fn put16(b: &mut [u8], at: usize, v: u16) {
        b[at..at + 2].copy_from_slice(&v.to_le_bytes());
    }
    fn put32(b: &mut [u8], at: usize, v: u32) {
        b[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }
    fn animation() -> Animation {
        Animation {
            key: 0,
            name: "test".into(),
            frames: 2,
            duration: 1.,
            tracks: vec![Track {
                bone: 1,
                kind: 2,
                flags: 0,
            }],
            sequence_frames: vec![2],
            sequence_offsets: vec![0],
        }
    }
    #[test]
    fn quantized_channel_reads_per_frame_and_checks_bounds() {
        let mut b = vec![0; 82];
        put32(&mut b, 12, 12);
        put32(&mut b, 16, 82);
        put16(&mut b, 22, 2);
        put16(&mut b, 24, 4);
        put32(&mut b, 32, 2);
        put32(&mut b, 36, 0.5f32.to_bits());
        put32(&mut b, 40, (-1f32).to_bits());
        b[48] = 3;
        put16(&mut b, 52 + 4 * 2, 1);
        let a = animation();
        assert_eq!(frame(&b, &a, 0).unwrap().values[0][0], Some(-1.));
        assert_eq!(frame(&b, &a, 1).unwrap().values[0][0], Some(0.5));
        assert!(frame(&b, &a, 2).is_err());
        assert!(frame(&b[..80], &a, 1).is_err());
    }
    #[test]
    fn chooses_next_sequence_without_repeating_overlap() {
        let mut block = vec![0; 82];
        put32(&mut block, 12, 12);
        put32(&mut block, 16, 82);
        put16(&mut block, 22, 2);
        put16(&mut block, 24, 4);
        put32(&mut block, 32, 2);
        put32(&mut block, 36, 0.5f32.to_bits());
        put32(&mut block, 40, (-1f32).to_bits());
        block[48] = 3;
        put16(&mut block, 52 + 4 * 2, 1);
        let mut bytes = block.clone();
        bytes.extend(&block);
        bytes[82 + 48] = 2;
        let mut a = animation();
        a.frames = 3;
        a.sequence_frames = vec![2, 2];
        a.sequence_offsets = vec![0, 82];
        assert_eq!(frame(&bytes, &a, 1).unwrap().values[0][0], Some(0.5));
        assert_eq!(frame(&bytes, &a, 2).unwrap().values[0][0], Some(0.));
    }
    #[test]
    fn indirect_quantization_reads_indexed_values() {
        let mut b = vec![0; 94];
        put32(&mut b, 12, 24);
        put32(&mut b, 16, 94);
        put16(&mut b, 22, 2);
        put16(&mut b, 24, 4);
        put32(&mut b, 32, 2);
        put32(&mut b, 36, 3);
        put32(&mut b, 40, 1);
        put32(&mut b, 44, 0.5f32.to_bits());
        put32(&mut b, 48, (-1f32).to_bits());
        put32(&mut b, 52, 1 | (3 << 3) | (6 << 6) | (7 << 9));
        b[56] = 1;
        b[60] = 2;
        put16(&mut b, 64 + 5 * 2, 1);
        let a = animation();
        assert_eq!(frame(&b, &a, 0).unwrap().values[0][0], Some(0.5));
        assert_eq!(frame(&b, &a, 1).unwrap().values[0][0], Some(2.));
        put32(&mut b, 40, 0);
        assert!(frame(&b, &a, 1).is_err());
    }
    #[test]
    fn eight_lane_incremental_channel_reads_values() {
        let mut b = vec![0; 114];
        put32(&mut b, 12, 52);
        put32(&mut b, 16, 114);
        put16(&mut b, 22, 2);
        put32(&mut b, 32, 13);
        put32(&mut b, 36, 0x201);
        put32(&mut b, 40, 0.5f32.to_bits());
        b[48] = 0b0010_0010;
        b[52] = 2;
        put16(&mut b, 84 + 10 * 2, 1);
        let a = animation();
        assert_eq!(frame(&b, &a, 0).unwrap().values[0][0], Some(0.5));
        assert_eq!(frame(&b, &a, 1).unwrap().values[0][0], Some(1.));
        b[52] = 0;
        assert_eq!(frame(&b, &a, 1).unwrap().values[0][0], Some(0.5));
    }
}
