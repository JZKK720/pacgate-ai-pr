//! Skill catalog API handlers — the bundled default legal skills (plan 043).
//!
//! Serves the read-only seed skills the bundle ships under
//! `deploy/client-bundle/deer-flow-skills/` (mounted read-only at
//! `PACGATE_SKILLS_DIR`). pacgate-api does not execute a skill itself; this is
//! the catalog surface so the qm lane, the pacgate-mcp bridge and operators
//! can list what the deployment ships, read a skill's `SKILL.md` and see its
//! support files.
//!
//! Layout mirrors the DeerFlow skills root: each immediate subdirectory that
//! contains a `SKILL.md` is one skill; anything else is ignored.

use std::path::{Path, PathBuf};

use axum::{
    extract::{Path as AxumPath, State},
    Json,
};
use serde::{Deserialize, Serialize};

use crate::{error::ApiError, state::AppState};

#[derive(Debug, Serialize, Deserialize)]
pub struct SkillSummary {
    pub name: String,
    pub description: String,
    pub path: String,
    pub file_count: usize,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SkillDetail {
    pub name: String,
    pub description: String,
    pub path: String,
    pub skill_md: String,
    pub files: Vec<String>,
}

fn skills_root(state: &AppState) -> Option<&PathBuf> {
    state.config.skills_dir.as_ref()
}

/// Parse `name` and `description` out of a SKILL.md frontmatter block.
///
/// Handles plain scalars and YAML block scalars (`|` / `>`), which is what
/// the bundled seeds use (`ima-skill` ships a `|` description).
fn parse_frontmatter(text: &str) -> (Option<String>, Option<String>) {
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

fn collect_files(dir: &Path) -> Vec<String> {
    fn walk(root: &Path, current: &Path, out: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(current) else { return };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(rel) = path.strip_prefix(root) else { continue };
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

fn is_safe_skill_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Pure catalog read over a skills root: returns every immediate subdirectory
/// that has a readable `SKILL.md` with a `name` in its frontmatter.
fn list_skills_in(root: &Path) -> Vec<SkillSummary> {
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
        let Ok(text) = std::fs::read_to_string(&skill_md) else { continue };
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
fn read_skill_in(root: &Path, name: &str) -> Result<SkillDetail, ApiError> {
    if !is_safe_skill_name(name) {
        return Err(ApiError::bad_request("invalid skill name"));
    }
    let dir = root.join(name);
    let skill_md = dir.join("SKILL.md");
    if !skill_md.is_file() {
        return Err(ApiError::not_found(format!("skill '{name}' not found")));
    }
    let text = std::fs::read_to_string(&skill_md)
        .map_err(|e| ApiError::internal(format!("could not read SKILL.md: {e}")))?;
    let (parsed_name, description) = parse_frontmatter(&text);
    Ok(SkillDetail {
        name: parsed_name.unwrap_or_else(|| name.to_string()),
        description: description.unwrap_or_default(),
        path: name.to_string(),
        skill_md: text,
        files: collect_files(&dir),
    })
}

/// `GET /api/skills` — list the bundled skills.
pub async fn list_skills(State(state): State<AppState>) -> Result<Json<Vec<SkillSummary>>, ApiError> {
    Ok(Json(match skills_root(&state) {
        Some(root) => list_skills_in(root),
        None => Vec::new(),
    }))
}

/// `GET /api/skills/:name` — one skill's SKILL.md and support-file list.
pub async fn get_skill(
    State(state): State<AppState>,
    AxumPath(name): AxumPath<String>,
) -> Result<Json<SkillDetail>, ApiError> {
    let Some(root) = skills_root(&state) else {
        return Err(ApiError::not_found("skills directory is not configured"));
    };
    read_skill_in(root, &name).map(Json)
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
            // A crate-only checkout (no bundle) is not a failure of this code.
            return;
        }
        let skills = list_skills_in(&root);
        let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
        for expected in [
            "baichen-legal-docx",
            "pacgate-legal-quotation",
            "ima-skill",
            "deliverable-docx",
            "cn-contract-review",
            "cn-nda-review",
            "en-contract-review",
            "en-nda-review",
            "matter-scoping",
            "openui-cards",
        ] {
            assert!(names.contains(&expected), "missing {expected}; got {names:?}");
        }
        let ima = skills.iter().find(|s| s.name == "ima-skill").unwrap();
        assert!(!ima.description.is_empty(), "ima-skill description should resolve from the block scalar");
        assert!(ima.file_count >= 9, "ima-skill has 10 files, got {}", ima.file_count);
    }

    #[test]
    fn reads_one_skill_with_its_support_files() {
        let root = bundled_seeds_dir();
        if !root.is_dir() {
            return;
        }
        let q = read_skill_in(&root, "pacgate-legal-quotation").unwrap();
        assert_eq!(q.name, "pacgate-legal-quotation");
        assert!(q.skill_md.contains("pacgate-legal-quotation"));
        assert!(q.files.iter().any(|f| f == "assets/pacgate-logo.png"), "files: {:?}", q.files);
        assert!(q.files.len() >= 21, "expected 21 files, got {}", q.files.len());

        let ima = read_skill_in(&root, "ima-skill").unwrap();
        assert!(ima.files.iter().any(|f| f == "knowledge-base/GUIDE.md"), "files: {:?}", ima.files);
    }

    #[test]
    fn unknown_and_unsafe_names_are_not_found_or_bad_request() {
        let root = bundled_seeds_dir();
        if !root.is_dir() {
            return;
        }
        assert!(matches!(read_skill_in(&root, "no-such-skill"), Err(e) if e.status == axum::http::StatusCode::NOT_FOUND));
        assert!(matches!(read_skill_in(&root, "../etc"), Err(e) if e.status == axum::http::StatusCode::BAD_REQUEST));
    }

    #[test]
    fn parses_plain_and_block_scalar_frontmatter() {
        let plain = "---\nname: baichen-legal-docx\ndescription: 百宸法律 Word 文档\n---\n\n# body\n";
        let (n, d) = parse_frontmatter(plain);
        assert_eq!(n.as_deref(), Some("baichen-legal-docx"));
        assert_eq!(d.as_deref(), Some("百宸法律 Word 文档"));

        let block = "---\nname: ima-skill\ndescription: |\n  第一行\n  第二行\nmetadata:\n  x: 1\n---\nbody\n";
        let (n, d) = parse_frontmatter(block);
        assert_eq!(n.as_deref(), Some("ima-skill"));
        let d = d.unwrap();
        assert!(d.contains("第一行") && d.contains("第二行"), "got {d:?}");
    }

    #[test]
    fn rejects_path_like_skill_names() {
        assert!(is_safe_skill_name("baichen-legal-docx"));
        assert!(!is_safe_skill_name("../secrets"));
        assert!(!is_safe_skill_name("a/b"));
        assert!(!is_safe_skill_name(""));
    }
}
