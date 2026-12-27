#!/usr/bin/env python3
"""Generate a narrative-style PacGate/Baichen legal feasibility analysis report DOCX.

Unlike generate_baichen_legal_docx.py (memo / issue-matrix schemas), this script
renders a chapter-based narrative report (章节式可行性分析报告), following the
firm's feasibility-report format: cover, info table, 重要说明, numbered chapters
with narrative body / bullets / tables, 免责声明 and firm signature.

Input JSON schema:
{
  "title": "法律可行性分析报告",
  "subtitle": "……",
  "subtitle_en": "……",            # optional
  "date": "示例日期",
  "info_rows": [["委托方", "..."], ...],
  "important_notes": ["...", ...],
  "chapters": [
    {"heading": "一、……", "blocks": [
      {"type": "section",    "text": "1.1 ……"},
      {"type": "subsection", "text": "（一）……"},
      {"type": "body",       "text": "……"},
      {"type": "bullet",     "text": "……"},
      {"type": "callout",    "text": "【核心结论】……"},
      {"type": "table", "headers": [...], "rows": [[...]], "widths": [...], "profile": "detail"}
    ]}
  ],
  "disclaimer": "……",
  "signature": ["北京市百宸律师事务所", "Pacgate Law Group", "示例日期"]
}
"""
from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from generate_baichen_legal_docx import (  # noqa: E402
    DETAIL_TABLE_WIDTH,
    INFO_TABLE_WIDTH,
    make_bullet_paragraph,
    make_paragraph,
    make_table,
    page_break_paragraph,
    render_to_docx,
    SUBTITLE_GRAY,
)


def render_feasibility_report(data: dict) -> list:
    els: list = []

    # ---- Cover ----
    els.append(make_paragraph("", spacing_after=140, line=None))
    els.append(make_paragraph(data.get("title", "法律可行性分析报告"), align="center", bold=True, font_size_pt=18, spacing_after=140, line=None))
    if data.get("subtitle"):
        els.append(make_paragraph(data["subtitle"], align="center", bold=True, font_size_pt=15, spacing_after=100, line=None))
    if data.get("subtitle_en"):
        els.append(make_paragraph(data["subtitle_en"], align="center", font_size_pt=11, spacing_after=160, line=None, color=SUBTITLE_GRAY))
    if data.get("date"):
        els.append(make_paragraph(data["date"], align="center", font_size_pt=12, spacing_after=220, line=None))

    # ---- Info table ----
    info_rows = data.get("info_rows") or []
    if info_rows:
        els.append(
            make_table(
                ["项目", "内容"],
                [list(r) for r in info_rows],
                column_widths=[1700, INFO_TABLE_WIDTH - 1700],
                table_width=INFO_TABLE_WIDTH,
                table_profile="info",
            )
        )
        els.append(make_paragraph("", spacing_after=160, line=None))

    # 封面独立成页：正式报告的标题页不应与正文同页。
    els.append(page_break_paragraph())

    # ---- 重要说明 ----
    notes = data.get("important_notes") or []
    if notes:
        els.append(make_paragraph("【重要说明】", bold=True, font_size_pt=12, spacing_before=120, spacing_after=80, keep_next=True))
        for n in notes:
            els.append(make_paragraph(n, font_size_pt=12, spacing_after=80, line=340))

    # ---- Chapters ----
    for ch in data.get("chapters", []):
        els.append(make_paragraph(ch.get("heading", ""), bold=True, font_size_pt=14, spacing_before=360, spacing_after=160, keep_next=True))
        for blk in ch.get("blocks", []):
            btype = blk.get("type")
            if btype == "section":
                els.append(make_paragraph(blk["text"], bold=True, font_size_pt=13, spacing_before=260, spacing_after=120, keep_next=True))
            elif btype == "subsection":
                els.append(make_paragraph(blk["text"], bold=True, font_size_pt=12, spacing_before=180, spacing_after=100, keep_next=True))
            elif btype == "body":
                els.append(make_paragraph(blk["text"], font_size_pt=12, spacing_after=100, line=340, first_line_chars=200))
            elif btype == "bullet":
                els.append(make_bullet_paragraph(blk["text"]))
            elif btype == "callout":
                els.append(make_paragraph(blk["text"], bold=True, font_size_pt=12, spacing_before=140, spacing_after=140, line=340))
            elif btype == "table":
                els.append(
                    make_table(
                        blk["headers"],
                        blk["rows"],
                        column_widths=blk.get("widths"),
                        table_width=DETAIL_TABLE_WIDTH,
                        table_profile=blk.get("profile", "detail"),
                    )
                )
                els.append(make_paragraph("", spacing_after=100, line=None))

            else:
                raise ValueError(f"无法识别的段落类型 {btype!r}")

    # ---- 免责声明与落款 ----
    if data.get("disclaimer"):
        els.append(make_paragraph("【免责声明】", bold=True, font_size_pt=12, spacing_before=280, spacing_after=80, keep_next=True))
        els.append(make_paragraph(data["disclaimer"], font_size_pt=12, spacing_after=160, line=340))
    sig = data.get("signature") or []
    if sig:
        for i, line in enumerate(sig):
            els.append(make_paragraph(line, align="right", font_size_pt=12, spacing_after=40 if i < len(sig) - 1 else 0, line=None))

    return els


def main():
    parser = argparse.ArgumentParser(description="Generate a narrative Baichen feasibility analysis report DOCX.")
    parser.add_argument("--input", required=True, help="Path to JSON payload")
    parser.add_argument("--output", required=True, help="Path to output .docx file")
    parser.add_argument(
        "--base-template",
        default=str(Path(__file__).resolve().parents[1] / "assets" / "baichen-templates" / "header-footer-template.docx"),
        help="Base DOCX template with PacGate/Baichen header and footer",
    )
    args = parser.parse_args()

    payload = json.loads(Path(args.input).read_text(encoding="utf-8"))
    output = Path(args.output)
    output.parent.mkdir(parents=True, exist_ok=True)
    render_to_docx(Path(args.base_template), output, render_feasibility_report(payload))
    print(output)


if __name__ == "__main__":
    main()
