//! Splitting of an H.264 Annex-B byte stream into access units.

use bytes::Bytes;

/// One H.264 access unit, including its start codes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessUnit {
    /// True when the unit contains an IDR slice (NAL type 5).
    pub key: bool,
    pub data: Bytes,
}

/// Splits an Annex-B stream at access unit delimiters (NAL type 9).
///
/// Bytes before the first delimiter belong to the first unit. Concatenating
/// the returned units reproduces the input exactly.
pub fn split_access_units(stream: &[u8]) -> Vec<AccessUnit> {
    // (start of start code incl. optional leading zero byte, NAL type)
    let mut nals: Vec<(usize, u8)> = Vec::new();
    let mut i = 0;
    while i + 3 < stream.len() {
        if stream[i] == 0 && stream[i + 1] == 0 && stream[i + 2] == 1 {
            let start = if i > 0 && stream[i - 1] == 0 { i - 1 } else { i };
            nals.push((start, stream[i + 3] & 0x1f));
            i += 3;
        } else {
            i += 1;
        }
    }

    let mut bounds: Vec<usize> = nals.iter().filter(|(_, t)| *t == 9).map(|(s, _)| *s).collect();
    if bounds.is_empty() {
        return Vec::new();
    }
    bounds[0] = 0;
    bounds.push(stream.len());

    bounds
        .windows(2)
        .map(|w| {
            let key = nals.iter().any(|(s, t)| *t == 5 && *s >= w[0] && *s < w[1]);
            AccessUnit { key, data: Bytes::copy_from_slice(&stream[w[0]..w[1]]) }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    const AUD: [u8; 6] = [0, 0, 0, 1, 0x09, 0xF0];

    fn nal_types(data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut i = 0;
        while i + 3 < data.len() {
            if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
                out.push(data[i + 3] & 0x1f);
                i += 3;
            } else {
                i += 1;
            }
        }
        out
    }

    #[test]
    fn splits_on_access_unit_delimiters() {
        let s: Vec<u8> = [
            &AUD[..],
            &[0u8, 0, 0, 1, 0x67, 1, 2][..],
            &[0u8, 0, 1, 0x68, 3][..],
            &[0u8, 0, 1, 0x65, 4, 5][..],
            &AUD[..],
            &[0u8, 0, 1, 0x41, 6][..],
        ]
        .concat();
        let aus = split_access_units(&s);
        assert_eq!(aus.len(), 2);
        assert!(aus[0].key && !aus[1].key);
        assert_eq!([&aus[0].data[..], &aus[1].data[..]].concat(), s);
    }

    #[test]
    fn clip_240p_has_60_units_with_idr_every_15() {
        let bytes = std::fs::read(crate::testdata("clip-240p.h264")).unwrap();
        let aus = split_access_units(&bytes);
        assert_eq!(aus.len(), 60);
        let keys: Vec<usize> = aus.iter().enumerate().filter(|(_, a)| a.key).map(|(i, _)| i).collect();
        assert_eq!(keys, vec![0, 15, 30, 45]);
        assert!(aus.iter().all(|a| a.data.starts_with(&[0, 0, 0, 1, 0x09]) || a.data.starts_with(&[0, 0, 1, 0x09])));
        let concat: Vec<u8> = aus.iter().flat_map(|a| a.data.iter().copied()).collect();
        assert_eq!(concat, bytes);
    }

    #[test]
    fn keyframes_carry_sps_and_pps() {
        let aus = split_access_units(&std::fs::read(crate::testdata("clip-360p.h264")).unwrap());
        assert_eq!(aus.len(), 30);
        for a in aus.iter().filter(|a| a.key) {
            assert!(nal_types(&a.data).contains(&7) && nal_types(&a.data).contains(&8));
        }
    }
}
