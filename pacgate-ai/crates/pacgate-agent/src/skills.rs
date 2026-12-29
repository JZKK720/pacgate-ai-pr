//! Read-only catalog over the bundled default legal skills (plan 043).
//!
//! One parser, two consumers: `pacgate-api`'s `GET /api/skills` routes and the
//! Rust agent lane's `list_skills` / `read_skill` tools read the same seed tree
//! (`PACGATE_SKILLS_DIR`, `deploy/client-bundle/deer-flow-skills/`) through this
//! module, so the catalog the HTTP API lists and the catalog the model can open
//! cannot drift apart.
//!
//! Layout mirrors the DeerFlow skills root: each immediate subdirectory that
//! contains a `SKILL.md` is one skill; anything else is ignored. The tree is
//! mounted read-only; nothing here writes.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Upper bound on a support file returned as text. `deliverable-docx`'s
/// `references/officecli-help.txt` is ~159 KB and is the largest shipped file;
/// 256 KiB returns it whole and still bounds a model-facing payload.
pub const MAX_SKILL_FILE_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SkillSummary {
    pub name: String,
    pub description: String,
    pub path: String,
    pub file_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SkillDetail {
    pub name: String,
    pub description: String,
    pub path: String,
    pub skill_md: String,
    pub files: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SkillFile {
    pub name: String,
    pub path: String,
    pub content: String,
    /// Full file size on disk, even when `truncated` is true.
    pub bytes: usize,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SkillError {
    #[error("invalid skill name")]
    InvalidName,
    #[error("skill '{0}' not found")]
    NotFound(String),
    #[error("invalid skill file path '{0}'")]
    InvalidFilePath(String),
    #[error("file '{0}' not found in skill '{1}'")]
    FileNotFound(String, String),
    #[error("'{0}' is a binary file and cannot be returned as text")]
    Binary(String),
    #[error("'{0}' is {1} bytes; the limit is {2} bytes")]
    TooLarge(String, u64, usize),
    #[error("could not read {0}: {1}")]
    Io(String, String),
}

/// Parse `name` and `description` out of a SKILL.md frontmatter block.
///
/// Handles plain scalars and YAML block scalars (`|` / `>`), which is what
/// the bundled seeds use (`ima-skill` ships a `|` description).
pub fn parse_frontmatter(text: &str) -> (Option<String>, Option<String>) {
    let body = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = body.lines();
    let first = lines.next().unwrap_or("");
    if first.trim() != "---" {
        return (None, None);
    }
    let mut fm = Vec::new();
    for line in lines {
        if line.trim() == "---" {
            break;
        }
        fm.push(line);
    }
    let raw = fm.join("\n");
    // Minimal frontmatter reader: `key: value`, `key: |` / `>` block scalars,
    // and quoted plain scalars. That is everything the bundled seeds use
    // (`name`, `description`, `metadata`). A line that does not start at
    // column 0 (indented continuation) is ignored for the two fields we need.
    let mut name: Option<String> = None;
    let mut description: Option<String> = None;
    let mut lines = raw.lines().peekable();
    while let Some(line) = lines.next() {
        let Some((key, rest)) = line.split_once(':') else { continue };
        if key != "name" && key != "description" {
            continue;
        }
        let value = rest.trim();
        let resolved = if value == "|" || value == ">" || value == "|-" || value == ">-" {
            let mut parts: Vec<String> = Vec::new();
            while let Some(next) = lines.peek() {
                if next.starts_with(' ') || next.starts_with('\t') {
                    parts.push(next.trim().to_string());
                    lines.next();
                } else if next.trim().is_empty() {
                    lines.next();
                } else {
                    break;
                }
            }
            parts.join("\n")
        } else {
            value.trim_matches('"').trim_matches('\'').to_string()
        };
        let resolved = resolved.trim().to_string();
        if resolved.is_empty() {
            continue;
        }
        if key == "name" {
            name = Some(resolved);
        } else {
            description = Some(resolved);
        }
    }
    (name, description)
}

pub fn is_safe_skill_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn collect_files(dir: &Path) -> Vec<String> {
    fn walk(root: &Path, current: &Path, out: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(current) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(rel) = path.strip_prefix(root) else {
                continue;
            };
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            if rel_str.starts_with('.') {
                continue;
            }
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                out.push(rel_str);
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

/// Pure catalog read over a skills root: returns every immediate subdirectory
/// that has a readable `SKILL.md` with a `name` in its frontmatter.
pub fn list_skills_in(root: &Path) -> Vec<SkillSummary> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let skill_md = dir.join("SKILL.md");
        let Ok(text) = std::fs::read_to_string(&skill_md) else {
            continue;
        };
        let (name, description) = parse_frontmatter(&text);
        let Some(name) = name else { continue };
        out.push(SkillSummary {
            name,
            description: description.unwrap_or_default(),
            path: dir
                .strip_prefix(root)
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default(),
            file_count: collect_files(&dir).len(),
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Pure read of one skill under a skills root.
pub fn read_skill_in(root: &Path, name: &str) -> Result<SkillDetail, SkillError> {
    if !is_safe_skill_name(name) {
        return Err(SkillError::InvalidName);
    }
    let dir = root.join(name);
    let skill_md = dir.join("SKILL.md");
    if !skill_md.is_file() {
        return Err(SkillError::NotFound(name.to_string()));
    }
    let text = std::fs::read_to_string(&skill_md)
        .map_err(|e| SkillError::Io(skill_md.display().to_string(), e.to_string()))?;
    let (parsed_name, description) = parse_frontmatter(&text);
    Ok(SkillDetail {
        name: parsed_name.unwrap_or_else(|| name.to_string()),
        description: description.unwrap_or_default(),
        path: name.to_string(),
        skill_md: text,
        files: collect_files(&dir),
    })
}

/// Accept only a plain relative path inside a skill directory: no absolute
/// path, no drive prefix, no `.`/`..`/hidden components, forward slashes only.
fn is_safe_relative_path(rel: &str) -> bool {
    if rel.is_empty() || rel.len() > 256 || rel.contains('\\') || rel.contains(':') {
        return false;
    }
    rel.split('/').all(|part| {
        !part.is_empty() && part != "." && part != ".." && !part.starts_with('.')
    })
}

/// Resolve one file inside a skill directory under the path guard: safe skill
/// name, plain relative path, existing regular file, and no symlink that
/// resolves outside the skill directory.
fn locate_skill_file(root: &Path, name: &str, file: &str) -> Result<PathBuf, SkillError> {
    if !is_safe_skill_name(name) {
        return Err(SkillError::InvalidName);
    }
    let dir: PathBuf = root.join(name);
    if !dir.join("SKILL.md").is_file() {
        return Err(SkillError::NotFound(name.to_string()));
    }
    if !is_safe_relative_path(file) {
        return Err(SkillError::InvalidFilePath(file.to_string()));
    }
    let target = dir.join(file);
    if !target.is_file() {
        return Err(SkillError::FileNotFound(file.to_string(), name.to_string()));
    }
    // Refuse a symlink that resolves outside the skill directory.
    if let (Ok(canon_dir), Ok(canon_target)) = (dir.canonicalize(), target.canonicalize()) {
        if !canon_target.starts_with(&canon_dir) {
            return Err(SkillError::InvalidFilePath(file.to_string()));
        }
    }
    Ok(target)
}

/// Read one BINARY asset of a skill (e.g. `assets/pacgate-logo.png`), bounded
/// by `max_bytes`. This is the only read path for binary seeds; text tools
/// (`read_skill_file`) still refuse them, so the bytes go straight to the one
/// caller that needs them (the IMA knowledge-base image upload) and never into
/// the transcript.
pub fn read_skill_binary_in(
    root: &Path,
    name: &str,
    file: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, SkillError> {
    let target = locate_skill_file(root, name, file)?;
    let size = std::fs::metadata(&target)
        .map_err(|e| SkillError::Io(target.display().to_string(), e.to_string()))?
        .len();
    if size > max_bytes as u64 {
        return Err(SkillError::TooLarge(file.to_string(), size, max_bytes));
    }
    std::fs::read(&target)
        .map_err(|e| SkillError::Io(target.display().to_string(), e.to_string()))
}

/// Read one text support file of a skill (e.g. `references/core.md` or
/// `knowledge-base/GUIDE.md`). Binary files are refused rather than mojibake'd;
/// files over [`MAX_SKILL_FILE_BYTES`] are truncated on a UTF-8 boundary.
pub fn read_skill_file_in(root: &Path, name: &str, file: &str) -> Result<SkillFile, SkillError> {
    let target = locate_skill_file(root, name, file)?;
    let raw = std::fs::read(&target)
        .map_err(|e| SkillError::Io(target.display().to_string(), e.to_string()))?;
    let total = raw.len();
    let cut = total.min(MAX_SKILL_FILE_BYTES);
    let content = match std::str::from_utf8(&raw[..cut]) {
        Ok(text) => text.to_string(),
        Err(err) => {
            let valid = err.valid_up_to();
            // A multi-byte character split at the truncation boundary is fine
            // when the file was actually cut; invalid bytes well inside the
            // prefix mean the file is binary.
            let boundary_split = total > cut && err.error_len().is_none();
            if boundary_split {
                std::str::from_utf8(&raw[..valid])
                    .map(str::to_string)
                    .unwrap_or_default()
            } else if valid == 0 || err.error_len().is_some() {
                return Err(SkillError::Binary(file.to_string()));
            } else {
                std::str::from_utf8(&raw[..valid])
                    .map(str::to_string)
                    .unwrap_or_default()
            }
        }
    };
    // A NUL byte in the first chunk is the reliable binary tell even when the
    // bytes happen to be valid UTF-8 (e.g. UTF-16 text).
    if content.contains('\0') {
        return Err(SkillError::Binary(file.to_string()));
    }
    Ok(SkillFile {
        name: name.to_string(),
        path: file.to_string(),
        content,
        bytes: total,
        truncated: total > cut,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The real bundled seeds, read from the repo tree (cwd = crate dir).
    fn bundled_seeds_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../deploy/client-bundle/deer-flow-skills")
    }

    #[test]
    fn catalog_lists_the_bundled_legal_skills() {
        let root = bundled_seeds_dir();
        if !root.is_dir() {
            return;
        }
        let skills = list_skills_in(&root);
        let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
        for expected in [
            "baichen-legal-docx",
            "pacgate-legal-quotation",
            "ima-skill",
            "deliverable-docx",
        ] {
            assert!(names.contains(&expected), "missing {expected}; got {names:?}");
        }
        let ima = skills.iter().find(|s| s.name == "ima-skill").unwrap();
        assert!(!ima.description.is_empty());
        assert!(ima.file_count >= 9);
    }

    #[test]
    fn reads_one_skill_and_a_support_file() {
        let root = bundled_seeds_dir();
        if !root.is_dir() {
            return;
        }
        let q = read_skill_in(&root, "pacgate-legal-quotation").unwrap();
        assert_eq!(q.name, "pacgate-legal-quotation");
        assert!(q.files.iter().any(|f| f == "assets/pacgate-logo.png"));

        let guide = read_skill_file_in(&root, "ima-skill", "knowledge-base/GUIDE.md").unwrap();
        assert!(guide.content.contains("search_knowledge_base"), "guide: {}", guide.content.len());
        assert!(!guide.truncated);

        let help = read_skill_file_in(&root, "deliverable-docx", "references/officecli-help.txt").unwrap();
        assert!(!help.content.is_empty());
        assert!(help.bytes >= help.content.len());
    }

    #[test]
    fn refuses_traversal_unknown_and_binary() {
        let root = bundled_seeds_dir();
        if !root.is_dir() {
            return;
        }
        assert_eq!(read_skill_in(&root, "../etc"), Err(SkillError::InvalidName));
        assert_eq!(read_skill_in(&root, "no-such-skill"), Err(SkillError::NotFound("no-such-skill".into())));
        for bad in ["../Cargo.toml", "/etc/passwd", "a/../../b", "a\\b", "", ".hidden"] {
            assert_eq!(
                read_skill_file_in(&root, "ima-skill", bad),
                Err(SkillError::InvalidFilePath(bad.to_string())),
                "path {bad:?} must be refused"
            );
        }
        assert_eq!(
            read_skill_file_in(&root, "ima-skill", "no-such-file.md"),
            Err(SkillError::FileNotFound("no-such-file.md".into(), "ima-skill".into()))
        );
        assert_eq!(
            read_skill_file_in(&root, "pacgate-legal-quotation", "assets/pacgate-logo.png"),
            Err(SkillError::Binary("assets/pacgate-logo.png".into()))
        );
        assert_eq!(
            read_skill_file_in(&root, "pacgate-legal-quotation", "assets/pacgate-letterhead-base.docx"),
            Err(SkillError::Binary("assets/pacgate-letterhead-base.docx".into()))
        );
    }

    #[test]
    fn truncation_never_splits_a_utf8_character_or_masks_binary() {
        let dir = std::env::temp_dir().join(format!("pacgate-skill-trunc-{}", uuid::Uuid::new_v4()));
        let skill = dir.join("demo");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(skill.join("SKILL.md"), "---\nname: demo\ndescription: d\n---\n").unwrap();
        // One CJK character is 3 bytes; cutting at MAX+0 lands mid-character.
        let text = "百".repeat(MAX_SKILL_FILE_BYTES); // 3 * MAX bytes
        std::fs::write(skill.join("big.md"), &text).unwrap();
        let big = read_skill_file_in(&dir, "demo", "big.md").unwrap();
        assert!(big.truncated);
        assert_eq!(big.bytes, text.len());
        assert_eq!(big.content.chars().count(), MAX_SKILL_FILE_BYTES / 3);

        std::fs::write(skill.join("bin.dat"), [0x89u8, 0x50, 0x4E, 0x47, 0x00, 0xFF, 0xFE]).unwrap();
        assert_eq!(
            read_skill_file_in(&dir, "demo", "bin.dat"),
            Err(SkillError::Binary("bin.dat".into()))
        );

        // The binary reader applies the same path guard and a caller-set cap.
        assert_eq!(
            read_skill_binary_in(&dir, "demo", "bin.dat", 7).unwrap(),
            vec![0x89u8, 0x50, 0x4E, 0x47, 0x00, 0xFF, 0xFE]
        );
        assert_eq!(
            read_skill_binary_in(&dir, "demo", "bin.dat", 6),
            Err(SkillError::TooLarge("bin.dat".into(), 7, 6))
        );
        assert_eq!(
            read_skill_binary_in(&dir, "demo", "../bin.dat", 7),
            Err(SkillError::InvalidFilePath("../bin.dat".into()))
        );
        assert_eq!(
            read_skill_binary_in(&dir, "demo", "missing.png", 7),
            Err(SkillError::FileNotFound("missing.png".into(), "demo".into()))
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn binary_assets_of_the_real_seeds_are_readable_with_their_real_signature() {
        let root = bundled_seeds_dir();
        if !root.is_dir() {
            return;
        }
        let logo = read_skill_binary_in(&root, "pacgate-legal-quotation", "assets/pacgate-logo.png", 1024 * 1024)
            .expect("the bundled logo is a readable PNG asset");
        assert_eq!(&logo[..8], &[0x89u8, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]);
        assert_eq!(logo.len(), 7233);
        // Text tools still refuse it: the bytes are not a transcript payload.
        assert_eq!(
            read_skill_file_in(&root, "pacgate-legal-quotation", "assets/pacgate-logo.png"),
            Err(SkillError::Binary("assets/pacgate-logo.png".into()))
        );
    }
}
