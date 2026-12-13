use bytes::{BufMut, Bytes, BytesMut};

#[allow(dead_code)]
pub const NAL_TYPE_SLICE: u8 = 1;
pub const NAL_TYPE_IDR: u8 = 5;
#[allow(dead_code)]
pub const NAL_TYPE_SEI: u8 = 6;
pub const NAL_TYPE_SPS: u8 = 7;
pub const NAL_TYPE_PPS: u8 = 8;

/// Split an Annex-B byte buffer into individual NAL unit payloads (without start codes).
pub fn split_annex_b(data: &[u8]) -> Vec<&[u8]> {
    let mut positions = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if i + 4 <= data.len()
            && data[i] == 0
            && data[i + 1] == 0
            && data[i + 2] == 0
            && data[i + 3] == 1
        {
            positions.push((i, 4usize));
            i += 4;
        } else if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            positions.push((i, 3usize));
            i += 3;
        } else {
            i += 1;
        }
    }

    let mut nalus = Vec::with_capacity(positions.len());
    for idx in 0..positions.len() {
        let start = positions[idx].0 + positions[idx].1;
        let end = if idx + 1 < positions.len() {
            positions[idx + 1].0
        } else {
            data.len()
        };
        if start < end {
            nalus.push(&data[start..end]);
        }
    }
    nalus
}

/// Convert 4-byte length-prefixed AVCC NAL units (e.g. from RTSP/MP4) to Annex-B.
pub fn avcc_to_annex_b(avcc: &[u8]) -> Bytes {
    let mut out = BytesMut::with_capacity(avcc.len() + 16);
    let mut offset = 0;
    while offset + 4 <= avcc.len() {
        let len = u32::from_be_bytes([
            avcc[offset],
            avcc[offset + 1],
            avcc[offset + 2],
            avcc[offset + 3],
        ]) as usize;
        offset += 4;
        if offset + len > avcc.len() {
            break;
        }
        out.put_slice(&[0, 0, 0, 1]);
        out.put_slice(&avcc[offset..offset + len]);
        offset += len;
    }
    out.freeze()
}

/// Parse AVCDecoderConfigurationRecord (from RTSP SDP `extra_data`) into (SPS, PPS).
pub fn parse_avc_config_record(record: &[u8]) -> (Option<Bytes>, Option<Bytes>) {
    // ISO/IEC 14496-15 AVCDecoderConfigurationRecord:
    // byte 0: version (1), bytes 1..4: profile/compat/level, byte 4: lengthSizeMinusOne
    // byte 5: numOfSequenceParameterSets (low 5 bits)
    if record.len() < 7 || record[0] != 1 {
        return (None, None);
    }
    let mut pos = 5;
    let num_sps = (record[pos] & 0x1F) as usize;
    pos += 1;

    let mut sps = None;
    for _ in 0..num_sps {
        if pos + 2 > record.len() {
            return (sps, None);
        }
        let len = u16::from_be_bytes([record[pos], record[pos + 1]]) as usize;
        pos += 2;
        if pos + len > record.len() {
            return (sps, None);
        }
        if sps.is_none() {
            sps = Some(Bytes::copy_from_slice(&record[pos..pos + len]));
        }
        pos += len;
    }

    if pos >= record.len() {
        return (sps, None);
    }
    let num_pps = record[pos] as usize;
    pos += 1;

    let mut pps = None;
    for _ in 0..num_pps {
        if pos + 2 > record.len() {
            return (sps, pps);
        }
        let len = u16::from_be_bytes([record[pos], record[pos + 1]]) as usize;
        pos += 2;
        if pos + len > record.len() {
            return (sps, pps);
        }
        if pps.is_none() {
            pps = Some(Bytes::copy_from_slice(&record[pos..pos + len]));
        }
        pos += len;
    }

    (sps, pps)
}

pub fn nal_unit_type(nalu: &[u8]) -> u8 {
    nalu.first().map(|b| b & 0x1F).unwrap_or(0)
}

/// Tracks the latest SPS/PPS NAL units so keyframes always carry decoder parameters
/// for newly attached WebRTC / MSE browser viewers.
#[derive(Debug, Default, Clone)]
pub struct H264StreamState {
    pub sps: Option<Bytes>,
    pub pps: Option<Bytes>,
}

impl H264StreamState {
    pub fn set_params(&mut self, sps: Option<Bytes>, pps: Option<Bytes>) {
        if sps.is_some() {
            self.sps = sps;
        }
        if pps.is_some() {
            self.pps = pps;
        }
    }

    /// Inspect an Annex-B frame, update cached SPS/PPS, and return `(normalized_annex_b, is_keyframe)`.
    /// If the frame contains an IDR slice without inline SPS/PPS, prepends cached SPS/PPS.
    pub fn process_annex_b(&mut self, data: &[u8]) -> (Bytes, bool) {
        let nalus = split_annex_b(data);
        let mut has_sps = false;
        let mut has_pps = false;
        let mut is_keyframe = false;

        for nalu in &nalus {
            match nal_unit_type(nalu) {
                NAL_TYPE_SPS => {
                    self.sps = Some(Bytes::copy_from_slice(nalu));
                    has_sps = true;
                }
                NAL_TYPE_PPS => {
                    self.pps = Some(Bytes::copy_from_slice(nalu));
                    has_pps = true;
                }
                NAL_TYPE_IDR => {
                    is_keyframe = true;
                }
                _ => {}
            }
        }

        if is_keyframe && (!has_sps || !has_pps) {
            let mut out = BytesMut::with_capacity(data.len() + 64);
            if !has_sps {
                if let Some(sps) = &self.sps {
                    out.put_slice(&[0, 0, 0, 1]);
                    out.put_slice(sps);
                }
            }
            if !has_pps {
                if let Some(pps) = &self.pps {
                    out.put_slice(&[0, 0, 0, 1]);
                    out.put_slice(pps);
                }
            }
            out.put_slice(data);
            return (out.freeze(), true);
        }

        (Bytes::copy_from_slice(data), is_keyframe)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_annex_b_and_injects_sps_pps_on_idr() {
        let mut state = H264StreamState::default();
        // Frame 1: SPS + PPS
        let param_frame = [
            0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1e, // SPS
            0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80, // PPS
        ];
        let (_, kf1) = state.process_annex_b(&param_frame);
        assert!(!kf1);
        assert!(state.sps.is_some());
        assert!(state.pps.is_some());

        // Frame 2: bare IDR
        let idr_frame = [0, 0, 0, 1, 0x65, 0x88, 0x84, 0x21];
        let (out, kf2) = state.process_annex_b(&idr_frame);
        assert!(kf2);
        let nalus = split_annex_b(&out);
        assert_eq!(nalus.len(), 3);
        assert_eq!(nal_unit_type(nalus[0]), NAL_TYPE_SPS);
        assert_eq!(nal_unit_type(nalus[1]), NAL_TYPE_PPS);
        assert_eq!(nal_unit_type(nalus[2]), NAL_TYPE_IDR);
    }

    #[test]
    fn converts_avcc_to_annex_b() {
        let avcc = [0, 0, 0, 3, 0x65, 0x11, 0x22, 0, 0, 0, 2, 0x41, 0x33];
        let annex = avcc_to_annex_b(&avcc);
        let nalus = split_annex_b(&annex);
        assert_eq!(nalus.len(), 2);
        assert_eq!(nalus[0], &[0x65, 0x11, 0x22]);
        assert_eq!(nalus[1], &[0x41, 0x33]);
    }
}
