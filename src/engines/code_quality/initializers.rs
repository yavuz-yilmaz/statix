const MAX_LINES: usize = 200;

struct Cursor<'a> {
    text: String,
    line_offsets: Vec<usize>,
    lines: &'a [&'a str],
    position: usize,
}

impl<'a> Cursor<'a> {
    fn new(lines: &'a [&'a str]) -> Self {
        let mut line_offsets = Vec::with_capacity(lines.len());
        let mut text = String::new();
        for line in lines {
            line_offsets.push(text.len());
            text.push_str(line);
            text.push('\n');
        }
        Self {
            text,
            line_offsets,
            lines,
            position: 0,
        }
    }

    fn rest(&self) -> &str {
        &self.text[self.position..]
    }

    fn next(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn take(&mut self, character: char) -> bool {
        if self.next() != Some(character) {
            return false;
        }
        self.position += character.len_utf8();
        true
    }

    fn skip_whitespace(&mut self) {
        self.position += self.rest().len() - self.rest().trim_start().len();
    }

    fn balance(&mut self, open: char, close: char) -> Option<()> {
        if !self.take(open) {
            return None;
        }
        let mut depth = 1;
        for (byte, ch) in self.rest().char_indices() {
            if ch == open {
                depth += 1;
            }
            if ch == close {
                depth -= 1;
            }
            if depth == 0 {
                self.position += byte + close.len_utf8();
                return Some(());
            }
        }
        None
    }

    fn name(&mut self) -> Option<&str> {
        let start = self.position;
        let mut angles: usize = 0;
        while let Some(ch) = self.next() {
            match ch {
                '<' => angles += 1,
                '>' => angles = angles.saturating_sub(1),
                ch if (ch == ',' || ch.is_whitespace()) && angles > 0 => {}
                ch if ch.is_ascii_alphanumeric()
                    || matches!(ch, '_' | ':' | '~' | '.' | '*' | '&' | '[' | ']') => {}
                _ => break,
            }
            self.position += ch.len_utf8();
        }
        (self.position > start).then(|| &self.text[start..self.position])
    }

    fn line_and_column(&self) -> (usize, usize) {
        let line = self
            .line_offsets
            .partition_point(|offset| *offset <= self.position)
            - 1;
        (
            line,
            (self.position - self.line_offsets[line]).min(self.lines[line].len()),
        )
    }
}

pub(super) fn body_start(lines: &[&str], start: usize) -> Option<(usize, usize)> {
    let count = (lines.len() - start).min(MAX_LINES + 1);
    let slice = &lines[start..start + count];
    let mut cursor = Cursor::new(slice);
    let signature = cursor.rest().find(['(', '{', ';'])?;
    cursor.position = signature;
    cursor.balance('(', ')')?;
    loop {
        cursor.skip_whitespace();
        if cursor.take(':') {
            if cursor.next() == Some(':') {
                return None;
            }
            break;
        }
        if cursor.take('&') {
            continue;
        }
        if cursor.next() == Some('(') {
            cursor.balance('(', ')')?;
            continue;
        }
        if !matches!(
            cursor.name()?,
            "const" | "volatile" | "noexcept" | "override" | "final"
        ) {
            return None;
        }
    }
    loop {
        cursor.skip_whitespace();
        cursor.name()?;
        match cursor.next()? {
            '(' => cursor.balance('(', ')'),
            '{' => cursor.balance('{', '}'),
            _ => None,
        }?;
        cursor.skip_whitespace();
        while cursor.take('.') {}
        cursor.skip_whitespace();
        let checkpoint = cursor.position;
        if cursor.name() == Some("try") {
            cursor.skip_whitespace();
        } else {
            cursor.position = checkpoint;
        }
        if cursor.next() == Some('{') {
            let (line, col) = cursor.line_and_column();
            return Some((start + line, col));
        }
        if !cursor.take(',') {
            return None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn member_initializers_end_before_constructor_body() {
        let body = [
            "Widget::Widget(int n) noexcept",
            "  : Base<int, short>(n),",
            "    value_{n} {",
            "      consume(value_);",
            "    }",
        ];
        assert_eq!(body_start(&body, 0), Some((2, 14)));
    }

    #[test]
    fn declarations_without_initializers_fall_back_to_normal_body_scan() {
        assert_eq!(
            body_start(
                &["function(arg): Promise<number> {", "  return arg;", "}"],
                0
            ),
            None
        );
        assert_eq!(body_start(&["void method() noexcept;"], 0), None);
    }
}
