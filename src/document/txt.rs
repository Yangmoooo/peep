use std::path::Path;

use encoding_rs::GB18030;

use super::{
    AdapterInput, AdapterOutput, DocumentFormat, DocumentMetadata, FormatAdapter, LoadError,
    LoadWarning, detect_chapter_headings, plain_document,
};

pub(super) struct TxtAdapter;

impl FormatAdapter for TxtAdapter {
    fn format(&self) -> DocumentFormat { DocumentFormat::Txt }

    fn probe(&self, path: &Path, prefix: &[u8]) -> u8 {
        if prefix.starts_with(b"PK\x03\x04") {
            return 0;
        }
        if path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("txt"))
        {
            return 90;
        }
        if std::str::from_utf8(prefix.strip_prefix(b"\xef\xbb\xbf").unwrap_or(prefix)).is_ok() {
            return 40;
        }
        10
    }

    fn load(&self, input: AdapterInput<'_>) -> Result<AdapterOutput, LoadError> {
        let (text, used_gb18030) =
            decode_and_sanitise(input.bytes, input.path, input.limits.max_text_bytes)?;

        let title =
            input.path.file_stem().and_then(|name| name.to_str()).unwrap_or("Untitled").to_owned();
        let metadata =
            DocumentMetadata { title: Some(title.clone()), ..DocumentMetadata::default() };
        let warnings = if used_gb18030 {
            vec![LoadWarning::new(
                "txt.gb18030",
                "TXT was decoded as GB18030 because it was not valid UTF-8",
            )]
        } else {
            Vec::new()
        };

        let toc = detect_chapter_headings(&text);
        Ok(AdapterOutput { document: plain_document(text, metadata, title, toc), warnings })
    }
}

fn decode_and_sanitise(
    bytes: Vec<u8>,
    path: &Path,
    max_text_bytes: usize,
) -> Result<(String, bool), LoadError> {
    let has_bom = bytes.starts_with(b"\xef\xbb\xbf");
    let slice = if has_bom { &bytes[3..] } else { &bytes[..] };
    if let Ok(utf8) = std::str::from_utf8(slice) {
        if looks_binary(utf8) {
            return Err(LoadError::UnsupportedFormat(path.to_path_buf()));
        }
        if !has_bom && !needs_sanitisation(utf8) {
            if bytes.len() > max_text_bytes {
                return Err(LoadError::TextTooLarge { limit: max_text_bytes });
            }
            // SAFETY: `slice == &bytes[..]` was already validated as UTF-8
            // above.
            let text = String::from_utf8(bytes).expect("validated UTF-8");
            return Ok((text, false));
        }
        let text = sanitise_text(utf8, max_text_bytes)?;
        return Ok((text, false));
    }

    let (decoded, _, had_errors) = GB18030.decode(&bytes);
    if had_errors {
        return Err(LoadError::InvalidTextEncoding);
    }
    if looks_binary(&decoded) {
        return Err(LoadError::UnsupportedFormat(path.to_path_buf()));
    }
    let text = if needs_sanitisation(&decoded) {
        sanitise_text(&decoded, max_text_bytes)?
    } else {
        if decoded.len() > max_text_bytes {
            return Err(LoadError::TextTooLarge { limit: max_text_bytes });
        }
        decoded.into_owned()
    };
    Ok((text, true))
}

fn needs_sanitisation(text: &str) -> bool {
    text.chars().any(|character| {
        character == '\r' || (character.is_control() && !matches!(character, '\n' | '\t'))
    })
}

fn sanitise_text(text: &str, max_text_bytes: usize) -> Result<String, LoadError> {
    let mut output = String::with_capacity(text.len().min(max_text_bytes));
    let mut chars = text.chars().peekable();
    while let Some(character) = chars.next() {
        match character {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                output.push('\n');
            }
            '\n' | '\t' => output.push(character),
            other if other.is_control() => {}
            other => output.push(other),
        }
        if output.len() > max_text_bytes {
            return Err(LoadError::TextTooLarge { limit: max_text_bytes });
        }
    }
    Ok(output)
}

fn looks_binary(text: &str) -> bool {
    if text.contains('\0') {
        return true;
    }
    let sample = text.chars().take(4096);
    let mut total = 0_usize;
    let mut suspicious = 0_usize;
    for character in sample {
        total += 1;
        if character.is_control() && !matches!(character, '\n' | '\r' | '\t') {
            suspicious += 1;
        }
    }
    total > 0 && suspicious * 20 > total
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalises_all_common_newlines_and_sanitises_control_chars() {
        assert_eq!(sanitise_text("a\r\nb\rc\n", 1024).unwrap(), "a\nb\nc\n");
        assert_eq!(sanitise_text("a\tb\x1b[31mred\x07", 1024).unwrap(), "a\tb[31mred");
    }

    #[test]
    fn decodes_utf8_bom() {
        let (text, fallback) =
            decode_and_sanitise(b"\xef\xbb\xbfhello".to_vec(), Path::new("a.txt"), 1024).unwrap();
        assert_eq!(text, "hello");
        assert!(!fallback);
    }

    #[test]
    fn decodes_gb18030_fallback() {
        let (bytes, _, had_errors) = GB18030.encode("第一章");
        assert!(!had_errors);
        let (text, fallback) =
            decode_and_sanitise(bytes.into_owned(), Path::new("a.txt"), 1024).unwrap();
        assert_eq!(text, "第一章");
        assert!(fallback);
    }
}
