use bytes::Bytes;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum AudioCodec {
    /// G.711 μ-law (native on Wyze Cam v3, directly supported by WebRTC)
    Pcmu,
    /// G.711 A-law (native on some Wyze Cam v3 firmwares)
    Pcma,
    /// Signed 16-bit little-endian PCM
    Pcm16Le,
    /// AAC (native on Wyze Cam v4 TUTK/RTSP)
    Aac,
    /// Opus (native on Wyze Cam v4 KVS WebRTC)
    Opus,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct AudioFrame {
    pub codec: AudioCodec,
    pub sample_rate: u32,
    pub data: Bytes,
    pub duration_ms: u32,
}

/// Convert a single 16-bit linear PCM sample into an 8-bit G.711 μ-law (PCMU) byte.
/// Used to normalize raw PCM from Wyze Cam v3 directly into WebRTC-native PCMU.
pub fn pcm16_to_ulaw(sample: i16) -> u8 {
    const BIAS: i32 = 0x84;
    const CLIP: i32 = 32635;

    let mut s = sample as i32;
    let sign = if s < 0 {
        s = -s;
        0x80u8
    } else {
        0x00u8
    };
    if s > CLIP {
        s = CLIP;
    }
    s += BIAS;

    let mut exponent = 7u8;
    let mut mask = 0x4000;
    while exponent > 0 && (s & mask) == 0 {
        exponent -= 1;
        mask >>= 1;
    }
    let mantissa = ((s >> (exponent + 3)) & 0x0F) as u8;
    !(sign | (exponent << 4) | mantissa)
}

/// Convert a buffer of signed 16-bit little-endian PCM samples to G.711 μ-law (PCMU).
pub fn pcm16le_buf_to_pcmu(pcm: &[u8]) -> Bytes {
    let mut out = Vec::with_capacity(pcm.len() / 2);
    for &[lo, hi] in pcm.as_chunks::<2>().0 {
        let sample = i16::from_le_bytes([lo, hi]);
        out.push(pcm16_to_ulaw(sample));
    }
    Bytes::from(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_silence_to_ulaw_ff() {
        assert_eq!(pcm16_to_ulaw(0), 0xFF);
        let buf = pcm16le_buf_to_pcmu(&[0, 0, 0, 0]);
        assert_eq!(buf.as_ref(), &[0xFF, 0xFF]);
    }
}
