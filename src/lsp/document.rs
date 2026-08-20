//! Open-buffer storage and the coordinate translation the protocol needs.
//!
//! alint and LSP disagree about how to name a position in three separate
//! ways, and every one of them is a source of off-by-one squiggles:
//!
//! | | alint ([`crate::yaml::Pos`]) | LSP |
//! |---|---|---|
//! | line | 1-based | 0-based |
//! | column origin | 0-based | 0-based |
//! | column unit | Unicode scalars (chars) | negotiated: UTF-16 by default |
//!
//! The column unit is the one that actually bites. yaml-rust2 advances its
//! marker once per character, and the text-level rules count with
//! `chars().count()`, so alint columns are char counts throughout. LSP
//! clients, unless they negotiate otherwise, count UTF-16 code units — so
//! a line containing an emoji shifts every column after it by one, and a
//! diagnostic anchored past that point lands on the wrong character.
//! [`Document`] does the conversion in both directions against the actual
//! line text, which is the only way to get it right.

/// How a client counts columns, as negotiated during `initialize`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PositionEncoding {
    /// Byte offsets. Cheapest for us, but only offered by 3.17 clients.
    Utf8,
    /// UTF-16 code units — the protocol default, so also our fallback.
    Utf16,
    /// Unicode scalars, i.e. exactly alint's own unit.
    Utf32,
}

impl PositionEncoding {
    pub fn as_str(self) -> &'static str {
        match self {
            PositionEncoding::Utf8 => "utf-8",
            PositionEncoding::Utf16 => "utf-16",
            PositionEncoding::Utf32 => "utf-32",
        }
    }

    fn width(self, c: char) -> u32 {
        match self {
            PositionEncoding::Utf8 => c.len_utf8() as u32,
            PositionEncoding::Utf16 => c.len_utf16() as u32,
            PositionEncoding::Utf32 => 1,
        }
    }
}

/// One open buffer, kept as the client's text plus a line index.
///
/// The client owns the authoritative content; we only mirror it. Sync is
/// full-text (see [`crate::lsp::server`]), so an update is a wholesale
/// replacement and the index is simply rebuilt — no incremental-edit
/// arithmetic to get wrong.
pub struct Document {
    text: String,
    /// Byte offset at which each line begins. Never empty.
    line_starts: Vec<usize>,
    /// The client's version counter, echoed back on publishDiagnostics so
    /// the editor can discard diagnostics for text it has already replaced.
    pub version: i64,
}

impl Document {
    pub fn new(text: String, version: i64) -> Self {
        let line_starts = index_lines(&text);
        Document {
            text,
            line_starts,
            version,
        }
    }

    pub fn replace(&mut self, text: String, version: i64) {
        self.line_starts = index_lines(&text);
        self.text = text;
        self.version = version;
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn line_count(&self) -> u32 {
        self.line_starts.len() as u32
    }

    /// Index of the last line, for clamping. Always valid.
    fn last_line(&self) -> u32 {
        self.line_count() - 1
    }

    /// One line's text, without its terminator. Out-of-range indices yield
    /// `""` rather than panicking: line numbers reaching this method come
    /// from rule spans and from client requests, and neither is worth
    /// crashing the server over.
    pub fn line(&self, line: u32) -> &str {
        let Some(&start) = self.line_starts.get(line as usize) else {
            return "";
        };
        let end = self
            .line_starts
            .get(line as usize + 1)
            .map(|&next| next - 1) // drop the '\n'
            .unwrap_or(self.text.len());
        self.text[start..end].trim_end_matches('\r')
    }

    /// Convert an alint position (1-based line, char column) into an LSP
    /// one (0-based line, column in `encoding` units), clamped into the
    /// document. Clamping matters because a rule may anchor a finding to
    /// the line *after* the last one — `yaml[new-line-at-end-of-file]`
    /// does exactly that on an empty file — and an out-of-range position
    /// makes some clients drop the whole diagnostic batch.
    pub fn to_lsp(&self, line: u32, char_col: u32, encoding: PositionEncoding) -> (u32, u32) {
        let line0 = line.saturating_sub(1).min(self.last_line());
        (line0, self.encode_col(line0, char_col, encoding))
    }

    /// Column-only half of [`Self::to_lsp`], for a line index already
    /// known to be in range.
    pub fn encode_col(&self, line0: u32, char_col: u32, encoding: PositionEncoding) -> u32 {
        encode_col(self.line(line0), char_col, encoding)
    }

    /// The inverse: an LSP column back to a char column, for requests that
    /// arrive as positions (hover, code actions).
    pub fn decode_col(&self, line0: u32, column: u32, encoding: PositionEncoding) -> u32 {
        decode_col(self.line(line0), column, encoding)
    }

    /// Byte offset of a char column on a line, for checking an edit's
    /// range against the buffer before it is offered. `None` when the
    /// position does not exist; a column exactly at the end of a line is
    /// a valid insertion point and does. Mirrors the applier's own
    /// resolution in [`crate::fix`] so the server and `--fix` agree on
    /// which edits are applicable.
    pub fn offset(&self, line0: u32, char_col: u32) -> Option<usize> {
        let &start = self.line_starts.get(line0 as usize)?;
        let text = self.line(line0);
        let mut offset = start;
        for (column, c) in text.chars().enumerate() {
            if column == char_col as usize {
                return Some(offset);
            }
            offset += c.len_utf8();
        }
        (char_col as usize == text.chars().count()).then_some(offset)
    }

    /// LSP column just past the end of a line — the insertion point for an
    /// appended `# noqa` comment.
    pub fn line_end_col(&self, line0: u32, encoding: PositionEncoding) -> u32 {
        encode_col(self.line(line0), u32::MAX, encoding)
    }
}

fn index_lines(text: &str) -> Vec<usize> {
    let mut starts = Vec::with_capacity(text.len() / 32 + 1);
    starts.push(0);
    for (offset, byte) in text.bytes().enumerate() {
        if byte == b'\n' {
            starts.push(offset + 1);
        }
    }
    starts
}

/// Char column -> encoded column. Saturates at the end of the line.
fn encode_col(line: &str, char_col: u32, encoding: PositionEncoding) -> u32 {
    if encoding == PositionEncoding::Utf32 {
        return char_col.min(line.chars().count() as u32);
    }
    line.chars()
        .take(char_col as usize)
        .map(|c| encoding.width(c))
        .sum()
}

/// Encoded column -> char column. A column landing inside a multi-unit
/// character (the middle of a surrogate pair) resolves to that character,
/// which is the only sensible reading of a cursor that cannot really be
/// there.
fn decode_col(line: &str, column: u32, encoding: PositionEncoding) -> u32 {
    if encoding == PositionEncoding::Utf32 {
        return column.min(line.chars().count() as u32);
    }
    let mut used = 0u32;
    for (index, c) in line.chars().enumerate() {
        let next = used + encoding.width(c);
        // `column` falls within this character's units — including the
        // interior of a surrogate pair, where no cursor can really sit.
        if column < next {
            return index as u32;
        }
        used = next;
    }
    line.chars().count() as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_split_without_their_terminators() {
        let doc = Document::new("a: 1\nb: 2\n".to_string(), 1);
        // A trailing newline opens a final empty line, which is how
        // editors count too (the cursor can sit there).
        assert_eq!(doc.line_count(), 3);
        assert_eq!(doc.line(0), "a: 1");
        assert_eq!(doc.line(1), "b: 2");
        assert_eq!(doc.line(2), "");
        assert_eq!(doc.line(99), "");
    }

    #[test]
    fn crlf_terminators_are_stripped() {
        let doc = Document::new("a: 1\r\nb: 2\r\n".to_string(), 1);
        assert_eq!(doc.line(0), "a: 1");
        assert_eq!(doc.line(1), "b: 2");
    }

    #[test]
    fn file_without_trailing_newline_has_no_phantom_line() {
        let doc = Document::new("a: 1".to_string(), 1);
        assert_eq!(doc.line_count(), 1);
        assert_eq!(doc.line(0), "a: 1");
    }

    #[test]
    fn ascii_columns_are_identical_in_every_encoding() {
        let doc = Document::new("- name: hello\n".to_string(), 1);
        for encoding in [
            PositionEncoding::Utf8,
            PositionEncoding::Utf16,
            PositionEncoding::Utf32,
        ] {
            assert_eq!(doc.to_lsp(1, 8, encoding), (0, 8));
            assert_eq!(doc.decode_col(0, 8, encoding), 8);
        }
    }

    #[test]
    fn non_ascii_shifts_columns_per_encoding() {
        // "é" is 1 char, 2 UTF-8 bytes, 1 UTF-16 unit.
        // "🎉" is 1 char, 4 UTF-8 bytes, 2 UTF-16 units.
        let doc = Document::new("- name: café🎉 x\n".to_string(), 1);
        let char_col = 13; // the space before "x"
        assert_eq!(doc.line(0).chars().nth(12), Some('🎉'));

        // 13 characters, of which one is 2 UTF-16 units and one is 2
        // UTF-8 bytes on top of the emoji's 4.
        assert_eq!(doc.encode_col(0, char_col, PositionEncoding::Utf32), 13);
        assert_eq!(doc.encode_col(0, char_col, PositionEncoding::Utf16), 14);
        assert_eq!(doc.encode_col(0, char_col, PositionEncoding::Utf8), 17);
    }

    #[test]
    fn column_conversion_round_trips() {
        let doc = Document::new("key: café🎉 tail\n".to_string(), 1);
        let char_count = doc.line(0).chars().count() as u32;
        for encoding in [
            PositionEncoding::Utf8,
            PositionEncoding::Utf16,
            PositionEncoding::Utf32,
        ] {
            for char_col in 0..=char_count {
                let encoded = doc.encode_col(0, char_col, encoding);
                assert_eq!(
                    doc.decode_col(0, encoded, encoding),
                    char_col,
                    "{encoding:?} column {char_col} did not round-trip"
                );
            }
        }
    }

    #[test]
    fn positions_past_the_end_are_clamped_into_range() {
        let doc = Document::new("a: 1\n".to_string(), 1);
        let (line, _) = doc.to_lsp(9999, 0, PositionEncoding::Utf16);
        assert_eq!(line, doc.line_count() - 1);
        // A column past the end of a line saturates rather than wrapping.
        assert_eq!(doc.encode_col(0, 9999, PositionEncoding::Utf16), 4);
        assert_eq!(doc.decode_col(0, 9999, PositionEncoding::Utf16), 4);
    }

    #[test]
    fn column_inside_a_surrogate_pair_resolves_to_that_character() {
        let doc = Document::new("🎉x\n".to_string(), 1);
        // UTF-16 column 1 is the low half of the emoji: no cursor can
        // really be there, so it reads as the emoji itself.
        assert_eq!(doc.decode_col(0, 1, PositionEncoding::Utf16), 0);
        assert_eq!(doc.decode_col(0, 2, PositionEncoding::Utf16), 1);
    }

    #[test]
    fn line_end_col_is_the_append_point() {
        let doc = Document::new("- ping:  \n".to_string(), 1);
        assert_eq!(doc.line_end_col(0, PositionEncoding::Utf16), 9);
    }
}
