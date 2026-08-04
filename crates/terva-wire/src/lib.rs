//! LF-delimited JSON framing over stdio — the transport under every terva
//! external-process protocol (connproto, extproto).
//!
//! HARD RULE: stdout is the protocol wire. Every diagnostic byte goes to
//! stderr (terva captures it to `$TERVA_HOME/logs/<process>.log`). One
//! stray stdout write corrupts the frame stream.
//!
//! Mirrors `terva/packages/lineframe`: one JSON object per LF-terminated
//! line, 4 MiB cap, CRLF tolerated, a final unterminated line still delivered,
//! oversized lines skipped with a warning rather than killing the stream.
//!
//! # Protocol compatibility
//!
//! Protocol-agnostic: this crate is the framing layer under every terva
//! external-process protocol and carries no protocol version of its own.
//! Byte-parity target: `terva/packages/lineframe` (the 4 MiB
//! `MAX_FRAME_BYTES` matches `extproto.MaxFrameBytes` and connproto's cap).

use std::io::{self, BufRead, Write};

use serde::Serialize;

/// `connproto.MaxFrameBytes` — frames over this are skipped by the peer.
pub const MAX_FRAME_BYTES: usize = 4 << 20;

/// Reads frame lines. Returns `Ok(None)` on EOF.
pub struct FrameReader<R: BufRead> {
    inner: R,
}

impl<R: BufRead> FrameReader<R> {
    pub fn new(inner: R) -> Self {
        FrameReader { inner }
    }

    /// Next frame payload with the LF (and one trailing CR) stripped.
    /// Oversized lines are skipped with a stderr warning; empty lines are
    /// skipped silently (Go's lineframe delivers them and lets the JSON layer
    /// reject them — ours is deliberately more lenient).
    ///
    /// Matches Go's lineframe byte-for-byte where it matters: the size check
    /// counts everything before the LF *including* a CR (TrimCR runs after
    /// the check), a line of exactly MAX_FRAME_BYTES is accepted, a final
    /// unterminated line is still delivered, and an over-limit line is
    /// drained in bounded memory — a hostile multi-GiB line never gets
    /// buffered whole.
    pub fn next_frame(&mut self) -> io::Result<Option<Vec<u8>>> {
        // One byte past the cap is all we ever retain of an oversized line.
        const KEEP: usize = MAX_FRAME_BYTES + 1;
        loop {
            let mut line: Vec<u8> = Vec::new();
            let mut total: usize = 0; // bytes before the LF, incl. any CR
            let mut got_newline = false;
            loop {
                let available = self.inner.fill_buf()?;
                if available.is_empty() {
                    break; // EOF
                }
                match available.iter().position(|&b| b == b'\n') {
                    Some(pos) => {
                        if line.len() < KEEP {
                            let take = pos.min(KEEP - line.len());
                            line.extend_from_slice(&available[..take]);
                        }
                        total += pos;
                        self.inner.consume(pos + 1);
                        got_newline = true;
                        break;
                    }
                    None => {
                        let n = available.len();
                        if line.len() < KEEP {
                            let take = n.min(KEEP - line.len());
                            line.extend_from_slice(&available[..take]);
                        }
                        total += n;
                        self.inner.consume(n);
                    }
                }
            }
            if !got_newline && total == 0 {
                return Ok(None); // EOF, nothing pending
            }
            if total > MAX_FRAME_BYTES {
                eprintln!(
                    "[terva-wire] skipping oversized inbound frame ({total} bytes > {MAX_FRAME_BYTES} cap)"
                );
                if !got_newline {
                    return Ok(None); // oversized final unterminated line
                }
                continue;
            }
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            if line.is_empty() {
                if !got_newline {
                    return Ok(None);
                }
                continue;
            }
            return Ok(Some(line));
        }
    }
}

/// Encode one frame and write it as an LF-terminated line, flushed — the
/// single place allowed to touch the wire writer.
pub fn write_frame(w: &mut impl Write, frame: &impl Serialize) -> io::Result<()> {
    let mut line = serde_json::to_vec(frame).map_err(io::Error::other)?;
    if line.len() > MAX_FRAME_BYTES {
        return Err(io::Error::other(format!(
            "refusing to emit oversized frame ({} bytes > {} cap) — the host would silently drop it",
            line.len(),
            MAX_FRAME_BYTES
        )));
    }
    line.push(b'\n');
    w.write_all(&line)?;
    w.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_lf_crlf_and_final_unterminated_lines() {
        let data = b"{\"a\":1}\r\n{\"b\":2}\n{\"c\":3}";
        let mut reader = FrameReader::new(&data[..]);
        assert_eq!(reader.next_frame().unwrap().unwrap(), b"{\"a\":1}");
        assert_eq!(reader.next_frame().unwrap().unwrap(), b"{\"b\":2}");
        assert_eq!(reader.next_frame().unwrap().unwrap(), b"{\"c\":3}");
        assert!(reader.next_frame().unwrap().is_none());
    }

    #[test]
    fn skips_oversized_line_and_recovers() {
        let mut data = vec![b'x'; MAX_FRAME_BYTES + 1];
        data.push(b'\n');
        data.extend_from_slice(b"{\"ok\":true}\n");
        let mut reader = FrameReader::new(&data[..]);
        assert_eq!(reader.next_frame().unwrap().unwrap(), b"{\"ok\":true}");
        assert!(reader.next_frame().unwrap().is_none());
    }

    #[test]
    fn line_exactly_at_limit_is_accepted() {
        // Go's lineframe rejects on `len > max`, not `>=` — parity pinned by
        // its TestReadFrameEdges.
        let mut data = vec![b'y'; MAX_FRAME_BYTES];
        data.push(b'\n');
        let mut reader = FrameReader::new(&data[..]);
        assert_eq!(reader.next_frame().unwrap().unwrap().len(), MAX_FRAME_BYTES);
        assert!(reader.next_frame().unwrap().is_none());
    }

    #[test]
    fn cr_counts_toward_the_limit() {
        // Go trims the CR only after the size check, so a MAX-byte payload
        // plus CRLF is one byte over and gets dropped.
        let mut data = vec![b'z'; MAX_FRAME_BYTES];
        data.extend_from_slice(b"\r\n{\"ok\":true}\n");
        let mut reader = FrameReader::new(&data[..]);
        assert_eq!(reader.next_frame().unwrap().unwrap(), b"{\"ok\":true}");
        assert!(reader.next_frame().unwrap().is_none());
    }

    #[test]
    fn empty_and_blank_crlf_lines_are_skipped() {
        let data = b"\n\r\n{\"ok\":true}\n";
        let mut reader = FrameReader::new(&data[..]);
        assert_eq!(reader.next_frame().unwrap().unwrap(), b"{\"ok\":true}");
        assert!(reader.next_frame().unwrap().is_none());
    }

    #[test]
    fn write_frame_appends_lf() {
        #[derive(Serialize)]
        struct Warn {
            r#type: &'static str,
            message: &'static str,
        }
        let mut out = Vec::new();
        let frame = Warn {
            r#type: "warn",
            message: "hi",
        };
        write_frame(&mut out, &frame).unwrap();
        assert_eq!(out, b"{\"type\":\"warn\",\"message\":\"hi\"}\n");
    }
}
