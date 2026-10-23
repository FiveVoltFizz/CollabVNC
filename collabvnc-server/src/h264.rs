//! H.264 bitstream framing helpers.
//!
//! Platform-independent so they can be tested anywhere, although only the
//! macOS hardware encoder needs them: VideoToolbox emits AVCC, and the clients'
//! WebCodecs decoders are fed Annex-B.

/// Annex-B start code.
pub const START_CODE: [u8; 4] = [0, 0, 0, 1];

/// Rewrite AVCC framing — every NAL unit preceded by its length as a
/// `prefix`-byte big-endian integer — as Annex-B, every NAL unit preceded by a
/// start code. Appends to `out`. Stops at the first length that is zero or
/// runs past the end, rather than emitting a corrupt unit.
///
/// The NAL payloads are copied unchanged: both framings carry the same
/// emulation-prevention bytes, so only the separators differ.
pub fn avcc_to_annexb(avcc: &[u8], prefix: usize, out: &mut Vec<u8>) {
    let n = prefix.clamp(1, 4);
    let mut i = 0;
    while i + n <= avcc.len() {
        let len = avcc[i..i + n].iter().fold(0usize, |acc, &b| (acc << 8) | b as usize);
        i += n;
        if len == 0 || len > avcc.len() - i {
            break;
        }
        out.extend_from_slice(&START_CODE);
        out.extend_from_slice(&avcc[i..i + len]);
        i += len;
    }
}

/// The `avc1.PPCCLL` codec string WebCodecs wants, from an SPS NAL unit: the
/// bytes after the NAL header are profile_idc, the constraint flags, and
/// level_idc.
pub fn codec_string(sps: &[u8]) -> Option<String> {
    (sps.len() >= 4).then(|| format!("avc1.{:02X}{:02X}{:02X}", sps[1], sps[2], sps[3]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn annexb(avcc: &[u8], prefix: usize) -> Vec<u8> {
        let mut out = Vec::new();
        avcc_to_annexb(avcc, prefix, &mut out);
        out
    }

    #[test]
    fn rewrites_one_unit() {
        let avcc = [0, 0, 0, 3, 0x65, 0xAA, 0xBB];
        assert_eq!(annexb(&avcc, 4), [0, 0, 0, 1, 0x65, 0xAA, 0xBB]);
    }

    #[test]
    fn rewrites_several_units_in_order() {
        let avcc = [0, 0, 0, 2, 0x06, 0x01, 0, 0, 0, 3, 0x65, 0x02, 0x03];
        assert_eq!(annexb(&avcc, 4), [0, 0, 0, 1, 0x06, 0x01, 0, 0, 0, 1, 0x65, 0x02, 0x03]);
    }

    #[test]
    fn honours_shorter_length_prefixes() {
        // VideoToolbox can use 1-, 2- or 4-byte lengths; the format
        // description says which.
        assert_eq!(annexb(&[0, 2, 0x41, 0x9A], 2), [0, 0, 0, 1, 0x41, 0x9A]);
        assert_eq!(annexb(&[1, 0x41], 1), [0, 0, 0, 1, 0x41]);
    }

    #[test]
    fn multi_byte_lengths_are_big_endian() {
        let mut avcc = vec![0, 0, 0x01, 0x02]; // 258 bytes
        avcc.extend(std::iter::repeat(0x11).take(258));
        let out = annexb(&avcc, 4);
        assert_eq!(out.len(), 4 + 258);
        assert!(out[4..].iter().all(|&b| b == 0x11));
    }

    #[test]
    fn stops_at_a_length_past_the_end() {
        // First unit is fine; the second claims 9 bytes but only 2 remain.
        let avcc = [0, 0, 0, 1, 0x09, 0, 0, 0, 9, 0x65, 0x01];
        assert_eq!(annexb(&avcc, 4), [0, 0, 0, 1, 0x09]);
    }

    #[test]
    fn stops_at_a_zero_length_and_tolerates_junk() {
        assert_eq!(annexb(&[0, 0, 0, 0, 0x65], 4), Vec::<u8>::new());
        assert_eq!(annexb(&[], 4), Vec::<u8>::new());
        assert_eq!(annexb(&[0, 0], 4), Vec::<u8>::new()); // shorter than a prefix
        // A length that would overflow `i + len` on a careless implementation.
        assert_eq!(annexb(&[0xFF, 0xFF, 0xFF, 0xFF, 0x65], 4), Vec::<u8>::new());
    }

    #[test]
    fn codec_string_from_sps() {
        // Constrained High (profile 100 + constraint_set4/5) @ level 3.1.
        assert_eq!(codec_string(&[0x67, 0x64, 0x0C, 0x1F, 0xAC]).as_deref(), Some("avc1.640C1F"));
        // Constrained Baseline @ 5.1 — the old hard-coded default.
        assert_eq!(codec_string(&[0x67, 0x42, 0xE0, 0x33]).as_deref(), Some("avc1.42E033"));
        assert_eq!(codec_string(&[0x67, 0x42]), None);
    }
}
