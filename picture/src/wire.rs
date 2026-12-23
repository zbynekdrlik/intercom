//! What goes over the socket.
//!
//! Program to hub: messages of a [`HEADER_LEN`]-byte header (little endian) and a payload.
//!
//! | bytes | what |
//! |---|---|
//! | 0..4 | [`MAGIC`] |
//! | 4 | kind: 1 = a picture, 2 = the status |
//! | 5 | 1 = a key picture |
//! | 6 | the [`Stream`]: 0 = large, 1 = small |
//! | 7 | 0 |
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

/// The same pictures twice: every phone gets the one its line carries (intercom#103).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Stream {
    /// The picture's own size, for phones on the LAN.
    Large,
    /// Half of each side at a fraction of the rate, for phones over the internet or on a weak Wi-Fi.
    Small,
}

impl Stream {
    pub const ALL: [Stream; 2] = [Stream::Large, Stream::Small];

    /// Its place in a table of both.
    pub fn index(self) -> usize {
        self as usize
    }
}

/// One finished picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    pub stream: Stream,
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
    /// The large stream's size.
    pub width: u32,
    pub height: u32,
    /// Bits a second of each [`Stream`], by [`Stream::index`].
    pub rates: [u32; 2],
    /// Why there is no picture; `None` while there is one.
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    Picture(Picture),
    Status(Status),
}

/// What the hub asks for, for one stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wish {
    /// A phone watches it: encode.
    Watch(Stream),
    /// No phone watches it: leave the card alone.
    Idle(Stream),
    /// Its next picture has to be a key picture.
    Key(Stream),
}

impl Wish {
    /// Capital letters for the large stream, small ones for the small.
    pub fn byte(self) -> u8 {
        let (letter, stream) = match self {
            Wish::Watch(s) => (b'W', s),
            Wish::Idle(s) => (b'I', s),
            Wish::Key(s) => (b'K', s),
        };
        match stream {
            Stream::Large => letter,
            Stream::Small => letter.to_ascii_lowercase(),
        }
    }

    pub fn from_byte(b: u8) -> Option<Self> {
        Stream::ALL
            .into_iter()
            .flat_map(|s| [Wish::Watch(s), Wish::Idle(s), Wish::Key(s)])
            .find(|w| w.byte() == b)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireError {
    /// The other end is not ours, or of another version.
    BadMagic,
    BadKind(u8),
    BadStream(u8),
    TooLong(usize),
    BadStatus,
}

impl std::fmt::Display for WireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WireError::BadMagic => write!(f, "not a picture stream of this version"),
            WireError::BadKind(k) => write!(f, "unknown message kind {k}"),
            WireError::BadStream(n) => write!(f, "unknown stream {n}"),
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
    stream: Stream,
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
        let stream = Stream::ALL
            .into_iter()
            .find(|s| s.index() == usize::from(b[6]));
        let stream = stream.ok_or(WireError::BadStream(b[6]))?;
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
            stream,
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
            stream: self.stream,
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
    let (kind, key, stream, number, grid_ns, payload) = match message {
        Message::Picture(p) => (
            KIND_PICTURE,
            p.key,
            p.stream.index() as u8,
            p.number,
            p.grid_ns,
            &p.data[..],
        ),
        Message::Status(s) => {
            status = serde_json::to_vec(s).unwrap_or_default();
            (KIND_STATUS, false, 0, 0, 0, &status[..])
        }
    };
    let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
    out.extend_from_slice(&MAGIC);
    out.extend_from_slice(&[kind, u8::from(key), stream, 0]);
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
        for (key, stream) in [(true, Stream::Large), (false, Stream::Small)] {
            let p = Message::Picture(Picture {
                stream,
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
            rates: [4_000_000, 600_000],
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
        let mut stream = good.clone();
        stream[6] = 2;
        assert_eq!(read(&stream), Err(WireError::BadStream(2)));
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
        for s in Stream::ALL {
            for w in [Wish::Watch(s), Wish::Idle(s), Wish::Key(s)] {
                assert_eq!(Wish::from_byte(w.byte()), Some(w));
            }
        }
        assert_eq!(Wish::from_byte(b'?'), None);
    }
}
