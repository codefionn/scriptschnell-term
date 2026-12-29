//! Lossless terminal or command output. A redraw can use the previous
//! block of the same size as a base. No history crosses an attachment,
//! a replay gap or a channel.

use std::io;

use flate2::{Compress, Compression, Decompress, FlushCompress, FlushDecompress, Status};

use crate::proto::Msg;

/// Largest uncompressed block, also the limit for a hidden terminal.
pub const MAX_BLOCK: usize = 128 * 1024;

/// Original byte count, with the top two bits indicating how to decode it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header(u32);

impl Header {
    const XOR: u32 = 1 << 31;
    const PATCH: u32 = 1 << 30;
    const FLAGS: u32 = Self::XOR | Self::PATCH;

    pub fn parse(word: u32) -> io::Result<Self> {
        let header = Self(word);
        if word & Self::FLAGS == Self::FLAGS || !(1..=MAX_BLOCK).contains(&header.size()) {
            return Err(invalid());
        }
        Ok(header)
    }

    pub fn to_be_bytes(self) -> [u8; 4] {
        self.0.to_be_bytes()
    }

    pub fn size(self) -> usize {
        (self.0 & !Self::FLAGS) as usize
    }

    fn delta(self) -> bool {
        self.0 & Self::FLAGS != 0
    }

    fn patch(self) -> bool {
        self.0 & Self::PATCH != 0
    }
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid compressed remote output",
    )
}

fn xor(data: &mut [u8], base: &[u8]) {
    for (byte, old) in data.iter_mut().zip(base) {
        *byte ^= old;
    }
}

// A progress line may be too short to compress on its own. Keep it
// anyway, so changing a counter can cost just a few compressed bytes.
fn redraw(data: &[u8]) -> bool {
    (16..=MAX_BLOCK).contains(&data.len()) && matches!(data[0], 0x1b | b'\r')
}

// A two-byte offset plus at most six changed bytes fits in the space
// of even an empty zlib stream. Skip both compression passes here.
fn patch(data: &mut Vec<u8>, previous: &mut [u8]) -> bool {
    let mut pairs = data.iter().zip(previous.iter());
    let start = pairs.clone().position(|(a, b)| a != b).unwrap_or(0);
    let end = pairs.rposition(|(a, b)| a != b).map_or(0, |i| i + 1);
    if start > u16::MAX as usize || end - start > 6 {
        return false;
    }
    previous[start..end].copy_from_slice(&data[start..end]);
    data.copy_within(start..end, 2);
    data[..2].copy_from_slice(&(start as u16).to_be_bytes());
    data.truncate(2 + end - start);
    true
}

fn remember(previous: &mut Vec<u8>, data: &[u8]) {
    previous.clear();
    if redraw(data) {
        previous.extend_from_slice(data);
    }
}

fn deflate(compressor: &mut Compress, data: &[u8], out: &mut Vec<u8>) -> bool {
    compressor.reset();
    out.clear();
    out.reserve(data.len());
    let status = compressor.compress_vec(data, out, FlushCompress::Finish);
    matches!(status, Ok(Status::StreamEnd)) && out.len() + 5 < data.len()
}

/// Keep the compressor and its scratch space with one PTY reader or
/// session forwarder. Small echoes need neither.
#[derive(Default)]
pub struct Encoder {
    compressor: Option<Compress>,
    scratch: Vec<u8>,
    previous: Vec<u8>,
    difference: Vec<u8>,
}

impl Encoder {
    pub(crate) fn encode(&mut self, id: u32, mut data: Vec<u8>) -> Msg {
        match self.compress(&mut data) {
            Some(header) => Msg::Compressed(id, header, data),
            None => Msg::Data(id, data),
        }
    }

    /// Replace the bytes with a patch or zlib stream only when doing
    /// so saves space on the wire, including the header.
    pub fn compress(&mut self, data: &mut Vec<u8>) -> Option<Header> {
        let delta = redraw(data) && self.previous.len() == data.len();
        let mut header = data.len() as u32;
        if delta && patch(data, &mut self.previous) {
            return Some(Header(header | Header::PATCH));
        }
        let full = (64..=MAX_BLOCK).contains(&data.len());
        if !full && !delta {
            remember(&mut self.previous, data);
            return None;
        }
        let compressor = self
            .compressor
            .get_or_insert_with(|| Compress::new(Compression::default(), true));
        let smaller = full && deflate(compressor, data, &mut self.scratch);
        // Full-screen programs often repaint the same rows with a few
        // changes. The unchanged bytes become long runs of zeroes. Try
        // this only for redraws, and keep the smaller encoding.
        if delta {
            xor(&mut self.previous, data);
            if deflate(compressor, &self.previous, &mut self.difference)
                && (!smaller || self.difference.len() < self.scratch.len())
            {
                std::mem::swap(&mut self.scratch, &mut self.difference);
                header |= Header::XOR;
            }
        }
        remember(&mut self.previous, data);
        if !smaller && header & Header::XOR == 0 {
            return None;
        }
        data.clear();
        data.extend_from_slice(&self.scratch);
        Some(Header(header))
    }
}

/// Only the receiving client inflates these messages. The master and the
/// web relay can forward a block as it came in.
#[derive(Default)]
pub struct Decoder {
    decompressor: Option<Decompress>,
    previous: Vec<u8>,
    scratch: Vec<u8>,
}

impl Decoder {
    /// Start a fresh history on every attachment, including a replay gap.
    pub fn reset(&mut self) {
        self.previous.clear();
    }

    /// Borrow plain output directly or inflate one block into reusable
    /// storage. Check both lengths and the end of the stream before the
    /// caller shows any bytes or advances its resume offset.
    pub fn output<'a>(&'a mut self, msg: &'a Msg) -> io::Result<&'a [u8]> {
        let (header, data) = match msg {
            Msg::Data(_, bytes) | Msg::Stderr(_, bytes) => {
                remember(&mut self.previous, bytes);
                return Ok(bytes);
            }
            Msg::Compressed(_, header, data) | Msg::CompressedStderr(_, header, data) => {
                (*header, data)
            }
            _ => return Err(invalid()),
        };
        let len = header.size();
        if data.len() >= len || (header.delta() && len != self.previous.len()) {
            return Err(invalid());
        }
        if header.patch() {
            let [hi, lo, changes @ ..] = data.as_slice() else {
                return Err(invalid());
            };
            let start = u16::from_be_bytes([*hi, *lo]) as usize;
            if changes.len() > 6 || start + changes.len() > len {
                return Err(invalid());
            }
            self.previous[start..start + changes.len()].copy_from_slice(changes);
            return Ok(&self.previous);
        }
        let decoder = self
            .decompressor
            .get_or_insert_with(|| Decompress::new(true));
        decoder.reset(true);
        // One spare byte lets the inflater finish at exactly the limit.
        self.scratch.resize(len + 1, 0);
        let status = decoder.decompress(data, &mut self.scratch, FlushDecompress::Finish);
        if !matches!(status, Ok(Status::StreamEnd))
            || decoder.total_in() != data.len() as u64
            || decoder.total_out() != len as u64
        {
            return Err(invalid());
        }
        self.scratch.truncate(len);
        if header.delta() {
            xor(&mut self.scratch, &self.previous);
        }
        std::mem::swap(&mut self.previous, &mut self.scratch);
        Ok(&self.previous)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logs_shrink_and_different_sizes_start_fresh() {
        let log: Vec<u8> = (0..400)
            .flat_map(|i| {
                format!("\x1b[32m[{i:04}]\x1b[0m building the same library repeatedly…\r\n")
                    .into_bytes()
            })
            .collect();
        let mut encoder = Encoder::default();
        let mut decoder = Decoder::default();
        let mut wire = Vec::new();
        for bytes in [&log, &vec![0xff; MAX_BLOCK], &log] {
            let msg = encoder.encode(3, bytes.clone());
            assert!(matches!(msg, Msg::Compressed(3, ..)));
            msg.encode(&mut wire);
            assert!(wire.len() < bytes.len() / 8, "{} bytes", wire.len());
            let relayed = Msg::decode(&wire).unwrap().with_channel(4);
            assert_eq!(relayed.channel(), 4);
            assert_eq!(Decoder::default().output(&relayed).unwrap(), bytes);
            assert_eq!(decoder.output(&relayed).unwrap(), bytes);
        }
    }

    #[test]
    fn redraws_use_the_last_block_and_never_reach_back_across_a_gap() {
        let mut screen: Vec<u8> = (0..40)
            .flat_map(|i| format!("\x1b[{i};1HFile {i:04}   status: unchanged\x1b[K").into_bytes())
            .collect();
        let mut encoder = Encoder::default();
        let mut decoder = Decoder::default();
        let mut wire = Vec::new();
        let mut full = 0;
        for i in 0..5 {
            screen[40 + i] = b'*';
            let msg = encoder.encode(2, screen.clone());
            msg.encode(&mut wire);
            let msg = Msg::decode(&wire).unwrap();
            let Msg::Compressed(2, header, _) = msg else {
                panic!("expected a compressed screen");
            };
            if i == 0 {
                full = wire.len();
                assert!(!header.delta());
            } else {
                assert!(header.delta() && wire.len() < full / 3);
                assert!(Decoder::default().output(&msg).is_err());
            }
            assert_eq!(decoder.output(&msg).unwrap(), screen);
            if i == 4 {
                decoder.reset();
                assert!(decoder.output(&msg).is_err());
            }
        }

        // A raw echo also breaks the chain.
        encoder.encode(2, b"x".to_vec());
        let next = encoder.encode(2, screen.clone());
        assert_eq!(decoder.output(&next).unwrap(), screen);
    }

    #[test]
    fn a_plain_progress_line_can_be_the_base_of_a_redraw() {
        let mut encoder = Encoder::default();
        let mut decoder = Decoder::default();
        for i in 0..10 {
            let line = format!("\rBuilding packages [{i}/9], please wait…\x1b[K");
            let msg = encoder.encode(1, line.as_bytes().to_vec());
            if i == 0 {
                assert!(matches!(msg, Msg::Data(..)));
                assert!(encoder.compressor.is_none());
            } else {
                let Msg::Compressed(_, header, ref data) = msg else {
                    panic!("expected a compressed progress update");
                };
                assert!(header.patch());
                assert_eq!(data.len() + 5, 8);
            }
            assert!(encoder.compressor.is_none());
            assert_eq!(decoder.output(&msg).unwrap(), line.as_bytes());
        }
    }

    #[test]
    fn patches_are_bounded_and_widely_spaced_edits_use_xor_instead() {
        let mut line = b"\x1b[H0123456789abcdefgh".repeat(100);
        let mut encoder = Encoder::default();
        let mut decoder = Decoder::default();
        let first = encoder.encode(1, line.clone());
        assert_eq!(decoder.output(&first).unwrap(), line);
        let same = encoder.encode(1, line.clone());
        let Msg::Compressed(_, header, ref patch) = same else {
            panic!("expected a patch");
        };
        assert!(header.patch());
        assert_eq!(patch, &[0, 0]);
        assert_eq!(decoder.output(&same).unwrap(), line);
        for bytes in [vec![0], vec![255, 255, 0], vec![0; 9]] {
            assert!(decoder.output(&Msg::Compressed(1, header, bytes)).is_err());
        }
        assert!(Header::parse(header.0 | Header::XOR).is_err());
        line[12] = b'-';
        line[800] = b'+';
        let msg = encoder.encode(1, line.clone());
        assert!(matches!(msg, Msg::Compressed(_, h, _) if h.delta() && !h.patch()));
        assert_eq!(decoder.output(&msg).unwrap(), line);
    }

    #[test]
    fn echoes_and_incompressible_bytes_stay_plain() {
        let mut encoder = Encoder::default();
        assert_eq!(encoder.encode(1, b"x".to_vec()), Msg::Data(1, vec![b'x']));
        assert!(encoder.compressor.is_none());
        let data: Vec<u8> = (0..=255).collect();
        assert_eq!(encoder.encode(1, data.clone()), Msg::Data(1, data));
    }

    #[test]
    fn invalid_lengths_corrupt_truncated_and_trailing_data_are_rejected() {
        let mut decoder = Decoder::default();
        let Msg::Compressed(_, Header(len), data) =
            Encoder::default().encode(1, vec![0; MAX_BLOCK])
        else {
            panic!("expected compression");
        };
        let mut bad = data.clone();
        *bad.last_mut().unwrap() ^= 1;
        for (size, block) in [
            (len - 1, data.clone()),
            (128, data.clone()),
            (len, data[..data.len() - 1].to_vec()),
            (len, [data.as_slice(), &[0]].concat()),
            (len, bad),
        ] {
            let error = decoder
                .output(&Msg::Compressed(1, Header(size), block))
                .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        }
        let mut wire = Vec::new();
        Msg::Compressed(1, Header(u32::MAX), data).encode(&mut wire);
        assert!(Msg::decode(&wire).is_err());
    }
}
