use std::io::Read;
use std::path::{Component, Path};

use khive_runtime::{file_policy, KhiveRuntime, NamespaceToken, RuntimeError};
use serde_json::Value;

use super::{publish_body, register_one, RegisterSpec};

const MAX_SKILLS: usize = 1000;
const MAX_SKILL_BYTES: u64 = 1024 * 1024;

fn invalid(error: impl std::fmt::Display) -> RuntimeError {
    RuntimeError::InvalidInput(format!("tool.ingest: {error}"))
}

pub(super) async fn ingest(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    source: &str,
    trust: Option<&str>,
) -> Result<(usize, usize, Vec<String>), RuntimeError> {
    if !rt.config().blob.file_transfers {
        return Err(invalid("server file transfers are disabled"));
    }
    if rt.backend_id().as_str() != "main" {
        return Err(invalid("registry bodies require the main backend"));
    }
    rt.core().require_blob_store()?;
    let requested = Path::new(&source["skills:".len()..]);
    if requested.as_os_str().is_empty()
        || requested
            .components()
            .any(|part| matches!(part, Component::ParentDir))
    {
        return Err(invalid("skills source must name a directory without '..'"));
    }
    let (root, _) = file_policy::confined_file_roots().map_err(invalid)?;
    let directory = if requested.is_absolute() {
        requested.to_path_buf()
    } else {
        root.join(requested)
    };
    let relative = directory
        .strip_prefix(&root)
        .map_err(|_| invalid("skills directory must be under the import root"))?;
    let mut current = root.clone();
    for component in relative.components() {
        current.push(component);
        let metadata = std::fs::symlink_metadata(&current).map_err(invalid)?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(invalid("skills directory must contain no symlinks"));
        }
    }

    let mut files = Vec::new();
    if directory.join("SKILL.md").is_file() {
        files.push(directory.join("SKILL.md"));
    }
    for (index, entry) in std::fs::read_dir(&directory).map_err(invalid)?.enumerate() {
        if index >= MAX_SKILLS {
            return Err(invalid("skills directory has more than 1000 entries"));
        }
        let entry = entry.map_err(invalid)?;
        if entry.file_type().map_err(invalid)?.is_dir() {
            let file = entry.path().join("SKILL.md");
            if file.is_file() {
                files.push(file);
            }
        }
        if files.len() > MAX_SKILLS {
            return Err(invalid("skills directory has more than 1000 files"));
        }
    }
    files.sort();
    let mut registered = 0;
    let mut existing = 0;
    let mut names = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for path in files {
        let mut bytes = Vec::new();
        file_policy::open_import(&root, &path)
            .map_err(invalid)?
            .take(MAX_SKILL_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(invalid)?;
        if bytes.len() as u64 > MAX_SKILL_BYTES {
            return Err(invalid("skill file exceeds 1048576 bytes"));
        }
        let text = std::str::from_utf8(&bytes).map_err(invalid)?;
        let fallback = path
            .parent()
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .ok_or_else(|| invalid("skill directory name must be UTF-8"))?;
        let (name, description) = match text
            .strip_prefix("---\n")
            .or_else(|| text.strip_prefix("---\r\n"))
        {
            Some(header) => {
                let end = header
                    .split_inclusive('\n')
                    .scan(0usize, |offset, line| {
                        let start = *offset;
                        *offset += line.len();
                        Some((start, line))
                    })
                    .find_map(|(offset, line)| {
                        (line.trim_end_matches(['\r', '\n']) == "---").then_some(offset)
                    })
                    .ok_or_else(|| invalid("skill frontmatter is not closed"))?;
                let metadata: Value = yaml_serde::from_str(&header[..end]).map_err(invalid)?;
                let name = metadata
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or(fallback);
                let description = metadata
                    .get("description")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                (name.to_string(), description)
            }
            None => (fallback.to_string(), None),
        };
        if name.trim().is_empty() {
            return Err(invalid("skill name must not be empty"));
        }
        if !seen.insert(name.to_ascii_lowercase()) {
            return Err(invalid(format!("duplicate skill name {name:?}")));
        }
        let spec = RegisterSpec {
            name: name.clone(),
            kind: "skill".into(),
            description,
            schema: None,
            source: Some(source.to_string()),
            side_effect: "read".into(),
            trust: trust.unwrap_or("external").into(),
            capabilities: vec![],
            tags: vec![],
            declaration: None,
        };
        let (entity, created, _) = register_one(rt, token, spec).await?;
        if !created
            && (entity.entity_type.as_deref() != Some("skill")
                || entity
                    .properties
                    .as_ref()
                    .and_then(|p| p.get("source"))
                    .and_then(Value::as_str)
                    != Some(source))
        {
            return Err(invalid(format!(
                "{name:?} is already registered from another source"
            )));
        }
        publish_body(rt, token, entity.id, bytes, Some("text/markdown".into())).await?;
        if created {
            registered += 1;
            names.push(name);
        } else {
            existing += 1;
        }
    }
    Ok((registered, existing, names))
}
