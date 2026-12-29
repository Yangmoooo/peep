use std::collections::HashMap;
use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation;

use crate::text_util::{floor_char_boundary, grapheme_display_width};

const MAX_CACHED_WRAPPED_LINES: usize = 4_096;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VisualLine {
    range: Range<usize>,
    char_start: usize,
}

impl VisualLine {
    pub fn range(&self) -> Range<usize> { self.range.clone() }

    pub fn char_start(&self) -> usize { self.char_start }
}

#[derive(Debug)]
pub struct Viewport {
    line_starts: Vec<usize>,
    line_char_starts: Vec<usize>,
    total_chars: usize,
    anchor: usize,
    width: usize,
    height: usize,
    wrapped: HashMap<usize, Vec<VisualLine>>,
    max_anchor: Option<usize>,
    visible_end_cache: Option<(usize, usize, usize, usize)>,
}

impl Viewport {
    pub fn new(text: &str, anchor: usize) -> Self {
        let (line_starts, line_char_starts, total_chars) = index_hard_lines(text);
        let anchor = floor_char_boundary(text, anchor);
        Self {
            line_starts,
            line_char_starts,
            total_chars,
            anchor,
            width: 1,
            height: 1,
            wrapped: HashMap::new(),
            max_anchor: None,
            visible_end_cache: None,
        }
    }

    pub fn anchor(&self) -> usize { self.anchor }

    pub fn total_chars(&self) -> usize { self.total_chars }

    pub fn set_width(&mut self, width: usize) {
        let width = width.max(1);
        if self.width != width {
            self.width = width;
            self.wrapped.clear();
            self.max_anchor = None;
        }
    }

    fn set_height(&mut self, height: usize) {
        let height = height.max(1);
        if self.height != height {
            self.height = height;
            self.max_anchor = None;
        }
    }

    pub fn goto_byte(&mut self, text: &str, offset: usize) {
        let offset = floor_char_boundary(text, offset.min(text.len()));
        let (hard_line, segment) = self.locate(text, offset);
        self.anchor = self.wrap_hard_line(text, hard_line)[segment].range.start;
        self.clamp_anchor(text);
    }

    pub fn goto_percent(&mut self, text: &str, percent: f64) {
        if self.total_chars == 0 {
            self.anchor = 0;
            return;
        }
        let percent = percent.clamp(0.0, 100.0);
        let target = ((self.total_chars as f64) * percent / 100.0).round() as usize;
        let byte = self.byte_at_char(text, target.min(self.total_chars));
        self.goto_byte(text, byte);
    }

    pub fn goto_start(&mut self) { self.anchor = 0; }

    pub fn goto_end(&mut self, text: &str) { self.anchor = self.max_anchor(text); }

    pub fn scroll_by(&mut self, text: &str, delta: isize) {
        if delta == 0 {
            return;
        }
        let (mut hard_line, mut segment) = self.locate(text, self.anchor);
        if delta > 0 {
            for _ in 0..delta as usize {
                let segment_count = self.wrap_hard_line(text, hard_line).len();
                if segment + 1 < segment_count {
                    segment += 1;
                } else if hard_line + 1 < self.line_starts.len() {
                    hard_line += 1;
                    segment = 0;
                } else {
                    break;
                }
            }
        } else {
            for _ in 0..delta.unsigned_abs() {
                if segment > 0 {
                    segment -= 1;
                } else if hard_line > 0 {
                    hard_line -= 1;
                    segment = self.wrap_hard_line(text, hard_line).len().saturating_sub(1);
                } else {
                    break;
                }
            }
        }
        self.anchor = self.wrap_hard_line(text, hard_line)[segment].range.start;
        self.clamp_anchor(text);
    }

    pub fn visible_lines(&mut self, text: &str, height: usize) -> Vec<VisualLine> {
        if height == 0 {
            return Vec::new();
        }
        self.set_height(height);
        self.clamp_anchor(text);
        let (mut hard_line, mut segment) = self.locate(text, self.anchor);
        let mut lines = Vec::with_capacity(height);
        while lines.len() < height && hard_line < self.line_starts.len() {
            let wrapped = self.wrap_hard_line(text, hard_line);
            while segment < wrapped.len() && lines.len() < height {
                lines.push(wrapped[segment].clone());
                segment += 1;
            }
            hard_line += 1;
            segment = 0;
        }
        let end_chars = lines
            .last()
            .map_or(0, |last| last.char_start + text[last.range.clone()].chars().count());
        self.visible_end_cache = Some((self.anchor, self.width, self.height, end_chars));
        lines
    }

    pub fn progress_chars(&self, text: &str) -> usize { self.char_at_byte(text, self.anchor) }

    pub fn progress_percent(&mut self, text: &str) -> f64 {
        if self.total_chars == 0 {
            return 0.0;
        }
        let end_chars = match self.visible_end_cache {
            Some((anchor, width, height, cached))
                if anchor == self.anchor && width == self.width && height == self.height =>
            {
                cached
            }
            _ => {
                if self.visible_lines(text, self.height).is_empty() {
                    return 0.0;
                }
                self.visible_end_cache.map_or(0, |(_, _, _, cached)| cached)
            }
        };
        end_chars as f64 * 100.0 / self.total_chars as f64
    }

    fn locate(&mut self, text: &str, offset: usize) -> (usize, usize) {
        let hard_line =
            self.line_starts.partition_point(|start| *start <= offset).saturating_sub(1);
        let lines = self.wrap_hard_line(text, hard_line);
        let segment = lines
            .iter()
            .position(|line| offset >= line.range.start && offset < line.range.end)
            .unwrap_or_else(|| {
                lines.partition_point(|line| line.range.start <= offset).saturating_sub(1)
            });
        (hard_line, segment.min(lines.len().saturating_sub(1)))
    }

    fn wrap_hard_line(&mut self, text: &str, index: usize) -> &Vec<VisualLine> {
        if !self.wrapped.contains_key(&index) {
            if self.wrapped.len() >= MAX_CACHED_WRAPPED_LINES {
                self.wrapped
                    .retain(|&cached, _| cached.abs_diff(index) <= MAX_CACHED_WRAPPED_LINES / 4);
                if self.wrapped.len() >= MAX_CACHED_WRAPPED_LINES {
                    self.wrapped.clear();
                }
            }
            let start = self.line_starts[index];
            let end =
                self.line_starts.get(index + 1).map_or(text.len(), |next| next.saturating_sub(1));
            let slice = &text[start..end];
            let lines = if slice.is_empty() {
                vec![VisualLine { range: start..start, char_start: self.line_char_starts[index] }]
            } else {
                let mut lines = Vec::new();
                let mut segment_start = start;
                let mut segment_char_start = self.line_char_starts[index];
                let mut segment_chars = 0_usize;
                let mut columns = 0_usize;
                for (relative, grapheme) in slice.grapheme_indices(true) {
                    let width = grapheme_display_width(grapheme);
                    if columns > 0 && columns.saturating_add(width) > self.width {
                        let split = start + relative;
                        lines.push(VisualLine {
                            range: segment_start..split,
                            char_start: segment_char_start,
                        });
                        segment_start = split;
                        segment_char_start += segment_chars;
                        segment_chars = 0;
                        columns = 0;
                    }
                    columns = columns.saturating_add(width);
                    segment_chars += grapheme.chars().count();
                }
                lines
                    .push(VisualLine { range: segment_start..end, char_start: segment_char_start });
                lines
            };
            self.wrapped.insert(index, lines);
        }
        &self.wrapped[&index]
    }

    fn byte_at_char(&self, text: &str, char_offset: usize) -> usize {
        if char_offset >= self.total_chars {
            return text.len();
        }
        let hard_line =
            self.line_char_starts.partition_point(|start| *start <= char_offset).saturating_sub(1);
        let local = char_offset.saturating_sub(self.line_char_starts[hard_line]);
        let start = self.line_starts[hard_line];
        let end =
            self.line_starts.get(hard_line + 1).map_or(text.len(), |next| next.saturating_sub(1));
        text[start..end].char_indices().nth(local).map_or(end, |(offset, _)| start + offset)
    }

    pub(crate) fn char_at_byte(&self, text: &str, byte_offset: usize) -> usize {
        let byte_offset = floor_char_boundary(text, byte_offset);
        let hard_line =
            self.line_starts.partition_point(|start| *start <= byte_offset).saturating_sub(1);
        let start = self.line_starts[hard_line];
        self.line_char_starts[hard_line] + text[start..byte_offset].chars().count()
    }

    fn clamp_anchor(&mut self, text: &str) { self.anchor = self.anchor.min(self.max_anchor(text)); }

    fn max_anchor(&mut self, text: &str) -> usize {
        if let Some(anchor) = self.max_anchor {
            return anchor;
        }
        let mut remaining = self.height;
        let mut anchor = 0;
        for index in (0..self.line_starts.len()).rev() {
            let line_count = self.wrap_hard_line(text, index).len();
            if remaining <= line_count {
                let segment = line_count - remaining;
                anchor = self.wrap_hard_line(text, index)[segment].range.start;
                break;
            }
            remaining -= line_count;
        }
        self.max_anchor = Some(anchor);
        anchor
    }
}

fn index_hard_lines(text: &str) -> (Vec<usize>, Vec<usize>, usize) {
    let mut line_starts = vec![0];
    let mut line_char_starts = vec![0];
    let mut chars = 0_usize;
    for (byte, character) in text.char_indices() {
        chars += 1;
        if character == '\n' {
            line_starts.push(byte + 1);
            line_char_starts.push(chars);
        }
    }
    (line_starts, line_char_starts, chars)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_cjk_by_terminal_width() {
        let text = "中文测试";
        let mut viewport = Viewport::new(text, 0);
        viewport.set_width(4);
        let lines = viewport.visible_lines(text, 4);
        assert_eq!(&text[lines[0].range()], "中文");
        assert_eq!(&text[lines[1].range()], "测试");
    }

    #[test]
    fn counts_tabs_as_four_display_columns_without_changing_byte_offsets() {
        let text = "\tabcd";
        let mut viewport = Viewport::new(text, 0);
        viewport.set_width(6);
        let lines = viewport.visible_lines(text, 4);
        assert_eq!(&text[lines[0].range()], "\tab");
        assert_eq!(lines[1].range().start, 3);
        assert_eq!(&text[lines[1].range()], "cd");
    }

    #[test]
    fn never_splits_combining_grapheme() {
        let text = "a\u{301}b";
        let mut viewport = Viewport::new(text, 0);
        viewport.set_width(1);
        let lines = viewport.visible_lines(text, 4);
        assert_eq!(&text[lines[0].range()], "a\u{301}");
        assert_eq!(&text[lines[1].range()], "b");
    }

    #[test]
    fn scrolls_across_empty_hard_lines() {
        let text = "one\n\nthree";
        let mut viewport = Viewport::new(text, 0);
        viewport.set_width(20);
        viewport.scroll_by(text, 1);
        assert_eq!(viewport.anchor(), 4);
        viewport.scroll_by(text, 1);
        assert_eq!(viewport.anchor(), 5);
        viewport.scroll_by(text, -2);
        assert_eq!(viewport.anchor(), 0);
    }

    #[test]
    fn percent_is_independent_of_wrap_width() {
        let text = "abcdefghij";
        let mut viewport = Viewport::new(text, 0);
        viewport.set_width(2);
        viewport.goto_percent(text, 50.0);
        let before = viewport.progress_chars(text);
        viewport.set_width(8);
        let after = viewport.progress_chars(text);
        assert_eq!(before, after);
    }

    #[test]
    fn end_stops_at_the_start_of_the_last_page() {
        let text = "one\ntwo\nthree\nfour\nfive\nsix";
        let mut viewport = Viewport::new(text, 0);
        viewport.set_width(20);
        viewport.visible_lines(text, 3);
        viewport.goto_end(text);
        let lines = viewport.visible_lines(text, 3);
        assert_eq!(lines.len(), 3);
        assert_eq!(&text[lines[0].range()], "four");
        assert_eq!(&text[lines[2].range()], "six");

        viewport.scroll_by(text, 100);
        let lines = viewport.visible_lines(text, 3);
        assert_eq!(&text[lines[0].range()], "four");
        assert_eq!(&text[lines[2].range()], "six");
    }

    #[test]
    fn final_page_reports_full_progress() {
        let text = "one\ntwo\nthree\nfour\nfive\nsix";
        let mut viewport = Viewport::new(text, 0);
        viewport.set_width(20);
        viewport.visible_lines(text, 3);
        viewport.goto_end(text);

        assert_eq!(viewport.progress_percent(text), 100.0);

        viewport.goto_start();
        viewport.scroll_by(text, 100);
        assert_eq!(viewport.progress_percent(text), 100.0);
    }

    #[test]
    fn progress_tracks_the_bottom_of_the_page_without_moving_the_anchor() {
        let text = "一二三四五六七八九十";
        let mut viewport = Viewport::new(text, 0);
        viewport.set_width(4);
        viewport.visible_lines(text, 2);

        assert_eq!(viewport.progress_percent(text), 40.0);
        assert_eq!(viewport.anchor(), 0);
        assert_eq!(viewport.progress_chars(text), 0);

        viewport.scroll_by(text, 1);
        assert_eq!(viewport.progress_percent(text), 60.0);
        assert_eq!(viewport.anchor(), "一二".len());
        assert_eq!(viewport.progress_chars(text), 2);

        viewport.goto_percent(text, 50.0);
        assert_eq!(viewport.progress_chars(text), 4);
        assert_eq!(viewport.progress_percent(text), 80.0);
        assert_eq!(viewport.progress_chars(text), 4);
    }

    #[test]
    fn progress_updates_when_the_page_is_resized() {
        let text = "abcdefghij";
        let mut viewport = Viewport::new(text, 0);
        viewport.set_width(2);
        viewport.visible_lines(text, 2);
        assert_eq!(viewport.progress_percent(text), 40.0);

        viewport.set_width(3);
        assert_eq!(viewport.progress_percent(text), 60.0);
        viewport.visible_lines(text, 3);
        assert_eq!(viewport.progress_percent(text), 90.0);
        assert_eq!(viewport.anchor(), 0);
    }

    #[test]
    fn progress_handles_empty_text_and_trailing_blank_lines() {
        let mut empty = Viewport::new("", 0);
        empty.visible_lines("", 3);
        assert_eq!(empty.progress_percent(""), 0.0);

        let text = "a\n\nb\n\n";
        let mut viewport = Viewport::new(text, 0);
        viewport.set_width(20);
        viewport.visible_lines(text, 2);
        assert_eq!(viewport.progress_percent(text), 100.0 / 3.0);
        viewport.goto_end(text);
        assert_eq!(viewport.progress_percent(text), 100.0);
        assert!(viewport.anchor() > 0);
    }

    #[test]
    fn short_document_does_not_move_when_goto_end_is_pressed() {
        let text = "one\ntwo";
        let mut viewport = Viewport::new(text, 0);
        viewport.set_width(20);
        viewport.visible_lines(text, 4);
        viewport.goto_end(text);
        assert_eq!(viewport.anchor(), 0);
        assert_eq!(viewport.progress_percent(text), 100.0);
    }

    #[test]
    fn resizing_reclamps_an_old_end_anchor() {
        let text = "one\ntwo\nthree\nfour\nfive\nsix";
        let mut viewport = Viewport::new(text, 0);
        viewport.set_width(20);
        viewport.visible_lines(text, 3);
        viewport.goto_end(text);
        assert_eq!(&text[viewport.visible_lines(text, 3)[0].range()], "four");

        let lines = viewport.visible_lines(text, 5);
        assert_eq!(&text[lines[0].range()], "two");
        assert_eq!(&text[lines[4].range()], "six");
    }
}
