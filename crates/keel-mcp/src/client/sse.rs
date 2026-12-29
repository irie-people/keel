//! Server-sent events, as bytes arrive. MCP puts one JSON-RPC message in each
//! event's `data`; the other fields are not needed, since keel does not resume
//! a broken stream.

/// Turns a byte stream into the `data` of each event. A chunk may end anywhere,
/// inside a character too, so bytes are kept until their line is whole.
#[derive(Debug, Default)]
pub(crate) struct SseParser {
    line: Vec<u8>,
    data: Option<String>,
    /// The last byte was a CR, so an LF now is the rest of that line end.
    after_cr: bool,
    /// Past the first line, the only one a byte order mark may open.
    begun: bool,
}

impl SseParser {
    /// Feed the next chunk; returns the events it completed. An event without
    /// data (a keep-alive, or the empty one that opens a stream) is dropped.
    /// A line ends with CR, LF or both.
    pub(crate) fn push(&mut self, bytes: &[u8]) -> Vec<String> {
        let mut events = Vec::new();
        for &byte in bytes {
            let after_cr = std::mem::replace(&mut self.after_cr, byte == b'\r');
            match byte {
                b'\n' if after_cr => {}
                b'\r' | b'\n' => events.extend(self.end_line()),
                _ => self.line.push(byte),
            }
        }
        events
    }

    /// Take the line that is now whole; returns the event it completes.
    fn end_line(&mut self) -> Option<String> {
        let line = std::mem::take(&mut self.line);
        let line = String::from_utf8_lossy(&line);
        let mut line = line.as_ref();
        if !std::mem::replace(&mut self.begun, true) {
            line = line.strip_prefix('\u{feff}').unwrap_or(line);
        }
        if line.is_empty() {
            return self.data.take().filter(|data| !data.trim().is_empty());
        }
        let value = line.strip_prefix("data:")?;
        let value = value.strip_prefix(' ').unwrap_or(value);
        match &mut self.data {
            Some(data) => {
                data.push('\n');
                data.push_str(value);
            }
            None => self.data = Some(value.to_string()),
        }
        None
    }

    /// How much is held for an event that is not whole yet.
    pub(crate) fn held(&self) -> usize {
        self.line.len() + self.data.as_ref().map_or(0, String::len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_line_end_and_a_byte_order_mark_are_read() {
        let stream =
            "\u{feff}data: a\n\ndata: b\r\rdata: c\r\n\r\n: x\rdata: d\n\rdata: \u{feff}e\r\r";
        let want = ["a", "b", "c", "d", "\u{feff}e"];
        assert_eq!(SseParser::default().push(stream.as_bytes()), want);
        let mut parser = SseParser::default();
        let bytes = stream.as_bytes().iter();
        let got: Vec<String> = bytes.flat_map(|byte| parser.push(&[*byte])).collect();
        assert_eq!(got, want);
    }

    const STREAM: &str = ": hi\r\nid: 1\r\ndata:\r\n\r\nevent: message\ndata: {\"é\":\ndata: 1}\n\n\
                          :\r\n\r\ndata:x\n\ndata: unfinished";

    #[test]
    fn events_come_out_whole_however_they_are_cut() {
        let want = vec!["{\"é\":\n1}".to_string(), "x".to_string()];
        assert_eq!(SseParser::default().push(STREAM.as_bytes()), want);
        let mut parser = SseParser::default();
        let mut got = Vec::new();
        for byte in STREAM.as_bytes() {
            got.extend(parser.push(&[*byte]));
        }
        assert_eq!(got, want);
        assert_eq!(parser.held(), "data: unfinished".len());
    }
}
