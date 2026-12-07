//! What the shown container has said: its log as lines, kept to the newest few thousand.

use crate::client::Kind;

/// The most lines kept; older ones are dropped as new ones come.
const KEEP: usize = 5000;

#[derive(Default)]
pub struct Logs {
    /// The container these lines are of.
    pub of: Option<String>,
    pub lines: Vec<(Kind, String)>,
    /// How many lines were dropped from the front, so a line keeps its number (`dropped + index`) as others go.
    pub dropped: u64,
    /// What came after the last line break of each stream, waiting for the rest of its line.
    partial_out: String,
    partial_err: String,
    /// Counts the log streams begun, so pieces of a stream that was replaced are dropped.
    pub generation: u64,
    pub ended: bool,
}

impl Logs {
    /// Starts over for another container (or none), and returns the new stream's generation.
    pub fn begin(&mut self, of: Option<String>) -> u64 {
        self.generation += 1;
        *self = Logs { of, generation: self.generation, ..Logs::default() };
        self.generation
    }

    pub fn push(&mut self, kind: Kind, bytes: &[u8]) {
        let text = String::from_utf8_lossy(bytes);
        let partial = match kind {
            Kind::Out => &mut self.partial_out,
            Kind::Err => &mut self.partial_err,
        };
        partial.push_str(&text);
        while let Some(end) = partial.find('\n') {
            let line: String = partial.drain(..=end).collect();
            self.lines.push((kind, line.trim_end_matches(['\n', '\r']).to_string()));
        }
        if self.lines.len() > KEEP {
            let extra = self.lines.len() - KEEP;
            self.lines.drain(..extra);
            self.dropped += extra as u64;
        }
    }

    /// The stream ended: what is left of a line is a line.
    pub fn end(&mut self) {
        for (kind, partial) in
            [(Kind::Out, std::mem::take(&mut self.partial_out)), (Kind::Err, std::mem::take(&mut self.partial_err))]
        {
            if !partial.is_empty() {
                self.lines.push((kind, partial));
            }
        }
        self.ended = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_whole_however_the_bytes_come() {
        let mut logs = Logs::default();
        logs.begin(Some("web".into()));
        logs.push(Kind::Out, b"hel");
        logs.push(Kind::Err, b"oops\n");
        logs.push(Kind::Out, b"lo\nwor");
        logs.end();
        assert_eq!(
            logs.lines,
            vec![(Kind::Err, "oops".to_string()), (Kind::Out, "hello".to_string()), (Kind::Out, "wor".to_string())]
        );
    }

    #[test]
    fn a_new_stream_drops_the_old_lines_and_counts_up() {
        let mut logs = Logs::default();
        let first = logs.begin(Some("a".into()));
        logs.push(Kind::Out, b"x\n");
        let second = logs.begin(Some("b".into()));
        assert!(second > first);
        assert!(logs.lines.is_empty());
        assert_eq!(logs.of.as_deref(), Some("b"));
    }
}
