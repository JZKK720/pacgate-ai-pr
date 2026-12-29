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

use std::path::PathBuf;

use axum::{
    extract::{Path as AxumPath, State},
    Json,
};
use pacgate_agent::skills::{self, SkillDetail, SkillSummary};

use crate::{error::ApiError, state::AppState};

fn skills_root(state: &AppState) -> Option<&PathBuf> {
    state.config.skills_dir.as_ref()
}

fn map_skill_error(error: skills::SkillError) -> ApiError {
    match error {
        skills::SkillError::InvalidName
        | skills::SkillError::InvalidFilePath(_)
        | skills::SkillError::Binary(_) => ApiError::bad_request(error.to_string()),
        skills::SkillError::NotFound(_) | skills::SkillError::FileNotFound(_, _) => {
            ApiError::not_found(error.to_string())
        }
        // Only the upload path sets a byte cap; the text reader truncates instead.
        skills::SkillError::TooLarge(_, _, _) => ApiError::bad_request(error.to_string()),
        skills::SkillError::Io(_, _) => ApiError::internal(error.to_string()),
    }
}

/// `GET /api/skills` — list the bundled skills.
pub async fn list_skills(State(state): State<AppState>) -> Result<Json<Vec<SkillSummary>>, ApiError> {
    Ok(Json(match skills_root(&state) {
        Some(root) => skills::list_skills_in(root),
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
    skills::read_skill_in(root, &name)
        .map(Json)
        .map_err(map_skill_error)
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
        let skills = skills::list_skills_in(&root);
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
        let q = skills::read_skill_in(&root, "pacgate-legal-quotation").unwrap();
        assert_eq!(q.name, "pacgate-legal-quotation");
        assert!(q.skill_md.contains("pacgate-legal-quotation"));
        assert!(q.files.iter().any(|f| f == "assets/pacgate-logo.png"), "files: {:?}", q.files);
        assert!(q.files.len() >= 21, "expected 21 files, got {}", q.files.len());

        let ima = skills::read_skill_in(&root, "ima-skill").unwrap();
        assert!(ima.files.iter().any(|f| f == "knowledge-base/GUIDE.md"), "files: {:?}", ima.files);
    }

    #[test]
    fn unknown_and_unsafe_names_are_not_found_or_bad_request() {
        let root = bundled_seeds_dir();
        if !root.is_dir() {
            return;
        }
        let missing = read_skill_in(&root, "no-such-skill").map_err(map_skill_error).unwrap_err();
        assert_eq!(missing.status, axum::http::StatusCode::NOT_FOUND);
        let unsafe_name = read_skill_in(&root, "../etc").map_err(map_skill_error).unwrap_err();
        assert_eq!(unsafe_name.status, axum::http::StatusCode::BAD_REQUEST);
    }

    fn read_skill_in(
        root: &PathBuf,
        name: &str,
    ) -> Result<SkillDetail, skills::SkillError> {
        skills::read_skill_in(root, name)
    }

    fn parse_frontmatter(text: &str) -> (Option<String>, Option<String>) {
        skills::parse_frontmatter(text)
    }

    fn is_safe_skill_name(name: &str) -> bool {
        skills::is_safe_skill_name(name)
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

    /// The Rust legal-journey lane (in-process agent loop) must receive the
    /// skills root and IMA configuration. Reading the assembled source is crude,
    /// but — like the router-placement tests in lib.rs — it is what catches the
    /// wiring being dropped while the handlers and tools still pass their own
    /// unit tests (the 2026-12-28 field gap: /api/skills existed, the agent loop
    /// could not see a single skill or call IMA).
    #[test]
    fn main_wires_skills_and_ima_into_the_agent_dispatcher() {
        const MAIN: &str = include_str!("main.rs");
        let chain_start = MAIN
            .find("ToolDispatcher::new(")
            .expect("main must build the ToolDispatcher");
        let chain = &MAIN[chain_start..];
        let chain_end = chain.find("Arc::new(dispatcher)").unwrap_or(chain.len());
        let chain = &chain[..chain_end];
        assert!(
            chain.contains(".with_ima("),
            "the in-process agent loop must receive IMA config or ima_api is unconfigured"
        );
        assert!(
            chain.contains("with_skills_dir("),
            "the in-process agent loop must receive PACGATE_SKILLS_DIR or list_skills is unconfigured"
        );
        assert!(
            MAIN.contains("IMA_CONFIG_DIR"),
            "IMA credential dir must be overridable and default to /data/ima"
        );
    }
}
