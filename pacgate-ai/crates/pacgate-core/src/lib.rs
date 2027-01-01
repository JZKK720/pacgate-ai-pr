//! pacgate-core — Shared types, traits, and error definitions for the Pacgate Legal AI platform.
//!
//! Every other crate in the workspace depends on this crate. Keep it dependency-light.

pub mod enforcement;
pub mod http;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

// ─────────────────────────────────────────────────────────────────────────────
// Identifier new-types
// ─────────────────────────────────────────────────────────────────────────────

macro_rules! typed_id {
    ($name:ident) => {
        #[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
        pub struct $name(pub Uuid);

        impl $name {
            pub fn new() -> Self {
                Self(Uuid::new_v4())
            }
            pub fn as_str(&self) -> String {
                self.0.to_string()
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "{}", self.0)
            }
        }

        impl std::str::FromStr for $name {
            type Err = uuid::Error;
            fn from_str(s: &str) -> Result<Self, Self::Err> {
                Ok(Self(s.parse()?))
            }
        }
    };
}

typed_id!(DocumentId);
typed_id!(MatterId);
typed_id!(PersonaId);
typed_id!(WorkflowId);
typed_id!(TenantId);
typed_id!(UserId);
typed_id!(TemplateId);
typed_id!(MessageId);
typed_id!(ConversationId);
typed_id!(KbItemId);

// ─────────────────────────────────────────────────────────────────────────────
// LLM types
// ─────────────────────────────────────────────────────────────────────────────

/// The three-tier model strategy (Main / Mid / Low) mapping to different
/// capability/cost trade-offs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LlmTier {
    /// High-capability model — deep analysis, contract review, complex reasoning.
    #[default]
    Main,
    /// Mid-capability model — tabular review, batch extraction, structured output.
    Mid,
    /// Low-capability model — title generation, short summaries, labelling.
    Low,
}

/// Supported LLM providers with OpenAI-compatible chat completion APIs.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LlmProvider {
    /// Local Ollama endpoint (zero token cost, AMD NPU/GPU accelerated)
    Ollama { base_url: String },
    /// Anthropic Claude Sonnet 4.6 via API
    Anthropic,
    /// OpenAI GPT-5.4 via API
    OpenAI,
    /// Alibaba Qwen3.6 via DashScope (OpenAI-compatible)
    Qwen,
    /// DeepSeek-V4 via API
    DeepSeek,
    /// MiniMax-2.7 (abab7.5s) via API — China domestic LLM
    MiniMax,
    /// Custom OpenAI-compatible endpoint
    Custom { base_url: String, name: String },
}

/// A model config entry binding a tier to a concrete model name and provider.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelConfig {
    pub tier:       LlmTier,
    pub provider:   LlmProvider,
    pub model_name: String,
    /// Maximum tokens to request in a completion
    pub max_tokens: u32,
    /// Temperature (0.0–1.0)
    pub temperature: f32,
}

impl ModelConfig {
    /// Returns the default three-tier config using local Ollama.
    ///
    /// Prefer `from_env` in any binary: this constructor ignores the per-tier
    /// environment overrides and therefore always returns the FALLBACK roster.
    ///
    /// | Tier | Fallback tag                | Use case                                       |
    /// |------|-----------------------------|------------------------------------------------|
    /// | Main | inkling-2-small:cloud        | Deep-think · contract review · generative agents |
    /// | Mid  | nemotron-3.5-bolt:e4b-q8_0  | Agent automation · tabular review · core tasks   |
    /// | Low  | nemotron-3.5-bolt:e4b-q8_0  | Fast labels · short summaries · routing          |
    ///
    /// MID and LOW currently resolve to the same tag, deliberately. One ~9.1 GB
    /// resident model serves both, so an AIPC never has to hold two and evict
    /// between turns - the same reasoning that retired gemma4:12b in favour of a
    /// single model (commit a78073a). Mid and Low remain SEPARATE fields because
    /// they are separate intents: an operator with a 24 GB card can point Mid at
    /// `ornith-1.5:9b` (ingestion 1263 tok/s vs 1080) without touching Low, and
    /// that override is read from PACGATE_MODEL_MID. What A4 in
    /// scripts/test-model-roster-consistency.ps1 actually protects is Mid != Main,
    /// and Main is a cloud tag, so that property holds.
    pub fn default_local() -> Vec<Self> {
        Self::default_local_with_base_url("http://localhost:11434")
    }

    /// Returns the default three-tier config pointing at an explicit Ollama
    /// base URL. Containerized deployments must pass the host-reachable URL
    /// (e.g. `http://host.docker.internal:11434`) — `localhost` inside a
    /// container refers to the container itself, not the host.
    pub fn default_local_with_base_url(base_url: &str) -> Vec<Self> {
        Self::default_local_with_base_url_and_tags(
            base_url,
            Self::DEFAULT_MAIN_TAG,
            Self::DEFAULT_MID_TAG,
            Self::DEFAULT_LOW_TAG,
        )
    }

    /// Fallback tier tags.
    ///
    /// These are FALLBACKS, not the source of truth. Which local model sits in
    /// each tier is a per-machine roster decision (`plans/005`), not a compile
    /// time constant, and the machine that owns that decision is the AIPC — not
    /// the crate. Overriding them via `PACGATE_MODEL_MAIN` / `_MID` / `_LOW` is
    /// the supported path; see `ModelConfig::from_env`.
    ///
    /// These three values used to be applied unconditionally, which produced a
    /// 500 on every `/api/workflows/:id/execute` whenever the box's actual roster
    /// names differed. A model tag that no local Ollama serves returns HTTP 404
    /// with no fallback, so a stale pin here takes down all workflows at once.
    ///
    /// MAIN changed 2026-10-18 from `gemma4:12b-it-qat` to the cloud flash model.
    /// Measured: the local 12B drives a document workflow for one step
    /// (`list_documents`, `kb_search`) and stops - it never reaches `generate_docx`.
    /// The route still returns 200 and reports success, so the defect surfaced as an
    /// EMPTY RESULT rather than an error, and the only symptom was "no document was
    /// produced". Same test, only this tag changed: 2 failed at 60.7s vs 19/19 at
    /// 18.2s with a valid OOXML file and intact Chinese.
    ///
    /// This follows the agreed architecture (2026-08-30): the cloud model does main
    /// prompting and end results; local models are utility-only (title, memory,
    /// summarizer, VLM). `inkling-2-small:cloud` carries no weight layers on
    /// disk - it is served through ollama.com, so it still resolves in `ollama list`
    /// and never appears in `ollama ps`. `ollama signin` is already an AIPC install
    /// precondition. A firm that requires local-only processing overrides
    /// PACGATE_MODEL_MAIN in its own .env; see client-bundle/.env.example.
    /// MID changed 2026-10-19 from `qwen3.8:27b-mtp-q4_K_M` to `ornith-1.5:9b`.
    /// Measured: the dense 27B is 17.0 GB of weights, which cannot load on the
    /// 16 GB card the AIPCs ship with. It does not fail loudly - Ollama spills to
    /// CPU and the tier presents as a stall, so the Mid workflow looked broken
    /// rather than mis-sized. The 9B is 6.6 GB and fits with headroom on a 16 GB
    /// card. `scripts/test-aipc-capacity-fit.ps1` measures both and now blocks the
    /// suite while any shipped tier or picker entry is over budget. A machine with
    /// the VRAM overrides PACGATE_MODEL_MID and gets the 27B back.
    /// MID changed AGAIN 2026-11-07 from `ornith-1.5:9b` to
    /// `nemotron-3.5-bolt:e4b-q8_0`, aligning it with LOW. Both tags fit a 16 GB
    /// card, so this is not a capacity fix - the reason is residency. Mid and Low
    /// are both used on ordinary turns, and holding two distinct local models on a
    /// 16 GB card means the runner evicts one to load the other; .env.example
    /// already records that defect ("evicted a resident ornith (5.6 GB) even with
    /// 100 GiB of GPU memory free"). One tag means one resident model and no
    /// eviction between tier call. The recorded trade-off is ingestion-heavy work:
    /// ornith measured 1263 tok/s prefill vs nemotron's 1080, while nemotron wins
    /// generation 81 vs 64 tok/s. A machine that wants ornith's ingestion profile
    /// back overrides PACGATE_MODEL_MID - that is exactly what the per-tier
    /// override exists for, and A4 in test-model-roster-consistency.ps1 only
    /// requires Mid != Main (a cloud tag), so the invariant still holds.
    /// LOW changed 2026-11-04 from `gemma4:12b-it-qat` to `nemotron-3.5-bolt:e4b-q8_0`
    /// (9.8 GB). Measured at the shipped 65536 context: decode 97.2 tok/s vs 31.5,
    /// prefill 1162 tok/s vs 526. It also passes json_schema structured output,
    /// which was the property that had forced gemma4 to hold the Low tier.
    ///
    /// TRADE-OFF, accepted: its context ceiling is 65536 and a larger request is
    /// silently clamped, where gemma4 declared 262144. The stack ships 65536, so
    /// nothing changes today; code that needs a larger window must override this
    /// tier rather than assume it.
    pub const DEFAULT_MAIN_TAG: &'static str = "inkling-2-small:cloud";
    // MID and LOW are the same tag on purpose - see the MID note above. They stay
    // separate constants so PACGATE_MODEL_MID can diverge per machine.
    pub const DEFAULT_MID_TAG: &'static str = "nemotron-3.5-bolt:e4b-q8_0";
    pub const DEFAULT_LOW_TAG: &'static str = "nemotron-3.5-bolt:e4b-q8_0";

    /// Environment variables that override each tier's model tag.
    pub const ENV_MAIN_TAG: &'static str = "PACGATE_MODEL_MAIN";
    pub const ENV_MID_TAG: &'static str = "PACGATE_MODEL_MID";
    pub const ENV_LOW_TAG: &'static str = "PACGATE_MODEL_LOW";

    /// Build the three-tier config from explicit tags.
    ///
    /// `max_tokens`/`temperature` stay tier properties (a Low tier wants a short,
    /// hotter completion regardless of which model fills it); only the tag varies.
    pub fn default_local_with_base_url_and_tags(
        base_url: &str,
        main_tag: &str,
        mid_tag: &str,
        low_tag: &str,
    ) -> Vec<Self> {
        // A blank override is not a model name. Falling back to the default beats
        // sending an empty string to Ollama, which 404s with a less obvious error
        // than a wrong tag does.
        let pick = |tag: &str, fallback: &'static str| {
            let t = tag.trim();
            if t.is_empty() { fallback.to_string() } else { t.to_string() }
        };
        let main_tag = pick(main_tag, Self::DEFAULT_MAIN_TAG);
        let mid_tag = pick(mid_tag, Self::DEFAULT_MID_TAG);
        let low_tag = pick(low_tag, Self::DEFAULT_LOW_TAG);

        vec![
            ModelConfig {
                tier: LlmTier::Main,
                provider: LlmProvider::Ollama {
                    base_url: base_url.to_string(),
                },
                model_name: main_tag,
                max_tokens: 16384,
                temperature: 0.1,
            },
            ModelConfig {
                tier: LlmTier::Mid,
                provider: LlmProvider::Ollama {
                    base_url: base_url.to_string(),
                },
                model_name: mid_tag,
                max_tokens: 8192,
                temperature: 0.1,
            },
            ModelConfig {
                tier: LlmTier::Low,
                provider: LlmProvider::Ollama {
                    base_url: base_url.to_string(),
                },
                model_name: low_tag,
                max_tokens: 4096,
                temperature: 0.2,
            },
        ]
    }

    /// Build the three-tier config from the environment, honoring the per-tier
    /// tag overrides.
    ///
    /// `origin/main` carries the mechanism; each AIPC carries its own roster in
    /// the compose environment. That split is deliberate — the model roster is
    /// hardware the repo cannot observe, so pinning it in source guarantees the
    /// source and the machine disagree eventually.
    pub fn from_env(base_url: &str) -> Vec<Self> {
        let tag = |key: &str| std::env::var(key).unwrap_or_default();
        Self::default_local_with_base_url_and_tags(
            base_url,
            &tag(Self::ENV_MAIN_TAG),
            &tag(Self::ENV_MID_TAG),
            &tag(Self::ENV_LOW_TAG),
        )
    }

    /// Full local model roster available for per-tenant assignment via `TenantConfig::model_overrides`.
    ///
    /// Returns `(ollama_tag, description)` pairs.
    ///
    /// NOT authoritative. This is a starting list for an operator assigning
    /// per-tenant overrides, not a statement about what a given AIPC has. It
    /// previously named tags (`nemotron3:33b`, `qwen3.5:35b`, `qwen3.6:25b`) that
    /// no machine serves, which made it read as a roster when it was a wish list.
    /// Only tags confirmed present on a real box and pre-pulled by
    /// `ollama-models.txt` belong here; that file is the authoritative list for
    /// an install. Local tags must fit a 16 GB AIPC card (22-25 GB tags such as
    /// ornith-1.5:35b and nemotron-3.5-lightning:30b-a3b were removed from the
    /// compact pre-pull for paging on 16 GB cards; ornith-1.5:9b was retired
    /// 2026-12-03). `:cloud` tags carry zero local weights and are pre-pulled as
    /// manifest references by `install.ps1` (they route via ollama.com).
    pub fn local_model_roster() -> &'static [(&'static str, &'static str)] {
        &[
            (Self::DEFAULT_MAIN_TAG, "Deep-think · contract review · generative agents"),
            ("deepseek-v4.1-flash:1214-cloud", "DeepSeek specialist fallback · tool & code heavy tasks"),
            ("glm-5.4:cloud",       "Deep analysis · long-horizon reasoning specialist"),
            ("kimi-k3.2-flash:cloud", "Fast cloud flash (335B MoE) · 1M context · agentic drafting & vision"),
            ("minimax-m3.1-flash:cloud", "Fast cloud utility · detect / title / judge"),
            (Self::DEFAULT_MID_TAG, "Agent automation · tabular review · OpenViking VLM · core tasks"),
        ]
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Agent / tool types
// ─────────────────────────────────────────────────────────────────────────────

/// A structured tool call as emitted by the LLM in its response.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub id:        String,
    pub tool_name: String,
    pub arguments: serde_json::Value,
}

/// Result of executing a tool, returned back to the LLM as a tool result message.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolResult {
    pub tool_call_id: String,
    pub content:      serde_json::Value,
    pub is_error:     bool,
}

/// A single message in an agent conversation.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "snake_case")]
pub enum AgentMessage {
    System {
        content: String,
    },
    User {
        id:      MessageId,
        content: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<DocumentId>,
    },
    Assistant {
        id:         MessageId,
        content:    Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tool_calls: Vec<ToolCall>,
    },
    Tool {
        tool_call_id: String,
        content:      serde_json::Value,
        is_error:     bool,
    },
}

// ─────────────────────────────────────────────────────────────────────────────
// Citation types (inline references from agent responses)
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CitationRef {
    /// Inline marker index (e.g. [1], [2])
    pub ref_num:       u32,
    pub document_id:   DocumentId,
    /// 1-based page number
    pub page:          Option<u32>,
    /// Verbatim quote ≤ 25 words
    pub verbatim:      String,
}

// ─────────────────────────────────────────────────────────────────────────────
// Document model
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocumentFormat {
    Docx,
    Pdf,
    Txt,
    Markdown,
    /// `.xlsx` — read as OOXML text; numeric cells (`<v>`) are out of scope.
    Xlsx,
    /// `.pptx` — read as OOXML text.
    Pptx,
    /// `.html`/`.htm` — read by stripping tags, not rasterised.
    Html,
    /// Raster images — the OCR lane's input.
    ///
    /// Added 2026-10-21 so a client has a path to OCR at all. Images carry no
    /// extractable text of their own, so `extract_text_native` declines them and
    /// `pacgate-api/src/extract.rs` forwards them to ocr-service, whose
    /// `_prepare_pages` returns images as-is. ocr-service could always do this;
    /// only the store allowlist and the OCR call's filename stood in the way.
    ImagePng,
    ImageJpeg,
    ImageTiff,
    ImageBmp,
    ImageWebp,
}

impl DocumentFormat {
    /// Parse the `documents.format` column.
    ///
    /// That column holds a STORAGE KEY written by `FsDocumentStore::upload_bytes`
    /// ("markdown", "jpeg", ...), not a serde spelling. Every reader must come
    /// through here: the mapping used to be duplicated in `pacgate-api` and
    /// `pacgate-docx`, and adding the raster formats to one copy left the other
    /// reporting every image as `Txt` - which sent it down the UTF-8 text lane.
    ///
    /// An unknown key falls back to `Txt` rather than erroring, because the
    /// signature is infallible at both call sites (a row mapper). The store
    /// allowlist is the gate that keeps unknown keys out.
    pub fn from_storage_key(key: &str) -> Self {
        match key {
            "docx" => Self::Docx,
            "pdf" => Self::Pdf,
            "markdown" => Self::Markdown,
            "xlsx" => Self::Xlsx,
            "pptx" => Self::Pptx,
            "html" => Self::Html,
            "png" => Self::ImagePng,
            "jpeg" => Self::ImageJpeg,
            "tiff" => Self::ImageTiff,
            "bmp" => Self::ImageBmp,
            "webp" => Self::ImageWebp,
            _ => Self::Txt,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Document {
    pub id:          DocumentId,
    pub matter_id:   MatterId,
    pub tenant_id:   TenantId,
    pub name:        String,
    pub format:      DocumentFormat,
    /// Monotonically increasing version number starting at 1
    pub version:     u32,
    /// Storage path relative to tenant root (e.g. "matters/{id}/docs/{name}_v1.docx")
    pub storage_path: String,
    pub created_at:  DateTime<Utc>,
    pub updated_at:  DateTime<Utc>,
    /// User who uploaded / created the document
    pub owner_id:    UserId,
}

// ─────────────────────────────────────────────────────────────────────────────
// Matter model
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Matter {
    pub id:          MatterId,
    pub tenant_id:   TenantId,
    pub name:        String,
    pub description: Option<String>,
    pub external_key: Option<String>,
    pub persona_id:  Option<PersonaId>,
    pub created_by:  UserId,
    pub created_at:  DateTime<Utc>,
    pub updated_at:  DateTime<Utc>,
}

// ─────────────────────────────────────────────────────────────────────────────
// Legal jurisdiction
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Jurisdiction {
    // China & Greater China
    ChinaMainland,
    HongKong,
    Macau,
    Taiwan,
    // Common Law
    UnitedStates,
    UnitedKingdom,
    Australia,
    Canada,
    Singapore,
    India,
    Ireland,
    // Civil Law
    Germany,
    France,
    Spain,
    Italy,
    Netherlands,
    Austria,
    Switzerland,
    Belgium,
    // LATAM
    Brazil,
    Mexico,
    Argentina,
    // Asia
    Japan,
    // International
    EuropeanUnion,
    International,
}

impl Jurisdiction {
    /// ISO 3166-1 alpha-2 or region code for display
    pub fn code(&self) -> &'static str {
        match self {
            Self::ChinaMainland => "CN",
            Self::HongKong      => "HK",
            Self::Macau         => "MO",
            Self::Taiwan        => "TW",
            Self::UnitedStates  => "US",
            Self::UnitedKingdom => "GB",
            Self::Australia     => "AU",
            Self::Canada        => "CA",
            Self::Singapore     => "SG",
            Self::India         => "IN",
            Self::Ireland       => "IE",
            Self::Germany       => "DE",
            Self::France        => "FR",
            Self::Spain         => "ES",
            Self::Italy         => "IT",
            Self::Netherlands   => "NL",
            Self::Austria       => "AT",
            Self::Switzerland   => "CH",
            Self::Belgium       => "BE",
            Self::Brazil        => "BR",
            Self::Mexico        => "MX",
            Self::Argentina     => "AR",
            Self::Japan         => "JP",
            Self::EuropeanUnion => "EU",
            Self::International => "INTL",
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Practice area (persona type)
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PracticeArea {
    // International (from Suzie Law)
    Antitrust,
    Arbitration,
    BusinessOfLaw,
    CapitalMarkets,
    Employment,
    IntellectualProperty,
    Litigation,
    MergersAndAcquisitions,
    PrivacyData,
    RealEstate,
    Tax,
    Transactional,
    // China-specific
    ChinaLitigationArbitration,
    ChinaCorporateMA,
    ChinaLabor,
    ChinaIP,
    ChinaComplianceRegulatory,
    ChinaRealEstateConstruction,
    ChinaTax,
    CrossBorderLegal,
    // Custom
    Custom(String),
}

// ─────────────────────────────────────────────────────────────────────────────
// Tenant model
// ─────────────────────────────────────────────────────────────────────────────

/// A law firm (the tenant boundary). All matters, users, and documents
/// belong to a tenant. Per-tenant model config and security posture live
/// in `config_json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Tenant {
    pub id:          TenantId,
    pub name:        String,
    /// URL-safe slug for the tenant (e.g., "baisheng-law-firm")
    pub slug:        String,
    /// Per-tenant configuration: model_overrides, security posture, branding, etc.
    #[serde(default)]
    pub config:      TenantConfig,
    pub created_at:  DateTime<Utc>,
    pub updated_at:  DateTime<Utc>,
}

/// Per-tenant configuration stored as JSONB in the tenants table.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TenantConfig {
    /// Override model assignments per LLM tier (Main/Mid/Low).
    /// If empty, the system defaults from `ModelConfig::default_local()` are used.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_overrides: Vec<ModelConfig>,

    /// Whether this tenant requires approval for all tool actions (ethical wall).
    #[serde(default)]
    pub strict_security_posture: bool,

    /// Allowed egress hosts for research (empty = no external access).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_egress_hosts: Vec<String>,

    /// Firm branding (name, logo URL, color scheme).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branding: Option<Branding>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Branding {
    pub display_name: Option<String>,
    pub logo_url:     Option<String>,
    pub primary_color: Option<String>,
}

// ─────────────────────────────────────────────────────────────────────────────
// SOUL persona types (identity overlay, not workflow component)
// ─────────────────────────────────────────────────────────────────────────────

/// A SOUL persona — defines a user's AI identity, behavioral rules, and output format.
/// This is an identity overlay that wraps the agent's system prompt.
/// Workflows stay identity-agnostic; the SOUL only affects prompt + enforcement.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SoulPersona {
    pub id:              PersonaId,
    pub name:            String,
    /// If bound to a specific user (None = reusable across users)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_id:         Option<UserId>,
    /// Identity modes — triggered by context (which workflow/matter type)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub identity_modes:  Vec<IdentityMode>,
    /// Core values the persona adheres to
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub core_values:     Vec<String>,
    /// Hard boundary rules (red lines)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub boundary_rules:  Vec<BoundaryRule>,
    /// Output format for agent responses
    #[serde(default)]
    pub output_format:   OutputFormat,
    /// Escalation rules — who to escalate to and when
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub escalation_rules: Vec<EscalationRule>,
    /// System prompt preamble — injected before the workflow's system prompt
    pub system_preamble: String,
    /// Description of this SOUL
    pub description:     String,
    /// Model tier preference for this persona (Main/Mid/Low)
    #[serde(default)]
    pub model_tier:      LlmTier,
    /// Security level (A-E from the role pyramid)
    #[serde(default)]
    pub security_level:  SecurityLevel,
}

/// An identity mode within a SOUL — e.g., Justin's triple-role switching.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IdentityMode {
    /// Mode name (e.g., "managing_partner_assistant")
    pub name:          String,
    /// When to activate this mode (e.g., "when reviewing M&A documents")
    pub trigger:       String,
    /// Thinking mode for this identity (e.g., "analytical", "coordination")
    pub thinking_mode: String,
    /// Brief description of this mode's behavior
    pub description:   String,
}

/// A boundary rule (red line) — what the agent must not do.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoundaryRule {
    /// The rule text (e.g., "No legal conclusion without partner review")
    pub rule:              String,
    /// Where this rule is enforced
    pub enforcement_point: EnforcementPoint,
}

/// Where a boundary rule is enforced.
///
/// `PartialEq`/`Eq` were added on 2026-11-09 so `enforcement::evaluate_turn` can
/// branch on the declared point. Before that the variant was only ever written,
/// never compared - which is the same fact the `enforcement` module documents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum EnforcementPoint {
    /// Enforced by pacgate-auth middleware before/after API calls
    #[default]
    ApiMiddleware,
    /// Enforced via system prompt instruction to the agent
    AgentPrompt,
    /// Enforced as a workflow checkpoint/gate
    WorkflowGate,
}

/// Output format for agent responses.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum OutputFormat {
    /// Justin's format: conclusion / options / recommendation
    Decision3Part,
    /// Sylvie's format: 结论 / 依据 / 待确认事项
    LegalOpinion3Part,
    /// Standard legal output (no special formatting)
    #[default]
    Standard,
}

/// An escalation rule — when and where to escalate.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EscalationRule {
    /// Condition text (e.g., "risk >= P2" or "any P0 finding")
    pub condition:  String,
    /// Target role to escalate to (e.g., "partner", "lead_lawyer")
    pub target_role: String,
    /// Whether escalation blocks the workflow or is advisory
    pub blocking:   bool,
}

// ─────────────────────────────────────────────────────────────────────────────
// Legal domain enums (from client assets)
// ─────────────────────────────────────────────────────────────────────────────

/// Source level — the 4-level source grading from the client's requirements.
/// Tags every RAG chunk and agent output with its provenance.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SourceLevel {
    /// 法规原文, 官方解读 — highest authority
    AuthorityVerified,
    /// 元典, 北大法宝 — auxiliary legal databases
    AuxiliaryDB,
    /// Firm templates, playbooks, historical samples
    InternalTemplate,
    /// AI-generated content — lowest authority
    #[default]
    ModelInference,
}

/// Review status — the 3-state labeling from the client's requirements.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ReviewStatus {
    /// 有问题 — issue found
    HasIssue,
    /// 无问题 — no issue
    NoIssue,
    /// 资料不足 — insufficient data
    #[default]
    InsufficientData,
}

/// Security level — A-E from the client's role pyramid.
/// Controls what actions a user can perform.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SecurityLevel {
    /// Partner — full access, can sign off
    LevelA,
    /// Lead lawyer — matter-level access
    LevelB,
    /// Handling lawyer — task-level access
    LevelC,
    /// Assistant — read-only
    LevelD,
    /// Intern — supervised read-only
    #[default]
    LevelE,
}

/// Risk grade — from the client's evaluation framework.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RiskGrade {
    /// No risk
    #[default]
    Green,
    /// Moderate risk
    Yellow,
    /// High risk
    Red,
}

// ─────────────────────────────────────────────────────────────────────────────
// Project archive taxonomy (from 百宸完整项目及事项档案提交目录与整理说明 v1.0)
// ─────────────────────────────────────────────────────────────────────────────

/// Data classification tier — the T1-T4 system from the client's archive standard.
///
/// Controls access scope and sharing rules for all documents and RAG chunks.
/// Maps directly to the firm's local-deployment security model.
///
/// | Tier | Name | Scope |
/// |------|------|-------|
/// | T1 | 全所共享模板 | Blank templates, standard texts — shared template zone |
/// | T2 | 所内受限种子 | Completed project deliverables — restricted, no cross-project search by default |
/// | T3 | 项目专属资料 | Active project files, client data — project space only (MatterId-scoped) |
/// | T4 | 特别敏感资料 | Major dispute strategy, internal investigations — special approval, strict isolation |
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DataLevel {
    /// T1 — 全所共享模板: blank templates, standard texts, methodology.
    /// No client/project identity. Can enter shared template zone.
    T1SharedTemplate,
    /// T2 — 所内受限种子: completed project deliverables (reports, agreements, filings).
    /// Retains client context. Restricted seed zone, no default cross-project search.
    #[default]
    T2RestrictedSeed,
    /// T3 — 项目专属资料: active project files, client data, evidence, communications.
    /// Project space only (MatterId-scoped). Never enters template zone or training set.
    T3ProjectSpecific,
    /// T4 — 特别敏感资料: major dispute strategy, internal investigations, bulk PII.
    /// Special approval required. Strict isolation. National secrets excluded entirely.
    T4SpecialSensitive,
}

impl DataLevel {
    /// Returns true if this data level allows cross-project search.
    /// Only T1 is freely searchable across projects.
    pub fn allows_cross_project_search(&self) -> bool {
        matches!(self, DataLevel::T1SharedTemplate)
    }

    /// Returns true if this data level requires matter-scoped access control.
    /// T2 and above require matter-level isolation.
    pub fn requires_matter_scoping(&self) -> bool {
        !matches!(self, DataLevel::T1SharedTemplate)
    }

    /// Returns the string code (e.g., "T1", "T2") for DB storage.
    pub fn code(&self) -> &'static str {
        match self {
            DataLevel::T1SharedTemplate => "T1",
            DataLevel::T2RestrictedSeed => "T2",
            DataLevel::T3ProjectSpecific => "T3",
            DataLevel::T4SpecialSensitive => "T4",
        }
    }

    /// Parse a T-code string into a DataLevel.
    pub fn from_code(code: &str) -> Option<Self> {
        match code.trim() {
            "T1" | "t1" => Some(DataLevel::T1SharedTemplate),
            "T2" | "t2" => Some(DataLevel::T2RestrictedSeed),
            "T3" | "t3" => Some(DataLevel::T3ProjectSpecific),
            "T4" | "t4" => Some(DataLevel::T4SpecialSensitive),
            _ => None,
        }
    }
}

impl std::fmt::Display for DataLevel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.code())
    }
}

/// Archive directory — the 9-directory submission taxonomy (目录编号 00-08).
///
/// Each project/case archive is organized into these directories.
/// From 百宸完整项目及事项档案提交目录与整理说明 v1.0 §二.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveDirectory {
    /// 00 — 项目说明及文件目录: project overview, file index, language/jurisdiction/role.
    /// 必交 (mandatory for all projects).
    Directory00Overview,
    /// 01 — 核心律师工作成果: DD reports, legal opinions, memos, litigation strategy.
    /// 必交 — the main deliverables.
    Directory01CoreWork,
    /// 02 — 主要协议及程序文书: transaction agreements, corporate docs, litigation filings.
    /// 必交 — core legal instruments.
    Directory02Agreements,
    /// 03 — 关键修改稿及工作工具: red-line drafts, issue lists, negotiation points, evidence matrices.
    /// 有则提交 — representative versions only.
    Directory03DraftsTools,
    /// 04 — 决策批准及监管文件: board/shareholder approvals, regulatory filings, hearing materials.
    /// 有则提交.
    Directory04Approvals,
    /// 05 — 签署、交割、庭审或执行文件: signing pages, closing certificates, trial outlines.
    /// 有则提交.
    Directory05Closing,
    /// 06 — 最终交付及Closing Binder: final signed versions, closing binders, judgments.
    /// 有则提交 — cannot substitute for 01-05.
    Directory06FinalDelivery,
    /// 07 — 关键事实和证据附件: supporting facts and evidence — selective, not full data room.
    Directory07Evidence,
    /// 08 — 覆盖映射及复核记录: template coverage mapping, quality review records.
    /// By reviewer/summarizer.
    Directory08CoverageReview,
}

impl ArchiveDirectory {
    /// Returns the directory number as a string (e.g., "00", "01").
    pub fn number(&self) -> &'static str {
        match self {
            ArchiveDirectory::Directory00Overview => "00",
            ArchiveDirectory::Directory01CoreWork => "01",
            ArchiveDirectory::Directory02Agreements => "02",
            ArchiveDirectory::Directory03DraftsTools => "03",
            ArchiveDirectory::Directory04Approvals => "04",
            ArchiveDirectory::Directory05Closing => "05",
            ArchiveDirectory::Directory06FinalDelivery => "06",
            ArchiveDirectory::Directory07Evidence => "07",
            ArchiveDirectory::Directory08CoverageReview => "08",
        }
    }

    /// Returns the Chinese name of this directory.
    pub fn name_zh(&self) -> &'static str {
        match self {
            ArchiveDirectory::Directory00Overview => "项目说明及文件目录",
            ArchiveDirectory::Directory01CoreWork => "核心律师工作成果",
            ArchiveDirectory::Directory02Agreements => "主要协议及程序文书",
            ArchiveDirectory::Directory03DraftsTools => "关键修改稿及工作工具",
            ArchiveDirectory::Directory04Approvals => "决策批准及监管文件",
            ArchiveDirectory::Directory05Closing => "签署、交割、庭审或执行文件",
            ArchiveDirectory::Directory06FinalDelivery => "最终交付及Closing Binder/结案卷",
            ArchiveDirectory::Directory07Evidence => "关键事实和证据附件",
            ArchiveDirectory::Directory08CoverageReview => "覆盖映射及复核记录",
        }
    }

    /// Returns whether this directory is mandatory (必交) for all projects.
    pub fn is_mandatory(&self) -> bool {
        matches!(
            self,
            ArchiveDirectory::Directory00Overview
                | ArchiveDirectory::Directory01CoreWork
                | ArchiveDirectory::Directory02Agreements
        )
    }
}

impl std::fmt::Display for ArchiveDirectory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}_{}", self.number(), self.name_zh())
    }
}

/// Project business module — the 5 practice areas from the archive standard.
///
/// From 百宸五大业务代表性项目及事项档案第一阶段认领清单 v1.0.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ProjectBusinessModule {
    /// 非诉交易 — non-litigation transactions, VIE/red-chip, investment agreements.
    #[default]
    NonLitigation,
    /// 基金 — fund formation, fundraising, filing, investment, operations, dissolution.
    Fund,
    /// 律师日常通用 — daily general legal matters, client advisory.
    DailyGeneral,
    /// 合规 — compliance projects (risk identification → analysis → policy → implementation → review).
    Compliance,
    /// 诉讼/仲裁/执行 — litigation, arbitration, enforcement.
    Litigation,
}

/// Project overview metadata — the 项目概况表 from the archive standard §三.
///
/// Every project archive package must include this in directory 00.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProjectOverview {
    /// Project package number (PN编号 from the 认领清单).
    pub package_number: String,
    /// Short name or internal code (项目简称/内部编号).
    pub short_name: String,
    /// Business module and project type (业务模块及项目类型).
    pub business_module: ProjectBusinessModule,
    /// Primary stage: closed, completed, filed, adjudicated, liquidated, etc. (项目主要阶段).
    pub primary_stage: String,
    /// Time range of the project's main work (时间范围).
    pub time_range: String,
    /// Client and the firm's role (客户及本所角色).
    pub client_and_role: String,
    /// Jurisdiction and industry (法域和行业).
    pub jurisdiction_and_industry: String,
    /// Language(s) and which version is controlling (语言).
    pub language: String,
    /// Lead lawyer and reviewer (项目主办及复核人).
    pub lead_and_reviewer: String,
    /// Data classification level T1-T4 (资料使用等级).
    pub data_level: DataLevel,
    /// File source and usage permissions (文件来源和权限).
    pub source_and_permissions: String,
    /// Project highlights and limitations (项目亮点和限制).
    pub highlights_and_limitations: String,
}

/// File directory entry — the 文件目录表 from the archive standard §四.
///
/// Each project archive must include a file directory with these fields.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct FileDirectoryEntry {
    /// Sequence number (序号).
    pub seq: u32,
    /// Relative path / filename (相对路径/文件名).
    pub relative_path: String,
    /// File category (文件类别).
    pub category: String,
    /// Version and date (版本和日期).
    pub version_and_date: String,
    /// Language / jurisdiction / position (语言/法域/立场).
    pub language_jurisdiction_position: String,
    /// File source (文件来源).
    pub source: String,
    /// Data classification level (资料等级).
    pub data_level: DataLevel,
    /// Corresponding template number (对应模板编号).
    pub template_number: String,
    /// Notes (备注).
    pub notes: String,
}

// ─────────────────────────────────────────────────────────────────────────────
// Due diligence agent config (from dd-agents 中国法智能体改写清单)
// ─────────────────────────────────────────────────────────────────────────────

/// DD agent domain — the 9 domain expert areas from the dd-agents rewrite spec.
///
/// Each maps to one agent in the dd-agents open-source system, rewritten for
/// Chinese law (M&A due diligence for equity/asset/capital increases, focusing
/// on non-listed companies, SOEs, and foreign-invested targets).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DdAgentDomain {
    /// Legal — 标的权属, 公司治理, VIE/红筹, 重大合同, 诉讼执行
    #[default]
    Legal,
    /// Finance — CAS准则, 两套账核查, 应收坏账, 或有负债, 财政补贴依赖
    Finance,
    /// Commercial — 客户集中度, 续约风险, 经销特许合规, 供应链依赖
    Commercial,
    /// ProductTech — 数据合规(三法), 等保, 开源许可, 关键技术绑定
    ProductTech,
    /// Cybersecurity — 等保合规, CIIO, 数据泄露报告, 数据本地化
    Cybersecurity,
    /// HR — 劳动合同, 社保公积金, 经济补偿金敞口, 劳务派遣, 股权激励
    Hr,
    /// Tax — 股权转让所得税, 特殊性税务重组, 土增税, 间接转让7号公告
    Tax,
    /// Regulatory — 经营者集中申报, 外资安审, 国资程序, 行业准入许可 (改动最大, P0)
    Regulatory,
    /// ESG — 环保合规, 排污许可, 安全生产, 双碳政策敞口
    Esg,
}

impl DdAgentDomain {
    /// Returns the Chinese name of this DD domain.
    pub fn name_zh(&self) -> &'static str {
        match self {
            DdAgentDomain::Legal => "法律",
            DdAgentDomain::Finance => "财务",
            DdAgentDomain::Commercial => "商业",
            DdAgentDomain::ProductTech => "产品技术",
            DdAgentDomain::Cybersecurity => "网络安全",
            DdAgentDomain::Hr => "人力",
            DdAgentDomain::Tax => "税务",
            DdAgentDomain::Regulatory => "监管合规",
            DdAgentDomain::Esg => "ESG",
        }
    }
}

/// Severity level for DD findings — from the dd-agents rewrite spec.
///
/// P0 is the highest severity (deal-killer / one-vote veto).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DdSeverity {
    /// P0 — 一票否决 (deal-killer): e.g., 未申报经营者集中, 国资程序瑕疵, 社保大额欠缴
    #[default]
    P0Veto,
    /// P1 — 重大风险 (major risk): requires remediation before closing
    P1Major,
    /// P2 — 中等风险 (moderate risk): disclose and negotiate
    P2Moderate,
    /// P3 — 提示 (advisory): informational, no blocking
    P3Advisory,
}

/// Focus area category — whether to keep, delete, or add/rewrite from the
/// original US-law dd-agents to the Chinese-law version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FocusAreaAction {
    /// 保留 — keep from the original US-law version (universal M&A concepts)
    Keep,
    /// 删除/弱化 — delete or weaken (US-specific content not applicable in China)
    Delete,
    /// 新增/重写 — add or rewrite for Chinese law
    Add,
}

/// A single focus area for a DD agent — one item in the keep/delete/add list.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DdFocusArea {
    /// The focus area name (e.g., "标的权属核查", "VIE/红筹结构合规性")
    pub name: String,
    /// Action: keep, delete, or add
    pub action: FocusAreaAction,
    /// Default severity for findings in this area
    pub default_severity: DdSeverity,
    /// Chinese law references (e.g., "《公司法》", "《民法典》合同编", "32号令")
    pub legal_basis: Vec<String>,
}

/// DD agent configuration — one per domain expert from the dd-agents rewrite spec.
///
/// Defines the focus areas, severity rules, citation format, and Chinese-law
/// references for each of the 9 due diligence domain expert agents.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DdAgentConfig {
    /// Which DD domain this config covers
    pub domain: DdAgentDomain,
    /// Display name (Chinese)
    pub display_name: String,
    /// Focus areas with keep/delete/add classification
    pub focus_areas: Vec<DdFocusArea>,
    /// Primary Chinese law references for this domain
    pub primary_legal_basis: Vec<String>,
    /// Citation format template (e.g., "《法律名称》第XX条" or "〔2023〕京01民终XXXX号")
    pub citation_format: String,
    /// Whether this domain has the highest priority (P0 deal-killers)
    /// Regulatory domain has this set to true (前置审批 = 一票否决)
    pub has_p0_veto: bool,
}

impl DdAgentConfig {
    /// Get all focus areas that are new/rewritten for Chinese law
    pub fn chinese_additions(&self) -> Vec<&DdFocusArea> {
        self.focus_areas.iter().filter(|f| f.action == FocusAreaAction::Add).collect()
    }

    /// Get all focus areas that are kept from the original US version
    pub fn retained_areas(&self) -> Vec<&DdFocusArea> {
        self.focus_areas.iter().filter(|f| f.action == FocusAreaAction::Keep).collect()
    }

    /// Compose a system prompt string from this DD agent config.
    ///
    /// The prompt is structured as:
    /// 1. Domain identity (which DD expert this agent represents)
    /// 2. Focus areas with severity classification and legal basis
    /// 3. Citation format instruction
    /// 4. P0 veto warning (if applicable)
    /// 5. Output requirements
    ///
    /// This prompt is injected as an additional system prompt layer when
    /// running DD workflows through the WorkflowExecutor.
    pub fn compose_system_prompt(&self) -> String {
        let mut parts: Vec<String> = Vec::new();

        // Layer 1: Domain identity
        parts.push(format!(
            "## DD DOMAIN EXPERT: {} ({})\n\n你是一名中国法律尽调专家，专注于{}领域的尽职调查。",
            self.display_name,
            self.domain.name_zh(),
            self.domain.name_zh()
        ));

        // Layer 2: Focus areas
        if !self.focus_areas.is_empty() {
            parts.push("## 尽调关注领域 (Focus Areas)\n".to_string());
            for area in &self.focus_areas {
                let action_label = match area.action {
                    FocusAreaAction::Keep => "保留",
                    FocusAreaAction::Delete => "弱化",
                    FocusAreaAction::Add => "新增",
                };
                let severity_label = match area.default_severity {
                    DdSeverity::P0Veto => "P0-一票否决",
                    DdSeverity::P1Major => "P1-重大风险",
                    DdSeverity::P2Moderate => "P2-中等风险",
                    DdSeverity::P3Advisory => "P3-提示",
                };
                let legal_refs = if area.legal_basis.is_empty() {
                    String::new()
                } else {
                    format!(" | 依据: {}", area.legal_basis.join(", "))
                };
                parts.push(format!(
                    "- **{}** [{}] [{}{}]",
                    area.name, action_label, severity_label, legal_refs
                ));
            }
        }

        // Layer 3: Primary legal basis
        if !self.primary_legal_basis.is_empty() {
            parts.push(format!(
                "## 主要法律依据\n\n{}",
                self.primary_legal_basis.join(", ")
            ));
        }

        // Layer 4: Citation format
        if !self.citation_format.is_empty() {
            parts.push(format!(
                "## 引用格式\n\n引用法律条文时使用: {}",
                self.citation_format
            ));
        }

        // Layer 5: P0 veto warning
        if self.has_p0_veto {
            parts.push(
                "## P0 一票否决事项\n\n本领域存在P0级别风险项(一票否决)。\
发现P0风险时必须立即标记，不得在报告中遗漏或弱化。"
                    .to_string(),
            );
        }

        // Layer 6: Output instructions
        parts.push(
            "## 输出要求\n\n\
- 按关注领域逐项核查，标注严重级别(P0-P3)\n\
- 引用中国法律条文时使用规范引用格式\n\
- 发现问题必须明确标注，不得遗漏\n\
- 资料不足时标注\"资料不足\"而非跳过"
                .to_string(),
        );

        parts.join("\n\n")
    }
}

/// Build the 9 DD agent configs from the dd-agents 中国法智能体改写清单.
pub fn dd_agent_configs() -> Vec<DdAgentConfig> {
    vec![
        DdAgentConfig {
            domain: DdAgentDomain::Legal,
            display_name: "法律智能体".into(),
            focus_areas: vec![
                DdFocusArea { name: "控制权变更条款".into(), action: FocusAreaAction::Keep, default_severity: DdSeverity::P2Moderate, legal_basis: vec!["《民法典》合同编".into()] },
                DdFocusArea { name: "反转让/限制转让条款".into(), action: FocusAreaAction::Keep, default_severity: DdSeverity::P2Moderate, legal_basis: vec!["《民法典》合同编".into()] },
                DdFocusArea { name: "知识产权权属".into(), action: FocusAreaAction::Keep, default_severity: DdSeverity::P2Moderate, legal_basis: vec!["《专利法》".into(), "《商标法》".into()] },
                DdFocusArea { name: "标的权属核查(土地/房产/知产/特许经营)".into(), action: FocusAreaAction::Add, default_severity: DdSeverity::P1Major, legal_basis: vec!["《民法典》物权编".into(), "《城市房地产管理法》".into()] },
                DdFocusArea { name: "公司治理合规(决议有效性/国资进场/外资审批)".into(), action: FocusAreaAction::Add, default_severity: DdSeverity::P0Veto, legal_basis: vec!["《公司法》".into(), "32号令".into(), "《外商投资法》".into()] },
                DdFocusArea { name: "VIE/红筹结构合规性".into(), action: FocusAreaAction::Add, default_severity: DdSeverity::P1Major, legal_basis: vec!["外商投资准入".into(), "37号文登记".into()] },
                DdFocusArea { name: "代持/隐名股东".into(), action: FocusAreaAction::Add, default_severity: DdSeverity::P1Major, legal_basis: vec!["《公司法》".into()] },
                DdFocusArea { name: "对赌(估值调整)与回购条款效力".into(), action: FocusAreaAction::Add, default_severity: DdSeverity::P2Moderate, legal_basis: vec!["《九民纪要》".into()] },
                DdFocusArea { name: "诉讼与执行(被执行人/失信记录)".into(), action: FocusAreaAction::Add, default_severity: DdSeverity::P1Major, legal_basis: vec!["裁判文书网".into(), "信用中国".into()] },
            ],
            primary_legal_basis: vec!["《公司法》".into(), "《民法典》合同编/物权编".into(), "《外商投资法》".into(), "32号令".into(), "《九民纪要》".into()],
            citation_format: "法律名称 + 条款号（如《公司法》第XX条）".into(),
            has_p0_veto: true,
        },
        DdAgentConfig {
            domain: DdAgentDomain::Finance,
            display_name: "财务智能体".into(),
            focus_areas: vec![
                DdFocusArea { name: "收入交叉核验(>5%偏差预警)".into(), action: FocusAreaAction::Keep, default_severity: DdSeverity::P2Moderate, legal_basis: vec![] },
                DdFocusArea { name: "单位经济(CAC/LTV/NRR/GRR)".into(), action: FocusAreaAction::Keep, default_severity: DdSeverity::P3Advisory, legal_basis: vec![] },
                DdFocusArea { name: "会计准则口径(CAS vs 报表披露)".into(), action: FocusAreaAction::Add, default_severity: DdSeverity::P2Moderate, legal_basis: vec!["CAS 14".into()] },
                DdFocusArea { name: "两套账/体外循环核查".into(), action: FocusAreaAction::Add, default_severity: DdSeverity::P0Veto, legal_basis: vec!["《公司法》".into()] },
                DdFocusArea { name: "应收账款与坏账(账龄/集中度/关联方)".into(), action: FocusAreaAction::Add, default_severity: DdSeverity::P1Major, legal_basis: vec!["CAS".into()] },
                DdFocusArea { name: "或有负债(对外担保/民间借贷/表外融资)".into(), action: FocusAreaAction::Add, default_severity: DdSeverity::P1Major, legal_basis: vec!["《公司法》对外担保规定".into()] },
                DdFocusArea { name: "财政补贴依赖(政府补助占利润比重)".into(), action: FocusAreaAction::Add, default_severity: DdSeverity::P2Moderate, legal_basis: vec![] },
            ],
            primary_legal_basis: vec!["企业会计准则(CAS)".into(), "《公司法》".into()],
            citation_format: "CAS准则编号 + 报表科目".into(),
            has_p0_veto: true,
        },
        DdAgentConfig {
            domain: DdAgentDomain::Regulatory,
            display_name: "监管合规智能体(改动最大)".into(),
            focus_areas: vec![
                DdFocusArea { name: "反垄断(保留通用)".into(), action: FocusAreaAction::Keep, default_severity: DdSeverity::P2Moderate, legal_basis: vec![] },
                DdFocusArea { name: "经营者集中反垄断申报(SAMR)".into(), action: FocusAreaAction::Add, default_severity: DdSeverity::P0Veto, legal_basis: vec!["《反垄断法》".into(), "经营者集中申报标准规定".into()] },
                DdFocusArea { name: "外商投资安全审查+负面清单".into(), action: FocusAreaAction::Add, default_severity: DdSeverity::P0Veto, legal_basis: vec!["《外商投资法》".into(), "安全审查办法".into()] },
                DdFocusArea { name: "国资监管程序(进场交易/评估备案/审批)".into(), action: FocusAreaAction::Add, default_severity: DdSeverity::P0Veto, legal_basis: vec!["32号令".into()] },
                DdFocusArea { name: "行业准入许可(金融/医疗/教育/传媒/ICP)".into(), action: FocusAreaAction::Add, default_severity: DdSeverity::P1Major, legal_basis: vec!["各行业准入许可法规".into()] },
                DdFocusArea { name: "数据出境合规".into(), action: FocusAreaAction::Add, default_severity: DdSeverity::P1Major, legal_basis: vec!["《数据安全法》".into(), "数据出境相关规定".into()] },
            ],
            primary_legal_basis: vec!["《反垄断法》".into(), "《外商投资法》".into(), "32号令".into(), "各行业准入许可法规".into()],
            citation_format: "法律名称 + 条款号 / 行政法规名称".into(),
            has_p0_veto: true,
        },
        DdAgentConfig {
            domain: DdAgentDomain::Tax,
            display_name: "税务智能体".into(),
            focus_areas: vec![
                DdFocusArea { name: "所得税合规(保留)".into(), action: FocusAreaAction::Keep, default_severity: DdSeverity::P2Moderate, legal_basis: vec![] },
                DdFocusArea { name: "股权转让所得税(自然人20%个税/企业)".into(), action: FocusAreaAction::Add, default_severity: DdSeverity::P1Major, legal_basis: vec!["个人所得税法".into(), "企业所得税法".into()] },
                DdFocusArea { name: "特殊性税务重组(财税〔2009〕59号递延纳税)".into(), action: FocusAreaAction::Add, default_severity: DdSeverity::P1Major, legal_basis: vec!["财税〔2009〕59号".into()] },
                DdFocusArea { name: "土地增值税与契税(资产收购)".into(), action: FocusAreaAction::Add, default_severity: DdSeverity::P1Major, legal_basis: vec!["土地增值税规定".into(), "契税相关规定".into()] },
                DdFocusArea { name: "间接转让(7号公告非居民间接转让风险)".into(), action: FocusAreaAction::Add, default_severity: DdSeverity::P1Major, legal_basis: vec!["国家税务总局公告2015年第7号".into()] },
                DdFocusArea { name: "税收优惠可持续性(高新/西部大开发)".into(), action: FocusAreaAction::Add, default_severity: DdSeverity::P2Moderate, legal_basis: vec![] },
                DdFocusArea { name: "历史欠税与发票合规(虚开发票风险)".into(), action: FocusAreaAction::Add, default_severity: DdSeverity::P0Veto, legal_basis: vec![] },
            ],
            primary_legal_basis: vec!["企业所得税法".into(), "个人所得税法".into(), "财税〔2009〕59号".into(), "国家税务总局公告2015年第7号".into()],
            citation_format: "税法名称 + 条款号 / 税务公告编号".into(),
            has_p0_veto: true,
        },
        DdAgentConfig {
            domain: DdAgentDomain::Commercial,
            display_name: "商业智能体".into(),
            focus_areas: vec![
                DdFocusArea { name: "续约机制/客户流失风险".into(), action: FocusAreaAction::Keep, default_severity: DdSeverity::P2Moderate, legal_basis: vec![] },
                DdFocusArea { name: "客户集中度(>30%预警)".into(), action: FocusAreaAction::Keep, default_severity: DdSeverity::P2Moderate, legal_basis: vec![] },
                DdFocusArea { name: "定价模型/最惠条款(MFN)".into(), action: FocusAreaAction::Keep, default_severity: DdSeverity::P3Advisory, legal_basis: vec![] },
                DdFocusArea { name: "大客户合同控制权变更/转让限制条款".into(), action: FocusAreaAction::Add, default_severity: DdSeverity::P1Major, legal_basis: vec!["《民法典》合同编".into()] },
                DdFocusArea { name: "经销/特许网络合规(特许经营备案)".into(), action: FocusAreaAction::Add, default_severity: DdSeverity::P2Moderate, legal_basis: vec!["《商业特许经营管理条例》".into()] },
                DdFocusArea { name: "供应商资质与独家依赖(卡脖子)".into(), action: FocusAreaAction::Add, default_severity: DdSeverity::P1Major, legal_basis: vec![] },
            ],
            primary_legal_basis: vec!["《商业特许经营管理条例》".into(), "《民法典》合同编".into()],
            citation_format: "法律名称 + 条款号".into(),
            has_p0_veto: false,
        },
        DdAgentConfig {
            domain: DdAgentDomain::ProductTech,
            display_name: "产品技术智能体".into(),
            focus_areas: vec![
                DdFocusArea { name: "DPA(数据处理协议)分析".into(), action: FocusAreaAction::Keep, default_severity: DdSeverity::P2Moderate, legal_basis: vec![] },
                DdFocusArea { name: "技术SLA/数据可携/迁移复杂度".into(), action: FocusAreaAction::Keep, default_severity: DdSeverity::P3Advisory, legal_basis: vec![] },
                DdFocusArea { name: "数据合规(三法: PIPL/DSL/CSL)".into(), action: FocusAreaAction::Add, default_severity: DdSeverity::P1Major, legal_basis: vec!["《个人信息保护法》".into(), "《数据安全法》".into(), "《网络安全法》".into()] },
                DdFocusArea { name: "数据出境安全评估/标准合同/认证".into(), action: FocusAreaAction::Add, default_severity: DdSeverity::P1Major, legal_basis: vec!["数据出境相关规定".into()] },
                DdFocusArea { name: "等保(网络安全等级保护)定级与测评".into(), action: FocusAreaAction::Add, default_severity: DdSeverity::P2Moderate, legal_basis: vec!["等保2.0".into()] },
                DdFocusArea { name: "软件正版化与开源许可(GPL传染性)".into(), action: FocusAreaAction::Add, default_severity: DdSeverity::P2Moderate, legal_basis: vec![] },
                DdFocusArea { name: "关键技术与人员绑定(核心代码/竞业)".into(), action: FocusAreaAction::Add, default_severity: DdSeverity::P2Moderate, legal_basis: vec!["《劳动合同法》竞业限制".into()] },
            ],
            primary_legal_basis: vec!["《个人信息保护法》".into(), "《数据安全法》".into(), "《网络安全法》".into(), "等保2.0".into()],
            citation_format: "法律名称 + 条款号".into(),
            has_p0_veto: false,
        },
        DdAgentConfig {
            domain: DdAgentDomain::Cybersecurity,
            display_name: "网络安全智能体".into(),
            focus_areas: vec![
                DdFocusArea { name: "安全治理/事件历史/漏洞管理".into(), action: FocusAreaAction::Keep, default_severity: DdSeverity::P2Moderate, legal_basis: vec![] },
                DdFocusArea { name: "等保合规(备案与测评报告)".into(), action: FocusAreaAction::Add, default_severity: DdSeverity::P1Major, legal_basis: vec!["等保2.0".into()] },
                DdFocusArea { name: "关键信息基础设施(CIIO)认定与额外义务".into(), action: FocusAreaAction::Add, default_severity: DdSeverity::P0Veto, legal_basis: vec!["《网络安全法》关键信息基础设施保护".into()] },
                DdFocusArea { name: "数据泄露中国报告义务(网信/行业主管部门)".into(), action: FocusAreaAction::Add, default_severity: DdSeverity::P1Major, legal_basis: vec!["《网络安全法》".into()] },
                DdFocusArea { name: "关基与数据本地化(服务器/数据存储是否在境内)".into(), action: FocusAreaAction::Add, default_severity: DdSeverity::P1Major, legal_basis: vec!["数据本地化要求".into()] },
            ],
            primary_legal_basis: vec!["《网络安全法》".into(), "等保2.0".into(), "关键信息基础设施保护".into()],
            citation_format: "法律名称 + 条款号".into(),
            has_p0_veto: true,
        },
        DdAgentConfig {
            domain: DdAgentDomain::Hr,
            display_name: "人力智能体".into(),
            focus_areas: vec![
                DdFocusArea { name: "人员构成/薪酬分析/关键人才保留".into(), action: FocusAreaAction::Keep, default_severity: DdSeverity::P3Advisory, legal_basis: vec![] },
                DdFocusArea { name: "劳动合同合规(书面签订率/期限/竞业)".into(), action: FocusAreaAction::Add, default_severity: DdSeverity::P2Moderate, legal_basis: vec!["《劳动合同法》".into()] },
                DdFocusArea { name: "社保与公积金(欠缴/少缴/基数不实)".into(), action: FocusAreaAction::Add, default_severity: DdSeverity::P0Veto, legal_basis: vec!["社会保险法".into(), "住房公积金管理条例".into()] },
                DdFocusArea { name: "经济补偿金敞口(N/N+1测算)".into(), action: FocusAreaAction::Add, default_severity: DdSeverity::P1Major, legal_basis: vec!["《劳动合同法》第40/46/47条".into()] },
                DdFocusArea { name: "劳务派遣与外包合规(派遣比例≤10%)".into(), action: FocusAreaAction::Add, default_severity: DdSeverity::P2Moderate, legal_basis: vec!["劳务派遣暂行规定".into()] },
                DdFocusArea { name: "股权激励(未行权期权/限制性股票处理)".into(), action: FocusAreaAction::Add, default_severity: DdSeverity::P2Moderate, legal_basis: vec![] },
            ],
            primary_legal_basis: vec!["《劳动合同法》".into(), "社会保险法".into(), "住房公积金管理条例".into(), "劳务派遣暂行规定".into()],
            citation_format: "法律名称 + 条款号".into(),
            has_p0_veto: true,
        },
        DdAgentConfig {
            domain: DdAgentDomain::Esg,
            display_name: "ESG智能体".into(),
            focus_areas: vec![
                DdFocusArea { name: "环境污染/环保许可(保留通用)".into(), action: FocusAreaAction::Keep, default_severity: DdSeverity::P2Moderate, legal_basis: vec![] },
                DdFocusArea { name: "排污许可证/环评手续".into(), action: FocusAreaAction::Add, default_severity: DdSeverity::P1Major, legal_basis: vec!["排污许可管理条例".into()] },
                DdFocusArea { name: "土壤污染(工业用地/搬迁场地历史责任)".into(), action: FocusAreaAction::Add, default_severity: DdSeverity::P1Major, legal_basis: vec!["《土壤污染防治法》".into()] },
                DdFocusArea { name: "环保处罚与限产记录(行政处罚/督察)".into(), action: FocusAreaAction::Add, default_severity: DdSeverity::P2Moderate, legal_basis: vec![] },
                DdFocusArea { name: "安全生产(高危行业许可/事故历史)".into(), action: FocusAreaAction::Add, default_severity: DdSeverity::P0Veto, legal_basis: vec!["安全生产法".into()] },
                DdFocusArea { name: "双碳政策敞口(能耗双控/高耗能产能风险)".into(), action: FocusAreaAction::Add, default_severity: DdSeverity::P2Moderate, legal_basis: vec![] },
            ],
            primary_legal_basis: vec!["《环境保护法》".into(), "《土壤污染防治法》".into(), "排污许可管理条例".into(), "安全生产法".into()],
            citation_format: "法律名称 + 条款号".into(),
            has_p0_veto: true,
        },
    ]
}

/// Find a DD agent config by domain.
/// Returns None if no config exists for the given domain.
pub fn dd_config_for_domain(domain: DdAgentDomain) -> Option<DdAgentConfig> {
    dd_agent_configs().into_iter().find(|c| c.domain == domain)
}

/// Parse a DD domain from a string (e.g., "legal", "finance", "regulatory").
/// Case-insensitive. Returns None if the string doesn't match a known domain.
pub fn dd_domain_from_str(s: &str) -> Option<DdAgentDomain> {
    match s.to_lowercase().as_str() {
        "legal" | "法律" => Some(DdAgentDomain::Legal),
        "finance" | "财务" => Some(DdAgentDomain::Finance),
        "commercial" | "商业" => Some(DdAgentDomain::Commercial),
        "product_tech" | "producttech" | "产品技术" => Some(DdAgentDomain::ProductTech),
        "cybersecurity" | "网络安全" => Some(DdAgentDomain::Cybersecurity),
        "hr" | "人力" => Some(DdAgentDomain::Hr),
        "tax" | "税务" => Some(DdAgentDomain::Tax),
        "regulatory" | "监管合规" => Some(DdAgentDomain::Regulatory),
        "esg" => Some(DdAgentDomain::Esg),
        _ => None,
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Store traits (shared between pacgate-agent and pacgate-docx)
// ─────────────────────────────────────────────────────────────────────────────

use async_trait::async_trait;

/// Document storage trait — implemented by `FsDocumentStore` in `pacgate-docx`.
#[async_trait]
pub trait DocumentStore: Send + Sync {
    async fn matter_for_document(&self, _id: &DocumentId) -> Result<Option<MatterId>> {
        Ok(None)
    }
    async fn read(&self, id: &DocumentId) -> Result<String>;
    async fn read_version(&self, id: &DocumentId, version: u32) -> Result<String>;
    async fn list_for_matter(&self, matter_id: &MatterId) -> Result<Vec<Document>>;
    async fn find_in(&self, id: &DocumentId, query: &str) -> Result<Vec<FindResult>>;
    async fn create_from_structure(
        &self,
        matter_id: &MatterId,
        filename: &str,
        structure: &serde_json::Value,
    ) -> Result<Document>;
    async fn apply_edit(
        &self,
        id: &DocumentId,
        find: &str,
        replace: &str,
        ctx_before: Option<&str>,
        ctx_after: Option<&str>,
    ) -> Result<Document>;
    async fn replicate(&self, id: &DocumentId, count: u32) -> Result<Vec<Document>>;
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FindResult {
    pub page: u32,
    pub context: String,
    pub match_start: usize,
    pub match_len: usize,
}

/// Workflow store trait.
#[async_trait]
pub trait WorkflowStore: Send + Sync {
    async fn get_prompt(&self, workflow_id: &str) -> Result<String>;
}

/// KB store trait.
#[async_trait]
pub trait KbStore: Send + Sync {
    async fn search(&self, matter_id: &MatterId, query: &str, top_k: u32) -> Result<Vec<KbChunk>>;

    /// The full SANITISED text of one document, or `None` when there is none.
    ///
    /// Added 2026-11-03 because the agent tools were reading `documents.storage_path`
    /// (the client original) while `kb_chunks` held the redaction. Returning `None`
    /// rather than the original is deliberate: the caller must decide to refuse, so
    /// an unredacted body can never be served by accident.
    async fn sanitised_text(&self, document_id: &DocumentId) -> Result<Option<String>>;
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KbChunk {
    pub score: f32,
    pub document_id: DocumentId,
    pub page: u32,
    pub text: String,
}

// ─────────────────────────────────────────────────────────────────────────────
// Error types
// ─────────────────────────────────────────────────────────────────────────────

use thiserror::Error;

#[derive(Debug, Error)]
pub enum PacgateError {
    #[error("document not found: {id}")]
    DocumentNotFound { id: String },

    #[error("matter not found: {id}")]
    MatterNotFound { id: String },

    #[error("tool not found: {name}")]
    ToolNotFound { name: String },

    #[error("LLM error: {0}")]
    LlmError(String),

    #[error("DOCX error: {0}")]
    DocxError(String),

    #[error("storage error: {0}")]
    StorageError(String),

    #[error("auth error: {0}")]
    AuthError(String),

    #[error("tenant error: {0}")]
    TenantError(String),

    #[error("search error: {0}")]
    SearchError(String),

    #[error("validation error: {0}")]
    ValidationError(String),

    #[error("serialization error: {0}")]
    SerializationError(#[from] serde_json::Error),

    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

pub type Result<T, E = PacgateError> = std::result::Result<T, E>;

#[cfg(test)]
mod model_config_tests {
    use super::*;

    #[test]
    fn default_local_uses_localhost() {
        let configs = ModelConfig::default_local();
        assert_eq!(configs.len(), 3);
        for cfg in &configs {
            match &cfg.provider {
                LlmProvider::Ollama { base_url } => {
                    assert_eq!(base_url, "http://localhost:11434");
                }
                other => panic!("unexpected provider: {other:?}"),
            }
        }
    }

    #[test]
    fn default_local_with_base_url_propagates_to_all_tiers() {
        let base = "http://host.docker.internal:11434";
        let configs = ModelConfig::default_local_with_base_url(base);
        assert_eq!(configs.len(), 3);

        let tiers: Vec<_> = configs.iter().map(|c| c.tier).collect();
        assert_eq!(tiers, vec![LlmTier::Main, LlmTier::Mid, LlmTier::Low]);

        for cfg in &configs {
            match &cfg.provider {
                LlmProvider::Ollama { base_url } => {
                    assert_eq!(base_url, base, "tier {:?} must carry the explicit base url", cfg.tier);
                }
                other => panic!("unexpected provider: {other:?}"),
            }
        }
    }

    #[test]
    fn default_local_delegates_with_default_url() {
        // Both constructors must produce identical configs for the default URL.
        let a = ModelConfig::default_local();
        let b = ModelConfig::default_local_with_base_url("http://localhost:11434");
        assert_eq!(
            serde_json::to_string(&a).unwrap(),
            serde_json::to_string(&b).unwrap()
        );
    }

    fn tag_of(cfg: &ModelConfig) -> &str {
        &cfg.model_name
    }

    #[test]
    fn explicit_tags_fill_each_tier() {
        let configs = ModelConfig::default_local_with_base_url_and_tags(
            "http://localhost:11434",
            "main-tag",
            "mid-tag",
            "low-tag",
        );
        assert_eq!(configs.len(), 3);
        assert_eq!(configs[0].tier, LlmTier::Main);
        assert_eq!(tag_of(&configs[0]), "main-tag");
        assert_eq!(configs[1].tier, LlmTier::Mid);
        assert_eq!(tag_of(&configs[1]), "mid-tag");
        assert_eq!(configs[2].tier, LlmTier::Low);
        assert_eq!(tag_of(&configs[2]), "low-tag");
    }

    #[test]
    fn blank_tag_falls_back_rather_than_sending_an_empty_model_name() {
        // The failure this prevents: an operator sets PACGATE_MODEL_MID="" to "clear"
        // it, and Ollama receives an empty model name and 404s with an error far less
        // obvious than a wrong tag would produce.
        let configs = ModelConfig::default_local_with_base_url_and_tags(
            "http://localhost:11434",
            "   ",
            "",
            "\t",
        );
        assert_eq!(tag_of(&configs[0]), ModelConfig::DEFAULT_MAIN_TAG);
        assert_eq!(tag_of(&configs[1]), ModelConfig::DEFAULT_MID_TAG);
        assert_eq!(tag_of(&configs[2]), ModelConfig::DEFAULT_LOW_TAG);
    }

    #[test]
    fn blank_tag_is_trimmed_not_merely_checked() {
        // A whitespace-padded tag would otherwise be sent verbatim and 404.
        let configs = ModelConfig::default_local_with_base_url_and_tags(
            "http://localhost:11434",
            "  spaced-tag  ",
            "mid",
            "low",
        );
        assert_eq!(tag_of(&configs[0]), "spaced-tag");
    }

    #[test]
    fn tier_completion_settings_do_not_move_with_the_tag() {
        // Only the tag is configurable; a Low tier must stay short and warmer no
        // matter which model fills it, or the override quietly changes behaviour.
        let configs = ModelConfig::default_local_with_base_url_and_tags(
            "http://localhost:11434",
            "m",
            "d",
            "l",
        );
        assert_eq!(configs[0].max_tokens, 16384);
        assert_eq!(configs[1].max_tokens, 8192);
        assert_eq!(configs[2].max_tokens, 4096);
        assert!(configs[2].temperature > configs[0].temperature);
    }

    #[test]
    fn local_model_roster_offers_all_cloud_picker_models_and_fitting_local_defaults() {
        let tags: Vec<&str> = ModelConfig::local_model_roster()
            .iter()
            .map(|(tag, _)| *tag)
            .collect();
        for expected in [
            "inkling-2-small:cloud",
            "deepseek-v4.1-flash:1214-cloud",
            "glm-5.4:cloud",
            "kimi-k3.2-flash:cloud",
            "minimax-m3.1-flash:cloud",
            "nemotron-3.5-bolt:e4b-q8_0",
        ] {
            assert!(tags.contains(&expected), "roster missing {expected}: {tags:?}");
        }
        for over_cap in ["ornith-1.5:35b", "nemotron-3.5-lightning:30b-a3b", "qwen4:35b-a3b"] {
            assert!(!tags.contains(&over_cap), "over-cap tag {over_cap} must not be suggested on 16 GB AIPCs");
        }
    }

    #[test]
    fn defaults_are_not_the_tags_that_404ed() {
        // Regression guard for the original defect: these three were applied
        // unconditionally and all three returned HTTP 404 on a live Ollama, taking
        // down every workflow run. They must not come back.
        for stale in ["nemotron3:33b", "qwen3.6:27b", "qwen3.5:9b"] {
            assert_ne!(ModelConfig::DEFAULT_MAIN_TAG, stale);
            assert_ne!(ModelConfig::DEFAULT_MID_TAG, stale);
            assert_ne!(ModelConfig::DEFAULT_LOW_TAG, stale);
        }
    }

    #[test]
    fn tenant_config_deserializes_model_overrides() {
        let json = r#"{
            "model_overrides": [
                {"tier": "main", "provider": {"ollama": {"base_url": "http://host.docker.internal:11434"}},
                 "model_name": "gemma4:12b-it-qat", "max_tokens": 8192, "temperature": 0.1}
            ]
        }"#;
        let config: TenantConfig = serde_json::from_str(json).unwrap();
        assert_eq!(config.model_overrides.len(), 1);
        assert_eq!(config.model_overrides[0].model_name, "gemma4:12b-it-qat");
    }

    #[test]
    fn tenant_config_defaults_when_empty() {
        let config: TenantConfig = serde_json::from_str("{}").unwrap();
        assert!(config.model_overrides.is_empty());
    }
}

#[cfg(test)]
mod document_format_tests {
    use super::DocumentFormat;

    /// The `documents.format` column holds storage keys, not serde spellings.
    /// The bug this pins: the key->variant mapping was duplicated, so the raster
    /// formats were added to one copy and missed in the other, and a `.png`
    /// resolved to `Txt` - which hands binary bytes to the UTF-8 text lane.
    #[test]
    fn storage_keys_map_to_their_own_variant() {
        let cases = [
            ("docx", DocumentFormat::Docx),
            ("pdf", DocumentFormat::Pdf),
            ("txt", DocumentFormat::Txt),
            ("markdown", DocumentFormat::Markdown),
            ("xlsx", DocumentFormat::Xlsx),
            ("pptx", DocumentFormat::Pptx),
            ("html", DocumentFormat::Html),
            ("png", DocumentFormat::ImagePng),
            ("jpeg", DocumentFormat::ImageJpeg),
            ("tiff", DocumentFormat::ImageTiff),
            ("bmp", DocumentFormat::ImageBmp),
            ("webp", DocumentFormat::ImageWebp),
        ];
        for (key, expected) in cases {
            assert_eq!(
                DocumentFormat::from_storage_key(key),
                expected,
                "storage key {key:?} must not fall through to another variant"
            );
        }
    }

    #[test]
    fn unknown_storage_key_falls_back_to_txt() {
        assert_eq!(
            DocumentFormat::from_storage_key("doc"),
            DocumentFormat::Txt,
            "a legacy key is not silently reinterpreted as an image"
        );
    }
}
