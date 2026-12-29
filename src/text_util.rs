use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use directories::UserDirs;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

const TAB_DISPLAY_WIDTH: usize = 4;
const TAB_SPACES: &str = "    ";

pub(crate) fn grapheme_display_width(grapheme: &str) -> usize {
    if grapheme == "\t" { TAB_DISPLAY_WIDTH } else { UnicodeWidthStr::width(grapheme) }
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn display_width(value: &str) -> usize {
    if !value.contains('\t') {
        return UnicodeWidthStr::width(value);
    }
    value.graphemes(true).map(grapheme_display_width).sum()
}

pub(crate) fn expand_tabs_for_display(value: &str) -> Cow<'_, str> {
    if !value.contains('\t') {
        Cow::Borrowed(value)
    } else {
        Cow::Owned(value.replace('\t', TAB_SPACES))
    }
}

pub(crate) fn floor_char_boundary(text: &str, offset: usize) -> usize {
    let mut offset = offset.min(text.len());
    while offset > 0 && !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

pub(crate) fn normalise_newlines(text: &str) -> Cow<'_, str> {
    if !text.contains('\r') {
        return Cow::Borrowed(text);
    }
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut start = 0;
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\r' {
            out.push_str(&text[start..index]);
            out.push('\n');
            if index + 1 < bytes.len() && bytes[index + 1] == b'\n' {
                index += 2;
            } else {
                index += 1;
            }
            start = index;
        } else {
            index += 1;
        }
    }
    out.push_str(&text[start..]);
    Cow::Owned(out)
}

pub(crate) fn collapse_whitespace(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(crate) fn home_dir() -> Option<&'static Path> {
    static HOME: OnceLock<Option<PathBuf>> = OnceLock::new();
    HOME.get_or_init(|| UserDirs::new().map(|directories| directories.home_dir().to_path_buf()))
        .as_deref()
}

pub(crate) fn compact_home(path: &Path) -> String {
    if let Some(home) = home_dir()
        && let Ok(relative) = path.strip_prefix(home)
    {
        return if relative.as_os_str().is_empty() {
            "~".to_owned()
        } else {
            format!("~/{}", relative.display())
        };
    }
    path.display().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalises_newlines_without_allocating_when_already_lf() {
        assert!(matches!(normalise_newlines("a\nb\n"), Cow::Borrowed("a\nb\n")));
        assert_eq!(normalise_newlines("a\r\nb\rc\r\n"), "a\nb\nc\n");
    }

    #[test]
    fn floors_to_utf8_char_boundary() {
        let text = "中文";
        assert_eq!(floor_char_boundary(text, 0), 0);
        assert_eq!(floor_char_boundary(text, 2), 0);
        assert_eq!(floor_char_boundary(text, 3), 3);
        assert_eq!(floor_char_boundary(text, 100), 6);
    }
}
