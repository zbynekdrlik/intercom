//! What goes over the socket.
//!
//! Program to hub: messages of a [`HEADER_LEN`]-byte header (little endian) and a payload.
//!
//! | bytes | what |
//! |---|---|
//! | 0..4 | [`MAGIC`] |
//! | 4 | kind: 1 = a picture, 2 = the status |
//! | 5 | 1 = a key picture |
//! | 6..8 | 0 |
//! | 8..12 | the payload's length |
//! | 12..20 | the picture's number in this stream |
//! | 20..28 | the picture's grid time, ns |
//!
//! A picture's payload is H.264 with start codes (Annex B); a status is JSON ([`Status`]).
//! Hub to program: one byte per [`Wish`].

use serde::{Deserialize, Serialize};

/// Changes with every change of the format: the two programs come in one package.
pub const MAGIC: [u8; 4] = *b"ICP1";
pub const HEADER_LEN: usize = 28;
/// More than a picture at our rate can take; a longer one means the stream is out of step.
pub const MAX_PAYLOAD: usize = 4 * 1024 * 1024;

const KIND_PICTURE: u8 = 1;
const KIND_STATUS: u8 = 2;

/// One finished picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    pub key: bool,
    /// +1 for each picture of one encoder. After a step of more than 1 only a key picture helps.
    pub number: u64,
    pub grid_ns: i64,
    pub data: Vec<u8>,
}

/// How the program is, once a second and on each change.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Status {
    /// The writer (vswitcher) is there and its pictures come.
    pub source_live: bool,
    pub width: u32,
    pub height: u32,
    /// Bits a second the encoder is set to.
    pub rate: u32,
    /// Why there is no picture; `None` while there is one.
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    Picture(Picture),
    Status(Status),
}

/// What the hub asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wish {
    /// A phone watches: encode.
    Watch,
    /// No phone watches: leave the card alone.
    Idle,
    /// The next picture has to be a key picture.
    Key,
}

impl Wish {
    pub fn byte(self) -> u8 {
        match self {
            Wish::Watch => b'W',
            Wish::Idle => b'I',
            Wish::Key => b'K',
        }
    }

    pub fn from_byte(b: u8) -> Option<Self> {
        [Wish::Watch, Wish::Idle, Wish::Key]
            .into_iter()
            .find(|w| w.byte() == b)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireError {
    /// The other end is not ours, or of another version.
    BadMagic,
    BadKind(u8),
    TooLong(usize),
    BadStatus,
}

impl std::fmt::Display for WireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WireError::BadMagic => write!(f, "not a picture stream of this version"),
            WireError::BadKind(k) => write!(f, "unknown message kind {k}"),
            WireError::TooLong(n) => write!(f, "a message of {n} bytes"),
            WireError::BadStatus => write!(f, "a status that is not one"),
        }
    }
}

impl std::error::Error for WireError {}

/// A read header: what payload to read next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    kind: u8,
    key: bool,
    len: usize,
    number: u64,
    grid_ns: i64,
}

impl Header {
    pub fn parse(b: &[u8; HEADER_LEN]) -> Result<Self, WireError> {
        if b[..4] != MAGIC {
            return Err(WireError::BadMagic);
        }
        let kind = b[4];
        if kind != KIND_PICTURE && kind != KIND_STATUS {
            return Err(WireError::BadKind(kind));
        }
        let len = u32::from_le_bytes([b[8], b[9], b[10], b[11]]) as usize;
        if len > MAX_PAYLOAD {
            return Err(WireError::TooLong(len));
        }
        let eight = |at: usize| {
            let mut v = [0u8; 8];
            v.copy_from_slice(&b[at..at + 8]);
            v
        };
        Ok(Header {
            kind,
            key: b[5] & 1 != 0,
            len,
            number: u64::from_le_bytes(eight(12)),
            grid_ns: i64::from_le_bytes(eight(20)),
        })
    }

    pub fn payload_len(&self) -> usize {
        self.len
    }

    /// The message, once its payload is read.
    pub fn finish(self, data: Vec<u8>) -> Result<Message, WireError> {
        if self.kind == KIND_STATUS {
            return serde_json::from_slice(&data)
                .map(Message::Status)
                .map_err(|_| WireError::BadStatus);
        }
        Ok(Message::Picture(Picture {
            key: self.key,
            number: self.number,
            grid_ns: self.grid_ns,
            data,
        }))
    }
}

/// A message's bytes.
pub fn encode(message: &Message) -> Vec<u8> {
    let status;
    let (kind, key, number, grid_ns, payload) = match message {
        Message::Picture(p) => (KIND_PICTURE, p.key, p.number, p.grid_ns, &p.data[..]),
        Message::Status(s) => {
            status = serde_json::to_vec(s).unwrap_or_default();
            (KIND_STATUS, false, 0, 0, &status[..])
        }
    };
    let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
    out.extend_from_slice(&MAGIC);
    out.extend_from_slice(&[kind, u8::from(key), 0, 0]);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&number.to_le_bytes());
    out.extend_from_slice(&grid_ns.to_le_bytes());
    out.extend_from_slice(payload);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(bytes: &[u8]) -> Result<Message, WireError> {
        let head: [u8; HEADER_LEN] = bytes[..HEADER_LEN].try_into().unwrap();
        let h = Header::parse(&head)?;
        assert_eq!(h.payload_len(), bytes.len() - HEADER_LEN);
        h.finish(bytes[HEADER_LEN..].to_vec())
    }

    #[test]
    fn a_picture_and_a_status_come_back_as_they_were() {
        for key in [true, false] {
            let p = Message::Picture(Picture {
                key,
                number: 0x0102_0304_0506,
                grid_ns: -7,
                data: vec![0, 0, 0, 1, 0x65, 9],
            });
            assert_eq!(read(&encode(&p)), Ok(p));
        }
        let s = Message::Status(Status {
            source_live: true,
            width: 1920,
            height: 1080,
            rate: 4_000_000,
            reason: Some("x".into()),
        });
        assert_eq!(read(&encode(&s)), Ok(s));
    }

    #[test]
    fn a_foreign_or_broken_stream_is_refused() {
        let good = encode(&Message::Status(Status::default()));
        let mut magic = good.clone();
        magic[3] = b'2';
        assert_eq!(read(&magic), Err(WireError::BadMagic));
        let mut kind = good.clone();
        kind[4] = 3;
        assert_eq!(read(&kind), Err(WireError::BadKind(3)));
        let mut text = good.clone();
        text[HEADER_LEN] = b'x';
        assert_eq!(read(&text), Err(WireError::BadStatus));
        let mut head: [u8; HEADER_LEN] = good[..HEADER_LEN].try_into().unwrap();
        head[8..12].copy_from_slice(&(MAX_PAYLOAD as u32).to_le_bytes());
        assert!(Header::parse(&head).is_ok());
        head[8..12].copy_from_slice(&(MAX_PAYLOAD as u32 + 1).to_le_bytes());
        assert_eq!(
            Header::parse(&head),
            Err(WireError::TooLong(MAX_PAYLOAD + 1))
        );
    }

    #[test]
    fn a_wish_is_one_byte() {
        for w in [Wish::Watch, Wish::Idle, Wish::Key] {
            assert_eq!(Wish::from_byte(w.byte()), Some(w));
        }
        assert_eq!(Wish::from_byte(b'?'), None);
    }
}
