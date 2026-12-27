# Baichen / PacGate DOCX Output

This reference describes the high-quality Word output chain for PacGate/Baichen-style legal documents.

## Purpose

Use the generator when you need:
- Internal legal review reports
- External issue lists or comments matrices
- Branded DOCX output that preserves the firm's header, footer, font system, and formal appearance better than plain HTML conversion

## Assets

These assets are bundled in:
- `assets/baichen-templates/header-footer-template.docx`
- `references/排版规范.md`

## Style Rules Confirmed From Firm Materials

- Chinese font: `宋体`
- English font: `Times New Roman`
- Default body size: `12 pt`
- Default font color: black
- Use firm logo and firm footer in formal documents
- Use Office-compatible output, not WPS-oriented formatting

## Generator Script

Script path:

`scripts/generate_baichen_legal_docx.py`

## Supported Output Types

### 1. Internal review report

Use:

```bash
python3 scripts/generate_baichen_legal_docx.py \
  --template internal-review \
  --input scripts/examples/internal_review_report.sample.json \
  --output internal-review.docx
```

### 2. External issues matrix

Use:

```bash
python3 scripts/generate_baichen_legal_docx.py \
  --template external-matrix \
  --input scripts/examples/external_issues_matrix.sample.json \
  --output external-matrix.docx
```

## Style Profiles

The generator also supports reusable visual profiles:

- `internal-review`
- `external-matrix`
- `case-analysis`

Example:

```bash
python3 scripts/generate_baichen_legal_docx.py \
  --template internal-review \
  --style-profile case-analysis \
  --input scripts/examples/internal_review_report.sample.json \
  --output internal-review-case-analysis-style.docx
```

Use this when you want to keep the same content schema but borrow a different PacGate visual rhythm.

## Table Profiles

The generator now separates document-level profiles from table-level profiles.

Current built-in table profiles:

- `info`
- `summary`
- `key-findings`
- `detail`
- `issue-matrix`

This matters because internal review reports and external comments matrices should not share exactly the same table density or emphasis.

## JSON Input Notes

The generator expects structured JSON rather than free text.

For internal review:
- `matter_name`
- `counterparty_or_owner`
- `document_scope`
- `review_context`
- optional review_position (review perspective, defaults to review_context or 待确认)
- `review_date`
- `confidence_level`
- `overall_recommendation`
- `overall_risk_rating`
- `key_blockers`
- Optional business_timeline (plain text). Omit or leave blank to skip the section and renumber subsequent headings.
- key_findings[] accepts strings or objects such as {"finding":"范围未确定","risk":"中"}. Only include confirmed ratings. If all ratings are absent, omit the column. Mixed entries without a rating display an em dash.
- `clause_or_control_review[]`
- optional `privacy_notes{}`
- `escalation_analysis{}`
- `recommended_next_steps[]`
- `drafting_notes{}`
- `internal_warning`

For external matrix:
- `matter_name`
- `recipient_name`
- `comments[]`
- optional `additional_notes[]`
- optional `closing`
- `sending_warning (internal only, excluded from output)`

## 本机工作流

保持原 JSON 结构。使用 SKILL.md 中对应命令，脚本将材料组装成 OfficeCLI batch JSON，选择器保存在文件内。OfficeCLI 在工作副本上排版，再从最终 DOCX 导出 HTML。排版输入和过程回执只留本案工作区。
