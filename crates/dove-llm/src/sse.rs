//! Server-sent events framing: bytes in, `event:`/`data:`/`id:` events out,
//! split on blank lines (the WHATWG event-stream format). Slice 1.
//!
//! [`SseParser`] is push-based so recorded byte streams can be fed in any
//! chunking; [`SseReader`] pulls from a blocking [`Read`] (the HTTP body).

use std::{collections::VecDeque, io, io::Read};

/// One dispatched event.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SseEvent {
    /// The `event:` field; `None` means the default `message` type.
    pub event: Option<String>,
    /// Every `data:` line of the event, joined with `\n`.
    pub data: String,
    /// The last `id:` seen on the stream, if any.
    pub id: Option<String>,
}

impl SseEvent {
    /// The event type, `message` when none was sent.
    pub fn name(&self) -> &str {
        self.event.as_deref().unwrap_or("message")
    }
}

/// Incremental parser. Lines end in `\n`, `\r\n` or `\r`; a blank line
/// dispatches the pending event; `:` lines are comments.
#[derive(Debug, Default)]
pub struct SseParser {
    line: Vec<u8>,
    /// The previous chunk ended in `\r`: a leading `\n` belongs to it.
    after_cr: bool,
    /// Bytes seen yet (a UTF-8 BOM is skipped once, at the very start).
    started: bool,
    event: Option<String>,
    data: String,
    has_data: bool,
    last_id: Option<String>,
}

impl SseParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed `bytes`; every event they complete is appended to `out`.
    pub fn feed(&mut self, mut bytes: &[u8], out: &mut VecDeque<SseEvent>) {
        if !self.started && !bytes.is_empty() {
            self.started = true;
            if let Some(rest) = bytes.strip_prefix(b"\xEF\xBB\xBF") {
                bytes = rest;
            }
        }
        for &byte in bytes {
            if self.after_cr {
                self.after_cr = false;
                if byte == b'\n' {
                    continue;
                }
            }
            match byte {
                b'\n' => self.end_line(out),
                b'\r' => {
                    self.after_cr = true;
                    self.end_line(out);
                }
                _ => self.line.push(byte),
            }
        }
    }

    /// End of input. A final event that lacks its blank line is still
    /// dispatched (servers that close right after `data:` lose nothing); a
    /// partial line is processed first.
    pub fn finish(&mut self) -> Option<SseEvent> {
        let mut out = VecDeque::new();
        if !self.line.is_empty() {
            self.end_line(&mut out);
        }
        self.dispatch(&mut out);
        out.pop_front()
    }

    fn end_line(&mut self, out: &mut VecDeque<SseEvent>) {
        if self.line.is_empty() {
            self.dispatch(out);
            return;
        }
        let line = std::mem::take(&mut self.line);
        let line = String::from_utf8_lossy(&line);
        if line.starts_with(':') {
            return;
        }
        let (field, value) = match line.find(':') {
            Some(colon) => {
                let value = &line[colon + 1..];
                (&line[..colon], value.strip_prefix(' ').unwrap_or(value))
            }
            None => (&line[..], ""),
        };
        match field {
            "event" => self.event = Some(value.to_owned()),
            "data" => {
                if self.has_data {
                    self.data.push('\n');
                }
                self.data.push_str(value);
                self.has_data = true;
            }
            "id" if !value.contains('\0') => self.last_id = Some(value.to_owned()),
            _ => {}
        }
    }

    fn dispatch(&mut self, out: &mut VecDeque<SseEvent>) {
        let event = self.event.take();
        if !self.has_data {
            return;
        }
        self.has_data = false;
        out.push_back(SseEvent { event, data: std::mem::take(&mut self.data), id: self.last_id.clone() });
    }
}

/// Pulls events from a blocking reader. Each `next` blocks until one event
/// is complete or the stream ends.
pub struct SseReader<R> {
    reader: R,
    parser: SseParser,
    ready: VecDeque<SseEvent>,
    buf: Box<[u8]>,
    done: bool,
}

impl<R: Read> SseReader<R> {
    pub fn new(reader: R) -> Self {
        Self {
            reader,
            parser: SseParser::new(),
            ready: VecDeque::new(),
            buf: vec![0; 16 * 1024].into_boxed_slice(),
            done: false,
        }
    }

    /// The next event; `Ok(None)` at a clean end of stream.
    pub fn next_event(&mut self) -> io::Result<Option<SseEvent>> {
        loop {
            if let Some(event) = self.ready.pop_front() {
                return Ok(Some(event));
            }
            if self.done {
                return Ok(None);
            }
            match self.reader.read(&mut self.buf) {
                Ok(0) => {
                    self.done = true;
                    return Ok(self.parser.finish());
                }
                Ok(read) => self.parser.feed(&self.buf[..read], &mut self.ready),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => {
                    self.done = true;
                    return Err(error);
                }
            }
        }
    }
}

impl<R: Read> Iterator for SseReader<R> {
    type Item = io::Result<SseEvent>;

    fn next(&mut self) -> Option<Self::Item> {
        self.next_event().transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_chunked(input: &[u8], chunk: usize) -> Vec<SseEvent> {
        let mut parser = SseParser::new();
        let mut out = VecDeque::new();
        for piece in input.chunks(chunk) {
            parser.feed(piece, &mut out);
        }
        out.extend(parser.finish());
        out.into()
    }

    #[test]
    fn frames_events_on_blank_lines_in_any_chunking() {
        let input = "\u{feff}: comment\nevent: message_start\ndata: {\"a\":1}\n\n\
                     data: line one\r\ndata:line two\r\n\r\n\
                     id: 7\revent: ping\rdata: {}\r\r"
            .as_bytes();
        let expected = vec![
            SseEvent { event: Some("message_start".into()), data: "{\"a\":1}".into(), id: None },
            SseEvent { event: None, data: "line one\nline two".into(), id: None },
            SseEvent { event: Some("ping".into()), data: "{}".into(), id: Some("7".into()) },
        ];
        for chunk in [1, 2, 3, 7, input.len()] {
            assert_eq!(parse_chunked(input, chunk), expected, "chunk size {chunk}");
        }
        assert_eq!(expected[1].name(), "message");
    }

    #[test]
    fn events_without_data_are_dropped_and_a_trailing_event_is_kept() {
        let events = parse_chunked(b"event: lonely\n\ndata: [DONE]", 4);
        assert_eq!(events, vec![SseEvent { event: None, data: "[DONE]".into(), id: None }]);
    }

    #[test]
    fn splits_multibyte_characters_across_chunks() {
        let input = "data: héllo ✓\n\n".as_bytes();
        assert_eq!(parse_chunked(input, 1)[0].data, "héllo ✓");
    }

    #[test]
    fn reader_pulls_from_a_blocking_source() {
        let body: &[u8] = b"data: 1\n\ndata: 2\n\n";
        let events: Vec<_> = SseReader::new(body).map(|event| event.unwrap().data).collect();
        assert_eq!(events, ["1", "2"]);
    }
}
