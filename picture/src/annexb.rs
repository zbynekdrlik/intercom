//! Cutting a recorded H.264 file into its pictures (for `intercom-picture-clip`).

/// The type of an access unit's NAL.
const SLICE: u8 = 1;
const KEY_SLICE: u8 = 5;

/// One picture of a file: its bytes with start codes, and whether it is a key picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unit {
    pub key: bool,
    pub data: Vec<u8>,
}

/// The file's pictures. For streams of one slice a picture: what stands before a slice (SPS, PPS,
/// SEI) belongs to it.
pub fn units(file: &[u8]) -> Vec<Unit> {
    let mut starts = Vec::new();
    let mut at = 0;
    while at + 3 <= file.len() {
        if file[at..at + 3] == [0, 0, 1] {
            // the longer start code's first zero belongs to it
            let from = if at > 0 && file[at - 1] == 0 {
                at - 1
            } else {
                at
            };
            starts.push((from, at + 3));
            at += 3;
        } else {
            at += 1;
        }
    }
    let mut out = Vec::new();
    let mut open = Vec::new();
    for (i, &(from, body)) in starts.iter().enumerate() {
        let end = starts.get(i + 1).map_or(file.len(), |s| s.0);
        let kind = file.get(body).map_or(0, |b| b & 0x1f);
        open.extend_from_slice(&file[from..end]);
        if kind == SLICE || kind == KEY_SLICE {
            out.push(Unit {
                key: kind == KEY_SLICE,
                data: std::mem::take(&mut open),
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_cut_before_what_leads_each_slice() {
        let sps = [0, 0, 0, 1, 0x67, 1];
        let pps = [0, 0, 0, 1, 0x68, 2];
        let key = [0, 0, 1, 0x65, 3];
        let p = [0, 0, 0, 1, 0x41, 4, 0, 0];
        let file = [&sps[..], &pps, &key, &p, &sps, &pps, &key].concat();
        let got = units(&file);
        let first = [&sps[..], &pps, &key].concat();
        assert_eq!(got.len(), 3);
        assert_eq!((got[0].key, &got[0].data), (true, &first));
        assert!(!got[1].key);
        assert_eq!(got[1].data[4], 0x41);
        assert!(got[2].key);
        let all: Vec<u8> = got.into_iter().flat_map(|u| u.data).collect();
        assert_eq!(all, file);
    }

    #[test]
    fn a_file_without_a_picture_has_none() {
        assert!(units(b"").is_empty());
        assert!(units(&[0, 0, 0, 1, 0x67, 1]).is_empty());
    }
}
