use std::ops::Range;

use orgize::{Org, SyntaxKind, rowan::ast::AstNode};

pub(super) fn format_chapter(source: &str, offset: u32, preserve_breaks: bool) -> (String, u32) {
    let org = Org::parse(source);
    let mut remaining = offset;
    let anchor = source
        .char_indices()
        .find_map(|(index, character)| {
            let units = character.len_utf16() as u32;
            if remaining < units {
                return Some(index);
            }
            remaining -= units;
            None
        })
        .unwrap_or(source.len());
    let mut layout = ChapterLayout {
        source,
        text: String::with_capacity(source.len()),
        cursor: 0,
        anchor,
        mapped: None,
    };
    for paragraph in org
        .document()
        .syntax()
        .descendants()
        .filter(|node| node.kind() == SyntaxKind::PARAGRAPH)
    {
        use SyntaxKind::{AFFILIATED_KEYWORD, BLANK_LINE, LINE_BREAK};
        let mut contents = paragraph
            .children_with_tokens()
            .filter(|part| !matches!(part.kind(), AFFILIATED_KEYWORD | BLANK_LINE));
        let Some(first) = contents.next() else {
            continue;
        };
        let start = usize::from(first.text_range().start());
        let end = usize::from(contents.last().unwrap_or(first).text_range().end());
        let mut hard_breaks = paragraph
            .descendants()
            .filter(|node| node.kind() == LINE_BREAK)
            .map(|node| node.text_range())
            .peekable();

        for (index, ending) in source[start..end].match_indices(['\r', '\n']) {
            let index = start + index;
            let next = match ending {
                "\r" if source.as_bytes().get(index + 1) == Some(&b'\n') => index + 2,
                "\n" if index > start && source.as_bytes()[index - 1] == b'\r' => continue,
                _ => index + 1,
            };
            if let Some(range) = hard_breaks.next_if(|range| usize::from(range.end()) == next) {
                layout.replace(usize::from(range.start())..next, "\n");
            } else if next < end && !preserve_breaks {
                let left = source[layout.cursor..index].trim_end_matches([' ', '\t']);
                let right = source[next..end].trim_start_matches([' ', '\t']);
                let space = if left.chars().next_back().is_some_and(is_east_asian)
                    && right.starts_with(is_east_asian)
                {
                    ""
                } else {
                    " "
                };
                layout.replace((layout.cursor + left.len())..(end - right.len()), space);
            } else if ending == "\r" {
                layout.replace(index..next, "\n");
            }
        }

        // Org 也允许在文件末尾写显式换行标记。
        for range in hard_breaks {
            layout.replace(usize::from(range.start())..usize::from(range.end()), "\n");
        }
    }
    layout.finish()
}

fn is_east_asian(character: char) -> bool {
    matches!(character,
        '\u{2e80}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' | '\u{fe10}'..='\u{fe1f}'
        | '\u{fe30}'..='\u{fe4f}' | '\u{ff01}'..='\u{ff60}' | '\u{20000}'..='\u{323af}')
}

struct ChapterLayout<'a> {
    source: &'a str,
    text: String,
    cursor: usize,
    anchor: usize,
    mapped: Option<usize>,
}

impl ChapterLayout<'_> {
    fn replace(&mut self, range: Range<usize>, replacement: &str) {
        // 阅读位置以 UTF-16 保存，编辑范围沿用 Org 解析器的 UTF-8 偏移。
        if self.mapped.is_none() && self.anchor < range.end {
            self.mapped = Some(self.text.len() + self.anchor.min(range.start) - self.cursor);
        }
        self.text.push_str(&self.source[self.cursor..range.start]);
        self.text.push_str(replacement);
        self.cursor = range.end;
    }

    fn finish(mut self) -> (String, u32) {
        let mapped = self
            .mapped
            .unwrap_or_else(|| self.text.len() + self.anchor - self.cursor);
        self.text.push_str(&self.source[self.cursor..]);
        let offset = self.text[..mapped].encode_utf16().count() as u32;
        (self.text, offset)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 按正文段落处理换行并保留字面块() {
        let source = concat!(
            "中文\r\n  接续。\nEnglish\n  words  \\\\ \n下一行\n\n",
            "- 项目一\n  接续\n- 项目二\n\n",
            "#+begin_src text\n  first\n    second\n#+end_src\n\n",
            "#+begin_verse\n  第一行\n  第二行\n#+end_verse",
        );
        assert_eq!(
            format_chapter(source, 0, false).0,
            concat!(
                "中文接续。 English words  \n下一行\n\n",
                "- 项目一接续\n- 项目二\n\n",
                "#+begin_src text\n  first\n    second\n#+end_src\n\n",
                "#+begin_verse\n  第一行\n  第二行\n#+end_verse",
            )
        );
        assert_eq!(
            format_chapter("甲\r\n乙 \\\\ \n丙\n\n丁", 0, true).0,
            "甲\n乙 \n丙\n\n丁",
        );
    }

    #[test]
    fn 旧阅读位置跟随原文字符() {
        let source = "📖中文\r\n  接着读\\\\\n下一行";
        let old_offset = source.split_once('下').unwrap().0.encode_utf16().count() as u32;
        let (text, offset) = format_chapter(source, old_offset, false);
        assert_eq!(text, "📖中文接着读\n下一行");
        assert_eq!(offset, "📖中文接着读\n".encode_utf16().count() as u32);
    }
}
