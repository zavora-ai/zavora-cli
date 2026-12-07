//! Chunks of whole lines, so every passage carries the line range it came from.
//!
//! `adk-rag`'s chunkers record no position, and its recursive chunker joins
//! words without their spaces when a sentence outgrows a chunk; a project index
//! needs `path:12-40` and the exact text of those lines.

use adk_rag::{Chunk, Chunker, Document};

/// Metadata key of a chunk's first line, counted from 1.
pub const START_LINE: &str = "start_line";
/// Metadata key of a chunk's last line.
pub const END_LINE: &str = "end_line";

/// Splits a document into runs of whole lines of at most `max_bytes`.
///
/// A chunk ends early at a blank line once it is half full, or before a
/// Markdown heading once it is a third full, so passages follow paragraphs,
/// sections and functions. A chunk cut by size repeats its last
/// `overlap_lines` lines at the start of the next. A single line longer than
/// `max_bytes` becomes several chunks with the same line range.
///
/// # Example
///
/// ```
/// use adk_rag::{Chunker, Document};
/// use zavora_cli::rag::chunker::{LineChunker, START_LINE};
///
/// let chunks = LineChunker::new(64, 1).chunk(&Document::new("notes.md", "one\ntwo\n"));
/// assert_eq!(chunks[0].metadata[START_LINE], "1");
/// ```
#[derive(Debug, Clone)]
pub struct LineChunker {
    max_bytes: usize,
    overlap_lines: usize,
}

impl LineChunker {
    /// A chunker of at most `max_bytes` (at least 64) per chunk.
    pub fn new(max_bytes: usize, overlap_lines: usize) -> Self {
        Self {
            max_bytes: max_bytes.max(64),
            overlap_lines,
        }
    }
}

impl Default for LineChunker {
    /// About 400 tokens per chunk, which fits every supported embedder's input.
    fn default() -> Self {
        Self::new(1500, 2)
    }
}

/// One finished chunk before it becomes an `adk_rag::Chunk`.
struct Span {
    text: String,
    start: usize,
    end: usize,
}

fn floor_char_boundary(text: &str, index: usize) -> usize {
    let mut index = index.min(text.len());
    while !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

impl LineChunker {
    fn spans(&self, text: &str) -> Vec<Span> {
        let lines: Vec<&str> = text.split_inclusive('\n').collect();
        let mut spans = Vec::new();
        let mut first = 0usize;
        while first < lines.len() {
            let line = lines[first];
            if line.len() > self.max_bytes {
                let mut rest = line;
                while !rest.is_empty() {
                    let mut cut = floor_char_boundary(rest, self.max_bytes);
                    if cut == 0 {
                        cut = rest.chars().next().map_or(rest.len(), char::len_utf8);
                    }
                    spans.push(Span {
                        text: rest[..cut].to_string(),
                        start: first + 1,
                        end: first + 1,
                    });
                    rest = &rest[cut..];
                }
                first += 1;
                continue;
            }

            let mut bytes = 0usize;
            let mut last = first;
            let mut cut_by_size = false;
            while last < lines.len() {
                let line = lines[last];
                if bytes + line.len() > self.max_bytes {
                    cut_by_size = true;
                    break;
                }
                let heading = line.trim_start().starts_with('#');
                if heading && last > first && bytes * 3 >= self.max_bytes {
                    break;
                }
                bytes += line.len();
                last += 1;
                if line.trim().is_empty() && bytes * 2 >= self.max_bytes {
                    break;
                }
            }
            spans.push(Span {
                text: lines[first..last].concat(),
                start: first + 1,
                end: last,
            });
            first = if cut_by_size && last - first > self.overlap_lines {
                last - self.overlap_lines
            } else {
                last
            };
        }
        spans.retain(|span| !span.text.trim().is_empty());
        spans
    }
}

impl Chunker for LineChunker {
    fn chunk(&self, document: &Document) -> Vec<Chunk> {
        self.spans(&document.text)
            .into_iter()
            .enumerate()
            .map(|(index, span)| {
                Chunk::from_document(document, format!("{}#{index}", document.id), span.text)
                    .with_metadata(START_LINE, span.start.to_string())
                    .with_metadata(END_LINE, span.end.to_string())
            })
            .collect()
    }
}

/// Whether `text` still appears in lines `start..=end` of `current`, the file's
/// content now.
pub fn lines_contain(current: &str, start: usize, end: usize, text: &str) -> bool {
    if start == 0 || end < start {
        return false;
    }
    let segment: String = current
        .split_inclusive('\n')
        .skip(start - 1)
        .take(end - start + 1)
        .collect();
    segment.contains(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ranges(chunker: &LineChunker, text: &str) -> Vec<(usize, usize)> {
        chunker
            .spans(text)
            .iter()
            .map(|span| (span.start, span.end))
            .collect()
    }

    #[test]
    fn chunks_are_the_exact_text_of_their_line_range() {
        let text: String = (1..=40).map(|n| format!("line number {n}\n")).collect();
        let chunker = LineChunker::new(100, 1);
        let chunks = chunker.chunk(&Document::new("a.txt", text.clone()));
        assert!(chunks.len() > 1);
        for chunk in &chunks {
            let start: usize = chunk.metadata[START_LINE].parse().unwrap();
            let end: usize = chunk.metadata[END_LINE].parse().unwrap();
            let expected: String = text
                .split_inclusive('\n')
                .skip(start - 1)
                .take(end - start + 1)
                .collect();
            assert_eq!(chunk.text, expected);
            assert!(chunk.text.len() <= 100);
            assert!(lines_contain(&text, start, end, &chunk.text));
        }
        assert_eq!(chunks[0].id, "a.txt#0");
    }

    #[test]
    fn size_cuts_overlap_and_paragraphs_do_not() {
        // Seven 15-byte lines: a 64-byte chunk holds four, then repeats one.
        let text = "aaaaaaaaaaaaaa\n".repeat(7);
        assert_eq!(ranges(&LineChunker::new(64, 1), &text), [(1, 4), (4, 7)]);
        let paragraphs = "first paragraph of text that runs long\n\n\
                          second paragraph of text that runs on\n\nthird one\n";
        assert_eq!(
            ranges(&LineChunker::new(64, 1), paragraphs),
            [(1, 2), (3, 4), (5, 5)]
        );
    }

    #[test]
    fn a_heading_starts_a_new_chunk_and_long_lines_are_split() {
        let text = "intro line one\nintro line two\n# Usage\nrun it\n";
        assert_eq!(ranges(&LineChunker::new(90, 0), text), [(1, 2), (3, 4)]);

        let long = format!("short\n{}\nend\n", "é".repeat(100));
        let spans = LineChunker::new(64, 0).spans(&long);
        assert!(spans.iter().all(|span| span.text.len() <= 64));
        assert!(spans.iter().filter(|span| span.start == 2).count() >= 3);
        assert_eq!(
            spans
                .iter()
                .filter(|span| span.start == 2)
                .map(|span| span.text.as_str())
                .collect::<String>(),
            format!("{}\n", "é".repeat(100))
        );
    }

    #[test]
    fn a_changed_file_no_longer_contains_the_passage() {
        let before = "fn main() {\n    run();\n}\n";
        assert!(lines_contain(before, 2, 2, "    run();\n"));
        let after = "fn main() {\n    stop();\n}\n";
        assert!(!lines_contain(after, 2, 2, "    run();\n"));
        assert!(!lines_contain(after, 0, 2, "fn"));
    }
}
