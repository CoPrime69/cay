//! The frame format of the bridge's two hops: a 4-byte little-endian length, then that many bytes.
//! Chrome's native messaging says native-endian, which is little-endian on every target Cay
//! builds for, so one format serves both. A frame's bytes are never looked at here.

use std::fmt;
use std::io::{self, Read, Write};
use std::path::Path;

/// The largest frame either side reads or writes. The largest message is an element list of about
/// 8 KB and the extension refuses a reply over 16 KB, so this leaves room without letting a peer
/// make the bridge hold much.
pub const MAX_FRAME: usize = 64 * 1024;

/// The bridge pipe's name, as given to `Ipc::listen` and `Ipc::connect`.
pub const BRIDGE_PIPE: &str = "cay";

/// Whether a process image lies inside a folder, each end of the bridge's check on the other. Windows
/// paths ignore case, and a path's case depends on how it was reached. An empty folder holds nothing.
pub fn in_folder(image: &Path, folder: &Path) -> bool {
    let parts = |p: &Path| -> Vec<String> {
        p.components()
            .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
            .collect()
    };
    let (image, folder) = (parts(image), parts(folder));
    !folder.is_empty() && image.len() > folder.len() && image.starts_with(&folder)
}

/// Why a frame was refused. It carries lengths only, never frame content.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameError {
    /// A zero length: no message of the protocol is empty.
    Empty,
    /// Over [`MAX_FRAME`]; nothing of the payload was read or written.
    TooLarge {
        len: usize,
    },
    /// The stream ended inside a frame.
    Truncated,
    Io(io::ErrorKind),
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("empty frame"),
            Self::TooLarge { len } => write!(f, "frame of {len} bytes is too large"),
            Self::Truncated => f.write_str("stream ended inside a frame"),
            Self::Io(kind) => write!(f, "pipe failed: {kind}"),
        }
    }
}

impl std::error::Error for FrameError {}

/// Reads one frame; `None` when the stream ends cleanly between frames. The buffer grows only as
/// bytes arrive, so a length alone reserves nothing.
pub fn read_frame(r: &mut impl Read) -> Result<Option<Vec<u8>>, FrameError> {
    let mut header = [0u8; 4];
    let mut got = 0;
    while got < header.len() {
        match r.read(&mut header[got..]) {
            Ok(0) if got == 0 => return Ok(None),
            Ok(0) => return Err(FrameError::Truncated),
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(FrameError::Io(e.kind())),
        }
    }
    let len = u32::from_le_bytes(header) as usize;
    if len == 0 {
        return Err(FrameError::Empty);
    }
    if len > MAX_FRAME {
        return Err(FrameError::TooLarge { len });
    }
    let mut payload = Vec::new();
    match r.take(len as u64).read_to_end(&mut payload) {
        Ok(n) if n == len => Ok(Some(payload)),
        Ok(_) => Err(FrameError::Truncated),
        Err(e) => Err(FrameError::Io(e.kind())),
    }
}

/// Writes one frame in a single write, so on a message pipe it is one message, and flushes.
pub fn write_frame(w: &mut impl Write, payload: &[u8]) -> Result<(), FrameError> {
    if payload.is_empty() {
        return Err(FrameError::Empty);
    }
    if payload.len() > MAX_FRAME {
        return Err(FrameError::TooLarge { len: payload.len() });
    }
    let mut frame = Vec::with_capacity(4 + payload.len());
    frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    frame.extend_from_slice(payload);
    w.write_all(&frame)
        .and_then(|()| w.flush())
        .map_err(|e| FrameError::Io(e.kind()))
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use proptest::prelude::*;

    use super::*;

    fn encoded(frames: &[Vec<u8>]) -> Vec<u8> {
        let mut out = Vec::new();
        for f in frames {
            write_frame(&mut out, f).unwrap();
        }
        out
    }

    /// Returns at most `step` bytes per read, as a pipe may.
    struct Dribble<'a>(&'a [u8], usize);

    impl Read for Dribble<'_> {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            let n = self.1.min(out.len()).min(self.0.len());
            out[..n].copy_from_slice(&self.0[..n]);
            self.0 = &self.0[n..];
            Ok(n)
        }
    }

    fn payload() -> impl Strategy<Value = Vec<u8>> {
        prop::collection::vec(any::<u8>(), 1..2000)
    }

    proptest! {
        #[test]
        fn frames_come_back_whole_and_in_order_however_the_pipe_cuts_them(
            frames in prop::collection::vec(payload(), 0..8),
            step in 1usize..64,
        ) {
            let bytes = encoded(&frames);
            let mut r = Dribble(&bytes, step);
            let mut got = Vec::new();
            while let Some(f) = read_frame(&mut r).unwrap() {
                got.push(f);
            }
            prop_assert_eq!(got, frames);
        }

        /// Cutting a stream anywhere but a frame boundary is `Truncated`, never a short frame.
        #[test]
        fn a_stream_cut_inside_a_frame_is_truncated(p in payload(), cut in 1usize..2000) {
            let bytes = encoded(std::slice::from_ref(&p));
            let cut = cut % bytes.len();
            prop_assume!(cut != 0);
            let mut r = Cursor::new(&bytes[..cut]);
            prop_assert_eq!(read_frame(&mut r), Err(FrameError::Truncated));
        }

        /// Any bytes at all: no panic, and every frame read is exactly what the stream held.
        #[test]
        fn garbage_never_panics_and_frames_read_are_within_bounds(
            bytes in prop::collection::vec(any::<u8>(), 0..300),
        ) {
            let mut r = Cursor::new(&bytes[..]);
            let mut used = 0;
            while let Ok(Some(f)) = read_frame(&mut r) {
                prop_assert!(!f.is_empty() && f.len() <= MAX_FRAME);
                prop_assert_eq!(&bytes[used + 4..used + 4 + f.len()], &f[..]);
                used += 4 + f.len();
            }
        }

        #[test]
        fn a_length_over_the_limit_is_refused_before_any_payload_is_read(
            len in (MAX_FRAME as u32 + 1)..=u32::MAX,
        ) {
            let mut bytes = len.to_le_bytes().to_vec();
            bytes.extend_from_slice(b"rest");
            let mut r = Cursor::new(&bytes[..]);
            prop_assert_eq!(
                read_frame(&mut r),
                Err(FrameError::TooLarge { len: len as usize })
            );
            prop_assert_eq!(r.position(), 4);
        }
    }

    #[test]
    fn the_limit_itself_passes_both_ways() {
        let max = vec![7u8; MAX_FRAME];
        let bytes = encoded(std::slice::from_ref(&max));
        assert_eq!(read_frame(&mut &bytes[..]), Ok(Some(max)));
    }

    #[test]
    fn writing_refuses_what_reading_would_and_writes_nothing() {
        let mut out = Vec::new();
        assert_eq!(write_frame(&mut out, b""), Err(FrameError::Empty));
        assert_eq!(
            write_frame(&mut out, &vec![0; MAX_FRAME + 1]),
            Err(FrameError::TooLarge { len: MAX_FRAME + 1 })
        );
        assert!(out.is_empty());
    }

    #[test]
    fn a_zero_length_is_refused_and_a_clean_end_is_none() {
        assert_eq!(read_frame(&mut &[0u8; 4][..]), Err(FrameError::Empty));
        assert_eq!(read_frame(&mut &[][..]), Ok(None));
    }

    #[test]
    fn the_header_is_little_endian() {
        assert_eq!(encoded(&[b"ab".to_vec()]), [2, 0, 0, 0, b'a', b'b']);
    }

    /// One `write` call per frame: on a message pipe that is what keeps a frame one message.
    #[test]
    fn a_frame_is_one_write() {
        struct Count(usize);
        impl Write for Count {
            fn write(&mut self, b: &[u8]) -> io::Result<usize> {
                self.0 += 1;
                Ok(b.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut c = Count(0);
        write_frame(&mut c, b"abc").unwrap();
        assert_eq!(c.0, 1);
    }

    #[test]
    fn an_image_is_in_a_folder_only_strictly_below_it_whatever_the_case() {
        let dir = Path::new("C:/Program Files/Cay");
        for yes in [
            "C:/Program Files/Cay/a.exe",
            "c:/program files/CAY/bin/a.exe",
        ] {
            assert!(in_folder(Path::new(yes), dir), "{yes}");
        }
        for no in [
            "C:/Program Files/Cay",
            "C:/Program Files/Cay2/a.exe",
            "D:/Cay/a.exe",
            "",
        ] {
            assert!(!in_folder(Path::new(no), dir), "{no}");
        }
        assert!(!in_folder(Path::new("a.exe"), Path::new("")));
    }

    #[test]
    fn errors_show_lengths_only() {
        assert_eq!(
            FrameError::TooLarge { len: 9 }.to_string(),
            "frame of 9 bytes is too large"
        );
    }
}
