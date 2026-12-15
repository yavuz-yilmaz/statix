use std::borrow::Cow;

use crate::model::{Language, SourceFile};

use super::is_js;

pub(super) struct Comment<'a> {
    pub line: usize,
    pub raw: &'a str,
    pub block: bool,
}

pub(super) struct Source<'a> {
    pub file: &'a SourceFile,
    comments_only_masked: String,
    strings_and_comments_masked: String,
    pub comments: Vec<Comment<'a>>,
    pub starts: Vec<usize>,
    triple_quoted_lines: Vec<bool>,
}

impl<'a> Source<'a> {
    pub fn new(file: &'a SourceFile) -> Self {
        let text = &file.text;
        let bytes = text.as_bytes();
        let mut comments_only_masked = bytes.to_vec();
        let mut strings_and_comments_masked = bytes.to_vec();
        let starts = std::iter::once(0)
            .chain(text.match_indices('\n').map(|(index, _)| index + 1))
            .collect::<Vec<_>>();
        let mut comments = Vec::new();
        let mut triple_quoted_lines = vec![false; starts.len()];
        let mut at = 0;
        while at < bytes.len() {
            let tail = &bytes[at..];
            let line_comment = match file.language {
                Language::Python | Language::Ruby => tail.starts_with(b"#"),
                Language::Php => tail.starts_with(b"#") || tail.starts_with(b"//"),
                _ => tail.starts_with(b"//"),
            };
            let block_comment = !matches!(file.language, Language::Python | Language::Ruby)
                && tail.starts_with(b"/*");
            if line_comment || block_comment {
                let end = if block_comment {
                    block_comment_end(
                        bytes,
                        at,
                        matches!(file.language, Language::Rust | Language::Scala),
                    )
                } else {
                    find_byte(bytes, at, b'\n')
                };
                let line = starts.partition_point(|&offset| offset <= at);
                comments.push(Comment {
                    line,
                    raw: &text[at..end],
                    block: block_comment,
                });
                blank(&mut comments_only_masked[at..end]);
                blank(&mut strings_and_comments_masked[at..end]);
                at = end;
                continue;
            }

            if matches!(bytes[at], b'\'' | b'"' | b'`' | b'r')
                && let Some((opener, closer, escapes, multiline)) =
                    string_delimiter(bytes, at, file.language)
            {
                let start = at + opener;
                let end = if file.language == Language::Python && python_f_string(bytes, at) {
                    python_f_string_end(bytes, start, &closer)
                } else {
                    string_end(bytes, start, &closer, escapes, multiline)
                };
                if opener == 3 && file.language == Language::Python {
                    let first_line = starts.partition_point(|&offset| offset <= at) - 1;
                    let last_line =
                        starts.partition_point(|&offset| offset <= end.min(bytes.len())) - 1;
                    for line in triple_quoted_lines
                        .iter_mut()
                        .take(last_line + 1)
                        .skip(first_line)
                    {
                        *line = true;
                    }
                }
                blank(&mut strings_and_comments_masked[start..end]);
                at = if bytes[end..].starts_with(&closer) {
                    end + closer.len()
                } else {
                    end
                };
                continue;
            }

            if is_js(file.language) && bytes[at] == b'/' && is_js_regex_start(bytes, at) {
                let end = js_regex_end(bytes, at);
                if end > at {
                    blank(&mut strings_and_comments_masked[at..end]);
                    at = end;
                    continue;
                }
            }
            at += 1;
        }
        Self {
            file,
            comments_only_masked: String::from_utf8(comments_only_masked)
                .expect("byte-length mask preserves UTF-8"),
            strings_and_comments_masked: String::from_utf8(strings_and_comments_masked)
                .expect("byte-length mask preserves UTF-8"),
            comments,
            starts,
            triple_quoted_lines,
        }
    }

    pub fn raw(&self) -> &str {
        &self.file.text
    }

    pub fn code(&self) -> &str {
        &self.comments_only_masked
    }

    pub fn structural(&self) -> &str {
        &self.strings_and_comments_masked
    }

    pub fn triple_quoted(&self, zero_based_line: usize) -> bool {
        self.triple_quoted_lines
            .get(zero_based_line)
            .copied()
            .unwrap_or(false)
    }

    pub fn location(&self, offset: usize) -> (usize, usize) {
        location(&self.starts, self.raw(), offset)
    }
}

fn location(starts: &[usize], text: &str, offset: usize) -> (usize, usize) {
    let index = starts.partition_point(|&start| start <= offset) - 1;
    let column = text
        .get(starts[index]..offset)
        .map_or(0, |prefix| prefix.encode_utf16().count());
    (index + 1, column + 1)
}

fn blank(bytes: &mut [u8]) {
    for byte in bytes {
        if !matches!(*byte, b'\n' | b'\r' | b'\t') {
            *byte = b' ';
        }
    }
}

fn find_byte(bytes: &[u8], start: usize, target: u8) -> usize {
    bytes[start..]
        .iter()
        .position(|&b| b == target)
        .map_or(bytes.len(), |index| start + index)
}

fn block_comment_end(bytes: &[u8], start: usize, nested: bool) -> usize {
    let mut depth = 1;
    let mut at = start + 2;
    while at + 1 < bytes.len() {
        if bytes[at..].starts_with(b"*/") {
            depth -= 1;
            if depth == 0 {
                return at + 2;
            }
            at += 2;
        } else if nested && bytes[at..].starts_with(b"/*") {
            depth += 1;
            at += 2;
        } else {
            at += 1;
        }
    }
    bytes.len()
}

fn string_delimiter(
    bytes: &[u8],
    start: usize,
    language: Language,
) -> Option<(usize, Cow<'_, [u8]>, bool, bool)> {
    let byte = bytes[start];
    let tail = &bytes[start..];
    if language == Language::Rust && byte == b'r' {
        let hashes = tail[1..].iter().take_while(|&&ch| ch == b'#').count();
        if tail.get(1 + hashes) == Some(&b'"') {
            let mut end = vec![b'"'];
            end.resize(hashes + 1, b'#');
            return Some((hashes + 2, Cow::Owned(end), false, true));
        }
    }
    if language == Language::Rust && byte == b'\'' {
        let next = *tail.get(1)?;
        if next.is_ascii_alphabetic() && tail.get(2) != Some(&b'\'') {
            return None;
        }
    }
    if byte == b'`' && (is_js(language) || language == Language::Go) {
        return Some((1, Cow::Borrowed(&tail[..1]), language != Language::Go, true));
    }
    if !matches!(byte, b'\'' | b'"') {
        return None;
    }
    if tail.get(..3).is_some_and(|part| part == [byte; 3])
        && matches!(
            language,
            Language::Python | Language::Java | Language::Scala | Language::CSharp
        )
    {
        return Some((
            3,
            Cow::Borrowed(&tail[..3]),
            language == Language::Python,
            true,
        ));
    }
    Some((1, Cow::Borrowed(&tail[..1]), true, false))
}

fn string_end(
    bytes: &[u8],
    mut at: usize,
    delimiter: &[u8],
    escapes: bool,
    multiline: bool,
) -> usize {
    while at < bytes.len() {
        if escapes && bytes[at] == b'\\' {
            at = (at + 2).min(bytes.len());
            continue;
        }
        if bytes[at..].starts_with(delimiter) || (!multiline && bytes[at] == b'\n') {
            break;
        }
        at += 1;
    }
    at
}

fn python_f_string(bytes: &[u8], quote: usize) -> bool {
    let start = bytes[..quote]
        .iter()
        .rposition(|b| !b.is_ascii_alphabetic())
        .map_or(0, |at| at + 1);
    let prefix = &bytes[start..quote];
    !prefix.is_empty()
        && prefix.len() <= 3
        && (start == 0 || (!bytes[start - 1].is_ascii_digit() && bytes[start - 1] != b'_'))
        && prefix.iter().all(|b| b"bBfFrRuU".contains(b))
        && prefix.iter().any(|b| matches!(b, b'f' | b'F'))
}

fn python_f_string_end(bytes: &[u8], mut at: usize, delimiter: &[u8]) -> usize {
    while at < bytes.len() {
        if bytes[at..].starts_with(delimiter) {
            break;
        }
        match bytes[at] {
            b'\\' => at = (at + 2).min(bytes.len()),
            b'{' if bytes.get(at + 1) == Some(&b'{') => at += 2,
            b'{' => {
                let mut depth = 1;
                at += 1;
                while at < bytes.len() && depth > 0 {
                    match bytes[at] {
                        b'{' => depth += 1,
                        b'}' => depth -= 1,
                        b'\'' | b'"' => {
                            let (opener, close, escapes, multiline) =
                                string_delimiter(bytes, at, Language::Python).expect("quote");
                            let end = string_end(bytes, at + opener, &close, escapes, multiline);
                            at = if bytes[end..].starts_with(&close) {
                                end + close.len()
                            } else {
                                end
                            };
                            continue;
                        }
                        _ => {}
                    }
                    at += 1;
                }
            }
            _ => at += 1,
        }
    }
    at
}

fn is_js_regex_start(bytes: &[u8], index: usize) -> bool {
    bytes[..index]
        .iter()
        .rev()
        .find(|byte| !byte.is_ascii_whitespace())
        .is_none_or(|byte| {
            matches!(
                byte,
                b'=' | b'(' | b'[' | b'{' | b':' | b',' | b';' | b'!' | b'?' | b'&' | b'|'
            )
        })
}

fn js_regex_end(bytes: &[u8], start: usize) -> usize {
    let mut at = start + 1;
    let mut in_class = false;
    while at < bytes.len() && bytes[at] != b'\n' {
        match bytes[at] {
            b'\\' => at += 1,
            b'[' => in_class = true,
            b']' => in_class = false,
            b'/' if !in_class => return at + 1,
            _ => {}
        }
        at += 1;
    }
    start
}
