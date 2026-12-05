use serde::Serialize;

const TEXT_BYTES: usize = 16 * 1024;

#[derive(Debug, Serialize)]
pub(crate) struct InlineDiff {
    text: String,
    text_bytes: usize,
    text_total_bytes: usize,
    text_truncated: bool,
    text_altered: bool,
    trust: &'static str,
}

pub(crate) fn render(bytes: &[u8]) -> InlineDiff {
    let (mut text, _) = super::check_log::clean_log(bytes);
    // Unlike the check-log flag, A34 counts BOM and CRLF normalization as alteration.
    let text_altered = text.as_bytes() != bytes;
    let text_total_bytes = text.len();
    let mut text_bytes = text_total_bytes.min(TEXT_BYTES);
    while !text.is_char_boundary(text_bytes) {
        text_bytes -= 1;
    }
    text.truncate(text_bytes);
    InlineDiff {
        text,
        text_bytes,
        text_total_bytes,
        text_truncated: text_bytes < text_total_bytes,
        text_altered,
        trust: "untrusted",
    }
}
