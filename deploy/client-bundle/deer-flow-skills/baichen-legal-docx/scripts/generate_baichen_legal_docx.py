from __future__ import annotations
import argparse
import json
import sys
from pathlib import Path
from office_pair import build_pair

ACCENT_BLUE = "052643"
ACCENT_BLUE_2 = "0A3D5C"
GRID_GRAY = "AAAAAA"
LIGHT_GRAY = "F2F2F2"
ROW_GRAY = "FAFAFA"
SUBTITLE_GRAY = "595959"
RISK_RED = "891D22"
RISK_ORANGE = "B8490A"
RISK_GREEN = "1E5C30"
BODY_INDENT = 640
NOTE_INDENT = 280
TABLE_WIDTH_WIDE = 8900
INFO_TABLE_WIDTH = 8650
SUMMARY_TABLE_WIDTH = 8650
DETAIL_TABLE_WIDTH = 8750

STYLE_PROFILES = {
    "internal-review": {
        "opening_profile": "internal-review",
        "title_size": 18,
        "title_top_space": 860,
        "title_after": 105,
        "subtitle_after": 300,
        "info_table_width": INFO_TABLE_WIDTH,
        "summary_table_width": SUMMARY_TABLE_WIDTH,
        "detail_table_width": DETAIL_TABLE_WIDTH,
        "key_findings_widths": [650, 1180, 6920],
        "summary_widths": [1550, 7100],
        "info_widths": [1920, 6730],
    },
    "external-matrix": {
        "opening_profile": "external-matrix",
        "title_size": 17,
        "title_top_space": 780,
        "title_after": 95,
        "subtitle_after": 240,
        "info_table_width": 8600,
        "summary_table_width": 8600,
        "detail_table_width": 8750,
        "key_findings_widths": [650, 1180, 6920],
        "summary_widths": [1550, 7050],
        "info_widths": [1920, 6680],
    },
    "case-analysis": {
        "opening_profile": "case-analysis",
        "title_size": 19,
        "title_top_space": 900,
        "title_after": 110,
        "subtitle_after": 280,
        "info_table_width": 8650,
        "summary_table_width": 8650,
        "detail_table_width": 8750,
        "key_findings_widths": [650, 1180, 6920],
        "summary_widths": [1550, 7100],
        "info_widths": [1920, 6730],
    },
}


def get_style_profile(name: str) -> dict:
    return STYLE_PROFILES.get(name, STYLE_PROFILES["internal-review"])


def risk_color(value: str) -> str:
    mapping = {
        "RED": RISK_RED,
        "YELLOW": RISK_ORANGE,
        "GREEN": RISK_GREEN,
        "HIGH": RISK_RED,
        "MEDIUM": RISK_ORANGE,
        "LOW": RISK_GREEN,
        "高": RISK_RED,
        "中": RISK_ORANGE,
        "低": RISK_GREEN,
    }
    return mapping.get((value or "").strip().upper(), "000000")


def risk_display(value: str) -> str:
    mapping = {
        "RED": "高",
        "YELLOW": "中",
        "GREEN": "低",
        "HIGH": "高",
        "MEDIUM": "中",
        "LOW": "低",
        "高": "高",
        "中": "中",
        "低": "低",
    }
    return mapping.get((value or "").strip().upper(), value)


def make_paragraph(text="", *, runs=None, align=None, bold=False, font_size_pt=12,
                   font_east_asia="宋体", color="000000", spacing_before=0,
                   spacing_after=0, first_line_chars=0, keep_next=False, **other):
    if runs:
        text = "".join(runs)
    props = dict(text=str(text), font="Times New Roman", 
                 size=str(font_size_pt), color=color, bold=str(bold).lower(),
                 spaceBefore=f"{spacing_before/20:g}pt", spaceAfter=f"{spacing_after/20:g}pt")
    props["font.ea"] = font_east_asia
    if align:
        props["alignment"] = align
    if first_line_chars:
        props["firstLineIndent"] = "24pt"
    if keep_next:
        props["keepNext"] = "true"
    return ("paragraph", props)


def make_run(text, **style):
    return str(text)


def make_note_body(text="", **options):
    return make_paragraph(text, **options)


def make_note_title(text):
    return make_heading(text, 3)


def make_heading(text, level=2):
    return make_paragraph(text, bold=True, font_size_pt=15 if level == 2 else 13,
                          color=ACCENT_BLUE, spacing_before=180, keep_next=True)


def make_bullet_paragraph(text):
    return make_paragraph("• " + text)


def make_numbered_paragraph(index, text):
    return make_paragraph(f"{index}. {text}")


def make_body_paragraph(text, **options):
    return make_paragraph(text, **options)


def make_table(headers, rows, *, column_widths=None, **style):
    if not headers or any(len(row) != len(headers) for row in rows):
        raise ValueError("表格行列数不一致")
    return ("table", (headers, rows, column_widths))


def make_info_table(rows, *, style, header_left="项目", header_right="信息"):
    return make_table([header_left, header_right], rows, column_widths=style["info_widths"])


def page_break_paragraph():
    return ("break", None)


def render_to_docx(template_path, output_path, elements):
    from zipfile import ZipFile
    from xml.etree import ElementTree

    with ZipFile(template_path) as archive:
        body = ElementTree.fromstring(archive.read("word/document.xml")).find("{*}body")
    if body is None or any(node.tag.split("}")[-1] != "sectPr" for node in body):
        raise ValueError("生成器需要空正文的百宸信头，避免混入旧案内容")
    operations = []
    tables = 0
    new_page = False
    for kind, data in elements:
        if kind == "break":
            new_page = True
        elif kind == "paragraph":
            if new_page:
                data["pageBreakBefore"] = "true"
                new_page = False
            operations.append(dict(command="add", parent="/body", type="paragraph", props=data))
        else:
            headers, rows, widths = data
            tables += 1
            root = f"/body/tbl[{tables}]"
            props = dict(rows=str(1+len(rows)), cols=str(len(headers)))
            if widths:
                props["colwidths"] = ",".join(str(w) for w in widths)
            operations.append(dict(command="add", parent="/body", type="table", props=props))
            for r, row in enumerate([headers, *rows], 1):
                row_path = f"{root}/tr[{r}]"
                row_props = {"header": "true"} if r == 1 else {}
                if max(len(str(value)) for value in row) < 450:
                    row_props["cantSplit"] = "true"
                if row_props:
                    operations.append(dict(command="set", path=row_path, props=row_props))
                for c, value in enumerate(row, 1):
                    props = dict(text=str(value), size="11", font="Times New Roman")
                    if r == 1:
                        props.update(bold="true", shd="052643", color="FFFFFF")
                    cell = f"{row_path}/tc[{c}]"
                    operations.append(dict(command="set", path=cell, props=props))
                    operations.append(dict(command="set", path=cell+"/p[1]", props={"font.ea": "宋体"}))
    return build_pair(template_path, operations, output_path)


def make_key_findings_table(findings: list, *, style: dict) -> tuple:
    """风险列来自数据，不再按序号伪造 RED/YELLOW。

    findings 支持两种写法：纯字符串（只出「序号 / 核心问题」两列），
    或 {"finding": ..., "risk": "RED|YELLOW|GREEN|高|中|低"} 字典（出三列，缺 risk 补「—」）。
    """
    parsed: list[tuple[str, str]] = []
    for finding in findings:
        if isinstance(finding, dict):
            text = str(
                finding.get("finding")
                or finding.get("topic")
                or finding.get("text")
                or finding.get("comment")
                or ""
            ).strip()
            risk = str(finding.get("risk") or "").strip()
        else:
            text, risk = str(finding).strip(), ""
        parsed.append((text, risk))

    if any(risk for _, risk in parsed):
        rows = [[str(idx), risk or "—", text] for idx, (text, risk) in enumerate(parsed, start=1)]
        return make_table(
            ["序号", "风险", "核心问题"],
            rows,
            column_widths=style["key_findings_widths"],
            table_width=style["detail_table_width"],
            table_profile="key-findings",
        )
    rows = [[str(idx), text] for idx, (text, _) in enumerate(parsed, start=1)]
    first_col = 760
    return make_table(
        ["序号", "核心问题"],
        rows,
        column_widths=[first_col, style["detail_table_width"] - first_col],
        table_width=style["detail_table_width"],
        table_profile="summary",
    )


def make_summary_conclusion_table(data: dict, *, style: dict) -> tuple:
    rows = [
        ["核心结论", data.get("overall_recommendation", "")],
        ["优先处理", data.get("key_blockers", "")],
    ]
    return make_table(
        ["摘要结论", "内容"],
        rows,
        column_widths=style["summary_widths"],
        table_width=style["summary_table_width"],
        table_profile="summary",
    )


def chunk_list(items: list[dict], size: int) -> list[list[dict]]:
    return [items[i : i + size] for i in range(0, len(items), size)]


CN_NUMERALS = "一二三四五六七八九十"


def cn_chapter(n: int) -> str:
    """1 -> 一、12 -> 十二；超出一百回退阿拉伯数字。"""
    if 1 <= n <= 10:
        return CN_NUMERALS[n - 1]
    if 11 <= n <= 19:
        return "十" + CN_NUMERALS[n - 11]
    if 20 <= n <= 99:
        tens, ones = divmod(n, 10)
        suffix = CN_NUMERALS[ones - 1] if ones else ""
        return CN_NUMERALS[tens - 1] + "十" + suffix
    return str(n)


def or_pending(value: object) -> str:
    """空值统一落「待确认」，避免出现只有冒号没有内容的条目。"""
    if isinstance(value, bool):
        return "是" if value else "否"
    text = "" if value is None else str(value).strip()
    return text or "待确认"


def clause_group_name(index: int, chapter: int) -> str:
    return f"{chapter}.{index} 详细分析（{cn_chapter(index - 1)}）"


class NumberedSections:
    """惰性章节编号。

    只有真正输出章节标题时才占用一个序号，因此条件渲染（如 privacy_notes 为空、
    business_timeline 缺失）不会留下空号，也不会出现编号跳段。
    """

    def __init__(self) -> None:
        self._used = 0

    def peek_next_number(self) -> int:
        return self._used + 1

    def heading(self, title: str, level: int = 2) -> tuple:
        self._used += 1
        numeral = cn_chapter(self._used)
        return make_heading(f"{numeral}、{title}", level)


def build_internal_review_opening(data: dict, *, subtitle: str, style: dict) -> list[tuple]:
    overall_risk = data.get("overall_risk_rating", "")
    info_rows = [
        ("发布日期", data.get("review_date", "")),
        ("出具方", "北京市百宸律师事务所"),
        ("文件类别", subtitle),
        ("适用对象", "内部使用"),
        ("审查对象", data.get("document_scope", "")),
        ("审查立场", data.get("review_position") or data.get("review_context") or "待确认"),
        ("总体建议", data.get("overall_recommendation", "")),
        ("总体风险评级", overall_risk),
    ]
    opening = [
        make_paragraph("", spacing_before=style["title_top_space"], spacing_after=0, line=None),
        make_paragraph(data.get("matter_name", "未命名事项"), align="center", bold=True, font_east_asia="宋体", font_size_pt=style["title_size"], spacing_before=0, spacing_after=style["title_after"], line=None, color=ACCENT_BLUE),
        make_paragraph(subtitle, align="center", font_east_asia="宋体", font_size_pt=9, spacing_after=style["subtitle_after"], line=None, color=SUBTITLE_GRAY),
        make_info_table(info_rows, style=style),
        make_note_title("执行摘要"),
        make_note_body(
            f"本备忘基于当前提供文本对 {data.get('matter_name', '')} 进行内部审查。"
            f"结论上，{data.get('overall_recommendation', '')}",
        ),
        make_note_body(
            runs=[
                make_run("当前总体风险评级为 ", font_size_pt=12),
                make_run(overall_risk, bold=True, font_east_asia="宋体", font_size_pt=12, color=risk_color(overall_risk)),
                make_run("。建议优先处理：" + data.get("key_blockers", "上述关键事项") + "。", font_size_pt=12),
            ],
            spacing_after=125,
        ),
    ]
    opening.append(make_summary_conclusion_table(data, style=style))
    return opening


def build_external_matrix_opening(data: dict, *, style: dict) -> list[tuple]:
    recipient = data.get("recipient_name", "")
    matter = data.get("matter_name", "未命名事项")
    intro = f"感谢贵方提供 {matter} 的最新版本。我们已完成初步审阅，现将主要意见汇总如下："
    return [
        make_paragraph("", spacing_before=520, spacing_after=0, line=None),
        make_paragraph("问题清单 / Comments Matrix", align="center", bold=True, font_east_asia="宋体", font_size_pt=17, spacing_after=95, line=None, color=ACCENT_BLUE),
        make_paragraph(matter, align="center", font_east_asia="宋体", font_size_pt=11, spacing_after=240, line=None, color=SUBTITLE_GRAY),
        make_info_table(
            [
                ("收件人", recipient or "对方法务 / 商务联系人"),
                ("出具方", "北京市百宸律师事务所"),
                ("文件类别", "外发问题清单"),
                ("适用对象", "对方审阅 / 协商回复"),
            ],
            style=style,
        ),
        make_note_title("说明"),
        make_note_body(intro, spacing_after=80),
    ]


def build_case_analysis_opening(data: dict, *, subtitle: str, style: dict) -> list[tuple]:
    opening = build_internal_review_opening(data, subtitle=subtitle, style=style)
    if len(opening) >= 3:
        opening[2] = make_paragraph("案例分析", align="center", font_east_asia="宋体", font_size_pt=9, spacing_after=style["subtitle_after"], line=None, color=SUBTITLE_GRAY)
    return opening


def build_opening(data: dict, *, subtitle: str, style: dict) -> list[tuple]:
    profile = style.get("opening_profile", "internal-review")
    if profile == "external-matrix":
        return build_external_matrix_opening(data, style=style)
    if profile == "case-analysis":
        return build_case_analysis_opening(data, subtitle=subtitle, style=style)
    return build_internal_review_opening(data, subtitle=subtitle, style=style)


def render_internal_review(data: dict, *, style: dict) -> list[tuple]:
    parts = build_opening(data, subtitle="内部审查备忘", style=style)
    sections = NumberedSections()
    section_heading = sections.heading

    first_heading = section_heading("基本信息")
    parts.extend(
        [
            first_heading,
            make_info_table(
                [
                    ("事项名称", data.get("matter_name", "")),
                    ("相对方 / 业务负责人", data.get("counterparty_or_owner", "")),
                    ("审查对象", data.get("document_scope", "")),
                    ("审查背景", data.get("review_context", "")),
                    ("审查日期", data.get("review_date", "")),
                    ("置信度", data.get("confidence_level", "")),
                ],
                style=style,
                header_left="基本信息项目",
                header_right="详情",
            ),
            section_heading("核心发现"),
        ]
    )
    key_findings = data.get("key_findings", [])
    if key_findings:
        parts.append(make_key_findings_table(key_findings, style=style))
    else:
        parts.append(make_body_paragraph("本备忘未记录核心发现，待补充。", spacing_after=80))

    business_timeline = str(data.get("business_timeline") or "").strip()
    if business_timeline:
        parts.extend(
            [
                section_heading("业务时间表"),
                make_body_paragraph(business_timeline, spacing_after=80),
            ]
        )

    clause_items = data.get("clause_or_control_review") or []
    if clause_items:
        clause_section = sections.peek_next_number()
        parts.append(section_heading("逐项法律问题分析"))
        overview_rows = [
            [
                item.get("topic", ""),
                item.get("risk", ""),
                item.get("suggested_action", ""),
            ]
            for item in clause_items
        ]
        parts.append(make_heading(f"{clause_section}.1 条款风险概览", 3))
        parts.append(
            make_table(
                ["分析事项", "风险", "建议/路径"],
                overview_rows,
                column_widths=[2180, 1180, 5540],
                table_width=style["detail_table_width"],
                table_profile="detail",
            )
        )
        for idx, group in enumerate(chunk_list(clause_items, 4), start=2):
            detailed_rows = [
                [
                    item.get("topic", ""),
                    item.get("risk", ""),
                    item.get("current_position", ""),
                    item.get("suggested_action", ""),
                    item.get("notes", ""),
                ]
                for item in group
            ]
            parts.append(make_heading(clause_group_name(idx, clause_section), 3))
            parts.append(
                make_table(
                    ["分析事项", "风险", "现状/背景", "建议/路径", "备注"],
                    detailed_rows,
                    column_widths=[1500, 1180, 2060, 2290, 1870],
                    table_width=style["detail_table_width"],
                    table_profile="detail",
                )
            )

    privacy = data.get("privacy_notes") or {}
    if any(v is not None and str(v).strip() for v in privacy.values()):
        parts.extend(
            [
                section_heading("数据合规与内地法专项说明"),
                make_bullet_paragraph(f"个人信息涉及情况：{or_pending(privacy.get('pi_status'))}"),
                make_bullet_paragraph(f"敏感个人信息涉及情况：{or_pending(privacy.get('spi_status'))}"),
                make_bullet_paragraph(f"中国法专项问题：{or_pending(privacy.get('china_issues'))}"),
                make_bullet_paragraph(f"出境判断：{or_pending(privacy.get('outbound_transfer_view'))}"),
                make_bullet_paragraph(f"DPA / 附件状态：{or_pending(privacy.get('dpa_status'))}"),
            ]
        )

    escalation = data.get("escalation_analysis") or {}
    parts.extend(
        [
            section_heading("升级事项与缺失信息"),
            make_bullet_paragraph(f"是否需要升级：{or_pending(escalation.get('escalation_required'))}"),
            make_bullet_paragraph(f"升级责任人：{or_pending(escalation.get('escalation_owner'))}"),
            make_bullet_paragraph(f"升级原因：{or_pending(escalation.get('escalation_reason'))}"),
            make_bullet_paragraph(f"可能改变判断的缺失事实：{or_pending(escalation.get('missing_facts'))}"),
            section_heading("建议的下一步"),
        ]
    )
    next_steps = data.get("recommended_next_steps", [])
    if not next_steps:
        parts.append(make_bullet_paragraph("待确认"))
    for i, step in enumerate(next_steps, start=1):
        parts.append(make_numbered_paragraph(i, step))

    drafting = data.get("drafting_notes") or {}
    parts.extend(
        [
            section_heading("关键立场与底线"),
            make_bullet_paragraph(f"备选方案：{or_pending(drafting.get('fallback_positions'))}"),
            make_bullet_paragraph(f"可让步事项：{or_pending(drafting.get('concessions'))}"),
            make_bullet_paragraph(f"不可让渡底线：{or_pending(drafting.get('hold_points'))}"),
            section_heading("内部使用提醒"),
            make_body_paragraph(or_pending(data.get("internal_warning")), spacing_after=80),
        ]
    )
    return parts


def render_external_matrix(data: dict, *, style: dict) -> list[tuple]:
    parts = build_opening(data, subtitle="问题清单 / Comments Matrix", style=style)
    rows = []
    for item in data.get("comments", []):
        rows.append(
            [
                item.get("topic", ""),
                item.get("comment", ""),
                item.get("requested_change", ""),
                item.get("priority", ""),
            ]
        )
    if rows:
        parts.append(
            make_table(
                ["事项", "我们的意见", "请求修改", "优先级"],
                rows,
                column_widths=[1400, 3150, 3150, 1050],
                table_width=style["detail_table_width"],
                table_profile="issue-matrix",
            )
        )
    if data.get("additional_notes"):
        parts.append(make_heading("补充说明", 2))
        for note in data["additional_notes"]:
            parts.append(make_bullet_paragraph(note))
    parts.append(
        make_body_paragraph(
            data.get("closing", "如需，我们可在电话会议中进一步讨论上述事项。"),
            spacing_before=180,
            spacing_after=120,
            left_indent=480,
        )
    )
    if data.get("sending_warning"):
        print("内部提示（未写入外发文件）：请核对发送注意事项。", file=sys.stderr)
    return parts


def main():
    parser = argparse.ArgumentParser(description="Generate PacGate/Baichen-style legal DOCX files.")
    parser.add_argument("--template", choices=["internal-review", "external-matrix"], required=True)
    parser.add_argument(
        "--style-profile",
        choices=["internal-review", "external-matrix", "case-analysis"],
        help="Optional style profile. Defaults to the same value as --template.",
    )
    parser.add_argument("--input", required=True, help="Path to JSON payload")
    parser.add_argument("--output", required=True, help="Path to output .docx file")
    parser.add_argument(
        "--base-template",
        default=str(Path(__file__).resolve().parents[1] / "assets" / "baichen-templates" / "header-footer-template.docx"),
        help="Base DOCX template with PacGate/Baichen header and footer",
    )
    args = parser.parse_args()

    payload = json.loads(Path(args.input).read_text(encoding="utf-8"))
    base_template = Path(args.base_template)
    output = Path(args.output)
    output.parent.mkdir(parents=True, exist_ok=True)
    if args.style_profile and args.style_profile != args.template and not (args.template == "internal-review" and args.style_profile == "case-analysis"):
        parser.error("请使用与文档类型匹配的样式，案例分析仅用于内部审查。")
    style = get_style_profile(args.style_profile or args.template)

    if args.template == "internal-review":
        elements = render_internal_review(payload, style=style)
    else:
        elements = render_external_matrix(payload, style=style)

    render_to_docx(base_template, output, elements)
    print(output)


if __name__ == "__main__":
    main()
