//! H.264 bitstream framing helpers.
//!
//! Platform-independent so they can be tested anywhere. The clients' WebCodecs
//! decoders are fed Annex-B: VideoToolbox (macOS) emits AVCC, which is
//! rewritten; Media Foundation (Windows) emits Annex-B, which is inspected for
//! its parameter sets and IDR slices.

/// Annex-B start code.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub const START_CODE: [u8; 4] = [0, 0, 0, 1];

/// Rewrite AVCC framing — every NAL unit preceded by its length as a
/// `prefix`-byte big-endian integer — as Annex-B, every NAL unit preceded by a
/// start code. Appends to `out`. Stops at the first length that is zero or
/// runs past the end, rather than emitting a corrupt unit.
///
/// The NAL payloads are copied unchanged: both framings carry the same
/// emulation-prevention bytes, so only the separators differ.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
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

/// The NAL units of an Annex-B stream, start codes (3 or 4 bytes) removed.
/// Anything before the first start code is skipped.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn nal_units(annexb: &[u8]) -> Vec<&[u8]> {
    // Positions just past each start code.
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= annexb.len() {
        if annexb[i] == 0 && annexb[i + 1] == 0 && annexb[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::with_capacity(starts.len());
    for (k, &s) in starts.iter().enumerate() {
        let mut end = starts.get(k + 1).map_or(annexb.len(), |&n| n - 3);
        // A 4-byte start code's leading zero belongs to the separator.
        if k + 1 < starts.len() && end > s && annexb[end - 1] == 0 {
            end -= 1;
        }
        if end > s {
            out.push(&annexb[s..end]);
        }
    }
    out
}

/// `nal_unit_type` of a NAL unit: 5 is an IDR slice, 7 an SPS, 8 a PPS.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn nal_type(nal: &[u8]) -> u8 {
    nal.first().map_or(0, |b| b & 0x1F)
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
    fn splits_annexb_with_both_start_code_lengths() {
        let s = [0, 0, 0, 1, 0x67, 0x64, 0, 0, 1, 0x68, 0xEE, 0, 0, 0, 1, 0x65, 0x88, 0x00];
        let units = nal_units(&s);
        assert_eq!(units, vec![&[0x67, 0x64][..], &[0x68, 0xEE][..], &[0x65, 0x88, 0x00][..]]);
        assert_eq!(units.iter().map(|u| nal_type(u)).collect::<Vec<_>>(), [7, 8, 5]);
        // Junk before the first start code, and no start code at all.
        assert_eq!(nal_units(&[9, 9, 0, 0, 1, 0x41]), vec![&[0x41][..]]);
        assert!(nal_units(&[0x65, 1, 2]).is_empty());
        assert!(nal_units(&[]).is_empty());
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
