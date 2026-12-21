//! A server-sent events parser that takes bytes as they arrive.
//!
//! The network hands over chunks that can end anywhere: inside a line, or in
//! the middle of a UTF-8 character. The parser keeps bytes until a whole line
//! has arrived, so a stream fed one byte at a time parses exactly as one fed
//! whole.

/// One dispatched event: its `event:` name, if any, and its `data:` lines
/// joined with `\n`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SseFrame {
    /// The `event:` field, when the frame had one.
    pub event: Option<String>,
    /// Every `data:` line of the frame, joined with newlines.
    pub data: String,
}

/// Turns a byte stream into [`SseFrame`]s. Lines end at `\n` (a trailing `\r`
/// is dropped); a blank line ends a frame; lines starting with `:` are
/// comments.
#[derive(Debug, Default)]
pub struct SseParser {
    buf: Vec<u8>,
    event: Option<String>,
    data: Option<String>,
}

impl SseParser {
    /// An empty parser.
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed the next chunk; returns the frames it completed, in order.
    pub fn push(&mut self, bytes: &[u8]) -> Vec<SseFrame> {
        self.buf.extend_from_slice(bytes);
        let mut frames = Vec::new();
        let mut start = 0;
        while let Some(pos) = self.buf[start..].iter().position(|&b| b == b'\n') {
            let end = start + pos;
            let mut line = &self.buf[start..end];
            if let Some(stripped) = line.strip_suffix(b"\r") {
                line = stripped;
            }
            let line = String::from_utf8_lossy(line).into_owned();
            start = end + 1;
            if let Some(frame) = self.line(&line) {
                frames.push(frame);
            }
        }
        self.buf.drain(..start);
        frames
    }

    fn line(&mut self, line: &str) -> Option<SseFrame> {
        if line.is_empty() {
            let event = self.event.take();
            return self.data.take().map(|data| SseFrame { event, data });
        }
        if line.starts_with(':') {
            return None;
        }
        let (field, value) = match line.split_once(':') {
            Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
            None => (line, ""),
        };
        match field {
            "event" => self.event = Some(value.to_string()),
            "data" => match &mut self.data {
                Some(d) => {
                    d.push('\n');
                    d.push_str(value);
                }
                None => self.data = Some(value.to_string()),
            },
            _ => {}
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_frames_comments_and_multiline_data() {
        let mut p = SseParser::new();
        let frames =
            p.push(b": hello\r\nevent: ping\r\ndata: {}\r\n\r\ndata: a\ndata: b\n\nevent: x\n\n");
        assert_eq!(
            frames,
            vec![
                SseFrame {
                    event: Some("ping".into()),
                    data: "{}".into()
                },
                SseFrame {
                    event: None,
                    data: "a\nb".into()
                },
            ]
        );
    }

    #[test]
    fn keeps_a_split_utf8_character() {
        let text = "data: héllo\n\n".as_bytes();
        let mut p = SseParser::new();
        let mut frames = Vec::new();
        for b in text {
            frames.extend(p.push(&[*b]));
        }
        assert_eq!(frames[0].data, "héllo");
    }
}
