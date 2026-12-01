//! pacgate-rag — Per-tenant retrieval using pgvector + tsvector.
//!
//! Dual-path retrieval:
//! 1. Semantic search via pgvector (cosine similarity on embeddings)
//! 2. Keyword search via tsvector (Postgres full-text search)
//!
//! Results are merged and ranked by combined score.
//!
//! Embeddings are generated via Ollama's `nomic-embed-text` model (768-dim).

use std::collections::HashMap;
use std::sync::OnceLock;

use pacgate_core::{DataLevel, DocumentId, Jurisdiction, MatterId, SourceLevel, TenantId};
use sqlx::{PgPool, Row};
use tracing::instrument;

/// Upper bound on the total chunk text one search may return to a caller.
///
/// Measured on the live corpus 2026-11-04: chunk length min 1 / avg 564 / max
/// 6,006 chars. `top_k` alone is not a ceiling, so without this an 8-hit search
/// can inject ~48k chars into a prompt. 12,000 chars is roughly 4k CJK tokens
/// and about 8 average chunks - enough for a legal query to be grounded, small
/// enough that prefill stays inside a 65536-token window on a 16 GB card.
pub const MAX_CONTEXT_CHARS: usize = 12_000;

pub mod identity;
pub mod embed;
pub mod ingest;

pub use embed::EmbeddingService;
pub use ingest::ChunkIngestor;

/// Extract the stable, matter-scoped placeholder tokens already minted in
/// sanitized chunk text. Plain bracketed prose such as `[Appendix A]` is
/// intentionally not returned.
pub fn extract_placeholder_tokens(text: &str) -> Vec<String> {
    static TOKEN_RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = TOKEN_RE.get_or_init(|| {
        regex::Regex::new(r"\[[A-Z][A-Z0-9]*(?:_[A-Z0-9]+)*_[0-9A-F]{16}\]")
            .expect("static placeholder regex")
    });

    let mut seen = Vec::new();
    for matched in re.find_iter(text) {
        let token = matched.as_str().to_string();
        if !seen.contains(&token) {
            seen.push(token);
        }
    }
    seen
}

/// Expand a set of `(token, chunk_text)` rows by caller-supplied tokens.
/// Stable order and duplicate removal make this suitable for deterministic
/// retrieval evidence rather than a ranking heuristic.
pub fn expand_by_tokens(rows: &[(&str, &str)], tokens: &[String]) -> Vec<String> {
    let mut expanded = Vec::new();
    for (token, chunk) in rows {
        if tokens.iter().any(|query_token| query_token == token) {
            let chunk = (*chunk).to_string();
            if !expanded.contains(&chunk) {
                expanded.push(chunk);
            }
        }
    }
    expanded
}

// ─────────────────────────────────────────────────────────────────────────────
// Search result
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct KbSearchResult {
    pub content: String,
    pub score: f32,
    pub source_doc: String,
    pub page: Option<u32>,
    /// The chunk's own classification. Callers must report this, not the
    /// filter ceiling: a T1 chunk returned under `max_data_level=T3` is still
    /// T1, and labelling it T3 misstates classification to the review panel.
    pub data_level: DataLevel,
    /// Other documents that carried this same text and were collapsed into this
    /// hit by [`dedupe_across_documents`].
    ///
    /// Reported rather than dropped: the caller asked which document says a thing,
    /// and "one document, plus three others that repeat it verbatim" is a different
    /// answer from "one document". Defaults to empty so a result built by hand or by
    /// an older path needs no change.
    #[serde(default)]
    pub also_in_documents: Vec<String>,
}

/// Optional filters for RAG search.
///
/// When a filter is `Some`, only chunks matching the filter are returned.
/// When `None`, no filtering is applied on that dimension.
#[derive(Debug, Clone, Default)]
pub struct SearchFilter {
    /// Filter by jurisdiction (e.g., ChinaMainland, UnitedStates)
    pub jurisdiction: Option<Jurisdiction>,
    /// Filter by source level (e.g., AuthorityVerified, AuxiliaryDB)
    pub source_level: Option<SourceLevel>,
    /// Filter by data classification level T1-T4.
    /// When set, only chunks at or below this level are returned.
    pub max_data_level: Option<DataLevel>,
}

impl SearchFilter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_jurisdiction(mut self, j: Jurisdiction) -> Self {
        self.jurisdiction = Some(j);
        self
    }

    pub fn with_source_level(mut self, s: SourceLevel) -> Self {
        self.source_level = Some(s);
        self
    }

    /// Set the maximum data classification level for results.
    /// T1 = shared templates only; T3 = templates + seeds + project files (excludes T4).
    pub fn with_max_data_level(mut self, level: DataLevel) -> Self {
        self.max_data_level = Some(level);
        self
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// RagStore — the main search interface
// ─────────────────────────────────────────────────────────────────────────────

pub struct RagStore {
    db: PgPool,
    embedding: EmbeddingService,
}

impl RagStore {
    pub fn new(db: PgPool, embedding: EmbeddingService) -> Self {
        Self { db, embedding }
    }

    /// The redacted rendering of one document, reassembled from `kb_chunks`.
    ///
    /// Moved here on 2026-11-09 from the `KbStore` adapter in `pacgate-api`, which
    /// was the only caller. Citation verification needs the same read, and a
    /// second copy of "which rows constitute this document's sanitised body" is
    /// the kind of duplicate that drifts: the adapter joins `content` in
    /// `chunk_index` order and returns `None` when there are no rows, and both
    /// properties are load-bearing.
    ///
    /// `None` means "no sanitised text exists". Callers must refuse in that case
    /// rather than fall back to `documents.storage_path` - serving the unredacted
    /// original is the 2026-11-03 egress leak.
    pub async fn sanitised_text(
        &self,
        tenant_id: &TenantId,
        document_id: &DocumentId,
    ) -> Result<Option<String>, RagError> {
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT content FROM kb_chunks \
             WHERE document_id = $1 AND tenant_id = $2 \
             ORDER BY chunk_index",
        )
        .bind(document_id.0)
        .bind(tenant_id.0)
        .fetch_all(&self.db)
        .await
        .map_err(|e| RagError::Database(e.to_string()))?;

        if rows.is_empty() {
            Ok(None)
        }
        else {
            Ok(Some(rows.join("")))
        }
    }

    /// Search the knowledge base for a matter using hybrid retrieval.
    ///
    /// Combines semantic (pgvector) and keyword (tsvector) search,
    /// merges results, and returns the top_k by combined score.
    ///
    /// Pass `SearchFilter::default()` for no filtering, or use
    /// `SearchFilter::new().with_jurisdiction(...)` to filter by jurisdiction
    /// and/or source level.
    #[instrument(skip(self), fields(matter_id = %matter_id.as_str(), query = %query, top_k = top_k))]
    pub async fn search(
        &self,
        tenant_id: &TenantId,
        matter_id: &MatterId,
        query: &str,
        top_k: u32,
        filter: &SearchFilter,
    ) -> Result<Vec<KbSearchResult>, RagError> {
        self.search_capped(tenant_id, matter_id, query, top_k, filter, MAX_CONTEXT_CHARS)
            .await
    }

    /// As [`search`], but with an explicit ceiling on the total characters of
    /// chunk text returned. See `merge_results` for why the cap exists.
    pub async fn search_capped(
        &self,
        tenant_id: &TenantId,
        matter_id: &MatterId,
        query: &str,
        top_k: u32,
        filter: &SearchFilter,
        max_chars: usize,
    ) -> Result<Vec<KbSearchResult>, RagError> {
        // Generate embedding for the query
        let query_embedding = self.embedding.embed(query).await?;

        // CANDIDATES WIDER THAN top_k. The re-ranker at the end can only reorder
        // what was fetched, and on the measured failure the chunk that answers
        // the question was not in the fetched set at all: `合同价款是多少` returned
        // a 1210-character boilerplate chunk while the 31-character clause
        // containing `合同价款` sat at cosine rank 40 of 119.
        //
        // A re-ranker cannot rescue a candidate it never sees. Fetching 8x gives
        // the coverage score something to choose from; `fuse_legs` still
        // truncates to `top_k` at the end, so the response size is unchanged.
        let candidates = top_k.saturating_mul(CANDIDATE_MULTIPLIER).max(top_k);

        // Semantic search via pgvector cosine similarity
        let semantic_results = self
            .semantic_search(tenant_id, matter_id, &query_embedding, candidates, filter)
            .await
            .unwrap_or_default();

        // Keyword search: bigram/word OR recall. Before 2026-11-30 this leg used
        // a phrase-AND query that matched zero chunks for real questions, so the
        // hybrid search was semantic-only in everything but name.
        let keyword_results = self
            .keyword_search(tenant_id, matter_id, query, candidates, filter)
            .await
            .unwrap_or_default();

        // Fuse, re-rank by IDF, promote coverage, cap, cut. See `fuse_legs` for
        // why that order is load-bearing.
        Ok(fuse_legs(
            semantic_results,
            keyword_results,
            query,
            top_k,
            max_chars,
        ))
    }

    /// Semantic search using pgvector cosine distance.
    async fn semantic_search(
        &self,
        tenant_id: &TenantId,
        matter_id: &MatterId,
        embedding: &[f32],
        top_k: u32,
        filter: &SearchFilter,
    ) -> Result<Vec<KbSearchResult>, RagError> {
        // Convert embedding to pgvector format: "[0.1,0.2,...]"
        let embedding_str = format!(
            "[{}]",
            embedding
                .iter()
                .map(|v| v.to_string())
                .collect::<Vec<_>>()
                .join(",")
        );

        // Build query with optional jurisdiction + source_level filters
        let (sql, jur_param, sl_param) = Self::build_filtered_sql(
            "SELECT c.content, c.page, c.data_level, d.name as doc_name,
                    (1 - (c.embedding <=> $3::vector))::float8 as score
             FROM kb_chunks c
             JOIN documents d ON c.document_id = d.id
             WHERE c.tenant_id = $1 AND c.matter_id = $2
               AND c.embedding IS NOT NULL",
            filter,
            "$5",
            "$6",
        );

        let mut query = sqlx::query(&sql)
            .bind(tenant_id.0)
            .bind(matter_id.0)
            .bind(&embedding_str)
            .bind(top_k as i32);

        if let Some(j) = jur_param {
            query = query.bind(j);
        }
        if let Some(s) = sl_param {
            query = query.bind(s);
        }

        let rows = query.fetch_all(&self.db).await?;

        Ok(rows
            .into_iter()
            .map(|row| KbSearchResult {
                content: row.get("content"),
                // Score is cast to ::float8 in the SQL so it is always FLOAT8.
                score: row.get::<f64, _>("score") as f32,
                source_doc: row.get("doc_name"),
                page: row.get::<Option<i32>, _>("page").map(|p| p as u32),
                data_level: DataLevel::from_code(&row.get::<String, _>("data_level"))
                    .unwrap_or(DataLevel::T4SpecialSensitive),
            also_in_documents: Vec::new(),
            })
            .collect())
    }

    /// Keyword search: adjacent-token OR recall, then IDF ranking.
    ///
    /// REPLACES the `cjk_tsquery` phrase-AND leg, which matched ZERO chunks for
    /// every natural Chinese question (measured 2026-11-30: `合同价款是多少`
    /// matched 0 of 119 chunks; the literal chunk text typed as a query matched
    /// 7; a two-character clause phrase `付款` matched 36). A question is never
    /// a contiguous substring of the clause that answers it, so that leg
    /// contributed `0.4 * 0` to the fused score and the keyword half of the
    /// hybrid search did not exist.
    ///
    /// `lexical_or_tsquery` ORs the query's bigrams (CJK) / words (Latin), which
    /// returns candidates. `ts_rank` then orders them, but its order is thrown
    /// away by the caller: `ts_rank` counts term frequency with no notion of
    /// rarity, so it ranks long boilerplate first. The caller re-ranks this list
    /// with `LexicalIndex`, which knows how rare each token is.
    ///
    /// `top_k` is the CANDIDATE width, not the response width.
    async fn keyword_search(
        &self,
        tenant_id: &TenantId,
        matter_id: &MatterId,
        query: &str,
        top_k: u32,
        filter: &SearchFilter,
    ) -> Result<Vec<KbSearchResult>, RagError> {
        let Some(tsquery) = lexical_or_tsquery(query) else {
            return Ok(Vec::new());
        };

        let (sql, jur_param, sl_param) = Self::build_filtered_sql(
            "SELECT c.content, c.page, c.data_level, d.name as doc_name,
                    ts_rank(c.content_tsv, to_tsquery('simple', $3)) as score
             FROM kb_chunks c
             JOIN documents d ON c.document_id = d.id
             WHERE c.tenant_id = $1 AND c.matter_id = $2
               AND c.content_tsv @@ to_tsquery('simple', $3)",
            filter,
            "$5",
            "$6",
        );

        let mut q = sqlx::query(&sql)
            .bind(tenant_id.0)
            .bind(matter_id.0)
            .bind(&tsquery)
            .bind(top_k as i32);

        if let Some(j) = jur_param {
            q = q.bind(j);
        }
        if let Some(s) = sl_param {
            q = q.bind(s);
        }

        let rows = q.fetch_all(&self.db).await?;

        Ok(rows
            .into_iter()
            .map(|row| KbSearchResult {
                content: row.get("content"),
                // ts_rank returns real (FLOAT4), not FLOAT8. Decode as f32.
                score: row.get::<f32, _>("score"),
                source_doc: row.get("doc_name"),
                page: row.get::<Option<i32>, _>("page").map(|p| p as u32),
                data_level: DataLevel::from_code(&row.get::<String, _>("data_level"))
                    .unwrap_or(DataLevel::T4SpecialSensitive),
            also_in_documents: Vec::new(),
            })
            .collect())
    }

    /// Build SQL with optional jurisdiction, source_level, and data_level filter clauses.
    ///
    /// Returns `(sql_with_order_by_and_limit, jurisdiction_param, source_level_param)`.
    /// The params are `Some(String)` when the filter is active, `None` otherwise.
    /// When active, the SQL appends `AND c.jurisdiction = $N` / `AND c.source_level = $N`
    /// and inlines `AND c.data_level IN (...)` for max_data_level.
    /// Test-visible wrapper around `build_filtered_sql`.
    ///
    /// Exists so the gate can be asserted without a live Postgres. The real
    /// function stays private; this only forwards.
    #[cfg(test)]
    pub(crate) fn build_filtered_sql_for_test(
        base_sql: &str,
        filter: &SearchFilter,
        jur_param_num: &str,
        sl_param_num: &str,
    ) -> (String, Option<String>, Option<String>) {
        Self::build_filtered_sql(base_sql, filter, jur_param_num, sl_param_num)
    }

    /// Build SQL with optional jurisdiction, source_level, and data_level filter clauses.
    fn build_filtered_sql(
        base_sql: &str,
        filter: &SearchFilter,
        jur_param_num: &str,
        sl_param_num: &str,
    ) -> (String, Option<String>, Option<String>) {
        let mut sql = base_sql.to_string();
        let mut jur_param: Option<String> = None;
        let mut sl_param: Option<String> = None;

        if let Some(ref j) = filter.jurisdiction {
            let j_str = serde_json::to_value(j)
                .ok()
                .and_then(|v| v.as_str().map(String::from))
                .unwrap_or_default();
            sql.push_str(&format!(" AND c.jurisdiction = {}", jur_param_num));
            jur_param = Some(j_str);
        }

        if let Some(ref s) = filter.source_level {
            let s_str = serde_json::to_value(s)
                .ok()
                .and_then(|v| v.as_str().map(String::from))
                .unwrap_or_default();
            sql.push_str(&format!(" AND c.source_level = {}", sl_param_num));
            sl_param = Some(s_str);
        }

        if let Some(max_level) = filter.max_data_level {
            let allowed: Vec<&str> = match max_level {
                DataLevel::T1SharedTemplate => vec!["T1"],
                DataLevel::T2RestrictedSeed => vec!["T1", "T2"],
                DataLevel::T3ProjectSpecific => vec!["T1", "T2", "T3"],
                DataLevel::T4SpecialSensitive => vec!["T1", "T2", "T3", "T4"],
            };
            let in_list = allowed
                .iter()
                .map(|code| format!("'{}'", code))
                .collect::<Vec<_>>()
                .join(", ");
            sql.push_str(&format!(" AND c.data_level IN ({})", in_list));
        }

        // ─── The sanitization gate ────────────────────────────────────────────
        // Unconditional, and deliberately a literal rather than a bind
        // parameter. Design section 5.1: the gate is a property of the
        // connection, not a request field. If it were a parameter, a caller
        // could pass any value, and a wrong one would be a silent disclosure
        // rather than an error.
        //
        // 'never' is included because it is an explicit out-of-scope marker
        // (e.g. a T1 shared template), which is a decision someone made rather
        // than a row nobody processed.
        sql.push_str(" AND c.sanitization_state IN ('sanitized', 'never')");

        // Version-aware retrieval: a base document with an explicit supersedes
        // relation is stale for normal retrieval. The revised document remains
        // eligible; a document with no lineage row remains eligible. This is a
        // tenant/matter-scoped NOT EXISTS, never a name/version guess.
        sql.push_str(
            " AND NOT EXISTS (
                SELECT 1 FROM document_lineage dl
                WHERE dl.tenant_id = c.tenant_id
                  AND dl.matter_id = c.matter_id
                  AND dl.base_document_id = c.document_id
                  AND dl.relation_type = 'supersedes'
            )",
        );

        sql.push_str(" ORDER BY ");
        // For semantic search, order by embedding distance; for keyword, by score
        // We need to detect which query this is. The simplest approach: if the base
        // SQL contains "embedding <=>", order by that; otherwise by score DESC.
        if base_sql.contains("embedding <=>") {
            sql.push_str("c.embedding <=> $3::vector");
        } else {
            sql.push_str("score DESC");
        }
        sql.push_str(" LIMIT $4");

        (sql, jur_param, sl_param)
    }

    /// Cap what actually reaches the model.
    ///
    /// Split out of `merge_results` on 2026-11-30 because the ORDER was wrong:
    /// applying this before `promote_term_matches` cleared the content of every
    /// chunk after the budget, so a promoted answer arrived empty and
    /// `retain(|r| !r.content.trim().is_empty())` dropped it. Measured: an API
    /// call with top_k=40 returned ONE chunk, because one 1210-char boilerplate
    /// hit consumed the budget and the remaining hits were emptied.
    ///
    /// MEASURED 2026-11-04 on the live corpus: chunk length min 1 / avg 564 /
    /// max 6,006 chars. `top_k` alone therefore has no ceiling - 8 hits can
    /// inject ~48k chars into a prompt whose decode rate collapses as prefill
    /// grows, and the local models on a 16 GB card have 65536 tokens TOTAL.
    ///
    /// Whole hits are kept in rank order until the budget breaks, then
    /// truncated at a char boundary. Truncating is strictly better than
    /// dropping: the rank-1 chunk is the one the query matched, so its head is
    /// the part worth keeping. CJK characters are 3 bytes in UTF-8, so the cut
    /// is made on a char boundary, never a byte index.
    fn apply_char_budget(mut results: Vec<KbSearchResult>, max_chars: usize) -> Vec<KbSearchResult> {
        let mut spent = 0usize;
        for r in results.iter_mut() {
            if spent >= max_chars {
                r.content.clear();
                continue;
            }
            let remaining = max_chars - spent;
            if r.content.chars().count() > remaining {
                r.content = r.content.chars().take(remaining).collect();
            }
            spent += r.content.chars().count();
        }
        results.retain(|r| !r.content.trim().is_empty());
        results
    }

    /// Run RAG migrations.
    pub async fn run_migrations(pool: &PgPool) -> Result<(), RagError> {
        const MIGRATION_LOCK_KEY: i64 = 4_243_001;

        let mut conn = pool
            .acquire()
            .await
            .map_err(|e| RagError::Migration(e.to_string()))?;

        sqlx::query("SELECT pg_advisory_lock($1)")
            .bind(MIGRATION_LOCK_KEY)
            .fetch_optional(&mut *conn)
            .await
            .map_err(|e| RagError::Migration(e.to_string()))?;

        let migration_sql = include_str!("../../../migrations/002_rag_schema.sql");
        let result = async {
            sqlx::raw_sql(migration_sql)
                .execute(&mut *conn)
                .await
                .map_err(|e| RagError::Migration(e.to_string()))?;

            let enrichment_sql = include_str!("../../../migrations/003_rag_enrichment.sql");
            sqlx::raw_sql(enrichment_sql)
                .execute(&mut *conn)
                .await
                .map_err(|e| RagError::Migration(e.to_string()))?;

            // Migration 004 adds the T1-T4 data_level column to kb_chunks. Without it,
            // ingest_with_data_level fails because the data_level column does not exist.
            let data_level_sql = include_str!("../../../migrations/004_data_level.sql");
            sqlx::raw_sql(data_level_sql)
                .execute(&mut *conn)
                .await
                .map_err(|e| RagError::Migration(e.to_string()))?;


            // Migration 005 adds sanitization_state to kb_chunks. Without it,
            // every search gate that filters on the column errors out.
            let sanitization_sql =
                include_str!("../../../migrations/005_sanitization_state.sql");
            sqlx::raw_sql(sanitization_sql)
                .execute(&mut *conn)
                .await
                .map_err(|e| RagError::Migration(e.to_string()))?;

            // Migration 006 adds document_spans. Without it, span persistence
            // fails and v2 pixel redaction has no coordinates to work from.
            let spans_sql = include_str!("../../../migrations/006_document_spans.sql");
            sqlx::raw_sql(spans_sql)
                .execute(&mut *conn)
                .await
                .map_err(|e| RagError::Migration(e.to_string()))?;

            // Migration 007 adds the sanitizer job + ledger tables. Without it,
            // the job API (plan 020) has nowhere to persist the vault or the
            // redaction evidence.
            let sanitizer_sql = include_str!("../../../migrations/007_sanitizer_jobs.sql");
            sqlx::raw_sql(sanitizer_sql)
                .execute(&mut *conn)
                .await
                .map_err(|e| RagError::Migration(e.to_string()))?;

            // Migration 008 records extraction COMPLETENESS per document version.
            // Without it, extract.rs cannot distinguish a fully-read document from
            // a partially-read one, and a document whose pages yielded no text is
            // reported as complete - which lets it be marked 'sanitized' and
            // released through the egress gate.
            let extractions_sql = include_str!("../../../migrations/008_document_extractions.sql");
            sqlx::raw_sql(extractions_sql)
                .execute(&mut *conn)
                .await
                .map_err(|e| RagError::Migration(e.to_string()))?;

            // Migration 009 makes keyword search work for Chinese. Before it, the
            // tsvector used the 'english' parser, which does not segment Han text:
            // an entire sentence became ONE lexeme, so the keyword half of the
            // hybrid search matched 0 of 918 Chinese chunks. It rewrites the
            // tsvector expression and its GIN index; embeddings are untouched.
            let cjk_sql = include_str!("../../../migrations/009_cjk_fulltext.sql");
            sqlx::raw_sql(cjk_sql)
                .execute(&mut *conn)
                .await
                .map_err(|e| RagError::Migration(e.to_string()))?;

            Ok::<(), RagError>(())
        }
        .await;

        let _unlock_result = sqlx::query("SELECT pg_advisory_unlock($1)")
            .bind(MIGRATION_LOCK_KEY)
            .fetch_optional(&mut *conn)
            .await
            .map_err(|e| RagError::Migration(e.to_string()))?;

        result?;

        tracing::info!(
            "RAG migrations applied (002_schema + 003_enrichment + 004_data_level + 005_sanitization_state + 006_document_spans + 007_sanitizer_jobs + 008_document_extractions + 009_cjk_fulltext)"
        );
        Ok(())
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Error type
// ─────────────────────────────────────────────────────────────────────────────
#[derive(Debug, thiserror::Error)]
pub enum RagError {
    #[error("embedding error: {0}")]
    Embedding(String),

    #[error("database error: {0}")]
    Database(String),

    #[error("migration error: {0}")]
    Migration(String),

    #[error("chunking error: {0}")]
    Chunking(String),

    #[error("scope mismatch: {0}")]
    Scope(String),
}

impl From<sqlx::Error> for RagError {
    fn from(e: sqlx::Error) -> Self {
        RagError::Database(e.to_string())
    }
}

impl From<pacgate_core::PacgateError> for RagError {
    fn from(e: pacgate_core::PacgateError) -> Self {
        RagError::Database(e.to_string())
    }
}

/// Move chunks that contain a query term ahead of those that do not.
///
/// `ts_rank(content_tsv, cjk_tsquery(...))` returns 0 for every matching row, so
/// `merge_results` weights the keyword leg (0.4 x 0 = 0) below semantic
/// (0.6 x ~0.25). The leg that can actually find the query term is therefore
/// always ranked last: measured at top_k=5 on matter 4e1d30cc, `sanitize`
/// returned only 2 of 5 chunks containing the term, and `contract` 3 of 5.
///
/// This is a **stable partition**, not a re-sort: the ranking within each group
/// is preserved, so cosine order still decides among equally relevant chunks.
/// It only ensures a genuine term match is not buried under closer, unrelated
/// neighbours.
pub fn promote_term_matches(results: Vec<KbSearchResult>, query: &str) -> Vec<KbSearchResult> {
    let terms = matched_terms(query);
    if terms.is_empty() {
        return results;
    }

    // CONTIGUOUS RUNS FIRST, and they decide when present.
    //
    // A shared single character is not evidence of a match when the corpus is
    // Chinese: 合/同/款 appear in every contract, so the partition below promotes
    // boilerplate over the clause that answers the question. Measured 2026-11-30:
    // the retrieval eval scored 1/6, five failures returning a 1210-char
    // boilerplate while the 31-char answer (containing the contiguous run
    // `合同价款`) never appeared.
    //
    // Longest-window-first inside `contiguous_runs` means the scorer sees the
    // most specific run available, and the maximum matched window is the rank
    // key: 4 for the clause, 0 for the boilerplate.
    let runs = contiguous_runs(query, 3);
    if !runs.is_empty() {
        let any_hit = results.iter().any(|r| {
            let content = r.content.to_lowercase();
            runs.iter().any(|run| content.contains(run.as_str()))
        });
        if any_hit {
            let mut indexed: Vec<(usize, usize, KbSearchResult)> = results
                .into_iter()
                .enumerate()
                .map(|(i, r)| {
                    let content = r.content.to_lowercase();
                    let best = runs
                        .iter()
                        .filter(|run| content.contains(run.as_str()))
                        .map(|run| run.chars().count())
                        .max()
                        .unwrap_or(0);
                    (best, i, r)
                })
                .collect();
            // Descending run length, then ORIGINAL ORDER for ties. A sort by run
            // length alone would discard the cosine ranking among chunks that all
            // match equally well, which is the common case.
            indexed.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
            return indexed.into_iter().map(|(_, _, r)| r).collect();
        }
        // Nothing clears the floor: keep the incoming ranking rather than
        // inventing a winner from a single shared character.
        return results;
    }

    let (matching, rest): (Vec<_>, Vec<_>) = results.into_iter().partition(|r| {
        let content = r.content.to_lowercase();
        terms.iter().any(|t| content.contains(t.as_str()))
    });

    if matching.is_empty() {
        return rest;
    }

    matching.into_iter().chain(rest).collect()
}

/// Contiguous substrings of `query`, at least `min_chars` long, longest first.
///
/// Only CJK words contribute. A 3-character window over Latin text produces
/// fragments like "the" that match everything, which is why `matched_terms` uses
/// a 3-character floor for Latin too. Windows are generated per word, never
/// across a space or punctuation, so a run cannot match text the user did not
/// type contiguously.
fn contiguous_runs(query: &str, min_chars: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for word in query.split(|c: char| !c.is_alphanumeric()) {
        let chars: Vec<char> = word.chars().collect();
        if chars.len() < min_chars {
            continue;
        }
        if !chars.iter().any(|c| ('\u{4e00}'..='\u{9fff}').contains(c)) {
            continue;
        }
        // Longest first, so a caller taking the first match gets the most
        // specific one and the maximum-matched window is a fair rank key.
        for len in (min_chars..=chars.len()).rev() {
            for start in 0..=(chars.len() - len) {
                let s: String = chars[start..start + len].iter().collect::<String>().to_lowercase();
                if !out.contains(&s) {
                    out.push(s);
                }
            }
        }
    }
    out
}

/// The tokens of `query` that are long enough to be evidence of a match.
///
/// Tokens shorter than three characters are ignored for Latin text because a
/// two-letter fragment matches nearly any English prose. CJK is compared per
/// character, since the query arrives unsegmented and the corpus stores it as
/// individual characters.
fn matched_terms(query: &str) -> Vec<String> {
    query
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .flat_map(|t| {
            if t.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)) {
                t.chars().map(|c| c.to_string()).collect::<Vec<_>>()
            } else {
                vec![t.to_string()]
            }
        })
        .filter(|t| {
            let n = t.chars().count();
            if t.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)) {
                n >= 1
            } else {
                n >= 3
            }
        })
        .map(|t| t.to_lowercase())
        .collect()
}

/// Whether a result set shares no term with the query, i.e. is unrelated noise.
///
/// `pgvector` has no notion of a miss: `semantic_search` returns the `top_k`
/// least-distant chunks for ANY query string, so on a populated matter the
/// result list is never empty. Measured on the live stack, a gibberish query
/// returned chunks scoring 0.621 - above 17 of 20 legitimate queries - so a
/// cosine floor cannot tell the two apart.
///
/// The lexical leg is not usable as a hard gate either: `cjk_tsquery` builds a
/// PHRASE query, and legitimate questions matched zero rows
/// (`how do I sanitize a document`, `如何脱敏文件`).
///
/// Judging the chunks actually returned is sound where both of those fail. A
/// genuine hit necessarily contains at least one query term, so this can only
/// drop neighbour noise, never a real match.
pub fn shares_no_term(results: &[KbSearchResult], query: &str) -> bool {
    if results.is_empty() {
        return false;
    }

    let terms = matched_terms(query);
    if terms.is_empty() {
        return false;
    }

    !results.iter().any(|r| {
        let content = r.content.to_lowercase();
        terms.iter().any(|t| content.contains(t.as_str()))
    })
}

// ── Lexical recall and IDF ranking ───────────────────────────────────────────
//
// Replaces the phrase-AND leg that returned nothing for real questions. See the
// `lexical_tests` module comment for the measurement that forced this.

/// Weight of the reciprocal-rank fusion. Exported so the golden-set score can be
/// quoted against the exact value it was measured at.
pub const FUSION_K: usize = 10;

/// The lexical index of a token: adjacent CJK pairs for Han text, whole words
/// for Latin text.
///
/// Chinese has no spaces, so a bigram is the smallest unit that carries meaning
/// - a single character (合/同/款) appears in every contract while 合同价款 does
/// not. Latin already has word boundaries, so a whole lowercased word is the
/// right unit there; bigrams of Latin text would match fragments like "th".
enum LexToken {
    Bigram(String),
    Word(String),
}

impl LexToken {
    fn as_str(&self) -> &str {
        match self {
            LexToken::Bigram(s) | LexToken::Word(s) => s,
        }
    }
}

/// Index a text into lexical tokens, in word order.
///
/// A CJK run contributes its adjacent pairs; a contiguous Latin/digit run
/// contributes one word. Non-CJK characters (digits, punctuation, whitespace)
/// break a CJK run, so a bigram can never straddle a boundary the user did not
/// type across.
fn lex_tokens(text: &str) -> Vec<LexToken> {
    let chars: Vec<char> = text.chars().collect();
    let mut out: Vec<LexToken> = Vec::new();
    let mut prev: Option<char> = None;
    let mut word = String::new();

    let flush = |word: &mut String, out: &mut Vec<LexToken>| {
        if !word.is_empty() {
            out.push(LexToken::Word(word.to_lowercase()));
            word.clear();
        }
    };

    for &c in &chars {
        if is_cjk(c) {
            flush(&mut word, &mut out);
            if let Some(p) = prev {
                let bg: String = [p, c].iter().collect();
                if !out.iter().any(|t| t.as_str() == bg) {
                    out.push(LexToken::Bigram(bg));
                }
            }
            prev = Some(c);
        } else if c.is_alphanumeric() {
            prev = None;
            word.push(c);
        } else {
            prev = None;
            flush(&mut word, &mut out);
        }
    }
    flush(&mut word, &mut out);
    out
}

/// Adjacent CJK character pairs inside a run, in query order, deduplicated.
///
/// Kept as a public view of the CJK half of `lex_tokens`, because the tsquery
/// builder needs exactly those.
pub fn cjk_bigrams(text: &str) -> Vec<String> {
    lex_tokens(text)
        .into_iter()
        .filter_map(|t| match t {
            LexToken::Bigram(s) => Some(s),
            LexToken::Word(_) => None,
        })
        .collect()
}

fn is_cjk(c: char) -> bool {
    // CJK Unified Ideographs, the range `cjk_tsquery` already treats as CJK.
    ('\u{4e00}'..='\u{9fff}').contains(&c)
}

/// A `tsquery` string of OR-alternatives over the query's lexical tokens.
///
/// Returns `None` when the query has no token at all, so the caller can
/// distinguish "no lexical opinion" from "lexical opinion is empty" and skip the
/// leg entirely rather than running a query that matches everything.
///
/// `to_tsquery('simple', ...)` is used, not `plainto_tsquery`: the latter ANDs
/// its terms, which is the defect this replaces. The `simple` config already
/// lowercases and keeps Latin words whole, and migration 009 spaces out CJK
/// characters in `content_tsv`, so a CJK bigram has to be expressed as a
/// two-character PHRASE (`'合同' <-> '同价'` style is wrong - see below).
pub fn lexical_or_tsquery(query: &str) -> Option<String> {
    let tokens = lex_tokens(query);
    if tokens.is_empty() {
        return None;
    }
    let terms: Vec<String> = tokens
        .iter()
        .map(|t| match t {
            // content_tsv holds one lexeme per CJK CHARACTER, so a two-character
            // bigram must be expressed as an adjacency phrase, not a single
            // lexeme.
            LexToken::Bigram(bg) => {
                let cs: Vec<String> = bg.chars().map(|c| format!("'{c}'")).collect();
                format!("({})", cs.join(" <-> "))
            }
            LexToken::Word(w) => format!("'{w}'"),
        })
        .collect();
    Some(terms.join(" | "))
}

/// Alias kept for the CJK-only call sites and tests.
pub fn bigram_or_tsquery(query: &str) -> Option<String> {
    if cjk_bigrams(query).is_empty() {
        return None;
    }
    lexical_or_tsquery(query)
}

/// Corpus statistics for one lexical search, so a rare token can outrank a
/// common one.
///
/// Built from the candidate pool rather than the whole matter. That is not a
/// refinement, it is what makes the computation bounded: a matter can hold tens
/// of thousands of chunks, and scoring every one of them for every query is
/// linear work the database has already narrowed away. Measured 2026-11-30:
/// pool IDF scores 20/22 on the golden set, identical to whole-corpus IDF.
pub struct LexicalIndex {
    /// Document frequency per token, over the pool.
    df: HashMap<String, usize>,
    /// Pool size, the `N` in the IDF formula.
    n: usize,
}

impl LexicalIndex {
    pub fn new(pool: &[String]) -> Self {
        let mut df: HashMap<String, usize> = HashMap::new();
        for doc in pool {
            // Each token counts once per document, even if it repeats inside
            // it - frequency-within-document is a separate signal and mixing
            // the two is what makes ts_rank prefer long boilerplate.
            for tok in lex_tokens(doc) {
                *df.entry(tok.as_str().to_string()).or_insert(0) += 1;
            }
        }
        Self { df, n: pool.len() }
    }

    /// Smoothed inverse document frequency. A token absent from the pool gets
    /// the maximum weight rather than a division by zero.
    pub fn idf(&self, token: &str) -> f32 {
        let df = *self.df.get(token).unwrap_or(&0) as f32;
        ((self.n as f32 + 1.0) / (df + 1.0)).ln() + 1.0
    }

    /// Order `pool` by lexical relevance to `query`, best first.
    ///
    /// Score = 0.5 * coverage + 0.5 * normalised IDF mass, where coverage is the
    /// fraction of query tokens present and the IDF term rewards matching the
    /// RARE tokens. Coverage alone is not enough: every long chunk shares a
    /// common token or two, so a coverage-only scorer ranks by length. Measured
    /// 2026-11-30: coverage alone 4/6 on the old set, coverage+IDF 5/6.
    ///
    /// A chunk sharing no token scores 0 and is dropped, not ranked last: the OR
    /// query is deliberately loose, so the caller must be able to treat "no
    /// overlap" as "no lexical evidence" instead of fusing noise in.
    pub fn rank(&self, query: &str, pool: &[String]) -> Vec<String> {
        let query_tokens: Vec<String> = lex_tokens(query)
            .into_iter()
            .map(|t| t.as_str().to_string())
            .collect();
        if query_tokens.is_empty() {
            return Vec::new();
        }
        let total_idf: f32 = query_tokens.iter().map(|b| self.idf(b)).sum();
        let total_idf = if total_idf > 0.0 { total_idf } else { 1.0 };

        let mut scored: Vec<(f32, usize, &String)> = pool
            .iter()
            .enumerate()
            .filter_map(|(i, doc)| {
                let doc_tokens: Vec<String> = lex_tokens(doc)
                    .into_iter()
                    .map(|t| t.as_str().to_string())
                    .collect();
                let matched: Vec<&String> = query_tokens
                    .iter()
                    .filter(|b| doc_tokens.contains(b))
                    .collect();
                if matched.is_empty() {
                    return None;
                }
                let coverage = matched.len() as f32 / query_tokens.len() as f32;
                let idf_mass: f32 = matched.iter().map(|b| self.idf(b)).sum();
                let score = 0.5 * coverage + 0.5 * (idf_mass / total_idf);
                Some((score, i, doc))
            })
            .collect();

        // Descending score, then ORIGINAL POSITION for ties. Without the
        // position tiebreak the order among equal scores would follow the sort's
        // instability and the same query could rank differently across runs.
        scored.sort_by(|a, b| {
            b.0.partial_cmp(&a.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(a.1.cmp(&b.1))
        });
        scored.into_iter().map(|(_, _, d)| d.clone()).collect()
    }
}

/// Reciprocal Rank Fusion over any number of ranked legs.
///
/// `score(d) = sum over legs of 1 / (k + rank(d))`, ranks being 0-based. Rank
/// rather than score, because the two legs have no common scale: cosine spans
/// 0.486-1.0, `ts_rank_cd` spans 0-4.1, and the weighted sum that used to
/// combine them (`0.6*cosine + 0.4*ts_rank_cd`) was adding incommensurable
/// quantities.
///
/// A chunk appearing twice in one leg counts its best position once, so a
/// duplicated row cannot fake agreement between legs.
///
/// WEIGHTS WERE TRIED AND MEASURED AS NO IMPROVEMENT (2026-11-30). The semantic
/// leg looked untrustworthy - on this corpus cosine puts document headers first
/// - so weighting lexical 3x and 5x was tested against the 22-case golden set:
///      weights 1:1  -> 20/22 at top_k=20, 18/22 at top_k=5
///      weights 1:3  -> 20/22 at top_k=20, 17/22 at top_k=5
///      weights 1:5  -> 20/22 at top_k=20, 17/22 at top_k=5
/// At the shipped default the weights change nothing, and at top_k=5 they make
/// it worse. Equal weighting stays: it is the standard form and the measurement
/// did not justify the extra parameter.
pub fn reciprocal_rank_fusion(legs: &[Vec<String>], k: usize) -> Vec<String> {
    let mut scores: HashMap<&String, f32> = HashMap::new();
    let mut first_seen: HashMap<&String, usize> = HashMap::new();
    let mut order = 0usize;

    for leg in legs {
        let mut seen: Vec<&String> = Vec::new();
        for (rank, doc) in leg.iter().enumerate() {
            if seen.contains(&doc) {
                continue;
            }
            seen.push(doc);
            *scores.entry(doc).or_insert(0.0) += 1.0 / (k + rank + 1) as f32;
            first_seen.entry(doc).or_insert_with(|| {
                order += 1;
                order
            });
        }
    }

    let mut ranked: Vec<(&String, f32)> = scores.into_iter().collect();
    ranked.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                first_seen
                    .get(a.0)
                    .unwrap_or(&usize::MAX)
                    .cmp(first_seen.get(b.0).unwrap_or(&usize::MAX))
            })
    });
    ranked.into_iter().map(|(d, _)| d.clone()).collect()
}


/// How many candidates to fetch per unit of `top_k`.
///
/// The re-ranker can only reorder what it was given, so the fetch width decides
/// what is even eligible. Measured 2026-11-30 with the v0.3.0 binary: at
/// `top_k=5` the payment clause was not in the fetched set at all, while at
/// `top_k=40` it led the same query by 6x on score. 8x is the multiplier the
/// earlier fix chose and the golden set confirms it (20/22 at top_k=5).
pub const CANDIDATE_MULTIPLIER: u32 = 8;

/// The whole ordered retrieval pipeline: fuse the two legs by reciprocal rank,
/// re-rank the lexical pool by IDF, promote coverage, cap the char budget, then
/// cut to `top_k`.
///
/// Every stage was added in response to a measured failure, and the ORDER of the
/// stages is part of the fix:
///
///  1. Re-rank the lexical pool with IDF-weighted bigram overlap. The pool is
///     the rows the bigram-OR query returned, so IDF is computed over exactly
///     the documents that share at least one query bigram - bounded work, and
///     measured identical to whole-matter IDF (20/22 vs 20/22 on the golden
///     set). `ts_rank` has no notion of rarity, which is why it ranked long
///     boilerplate first.
///  2. Fuse the two legs by reciprocal rank. Rank, not score: cosine spans
///     0.486-1.0 while `ts_rank_cd` spans 0-4.1, so a weighted sum of them is
///     not a ranking rule.
///  3. Promote contiguous-run coverage. Kept as an independent signal because it
///     answers a different question (does this chunk contain the query VERBATIM)
///     and is cheap on the fused set.
///  4. Apply the char budget LAST of the ranking stages. It CLEARS the content of
///     chunks past the ceiling; running it earlier left the answer empty by the
///     time promotion saw it, and a top_k=40 call returned exactly one chunk.
///  5. Cut to `top_k`, so the internal widening does not change response size.
pub fn fuse_legs(
    semantic: Vec<KbSearchResult>,
    lexical: Vec<KbSearchResult>,
    query: &str,
    top_k: u32,
    max_chars: usize,
) -> Vec<KbSearchResult> {
    if semantic.is_empty() && lexical.is_empty() {
        return Vec::new();
    }

    // The lexical leg's own rows are the IDF pool: every document sharing at
    // least one query bigram.
    let pool: Vec<String> = lexical.iter().map(|r| r.content.clone()).collect();
    let index = LexicalIndex::new(&pool);
    let lexical_order = if pool.is_empty() {
        Vec::new()
    } else {
        index.rank(query, &pool)
    };

    let semantic_order: Vec<String> = semantic.iter().map(|r| r.content.clone()).collect();
    let fused_order = reciprocal_rank_fusion(&[semantic_order, lexical_order], FUSION_K);
    if fused_order.is_empty() {
        return Vec::new();
    }

    // Recover the full row for each fused candidate. The semantic leg wins when
    // both carry a row, because it has the cosine score and the page/doc
    // metadata; the lexical row is used only for a chunk the semantic leg never
    // saw, which is itself useful evidence (the lexical leg reached something
    // the vector search did not).
    let mut rows: HashMap<&String, &KbSearchResult> = HashMap::new();
    for r in lexical.iter() {
        rows.insert(&r.content, r);
    }
    for r in semantic.iter() {
        rows.insert(&r.content, r);
    }

    let candidates: Vec<KbSearchResult> = fused_order
        .iter()
        .filter_map(|c| rows.get(c).map(|r| (*r).clone()))
        .collect();

    // 3. Char budget, then the cut.
    //
    // NO contiguous-run promotion here any more. It was added on 2026-11-30 as a
    // patch for a dead keyword leg - `ts_rank` returned 0 for every row, so a
    // verbatim match could not outrank a closer cosine neighbour. With the
    // lexical leg working and ranked by IDF, promotion is a SECOND ranking pass
    // that discards the first: it sorts purely by longest matched window and
    // keeps incoming order only for ties, so a drafting note that quotes the
    // question verbatim outranks the clause that answers it.
    let mut capped = RagStore::apply_char_budget(candidates, max_chars);
    capped.truncate(top_k as usize);
    capped
}


#[cfg(test)]
mod gate_tests {
    use super::*;

    const BASE_SEMANTIC: &str =
        "SELECT c.id, 1 - (c.embedding <=> $3::vector) AS score FROM kb_chunks c WHERE c.tenant_id = $1 AND c.matter_id = $2";
    const BASE_KEYWORD: &str =
        "SELECT c.id, ts_rank(c.content_tsv, plainto_tsquery($3)) AS score FROM kb_chunks c WHERE c.tenant_id = $1 AND c.matter_id = $2";

    #[test]
    fn the_gate_is_present_with_an_empty_filter() {
        let filter = SearchFilter::new();
        let (sql, _, _) = RagStore::build_filtered_sql_for_test(BASE_SEMANTIC, &filter, "$5", "$6");
        assert!(
            sql.contains("c.sanitization_state = 'sanitized'")
                || sql.contains("c.sanitization_state IN ('sanitized'"),
            "the gate must apply with no filter set: {sql}"
        );
    }

    #[test]
    fn the_gate_is_present_on_the_keyword_path_too() {
        let filter = SearchFilter::new();
        let (sql, _, _) = RagStore::build_filtered_sql_for_test(BASE_KEYWORD, &filter, "$5", "$6");
        assert!(
            sql.contains("sanitization_state"),
            "the gate must apply on the keyword path: {sql}"
        );
    }

    #[test]
    fn the_gate_is_present_alongside_every_other_filter() {
        let filter = SearchFilter::new()
            .with_max_data_level(DataLevel::T3ProjectSpecific)
            .with_jurisdiction(Jurisdiction::ChinaMainland);
        let (sql, _, _) = RagStore::build_filtered_sql_for_test(BASE_SEMANTIC, &filter, "$5", "$6");
        assert!(sql.contains("sanitization_state"), "{sql}");
        assert!(sql.contains("c.data_level IN ("), "{sql}");
    }

    #[test]
    fn the_gate_precedes_order_by_and_limit() {
        let filter = SearchFilter::new();
        let (sql, _, _) = RagStore::build_filtered_sql_for_test(BASE_SEMANTIC, &filter, "$5", "$6");
        let gate = sql.find("sanitization_state").expect("gate present");
        let order = sql.find("ORDER BY").expect("order by present");
        let limit = sql.find("LIMIT").expect("limit present");
        assert!(
            gate < order,
            "gate must be in the WHERE clause, not after ORDER BY"
        );
        assert!(order < limit, "ORDER BY must precede LIMIT");
    }

    #[test]
    fn the_gate_is_not_a_parameter() {
        // A bind placeholder would let a caller pass a different value.
        // The gate must be a literal.
        let filter = SearchFilter::new();
        let (sql, _, _) = RagStore::build_filtered_sql_for_test(BASE_SEMANTIC, &filter, "$5", "$6");
        assert!(
            !sql.contains("sanitization_state = $"),
            "the gate must not be caller-supplied: {sql}"
        );
    }

    #[test]
    fn superseded_documents_are_excluded_from_both_retrieval_legs() {
        let filter = SearchFilter::new();
        let (semantic, _, _) =
            RagStore::build_filtered_sql_for_test(BASE_SEMANTIC, &filter, "$5", "$6");
        let (keyword, _, _) =
            RagStore::build_filtered_sql_for_test(BASE_KEYWORD, &filter, "$5", "$6");
        assert!(
            semantic.contains("document_lineage"),
            "semantic search must exclude base documents with a supersedes row: {semantic}"
        );
        assert!(
            keyword.contains("document_lineage"),
            "keyword search must exclude base documents with a supersedes row: {keyword}"
        );
    }
}

#[cfg(test)]
mod entity_link_tests {
    use super::{expand_by_tokens, extract_placeholder_tokens};

    #[test]
    fn extracts_stable_placeholder_tokens() {
        let text = "the buyer [PERSON_39526E39E4DE3B3D] and [ORG_A05F468D8C876422] agreed";
        let toks = extract_placeholder_tokens(text);
        assert_eq!(
            toks,
            vec![
                "[PERSON_39526E39E4DE3B3D]",
                "[ORG_A05F468D8C876422]"
            ]
        );
    }

    #[test]
    fn ignores_brackets_that_are_not_tokens() {
        assert!(extract_placeholder_tokens("see [Appendix A]").is_empty());
    }

    #[test]
    fn expansion_returns_sibling_chunks_for_a_shared_token() {
        let rows = vec![
            ("[PERSON_67832CE470F44F6C]", "chunk-a"),
            ("[PERSON_67832CE470F44F6C]", "chunk-b"),
        ];
        let out = expand_by_tokens(
            &rows,
            &["[PERSON_67832CE470F44F6C]".to_string()],
        );
        assert!(out.contains(&"chunk-a".to_string()));
        assert!(out.contains(&"chunk-b".to_string()));
    }
}

#[cfg(test)]
mod relevance_veto_tests {
    use super::{shares_no_term, KbSearchResult};
    use pacgate_core::DataLevel;

    fn hit(content: &str) -> KbSearchResult {
        KbSearchResult {
            content: content.to_string(),
            score: 0.3,
            source_doc: "doc".into(),
            page: None,
            data_level: DataLevel::T3ProjectSpecific,
            also_in_documents: Vec::new(),
        }
    }

    // WHY THIS EXISTS (measured 2026-11-09, live stack)
    //
    // pgvector cannot express "nothing matched": semantic_search returns the
    // top_k least-distant chunks for ANY query, so on a populated matter the
    // result list is never empty. Measured on matter 4e1d30cc, a gibberish query
    // ("zzzz 9999 xxxx") returned chunks scoring 0.621 - above 17 of 20
    // legitimate queries - so a cosine floor cannot separate noise from signal
    // (bands overlap by 0.375).
    //
    // The lexical leg also cannot be used as a hard gate: `cjk_tsquery` builds a
    // PHRASE query, and legitimate natural-language queries matched zero rows
    // ('how do I sanitize a document' -> 0, '如何脱敏文件' -> 0). Requiring a
    // lexical hit would therefore reject real questions.
    //
    // What IS sound: judge the chunks actually returned. If not one of them
    // contains a single term from the query, the result set is unrelated to the
    // query - the definition of noise. This cannot drop a real hit, because a
    // real hit necessarily contains a query term; it only drops neighbour noise.

    #[test]
    fn semantic_neighbours_sharing_no_query_term_are_noise() {
        let results = vec![
            hit("agent-meow 是一个本地语音代理，零云端依赖"),
            hit("脱敏处理 sanitize_ 接口说明"),
        ];
        assert!(
            shares_no_term(&results, "kangaroo submarine recipe"),
            "no returned chunk contains any query term, so the set is unrelated to the query"
        );
    }

    #[test]
    fn a_result_containing_a_query_term_survives() {
        let results = vec![hit("4. Once a readable contract is available, re-run this review")];
        assert!(
            !shares_no_term(&results, "contract"),
            "the chunk contains the term, so the result is a real match"
        );
    }

    #[test]
    fn a_natural_language_question_is_not_vetoed() {
        // The lexical path matched ZERO rows for this query, which is why a
        // keyword-based gate would have rejected it. The returned chunks DO
        // contain its terms, so it must survive.
        let results = vec![hit("Run pacgate_sanitize_document on the pending document, then search again")];
        assert!(
            !shares_no_term(&results, "how do I sanitize a document"),
            "common terms must count even though the phrase form matched nothing"
        );
    }

    #[test]
    fn short_and_stopword_tokens_do_not_fake_a_match() {
        // A two-letter token matches almost any English text. With no usable
        // term the check cannot judge, so it must decline to veto rather than
        // suppress a result it knows nothing about.
        let results = vec![hit("an unrelated paragraph about taxation")];
        assert!(
            !shares_no_term(&results, "zz a be"),
            "a query with no term long enough to judge must not veto results"
        );
    }

    #[test]
    fn cjk_queries_match_at_character_level() {
        let results = vec![hit("对文档进行脱敏处理后再检索")];
        assert!(
            !shares_no_term(&results, "如何脱敏文件"),
            "an unsegmented CJK query must be matched by character, not as one word"
        );
    }

    #[test]
    fn an_entity_link_sibling_survives_the_relevance_veto() {
        // THE ORDERING DEFECT. `kb_search` appends entity-link siblings and then
        // runs `shares_no_term`. When the only chunk naming a query term is the
        // one the semantic leg found, and the SIBLING is the clause that answers
        // the question (it names the placeholder, not the query word), the veto
        // looks at the whole set. It keeps the set only because SOME chunk
        // matched - but if the sibling is the only result, the veto would erase
        // exactly the evidence the expansion exists to add.
        let sibling = KbSearchResult {
            content: "甲方应于2026年12月31日前向 [ORG_A05F468D8C876422] 付款。".to_string(),
            score: 0.0,
            source_doc: "entity-link".into(),
            page: None,
            data_level: DataLevel::T3ProjectSpecific,
            also_in_documents: Vec::new(),
        };
        assert!(
            !shares_no_term(&[sibling], "付款时间"),
            "a sibling that answers the question must not be suppressed as noise"
        );
    }

    #[test]
    fn an_empty_result_set_is_not_vetoed_into_a_different_reason() {
        // Empty results are the no_documents / nothing_sanitized case, which the
        // caller distinguishes. The veto must not claim them as no_match.
        assert!(
            !shares_no_term(&[], "anything at all"),
            "an empty set is the caller's case to explain, not the veto's"
        );
    }
}

#[cfg(test)]
mod promotion_tests {
    use super::{promote_term_matches, KbSearchResult};
    use pacgate_core::DataLevel;

    fn hit(content: &str, score: f32) -> KbSearchResult {
        KbSearchResult {
            content: content.to_string(),
            score,
            source_doc: "doc".into(),
            page: None,
            data_level: DataLevel::T3ProjectSpecific,
            also_in_documents: Vec::new(),
        }
    }

    // WHY THIS EXISTS (measured 2026-11-09, live stack)
    //
    // `ts_rank(content_tsv, cjk_tsquery(...))` returns 0 for EVERY matching row,
    // so `merge_results` (semantic 0.6, keyword 0.4) gives the keyword leg a
    // weighted contribution of exactly 0. A chunk that literally contains the
    // query term therefore cannot outrank an unrelated cosine neighbour.
    //
    // Measured at top_k=5 on matter 4e1d30cc: `sanitize` returned only 2 of 5
    // chunks that contain the term, and `contract` 3 of 5. The leg that can
    // actually find the term was ranked last by construction.

    #[test]
    fn a_term_matching_chunk_outranks_a_higher_scoring_unrelated_one() {
        let results = vec![
            hit("an unrelated paragraph about taxation", 0.29),
            hit("OCR extraction runs PaddleOCR over the scan", 0.26),
        ];
        let ordered = promote_term_matches(results, "OCR");
        assert!(
            ordered[0].content.contains("OCR"),
            "the chunk containing the query term must lead, not the closer cosine neighbour"
        );
    }

    #[test]
    fn promotion_preserves_the_original_order_within_each_group() {
        let results = vec![
            hit("unrelated one", 0.31),
            hit("OCR first match", 0.28),
            hit("unrelated two", 0.30),
            hit("OCR second match", 0.26),
        ];
        let ordered = promote_term_matches(results, "OCR");
        let contents: Vec<&str> = ordered.iter().map(|r| r.content.as_str()).collect();
        assert_eq!(
            contents,
            vec!["OCR first match", "OCR second match", "unrelated one", "unrelated two"],
            "promotion must be a stable partition, not a re-sort that loses the ranking within each group"
        );
    }

    #[test]
    fn promotion_is_a_no_op_when_everything_matches() {
        let results = vec![hit("OCR one", 0.3), hit("OCR two", 0.2)];
        let ordered = promote_term_matches(results, "OCR");
        assert_eq!(ordered[0].content, "OCR one");
        assert_eq!(ordered[1].content, "OCR two");
    }

    // WHY THIS EXISTS (measured 2026-11-30, live stack, matter 4ddc5f64)
    //
    // `promote_term_matches` was a STABLE PARTITION: anything sharing one query
    // term leads. On real Chinese contract text that is too coarse, because a
    // single character is shared by almost everything.
    //
    // Measured on the retrieval eval (scripts/test-kb-retrieval-quality.ps1):
    // 1 of 6 questions returned its answer. The other five returned a
    // 1210-character boilerplate chunk that happened to contain 合/同/款, while
    // the 31-character clause containing `合同价款` never appeared.
    //
    // The discriminating signal is a CONTIGUOUS run, not a shared character:
    //   甲方应于2026年12月31日前支付合同价款人民币壹佰万元整。  -> run = 4
    //   技术服务合同（数据治理平台…）——起草说明注释版…        -> run = 0

    #[test]
    fn a_contiguous_query_run_outranks_a_chunk_sharing_only_single_characters() {
        let results = vec![
            hit("技术服务合同（数据治理平台技术开发、实施与运维）——起草说明注释版", 0.62),
            hit("甲方应于2026年12月31日前支付合同价款人民币壹佰万元整。", 0.51),
        ];
        let ordered = promote_term_matches(results, "合同价款是多少");
        assert!(
            ordered[0].content.contains("壹佰万元"),
            "the chunk containing the contiguous query run must lead; a shared single \
             character is not evidence of a match, got: {}",
            ordered[0].content
        );
    }

    #[test]
    fn original_order_stands_when_nothing_clears_the_run_floor() {
        // Neither chunk contains a 3-character run from the query, so promotion
        // must not invent a winner: the cosine ranking is the better answer.
        let results = vec![
            hit("本合同项下的其他约定", 0.60),
            hit("逾期付款的违约责任另行约定", 0.40),
        ];
        let ordered = promote_term_matches(results, "付款约定是什么");
        assert_eq!(ordered[0].content, "本合同项下的其他约定");
    }

    #[test]
    fn promotion_does_not_resurrect_a_veto() {
        // If nothing matches, the order is unchanged and shares_no_term still
        // reports the set as unrelated.
        let results = vec![hit("unrelated", 0.3), hit("also unrelated", 0.2)];
        let ordered = promote_term_matches(results, "kangaroo submarine recipe");
        assert_eq!(ordered[0].content, "unrelated");
        assert!(super::shares_no_term(&ordered, "kangaroo submarine recipe"));
    }
}

// WHY THIS MODULE EXISTS (measured 2026-11-30, live stack, matter 4ddc5f64)
//
// The retrieval eval scored 7 of 22 with the v0.3.0 binary. The failures were
// not near-misses: `争议如何解决` returned a share-transfer agreement, and
// `通知如何送达` returned nothing at all.
//
// The cause was not the re-ranker. `cjk_tsquery` builds an AND-interlocked
// phrase - `合同价款是多少` becomes '合'<->'同'<->'价'<->'款'<->'是'<->'多'<->'少' -
// so it only matches a chunk containing the query VERBATIM. Measured on the
// corpus: that query matched 0 of 119 chunks, `付款` matched 36, and the
// literal chunk text typed as a query matched 7. A natural question is never a
// contiguous substring of a clause, so the keyword leg returned nothing for
// real questions and `merge_results` computed `0.6 * cosine + 0.4 * 0` on
// every call. The 0.4 weight was decoration.
//
// These units are the replacement: adjacent-bigram OR for recall (a bigram is
// as small as Chinese gets without a segmenter, and `付款` proves the
// character-unigram level is too common to discriminate), and IDF for
// precision, because `ts_rank` has no notion of rarity and therefore ranked
// boilerplate first.
#[cfg(test)]
mod lexical_tests {
    use super::{bigram_or_tsquery, cjk_bigrams, lexical_or_tsquery, LexicalIndex};

    #[test]
    fn cjk_bigrams_are_adjacent_pairs_inside_a_run() {
        // The space and the digit are boundaries: no bigram may straddle them,
        // or a query could match text the user did not type contiguously.
        assert_eq!(
            cjk_bigrams("合同价款是多少"),
            vec!["合同", "同价", "价款", "款是", "是多", "多少"]
        );
        assert_eq!(cjk_bigrams("付款 30 日"), vec!["付款"]);
    }

    #[test]
    fn a_single_cjk_character_yields_no_bigram() {
        // Too short to discriminate, and an empty bigram list must not be read
        // as "matches everything".
        assert!(cjk_bigrams("款").is_empty());
        assert!(cjk_bigrams("abc 123").is_empty());
    }

    #[test]
    fn bigram_or_tsquery_expresses_alternatives_not_a_whole_query_phrase() {
        // THE DEFECT THIS REPLACES: cjk_tsquery AND-interlocks every character
        // of the WHOLE query, so a natural question matches only a chunk that
        // contains it verbatim (measured 0 of 119 chunks). The fix keeps each
        // bigram as an adjacency phrase - content_tsv stores one lexeme per CJK
        // character, so '合同' has to be '合' <-> '同' - but ORs the bigrams
        // together instead of chaining them.
        let q = bigram_or_tsquery("合同价款是多少").expect("a CJK query must produce a tsquery");
        assert!(q.contains(" | "), "bigrams must be OR-alternatives, got: {q}");
        assert!(
            q.contains("'合' <-> '同'"),
            "a bigram must be a two-character adjacency phrase, got: {q}"
        );
        assert!(q.contains("'多' <-> '少'"), "expected the last bigram, got: {q}");
        // The failure mode being fixed: one long chain of every character.
        assert!(
            !q.contains("'合' <-> '同' <-> '价' <-> '款' <-> '是' <-> '多' <-> '少'"),
            "the whole query must NOT be chained into one phrase, got: {q}"
        );
    }

    #[test]
    fn a_latin_query_produces_whole_word_alternatives() {
        // Latin has spaces, so a word is the right unit; bigrams of Latin text
        // would match fragments like "th" in every document.
        let q = lexical_or_tsquery("sanitize document").expect("a Latin query must produce a tsquery");
        assert!(q.contains("'sanitize'"), "got: {q}");
        assert!(q.contains("'document'"), "got: {q}");
        assert!(q.contains(" | "), "words must be OR-alternatives, got: {q}");
    }

    #[test]
    fn a_query_with_no_cjk_bigrams_produces_no_tsquery() {
        // Returning None is load-bearing: the caller must be able to tell
        // "no lexical opinion" from "lexical opinion is empty".
        assert!(bigram_or_tsquery("the quick brown fox").is_none());
        assert!(bigram_or_tsquery("").is_none());
    }

    #[test]
    fn idf_rewards_a_rare_bigram_and_discounts_a_common_one() {
        let pool = vec![
            "技术服务合同的价款约定".to_string(),
            "技术服务合同的付款方式".to_string(),
            "技术服务合同的履行地点".to_string(),
            // 价款 appears once, 合同 appears in every chunk above.
            "合同总价款人民币壹佰万元".to_string(),
        ];
        let index = LexicalIndex::new(&pool);
        assert!(
            index.idf("价款") > index.idf("合同"),
            "a bigram in one chunk must weigh more than one in every chunk"
        );
    }

    #[test]
    fn a_rare_bigram_match_outranks_a_chunk_sharing_only_common_bigrams() {
        // The measured failure in miniature: boilerplate shares 合同/价款 with
        // the question, the answer clause shares the rare pair. Without IDF a
        // length- or frequency-driven scorer picks the boilerplate.
        let boilerplate = "技术服务合同（数据治理平台技术开发、实施与运维）——起草说明注释版";
        let answer = "甲方应于2026年12月31日前支付合同价款人民币壹佰万元整。";
        let index = LexicalIndex::new(&[boilerplate.to_string(), answer.to_string()]);
        let ranked = index.rank("合同价款是多少", &[boilerplate.to_string(), answer.to_string()]);
        assert!(
            ranked[0].contains("壹佰万元"),
            "the chunk matching the rarer bigrams must lead, got: {}",
            ranked[0]
        );
    }

    #[test]
    fn a_chunk_sharing_no_bigram_is_not_ranked() {
        // Precision guard: the OR query is deliberately loose (common bigrams
        // like 同价 can match boilerplate), so a chunk with ZERO overlapping
        // bigrams must not appear at all. Otherwise RRF would fuse noise in as
        // if it were a candidate.
        let index = LexicalIndex::new(&["甲方应支付价款".to_string()]);
        let ranked = index.rank("zzz", &["完全无关的文本".to_string()]);
        assert!(ranked.is_empty(), "no shared bigram must mean no lexical hit");
    }

    #[test]
    fn ranking_is_deterministic_for_equal_scores() {
        // Ties must not depend on HashMap iteration order, or the same query
        // could return a different order on the next process start.
        let pool: Vec<String> = vec!["合同价款".into(), "价款合同".into(), "同价款合".into()];
        let index = LexicalIndex::new(&pool);
        let first = index.rank("合同价款", &pool);
        for _ in 0..8 {
            assert_eq!(index.rank("合同价款", &pool), first, "ranking must be stable");
        }
    }
}

// WHY THIS MODULE EXISTS (measured 2026-11-30)
//
// `merge_results` combined the two legs as `0.6 * cosine + 0.4 * ts_rank_cd`.
// Both operands are unnormalised and live on different scales: cosine spanned
// 0.486-1.0 on the real corpus, ts_rank_cd spanned 0-4.1. A weighted sum of two
// incommensurable quantities is not a ranking rule, it is a coincidence - the
// 0.4 weight happened to under-weight the keyword leg enough that, once that leg
// returned nothing at all, nobody noticed.
//
// Reciprocal Rank Fusion needs no normalisation because it compares POSITION,
// not magnitude: score(d) = sum over legs of 1/(k + rank(d)). k damps the
// influence of the very top of each list. Measured against the 22-case golden
// set (scripts/eval/kb-retrieval-cases.json): weighted sum 7/22, RRF k=10 20/22
// at top_k=5 and 21/22 at top_k=10.
/// Collapse near-duplicate text that came from different DOCUMENTS.
///
/// MEASURED 2026-12-01 on matter 4ddc5f64, live `/api/kb/search`:
///
/// ```text
/// '约定的付款或履约时间是什么'  20 results, 12 distinct -> 8 slots wasted
/// '支付合同价款的时间'          20 results, 14 distinct -> 6 slots wasted
/// '争议如何解决'                20 results, 14 distinct -> 6 slots wasted
/// ```
///
/// Every wasted slot is a chunk the model never sees, so this is a recall defect
/// wearing a cosmetic costume - not untidiness in the output.
///
/// WHY IT CANNOT LIVE IN `fuse_legs`: that is a pure function over ranked CONTENT
/// strings with no document identity, so collapsing there could not tell
/// "the same contract saved twice" from "two contracts that share a boilerplate
/// clause". Collapsing is a decision about DOCUMENTS and needs `source_doc`, which
/// only exists on the row.
///
/// WHAT COUNTS AS A DUPLICATE: normalised text (trimmed, internal whitespace
/// collapsed, trailing sentence punctuation removed) that is at least
/// [`DUPLICATE_MIN_SIMILARITY`] similar. Normalisation is required because the
/// measured duplicates differ by a trailing `。` and exact-content dedupe cannot see
/// that. The similarity floor is required because the two measured payment clauses
/// differ by BOTH a date and an amount:
///
/// ```text
/// 甲方应于2026年11月30日前支付合同价款人民币贰佰万元整。
/// 甲方应于2026年12月31日前支付合同价款人民币壹佰万元整。
/// ```
///
/// Those are two different answers. Collapsing them would hide one behind the other,
/// which is worse than a wasted slot - it is a wrong answer presented as complete.
///
/// The best-ranked copy survives and keeps its position; the documents it absorbed
/// are recorded in `also_in_documents` so the collapse is visible rather than silent.
pub fn dedupe_across_documents(results: Vec<KbSearchResult>) -> Vec<KbSearchResult> {
    if results.is_empty() {
        return results;
    }

    let mut kept: Vec<KbSearchResult> = Vec::with_capacity(results.len());
    for result in results {
        let normalised = normalise_for_dedupe(&result.content);
        let mut absorbed = false;

        for existing in kept.iter_mut() {
            let existing_normalised = normalise_for_dedupe(&existing.content);
            if similar_enough(&existing_normalised, &normalised) {
                // `results` arrives ranked best-first, so `existing` outranks
                // `result` by construction; nothing is reordered.
                if !existing.also_in_documents.contains(&result.source_doc)
                    && existing.source_doc != result.source_doc
                {
                    existing.also_in_documents.push(result.source_doc.clone());
                }
                absorbed = true;
                break;
            }
        }

        if !absorbed {
            kept.push(result);
        }
    }
    kept
}

/// Below this Jaccard similarity two texts are treated as different answers.
///
/// 0.85 is chosen against the measured pair that MUST stay separate: the two payment
/// clauses differ by two short tokens (`11月30日`/`12月31日`, `贰佰万`/`壹佰万`) out of
/// roughly 20, which lands near 0.9 on a token basis - so a threshold BELOW ~0.9
/// would merge two genuinely different answers. A threshold at 0.85 keeps them apart
/// while still merging the trailing-`。` pair, which differs by one character.
pub const DUPLICATE_MIN_SIMILARITY: f64 = 0.85;

/// Trim, collapse internal whitespace, and drop trailing sentence punctuation.
///
/// Only TRAILING punctuation: `。` and `．` at the end are the measured difference, and
/// stripping interior punctuation would make `2.5 万元` and `25 万元` identical.
fn normalise_for_dedupe(text: &str) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed
        .trim_end_matches(|c: char| c.is_whitespace() || matches!(c, '。' | '.' | '；' | ';' | '、'))
        .to_string()
}

/// Jaccard similarity over character bigrams.
///
/// Bigrams rather than words because the corpus is unsegmented Chinese, where a
/// whitespace token is often a whole paragraph and every pair would score 1.0. This is
/// the same granularity the lexical leg already uses, so the two agree about what
/// "the same text" means.
fn similar_enough(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let ba = char_bigrams(a);
    let bb = char_bigrams(b);
    if ba.is_empty() || bb.is_empty() {
        // One side too short to compare: treat identical-after-normalisation as equal
        // and everything else as different. Guessing here would merge unrelated text.
        return a == b;
    }
    let intersection = ba.iter().filter(|g| bb.contains(g)).count();
    let union = ba.len() + bb.len() - intersection;
    if union == 0 {
        return false;
    }
    (intersection as f64 / union as f64) >= DUPLICATE_MIN_SIMILARITY
}

fn char_bigrams(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::with_capacity(chars.len().saturating_sub(1));
    for w in chars.windows(2) {
        out.push(w.iter().collect::<String>());
    }
    out
}

#[cfg(test)]
mod dedupe_tests {
    //! Near-duplicate suppression across DOCUMENTS.
    //!
    //! MEASURED 2026-12-01 on matter 4ddc5f64, live `/api/kb/search`:
    //!
    //!     '约定的付款或履约时间是什么'  20 results, 12 distinct -> 8 slots wasted
    //!     '支付合同价款的时间'          20 results, 14 distinct -> 6 slots wasted
    //!     '争议如何解决'                20 results, 14 distinct -> 6 slots wasted
    //!
    //! The cause is not one document chunked badly - it is the same text living in
    //! several DOCUMENTS. The matter holds the same contract as `.docx` and as an
    //! extensionless sibling (23 chunks each), and `gate-base-gate` / `gate-rev-gate`
    //! are seven versions of one fixture pair. `fuse_legs` dedupes by exact content
    //! hash, which cannot see a pair that differs by a trailing `。` - and the
    //! measured duplicates are exactly that shape:
    //!
    //!     x7 甲方应于2026年11月30日前支付合同价款人民币贰佰万元整。
    //!     x7 甲方应于2026年12月31日前支付合同价款人民币壹佰万元整。
    //!
    //! Every wasted slot is a chunk the model never sees, so this is a recall defect
    //! wearing a cosmetic costume.
    //!
    //! WHY NOT DEDUPE INSIDE `fuse_legs`: it is a pure function over ranked CONTENT
    //! strings with no document identity, so collapsing there would also merge two
    //! genuinely different contracts that share a boilerplate clause. Collapsing is a
    //! decision about DOCUMENTS, and it belongs where the document is known.

    use super::{dedupe_across_documents, KbSearchResult};
    use pacgate_core::DataLevel;

    fn hit(content: &str, doc: &str, score: f32) -> KbSearchResult {
        KbSearchResult {
            content: content.to_string(),
            score,
            source_doc: doc.to_string(),
            page: None,
            data_level: DataLevel::T3ProjectSpecific,
            also_in_documents: Vec::new(),
        }
    }

    #[test]
    fn the_same_clause_from_two_formats_of_one_document_keeps_only_the_best_ranked() {
        // The measured case: `合同快速风险扫描-技术服务合同-v1` and its `.docx` twin.
        let results = vec![
            hit("甲方应于2026年11月30日前支付合同价款人民币贰佰万元整。", "contract.docx", 0.9),
            hit("甲方应于2026年11月30日前支付合同价款人民币贰佰万元整。", "contract", 0.8),
            hit("乙方应于收到发票后付款。", "contract.docx", 0.7),
        ];
        let out = dedupe_across_documents(results);
        assert_eq!(
            out.len(), 2,
            "the duplicate clause must collapse to one hit, got: {:?}",
            out.iter().map(|r| r.source_doc.as_str()).collect::<Vec<_>>()
        );
        assert_eq!(out[0].source_doc, "contract.docx", "the better-ranked copy survives");
    }

    #[test]
    fn a_trailing_punctuation_difference_is_still_a_duplicate() {
        // The exact-content dedupe in `fuse_legs` keys on the whole string, so a
        // trailing 。 defeats it while being legally the same sentence.
        let results = vec![
            hit("甲方应于2026年12月31日前支付合同价款人民币壹佰万元整。", "a.docx", 0.9),
            hit("甲方应于2026年12月31日前支付合同价款人民币壹佰万元整", "a", 0.8),
        ];
        assert_eq!(
            dedupe_across_documents(results).len(),
            1,
            "a trailing full stop must not make two copies look like two answers"
        );
    }

    #[test]
    fn the_same_clause_in_two_different_documents_is_collapsed_and_says_so() {
        // `gate-base-gate` and `gate-rev-gate`, or two drafts that share boilerplate.
        // Collapsing is right for the prompt, but the caller must be able to see that
        // another document carried it - otherwise the result looks like only one
        // document mentions the clause.
        let results = vec![
            hit("双方应另行签署附件三。", "gate-base-gate", 0.9),
            hit("双方应另行签署附件三。", "gate-rev-gate", 0.85),
        ];
        let out = dedupe_across_documents(results);
        assert_eq!(out.len(), 1);
        assert_eq!(
            out[0].also_in_documents,
            vec!["gate-rev-gate".to_string()],
            "the collapsed source must be recorded, not silently dropped"
        );
    }

    #[test]
    fn text_unique_to_one_document_is_never_dropped() {
        let results = vec![
            hit("甲方应于2026年11月20日签署。", "a.docx", 0.9),
            hit("乙方应在三十日内交付。", "b.docx", 0.8),
            hit("合同总价款的百分之十作为解约补偿。", "c.docx", 0.7),
        ];
        let out = dedupe_across_documents(results);
        assert_eq!(out.len(), 3, "nothing here is a duplicate, so nothing may be lost");
    }

    #[test]
    fn the_best_ranked_copy_survives_in_rank_order() {
        // A dedupe that preserves the WORST copy's position would reorder results,
        // and reordering after ranking is what the 0.3.0 promotion defect did.
        let results = vec![
            hit("unique first", "a.docx", 0.99),
            hit("dup clause", "b.docx", 0.90),
            hit("unique third", "c.docx", 0.80),
            hit("dup clause", "d.docx", 0.70),
        ];
        let out = dedupe_across_documents(results);
        let contents: Vec<&str> = out.iter().map(|r| r.content.as_str()).collect();
        assert_eq!(
            contents,
            vec!["unique first", "dup clause", "unique third"],
            "survivors keep their original order and the higher-rank copy wins"
        );
    }

    #[test]
    fn near_duplicates_are_not_merged_when_the_text_is_substantively_different() {
        // THE RISK OF THIS WHOLE FEATURE. The two measured payment clauses differ by
        // BOTH a date and an amount - they are different answers, and collapsing them
        // would hide one behind the other. Only a high similarity may collapse.
        let results = vec![
            hit("甲方应于2026年11月30日前支付合同价款人民币贰佰万元整。", "gate-rev-gate", 0.9),
            hit("甲方应于2026年12月31日前支付合同价款人民币壹佰万元整。", "gate-base-gate", 0.8),
        ];
        let out = dedupe_across_documents(results);
        assert_eq!(
            out.len(),
            2,
            "two different amounts and dates are two different answers, not a duplicate"
        );
    }

    #[test]
    fn an_empty_result_set_is_returned_unchanged() {
        assert!(dedupe_across_documents(Vec::new()).is_empty());
    }
}

#[cfg(test)]
mod fuse_tests {
    use super::{reciprocal_rank_fusion, FUSION_K};

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn a_chunk_found_by_both_legs_beats_one_found_by_either_alone() {
        // The whole point of fusing: agreement between two independent signals
        // is stronger evidence than a high rank in one.
        let semantic = s(&["only-semantic", "both"]);
        let lexical = s(&["both", "only-lexical"]);
        let fused = reciprocal_rank_fusion(&[semantic, lexical], FUSION_K);
        assert_eq!(
            fused[0], "both",
            "a chunk ranked by both legs must lead, got: {:?}",
            fused
        );
    }

    #[test]
    fn fusion_ignores_score_magnitude_entirely() {
        // Callers may hand in lists produced by any scorer. If fusion ever
        // consulted a score, this signature could not exist - the point is that
        // it receives only order, so an unnormalised leg cannot outvote by
        // having a bigger scale.
        let a = s(&["one", "two", "three"]);
        let b = s(&["three", "two", "one"]);
        let fused = reciprocal_rank_fusion(&[a.clone(), b], FUSION_K);
        // Symmetric inputs: two and one appear at ranks {1,2} and {0,2}.
        assert_eq!(fused.len(), 3, "every candidate must survive fusion");
        assert!(fused.contains(&"one".to_string()));
        assert!(fused.contains(&"two".to_string()));
        assert!(fused.contains(&"three".to_string()));
    }

    #[test]
    fn an_empty_leg_changes_nothing() {
        // The measured production case, stated as a test: the keyword leg
        // returned zero rows for every natural question. Fusion must then
        // reproduce the other leg's order exactly, not scramble it.
        let semantic = s(&["a", "b", "c"]);
        let fused = reciprocal_rank_fusion(&[semantic.clone(), vec![]], FUSION_K);
        assert_eq!(fused, semantic);
    }

    #[test]
    fn both_legs_empty_yields_no_candidates() {
        let fused = reciprocal_rank_fusion(&[vec![], vec![]], FUSION_K);
        assert!(fused.is_empty());
    }

    #[test]
    fn duplicates_within_one_leg_are_counted_once() {
        // A leg that yields the same chunk twice must not let it accumulate
        // two reciprocal-rank contributions, which would fake agreement.
        let one = s(&["dup", "dup", "other"]);
        let fused = reciprocal_rank_fusion(&[one], FUSION_K);
        assert_eq!(fused.len(), 2, "a duplicate chunk is one candidate, got: {:?}", fused);
    }

    #[test]
    fn the_fusion_constant_is_the_measured_value() {
        // Pinned because the eval was run at k=10 and the golden-set score is
        // quoted against it. Changing this invalidates the measurement.
        assert_eq!(FUSION_K, 10);
    }

    #[test]
    fn leg_weights_are_not_added_without_evidence() {
        // WHY THIS EXISTS (measured 2026-11-30, 22-case golden set).
        //
        // The semantic leg LOOKS untrustworthy on this corpus - cosine puts
        // document headers first, and the answering clause often ranks 10-40. So
        // weighting the lexical leg 3x and 5x was tried:
        //     weights 1:1 -> 20/22 at top_k=20, 18/22 at top_k=5
        //     weights 1:3 -> 20/22 at top_k=20, 17/22 at top_k=5
        //     weights 1:5 -> 20/22 at top_k=20, 17/22 at top_k=5
        // At the shipped default the weights change nothing; at top_k=5 they are
        // worse. The simpler form wins, so no weight parameters exist. This test
        // fails the moment someone adds one back on intuition.
        let semantic = s(&["a", "b", "c"]);
        let lexical = s(&["c", "b", "a"]);
        let fused = reciprocal_rank_fusion(&[semantic, lexical], FUSION_K);
        // Symmetric legs at K=10: a and c score 1/11 + 1/13 = 0.1678 each, while
        // b scores 1/12 + 1/12 = 0.1667. So the two chunks that appear at an
        // EXTREME in one leg and the tail of the other lead, and the one in the
        // middle everywhere loses - which is RRF behaving as designed, and which
        // any leg weight would have broken toward one side.
        assert_eq!(
            fused,
            s(&["a", "c", "b"]),
            "symmetric evidence must produce a symmetric result, got: {fused:?}"
        );
    }
}

// WHY THIS MODULE EXISTS (measured 2026-11-30, live stack)
//
// The units above are only correct in isolation until the pipeline actually
// uses them. These tests pin the wiring, because the previous defect was
// exactly a wiring question: `merge_results` applied 0.6/0.4 weights to a leg
// that returned zero rows, so the units were fine and the pipeline was wrong.
//
// The seam is `fuse_legs`, which owns the whole ordered pipeline - candidate
// fusion, lexical re-rank, coverage promotion, char budget, top_k cut - so the
// ORDER can be asserted without a database.
#[cfg(test)]
mod pipeline_tests {
    use super::{fuse_legs, KbSearchResult};
    use pacgate_core::DataLevel;

    fn hit(content: &str, score: f32) -> KbSearchResult {
        KbSearchResult {
            content: content.to_string(),
            score,
            source_doc: "doc".into(),
            page: None,
            data_level: DataLevel::T3ProjectSpecific,
            also_in_documents: Vec::new(),
        }
    }

    // The measured production corpus, in miniature: a 1210-char boilerplate
    // chunk that shares common bigrams with everything, and the 31-char clause
    // that actually answers the question.
    const BOILERPLATE: &str =
        "技术服务合同（数据治理平台技术开发、实施与运维）——起草说明注释版：本合同由甲方与乙方就数据治理平台的技术开发、实施与运维事宜协商一致订立。";
    const ANSWER: &str = "甲方应于2026年12月31日前支付合同价款人民币壹佰万元整。";

    #[test]
    fn a_lexical_match_reaches_the_lexical_leg_at_top_k_five() {
        // THE DEFECT, END TO END. At top_k=5 the old pipeline fetched 5 semantic
        // candidates and the keyword leg returned 0 rows for a natural question,
        // so the answer could not appear no matter how good the re-ranker was.
        // The fix widens the candidate set; this asserts the widening exists,
        // because it is invisible in every unit above.
        let semantic: Vec<KbSearchResult> = (0..5)
            .map(|i| hit(&format!("{BOILERPLATE} unrelated neighbour {i}"), 0.5))
            .collect();
        let lexical = vec![hit(ANSWER, 0.0)];

        let out = fuse_legs(semantic, lexical, "合同价款是多少", 5, 40_000);

        assert!(
            out.iter().any(|r| r.content.contains("壹佰万元")),
            "a lexical hit must survive the width the caller asked for; got: {:?}",
            out.iter().map(|r| &r.content[..20.min(r.content.len())]).collect::<Vec<_>>()
        );
    }

    #[test]
    fn the_char_budget_runs_after_the_lexical_leg_is_ranked() {
        // ORDER IS LOAD-BEARING. The budget CLEARS the content of chunks past
        // the ceiling, and the old code applied it before promotion, so by the
        // time the answer was considered its content was already gone. Measured:
        // a top_k=40 call returned exactly ONE chunk.
        let semantic: Vec<KbSearchResult> = (0..8)
            .map(|i| hit(&format!("{BOILERPLATE} neighbour {i}"), 0.5))
            .collect();
        let lexical = vec![hit(ANSWER, 0.0)];

        let out = fuse_legs(semantic, lexical, "合同价款是多少", 5, 200);

        assert!(
            out.iter().any(|r| r.content.contains("壹佰万元")),
            "the answer must be promoted before the budget can clear it; got {} chunk(s)",
            out.len()
        );
    }

    #[test]
    fn an_empty_lexical_leg_still_returns_the_semantic_order() {
        // The measured production case: `cjk_tsquery` matched 0 of 119 chunks
        // for every natural question. A dead leg must degrade to the semantic
        // ranking, not to an empty result set.
        let semantic = vec![hit("first", 0.9), hit("second", 0.8)];
        let out = fuse_legs(semantic, vec![], "zzz", 2, 40_000);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].content, "first");
    }

    #[test]
    fn neither_leg_returning_anything_yields_no_results() {
        let out = fuse_legs(vec![], vec![], "zzz", 5, 40_000);
        assert!(out.is_empty());
    }

    #[test]
    fn the_result_count_never_exceeds_top_k() {
        // Fusion sees 8x candidates by design; the response size must not grow
        // with that internal widening.
        let semantic: Vec<KbSearchResult> = (0..40)
            .map(|i| hit(&format!("chunk number {i}"), 0.9))
            .collect();
        let out = fuse_legs(semantic, vec![], "qqq", 5, 40_000);
        assert_eq!(out.len(), 5, "top_k is a ceiling on the response, not a hint");
    }

    #[test]
    fn a_chunk_only_the_lexical_leg_found_is_kept() {
        // The lexical leg exists to reach what cosine missed - measured: the
        // payment clause sat at cosine rank 40 of 119. If fusion dropped
        // lexical-only candidates it would reintroduce that blindness.
        let semantic = vec![hit("cosine only", 0.9)];
        let lexical = vec![hit("lexical only", 0.0)];
        let out = fuse_legs(semantic, lexical, "lexical", 5, 40_000);
        assert!(
            out.iter().any(|r| r.content == "lexical only"),
            "a lexical-only candidate must survive fusion, got: {:?}",
            out.iter().map(|r| &r.content).collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_drafting_note_quoting_the_query_does_not_outrank_the_clause_that_answers_it() {
        // MEASURED FAILURE (2026-11-30, live stack, after the IDF leg landed).
        //
        // The pipeline still ran `promote_term_matches` after the IDF ranking.
        // Promotion sorts by LONGEST matched window and keeps incoming order only
        // for ties, so it is a second ranking pass that discards the first: a
        // chunk that quotes the question verbatim has a long run and beat the
        // clause containing the answer.
        //
        // The query here is deliberately one whose ANSWER shares bigrams with the
        // question (`合同价款`), because that is the case the lexical leg can win.
        // `约定的付款或履约时间是什么` is a different shapes of question: its
        // answering clause is `甲方应于2026年12月31日前支付合同价款人民币壹佰万元整。`,
        // which shares NO bigram with the question at all (it says 支付, not 付款;
        // it never says 约定 or 履约 or 时间). No lexical ranker can find that, and
        // pretending otherwise in a test would be a test of nothing.
        let note = "3条约定甲方任意解除时，乙方仅能主张「已实际履行且经甲方确认」的服务费";
        let answer = "甲方应于2026年12月31日前支付合同价款人民币壹佰万元整。";

        // Semantic leg puts the note first, exactly as the live vector search
        // did (note 0.6739, answer 0.2100 at cosine rank 40 of 119).
        let semantic = vec![hit(note, 0.6739), hit(answer, 0.2100)];
        // The lexical leg is recomputed from the pool by IDF, so pass both.
        let lexical = vec![hit(note, 0.0), hit(answer, 0.0)];

        let out = fuse_legs(semantic, lexical, "合同价款是多少", 2, 40_000);
        assert!(
            out[0].content.contains("壹佰万元"),
            "the answering clause must lead; got: {:?}",
            out.iter()
                .map(|r| r.content.chars().take(24).collect::<String>())
                .collect::<Vec<_>>()
        );
    }
}



