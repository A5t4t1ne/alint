//! JSON-RPC 2.0 over stdio with LSP's `Content-Length` framing.
//!
//! Hand-rolled on top of `serde_json` (already a dependency) rather than
//! pulling in an async LSP framework: the message shape is a header block,
//! a blank line and a UTF-8 JSON body, which is a few dozen lines to read
//! and write correctly. Keeping it here means the server stays synchronous
//! and single-threaded, with no runtime to schedule around.
//!
//! The same "hostile input must not OOM" rule the YAML loader follows
//! applies at this layer: a `Content-Length` a client got wrong (or made
//! up) must not translate into an allocation of that size, and a header
//! line that never terminates must not be buffered forever.

use std::io::{self, BufRead, Read, Write};

use serde_json::Value;

/// Largest message body accepted. LSP payloads are documents and
/// diagnostics; anything past this is a malformed or hostile length field,
/// and honoring it would mean allocating whatever the peer asked for.
const MAX_MESSAGE_BYTES: usize = 64 * 1024 * 1024;

/// Largest header line accepted, so a stream that never sends `\n` cannot
/// grow the line buffer without bound.
const MAX_HEADER_LINE: usize = 8 * 1024;

/// The result of trying to read one message off the wire.
pub enum Incoming {
    Message(Value),
    /// Framing was intact but the body was not valid JSON. The connection
    /// is still in sync, so the caller can reply with a JSON-RPC parse
    /// error and keep serving.
    Malformed(String),
    /// The peer closed the stream cleanly between messages.
    Eof,
}

/// Read one `Content-Length`-framed message.
pub fn read_message(reader: &mut impl BufRead) -> io::Result<Incoming> {
    let mut content_length: Option<usize> = None;
    let mut saw_header = false;
    let mut line = Vec::new();

    loop {
        line.clear();
        let read = reader
            .by_ref()
            .take(MAX_HEADER_LINE as u64)
            .read_until(b'\n', &mut line)?;
        if read == 0 {
            // EOF. Between messages this is an orderly shutdown; partway
            // through a header block it is a truncated message.
            return if saw_header {
                Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "stream ended inside a header block",
                ))
            } else {
                Ok(Incoming::Eof)
            };
        }
        if read == MAX_HEADER_LINE && !line.ends_with(b"\n") {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "header line exceeds the size limit",
            ));
        }
        saw_header = true;

        let text = std::str::from_utf8(&line)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "header is not UTF-8"))?
            .trim_end_matches(['\r', '\n']);
        if text.is_empty() {
            break;
        }
        // `Content-Type` is accepted and ignored: LSP fixes the body
        // charset at UTF-8, so it carries nothing we act on. Unknown
        // headers are ignored too, per the spec's extensibility rule.
        if let Some((name, value)) = text.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                content_length = Some(value.trim().parse::<usize>().map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidData, "invalid Content-Length")
                })?);
            }
        }
    }

    let length = content_length.ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, "message has no Content-Length")
    })?;
    if length > MAX_MESSAGE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Content-Length {length} exceeds the {MAX_MESSAGE_BYTES} byte limit"),
        ));
    }

    let mut body = vec![0u8; length];
    reader.read_exact(&mut body)?;
    Ok(match serde_json::from_slice::<Value>(&body) {
        Ok(value) => Incoming::Message(value),
        Err(e) => Incoming::Malformed(e.to_string()),
    })
}

/// Write one `Content-Length`-framed message and flush it. Flushing on
/// every message is required: the peer is waiting on this reply and there
/// is no other event that would push the buffer out.
pub fn write_message(writer: &mut impl Write, message: &Value) -> io::Result<()> {
    let body = serde_json::to_vec(message).map_err(io::Error::other)?;
    write!(writer, "Content-Length: {}\r\n\r\n", body.len())?;
    writer.write_all(&body)?;
    writer.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn read_all(input: &[u8]) -> Vec<Incoming> {
        let mut reader = io::BufReader::new(input);
        let mut out = Vec::new();
        loop {
            match read_message(&mut reader).unwrap() {
                Incoming::Eof => return out,
                other => out.push(other),
            }
        }
    }

    #[test]
    fn round_trips_through_the_framing() {
        let message = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"});
        let mut buf = Vec::new();
        write_message(&mut buf, &message).unwrap();
        assert!(buf.starts_with(b"Content-Length: "));

        match read_all(&buf).pop() {
            Some(Incoming::Message(value)) => assert_eq!(value, message),
            _ => panic!("expected one message back"),
        }
    }

    #[test]
    fn reads_several_messages_from_one_stream() {
        let mut buf = Vec::new();
        write_message(&mut buf, &json!({"id": 1})).unwrap();
        write_message(&mut buf, &json!({"id": 2})).unwrap();
        assert_eq!(read_all(&buf).len(), 2);
    }

    #[test]
    fn content_type_header_is_tolerated() {
        let body = br#"{"id":7}"#;
        let mut input = Vec::new();
        input.extend_from_slice(b"Content-Type: application/vscode-jsonrpc; charset=utf-8\r\n");
        input.extend_from_slice(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes());
        input.extend_from_slice(body);
        match read_all(&input).pop() {
            Some(Incoming::Message(value)) => assert_eq!(value["id"], 7),
            _ => panic!("expected the message to parse"),
        }
    }

    #[test]
    fn body_length_is_counted_in_bytes_not_chars() {
        // "é" is two bytes; a char-based length would desynchronize the
        // stream and swallow the following message.
        let message = json!({"msg": "café"});
        let mut buf = Vec::new();
        write_message(&mut buf, &message).unwrap();
        write_message(&mut buf, &json!({"id": 2})).unwrap();
        let messages = read_all(&buf);
        assert_eq!(messages.len(), 2);
    }

    #[test]
    fn eof_between_messages_is_clean() {
        assert!(matches!(
            read_message(&mut io::BufReader::new(&b""[..])).unwrap(),
            Incoming::Eof
        ));
    }

    #[test]
    fn truncated_header_block_is_an_error() {
        let mut reader = io::BufReader::new(&b"Content-Length: 10\r\n"[..]);
        assert!(read_message(&mut reader).is_err());
    }

    #[test]
    fn bad_json_body_keeps_the_stream_in_sync() {
        let mut input = Vec::new();
        input.extend_from_slice(b"Content-Length: 3\r\n\r\n{ ,");
        write_message(&mut input, &json!({"id": 2})).unwrap();
        let messages = read_all(&input);
        assert!(matches!(messages[0], Incoming::Malformed(_)));
        // The next message must still be readable: framing survived.
        assert!(matches!(messages[1], Incoming::Message(_)));
    }

    #[test]
    fn absurd_content_length_is_refused_without_allocating() {
        let header = format!("Content-Length: {}\r\n\r\n", u64::MAX as u128 + 1);
        let mut reader = io::BufReader::new(header.as_bytes());
        assert!(read_message(&mut reader).is_err());

        let header = format!("Content-Length: {}\r\n\r\n", MAX_MESSAGE_BYTES + 1);
        let mut reader = io::BufReader::new(header.as_bytes());
        assert!(read_message(&mut reader).is_err());
    }

    #[test]
    fn unbounded_header_line_is_refused() {
        let mut input = b"Content-Length: ".to_vec();
        input.extend(std::iter::repeat(b'0').take(MAX_HEADER_LINE * 2));
        let mut reader = io::BufReader::new(&input[..]);
        assert!(read_message(&mut reader).is_err());
    }

    #[test]
    fn missing_content_length_is_refused() {
        let mut reader = io::BufReader::new(&b"X-Whatever: 1\r\n\r\n{}"[..]);
        assert!(read_message(&mut reader).is_err());
    }
}
