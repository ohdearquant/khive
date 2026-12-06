use std::path::Path;

use serde::Serialize;

use super::{resolve_commit, run_async, LocalGitError, Result, MAX_BLOB_WHOLE_BYTES};

#[derive(Debug, Serialize)]
pub(crate) struct LogEntry {
    pub sha: String,
    pub author_name: String,
    pub author_email: String,
    pub authored_at: String,
    pub committed_at: String,
    pub subject: String,
    pub parents: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

fn malformed() -> LocalGitError {
    LocalGitError::new("git_failed", "git log returned malformed commit framing")
}

fn text(bytes: &[u8]) -> Result<&str> {
    std::str::from_utf8(bytes)
        .map_err(|_| LocalGitError::new("git_failed", "git log returned invalid UTF-8"))
}

fn line<'a>(bytes: &mut &'a [u8]) -> Result<&'a [u8]> {
    let end = bytes
        .iter()
        .position(|byte| *byte == b'\n')
        .ok_or_else(malformed)?;
    let result = &bytes[..end];
    *bytes = &bytes[end + 1..];
    Ok(result)
}

fn length(value: &str) -> Result<usize> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(malformed());
    }
    let length = value.parse::<usize>().map_err(|_| malformed())?;
    if length > MAX_BLOB_WHOLE_BYTES as usize {
        return Err(LocalGitError::new(
            "output_limit",
            "git output exceeds the whole-blob limit",
        ));
    }
    Ok(length)
}

fn frame<'a>(bytes: &mut &'a [u8], length: usize, terminator: u8) -> Result<&'a [u8]> {
    if bytes.get(length) != Some(&terminator) {
        return Err(malformed());
    }
    let result = &bytes[..length];
    *bytes = &bytes[length + 1..];
    Ok(result)
}

fn object_id(value: &str) -> Result<String> {
    if !crate::object_id::is_40_hex(value.as_bytes()) {
        return Err(malformed());
    }
    Ok(value.to_ascii_lowercase())
}

fn metadata(mut bytes: &[u8], limit: usize) -> Result<Vec<LogEntry>> {
    let mut entries = Vec::new();
    while !bytes.is_empty() {
        if entries.len() == limit {
            return Err(malformed());
        }
        let count = length(
            text(line(&mut bytes)?)?
                .strip_prefix("log size ")
                .ok_or_else(malformed)?,
        )?;
        let record = text(frame(&mut bytes, count, 0)?)?;
        let mut fields = record.splitn(6, '\n');
        let mut field = || fields.next().ok_or_else(malformed);
        entries.push(LogEntry {
            sha: object_id(field()?)?,
            author_name: field()?.to_owned(),
            author_email: field()?.to_owned(),
            authored_at: field()?.to_owned(),
            committed_at: field()?.to_owned(),
            subject: field()?.to_owned(),
            parents: Vec::new(),
            body: None,
        });
    }
    Ok(entries)
}

fn message_body(mut message: &str) -> &str {
    fn next(message: &str) -> (&str, &str) {
        match message.find('\n') {
            Some(end) => (&message[..=end], &message[end + 1..]),
            None => (message, ""),
        }
    }
    let blank = |line: &str| {
        line.bytes()
            .all(|byte| matches!(byte, b' ' | b'\t' | b'\n' | b'\r'))
    };
    while !message.is_empty() && blank(next(message).0) {
        message = next(message).1;
    }
    while !message.is_empty() && !blank(next(message).0) {
        message = next(message).1;
    }
    while !message.is_empty() && blank(next(message).0) {
        message = next(message).1;
    }
    message
}

fn objects(mut bytes: &[u8], entries: &mut [LogEntry], include_body: bool) -> Result<()> {
    for entry in entries {
        let mut header = text(line(&mut bytes)?)?.split(' ');
        if header.next() != Some(entry.sha.as_str()) || header.next() != Some("commit") {
            return Err(malformed());
        }
        let count = length(header.next().ok_or_else(malformed)?)?;
        if header.next().is_some() {
            return Err(malformed());
        }
        let record = frame(&mut bytes, count, b'\n')?;
        let separator = record
            .windows(2)
            .position(|bytes| bytes == b"\n\n")
            .ok_or_else(malformed)?;
        let headers = &record[..separator];
        for header in headers.split(|byte| *byte == b'\n') {
            if let Some(parent) = header.strip_prefix(b"parent ") {
                entry.parents.push(object_id(text(parent)?)?);
            }
        }
        if include_body {
            let message = text(&record[separator + 2..])?;
            entry.body = Some(message_body(message).to_owned());
        }
    }
    if !bytes.is_empty() {
        return Err(malformed());
    }
    Ok(())
}

pub(crate) async fn log(
    program: &Path,
    repo: &Path,
    reference: &str,
    limit: usize,
    path: Option<&str>,
    include_body: bool,
) -> Result<Vec<LogEntry>> {
    let resolved = resolve_commit(program, repo, reference).await?;
    let count = limit.to_string();
    let mut argv = vec![
        "--literal-pathspecs",
        "log",
        "-z",
        "--log-size",
        "--no-color",
        "--no-show-signature",
        "--format=tformat:%H%n%an%n%ae%n%aI%n%cI%n%s",
        "-n",
        &count,
        "--end-of-options",
        &resolved,
    ];
    if let Some(path) = path {
        argv.extend(["--", path]);
    }
    let bytes = run_async(program, repo, &argv, None).await?;
    let mut entries = metadata(&bytes, limit)?;
    if entries.is_empty() {
        return Ok(entries);
    }
    let input = entries
        .iter()
        .map(|entry| format!("{}\n", entry.sha))
        .collect::<String>();
    // Pretty formats use C strings for messages; raw object lengths keep NUL-bearing bodies whole.
    let bytes = run_async(
        program,
        repo,
        &["cat-file", "--batch"],
        Some(input.into_bytes()),
    )
    .await?;
    objects(&bytes, &mut entries, include_body)?;
    Ok(entries)
}

pub(crate) async fn compare_ancestry(
    program: &Path,
    repo: &Path,
    base: &str,
    head: &str,
) -> Result<(String, String, bool)> {
    let base = resolve_commit(program, repo, base).await?;
    let head = resolve_commit(program, repo, head).await?;
    let is_ancestor = super::is_ancestor(program, repo, &base, &head).await?;
    Ok((base, head, is_ancestor))
}

#[cfg(test)]
#[path = "local_git_log_tests.rs"]
mod tests;
