//! Bounded pipe IO for the supervisor side of the adapter wire.
//!
//! One JSON-RPC object per line, each frame bounded by the
//! negotiated `max_frame_bytes`. Reads never block past their
//! deadline: stdout is nonblocking and the reader polls to a
//! wall-clock bound, so a silent or wedged child parks nothing.
//! The caller keeps the accumulation buffer across reads, so no
//! over-read byte is ever lost. Writes are single small frames at
//! bind time; steady-state drain waits belong to the traffic slice.

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::unix::io::{AsRawFd, FromRawFd, IntoRawFd};
use std::process::{ChildStdin, ChildStdout};
use std::time::Instant;

/// Marks the fd non-blocking via fcntl: std files expose no
/// portable non-blocking switch, and the supervisor owns Unix
/// process groups already.
pub(crate) fn set_nonblocking(fd: std::os::unix::io::RawFd) -> io::Result<()> {
    // SAFETY: fcntl on an owned open fd; flags read-modify-write
    // cannot race another thread in this process for a pipe end
    // only this module touches.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    let set =
        unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) };
    if set < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Bounded line reader over the child's stdout.
#[derive(Debug)]
pub(crate) struct PipeReader {
    file: File,
    buf: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ReadError {
    /// No complete line before the deadline.
    Timeout,
    /// EOF before any byte of a line (or mid-line): the write ends
    /// are all closed, which is also the FD-closure observation the
    /// fence needs.
    Eof,
    /// A line longer than the frame cap: the peer is not speaking
    /// the negotiated wire.
    OverCap(usize),
    Io(String),
}

impl PipeReader {
    pub(crate) fn new(file: File) -> io::Result<Self> {
        set_nonblocking(file.as_raw_fd())?;
        Ok(Self {
            file,
            buf: Vec::new(),
        })
    }

    /// Takes a child stdout into a non-blocking reader.
    pub(crate) fn from_child_stdout(stdout: ChildStdout) -> io::Result<Self> {
        let raw = stdout.into_raw_fd();
        // SAFETY: into_raw_fd relinquishes ownership; from_raw_fd
        // takes it exactly once here.
        let file = unsafe { File::from_raw_fd(raw) };
        Self::new(file)
    }

    /// Reads one `\n`-terminated frame before `deadline`,
    /// returning the line without the terminator (a trailing CR
    /// is stripped first, so CRLF twins its LF shape). Never
    /// blocks past the deadline; never reads past one line.
    /// Buffered bytes never exceed `cap + 1`: reads are sized to
    /// the remaining budget, so an over-cap peer is refused
    /// without absorbing its whole frame. The single exception
    /// is a one-byte terminator lookahead: at exactly `cap + 1`
    /// buffered bytes with a trailing CR and no newline yet, the
    /// CR may be the CRLF terminator (which the reference
    /// reader admits at the exact bound) rather than payload, so
    /// one more byte is read to decide — LF completes the frame,
    /// anything else refuses as over-cap. No further payload is
    /// absorbed in either case.
    pub(crate) fn read_line_before(
        &mut self,
        deadline: Instant,
        cap: usize,
    ) -> Result<String, ReadError> {
        // Mirrors the reference adapter's accumulation rule: the
        // bound covers buffered bytes (content sans terminator),
        // never the wire. The one-byte CR lookahead below
        // decides without retaining extra payload either way.
        let ceiling = cap.saturating_add(1);
        loop {
            if let Some(end) = self.buf.iter().position(|byte| *byte == b'\n')
            {
                let mut line: Vec<u8> = self.buf.drain(..=end).collect();
                line.pop();
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                if line.len() > cap {
                    return Err(ReadError::OverCap(line.len()));
                }
                return String::from_utf8(line)
                    .map_err(|_| ReadError::Io("non-UTF8 frame".to_string()));
            }
            if self.buf.len() >= ceiling {
                // Full budget with no newline: only a trailing CR
                // keeps the verdict open (it may be the CRLF
                // terminator). Anything else is certainly over.
                if self.buf.last() != Some(&b'\r') {
                    return Err(ReadError::OverCap(self.buf.len()));
                }
                if Instant::now() >= deadline {
                    return Err(ReadError::Timeout);
                }
                let mut lookahead = [0u8; 1];
                match self.file.read(&mut lookahead) {
                    Ok(0) => return Err(ReadError::Eof),
                    Ok(_) if lookahead[0] == b'\n' => {
                        // Exact-bound CRLF: the buffered CR was the
                        // terminator, so content is exactly `cap`.
                        let mut line = std::mem::take(&mut self.buf);
                        line.pop();
                        debug_assert_eq!(line.len(), cap);
                        if line.len() > cap {
                            return Err(ReadError::OverCap(line.len()));
                        }
                        return String::from_utf8(line).map_err(|_| {
                            ReadError::Io("non-UTF8 frame".to_string())
                        });
                    },
                    Ok(_) => {
                        // The CR was payload: content is over bound.
                        // The lookahead byte is not retained.
                        return Err(ReadError::OverCap(ceiling));
                    },
                    Err(error)
                        if error.kind() == io::ErrorKind::WouldBlock =>
                    {
                        std::thread::sleep(std::time::Duration::from_millis(
                            5,
                        ));
                    },
                    Err(error)
                        if error.kind() == io::ErrorKind::Interrupted =>
                    {
                        continue;
                    },
                    Err(error) => {
                        return Err(ReadError::Io(error.to_string()));
                    },
                }
                continue;
            }
            if Instant::now() >= deadline {
                return Err(ReadError::Timeout);
            }
            // Size the read to the remaining budget: an over-cap
            // frame is refused once the budget fills, without ever
            // absorbing the peer's whole oversized write.
            let remaining = ceiling - self.buf.len();
            let take = remaining.min(4096);
            let mut chunk = [0u8; 4096];
            match self.file.read(&mut chunk[..take]) {
                Ok(0) => {
                    if self.buf.is_empty() {
                        return Err(ReadError::Eof);
                    }
                    return Err(ReadError::Eof);
                },
                Ok(bytes) => self.buf.extend_from_slice(&chunk[..bytes]),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                },
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                    continue;
                },
                Err(error) => {
                    return Err(ReadError::Io(error.to_string()));
                },
            }
        }
    }

    /// Proves whether every write end (child and descendants) is
    /// closed. Never blocks. Returns `None` on an uncertain
    /// observation (anything but clean EOF, open-with-writer, or
    /// would-block): uncertainty is never cessation.
    pub(crate) fn is_eof(&mut self) -> Option<bool> {
        let mut probe = [0u8; 1];
        match self.file.read(&mut probe) {
            Ok(0) => Some(true),
            Ok(_) => {
                self.buf.extend_from_slice(&probe);
                Some(false)
            },
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                Some(false)
            },
            Err(error) if error.kind() == io::ErrorKind::Interrupted => None,
            Err(_) => None,
        }
    }
}

/// Writes one frame plus newline, bounded by `deadline` and the
/// negotiated `cap`. A wedged child that stops reading must not
/// park the writer: partial writes resume until done or the
/// deadline fires. A frame larger than the cap is refused before
/// any byte is written — the negotiated bound is enforced before
/// acceptance, on both directions.
pub(crate) fn write_frame_bounded(
    stdin: &mut ChildStdin,
    text: &str,
    deadline: Instant,
    cap: u64,
) -> io::Result<()> {
    if text.len() as u64 > cap {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "frame of {} bytes exceeds negotiated cap of {cap}",
                text.len()
            ),
        ));
    }
    set_nonblocking(stdin.as_raw_fd())?;
    let mut out = Vec::with_capacity(text.len() + 1);
    out.extend_from_slice(text.as_bytes());
    out.push(b'\n');
    let mut written = 0;
    while written < out.len() {
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "frame write deadline elapsed",
            ));
        }
        match stdin.write(&out[written..]) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "pipe closed mid-frame",
                ));
            },
            Ok(bytes) => written += bytes,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(std::time::Duration::from_millis(5));
            },
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                continue;
            },
            Err(error) => return Err(error),
        }
    }
    stdin.flush()
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixStream;

    use super::*;

    fn pair() -> (File, File) {
        let (reader, writer) = UnixStream::pair().expect("socketpair");
        let reader_fd = reader.into_raw_fd();
        let writer_fd = writer.into_raw_fd();
        // CLOEXEC from birth: a concurrently spawned test child
        // must never inherit a phantom write end that would wedge
        // a later EOF observation.
        // SAFETY: each raw fd is converted exactly once here;
        // flag queries set nothing else.
        unsafe {
            for fd in [reader_fd, writer_fd] {
                let flags = libc::fcntl(fd, libc::F_GETFD);
                assert!(flags >= 0, "fd flags are readable");
                assert_eq!(
                    libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC),
                    0,
                    "test pair is close-on-exec"
                );
            }
            (File::from_raw_fd(reader_fd), File::from_raw_fd(writer_fd))
        }
    }

    #[test]
    fn line_read_returns_without_terminator() {
        let _serial = super::super::GROUP_TEST_SERIALIZER
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (reader, mut writer) = pair();
        writer.write_all(b"{\"a\":1}\n").expect("write");
        let mut reader = PipeReader::new(reader).expect("nonblocking");
        let line = reader
            .read_line_before(
                Instant::now() + std::time::Duration::from_secs(5),
                1_048_576,
            )
            .expect("line reads");
        assert_eq!(line, "{\"a\":1}");
    }

    #[test]
    fn silence_times_out_without_hanging() {
        let _serial = super::super::GROUP_TEST_SERIALIZER
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (reader, _writer) = pair();
        let mut reader = PipeReader::new(reader).expect("nonblocking");
        let start = Instant::now();
        let Err(ReadError::Timeout) = reader.read_line_before(
            start + std::time::Duration::from_millis(100),
            1_048_576,
        ) else {
            panic!("silence must time out");
        };
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
    }

    #[test]
    fn closed_write_end_is_eof() {
        let _serial = super::super::GROUP_TEST_SERIALIZER
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (reader, writer) = pair();
        drop(writer);
        let mut reader = PipeReader::new(reader).expect("nonblocking");
        assert_eq!(reader.is_eof(), Some(true), "closed peer is EOF");
    }

    #[test]
    fn open_write_end_is_not_eof() {
        let _serial = super::super::GROUP_TEST_SERIALIZER
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (reader, _writer) = pair();
        let mut reader = PipeReader::new(reader).expect("nonblocking");
        assert_eq!(
            reader.is_eof(),
            Some(false),
            "live peer holds the fd open"
        );
    }

    #[test]
    fn over_cap_frame_refuses() {
        let _serial = super::super::GROUP_TEST_SERIALIZER
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (reader, mut writer) = pair();
        writer.write_all(&[b'x'; 100]).expect("write");
        writer.write_all(b"\n").expect("newline");
        let mut reader = PipeReader::new(reader).expect("nonblocking");
        let Err(ReadError::OverCap(_)) = reader.read_line_before(
            Instant::now() + std::time::Duration::from_secs(5),
            10,
        ) else {
            panic!("over-cap frame must refuse");
        };
    }

    #[test]
    fn exact_cap_crlf_is_admitted_like_its_lf_twin() {
        // Content exactly at the cap with a CRLF terminator: the
        // buffered CR is the terminator, decided by a one-byte
        // lookahead for the LF — never by absorbing payload.
        let (reader, mut writer) = pair();
        writer.write_all(&[b'y'; 10]).expect("write");
        writer.write_all(b"\r\n").expect("crlf");
        let mut reader = PipeReader::new(reader).expect("nonblocking");
        let line = reader
            .read_line_before(
                Instant::now() + std::time::Duration::from_secs(5),
                10,
            )
            .expect("exact-cap CRLF reads");
        assert_eq!(line.len(), 10);
        assert!(reader.buf.is_empty(), "no payload retained past the frame");
    }

    #[test]
    fn one_payload_byte_over_lf_refuses() {
        let (reader, mut writer) = pair();
        writer.write_all(&[b'x'; 11]).expect("write");
        writer.write_all(b"\n").expect("newline");
        let mut reader = PipeReader::new(reader).expect("nonblocking");
        let Err(ReadError::OverCap(_)) = reader.read_line_before(
            Instant::now() + std::time::Duration::from_secs(5),
            10,
        ) else {
            panic!("one byte over the cap must refuse");
        };
        assert!(
            reader.buf.len() <= 11,
            "refusal retains no more than the budget"
        );
    }

    #[test]
    fn one_payload_byte_over_crlf_refuses() {
        // Eleven payload bytes (none of them CR) plus CRLF: the
        // budget fills with no trailing CR, so the verdict is
        // certain before any lookahead.
        let (reader, mut writer) = pair();
        writer.write_all(&[b'x'; 11]).expect("write");
        writer.write_all(b"\r\n").expect("crlf");
        let mut reader = PipeReader::new(reader).expect("nonblocking");
        let Err(ReadError::OverCap(_)) = reader.read_line_before(
            Instant::now() + std::time::Duration::from_secs(5),
            10,
        ) else {
            panic!("one payload byte over the cap must refuse");
        };
    }

    #[test]
    fn exact_cap_boundary_passes() {
        let _serial = super::super::GROUP_TEST_SERIALIZER
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Content exactly at the cap (sans terminator) is accepted;
        // one byte more is refused. The bound covers content, not
        // the wire newline.
        let (reader, mut writer) = pair();
        writer.write_all(&[b'y'; 10]).expect("write");
        writer.write_all(b"\n").expect("newline");
        let mut reader = PipeReader::new(reader).expect("nonblocking");
        let line = reader
            .read_line_before(
                Instant::now() + std::time::Duration::from_secs(5),
                10,
            )
            .expect("exact-cap line reads");
        assert_eq!(line.len(), 10);
    }

    #[test]
    fn over_cap_refuses_without_absorbing_the_frame() {
        let _serial = super::super::GROUP_TEST_SERIALIZER
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // A 64 KiB oversized write against a tiny cap must refuse
        // while holding at most cap + 1 bytes — the reader sizes
        // each read to the remaining budget instead of absorbing
        // whole chunks first.
        let (reader, mut writer) = pair();
        writer.write_all(&[b'z'; 65_536]).expect("write");
        writer.write_all(b"\n").expect("newline");
        let mut reader = PipeReader::new(reader).expect("nonblocking");
        let Err(ReadError::OverCap(_)) = reader.read_line_before(
            Instant::now() + std::time::Duration::from_secs(5),
            10,
        ) else {
            panic!("oversized frame must refuse");
        };
        assert!(
            reader.buf.len() <= 11,
            "allocation never exceeds cap + 1, held {}",
            reader.buf.len()
        );
    }

    #[test]
    fn oversized_write_is_refused_before_any_byte() {
        let _serial = super::super::GROUP_TEST_SERIALIZER
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        use std::process::Stdio;
        let mut child = std::process::Command::new("/bin/cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .expect("cat spawns");
        let mut stdin = child.stdin.take().expect("cat stdin is piped");
        let oversized = "q".repeat(11);
        let result = write_frame_bounded(
            &mut stdin,
            &oversized,
            Instant::now() + std::time::Duration::from_secs(5),
            10,
        );
        assert!(result.is_err(), "frame beyond the cap refuses");
        drop(stdin);
        let _ = child.kill();
        let _ = child.wait();
    }
}
