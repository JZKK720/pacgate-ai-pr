#!/usr/bin/env python3
"""Local structural checks and human review reminders for quotation drafts."""
import argparse
import re
import sys
from pathlib import Path
from zipfile import BadZipFile, ZipFile

from xml.etree import ElementTree as etree

FIRM = "北京市百宸律师事务所"
PLACEHOLDER = re.compile(r"\{\{[^{}]+\}\}|\[律师事务所全称\]|\bXXX+\b|待填写", re.I)
PENDING = re.compile(
    r"待\s*(?:确认|核实|补充|定|明确|核准|完善|协商|审核)|尚?未(?:经)?(?:确认|核准|确定)"
    r"|另行(?:确认|协商确定)|建议方案|仅供测试|虚构示例|测试稿|测试版|草稿|仅供内部讨论|需确认|待审稿|征求意见稿|\b(?:TBD|TBC|TODO)\b", re.I
)
TERMS = re.compile(
    r"税|有效期|工作日|\d+\s*[天日周月年%％]|团队|律师|人员|期限|交付|报价|费用|付款|支付|元|折扣|优惠"
)
TOPICS = {
    "服务范围或工作内容": ("服务范围", "服务内容", "工作内容"),
    "报价或费用": ("报价", "费用", "律师服务费"),
    "付款安排": ("付款", "支付"),
    "报价有效期": ("有效期",),
    "范围边界或另行费用": ("不包含", "另行", "范围假设", "范围说明"),
    "正式委托合同": ("委托合同", "委托协议"),
}


def read_docx(path):
    if not path.is_file():
        raise FileNotFoundError("文件不存在")
    with ZipFile(path) as archive:
        if archive.testzip():
            raise BadZipFile("DOCX 压缩包损坏")
        parts = [name for name in archive.namelist()
                 if re.fullmatch(r"word/(?:document|header[^/]*|footer[^/]*)\.xml", name)]
        if "word/document.xml" not in parts:
            raise ValueError("缺少 Word 正文")
        roots = {name: etree.fromstring(archive.read(name)) for name in parts}
    lines = tuple("".join(t.text or "" for t in p.findall(".//{*}t")).strip()
                  for root in roots.values() for p in root.findall(".//{*}p"))
    logo = any(root.find(".//{*}drawing") is not None or root.find(".//{*}pict") is not None
               for name, root in roots.items() if name.startswith("word/header"))
    return lines, logo


def basic_errors(args, text, logo):
    if args.client.strip() not in text or not args.client.strip():
        yield "未找到客户法定全称"
    if args.firm.strip() not in text or not args.firm.strip():
        yield "未找到正式服务机构名称"
    if args.product and args.client.strip() == args.product.strip():
        yield "客户名称与产品/品牌名称相同，请重新核对主体"
    if not logo:
        yield "页眉中未检测到 Logo 图片"
    if PLACEHOLDER.search(text):
        yield "存在未处理占位符"


def review(args, lines, logo):
    text = "\n".join(lines)
    errors = list(basic_errors(args, text, logo))
    warnings = [f"未检测到{label}" for label, terms in TOPICS.items()
                if not any(term in text for term in terms)]
    if args.product and args.product not in text:
        warnings.append("未找到产品/品牌名称")
    print(f"模式 {args.mode}。以下仅供本地核对，脚本无法验证授权、金额或实际版式。")
    for line in dict.fromkeys(lines):
        if PENDING.search(line):
            warnings.append(f"待确认或草稿标记：{line}")
        elif TERMS.search(line):
            print(f"复核项：{line}")
    if args.mode == "final":
        if not args.terms_confirmed:
            errors.append("缺少商务条件核准声明。请逐项核对用户确认记录。")
        if warnings:
            errors.append("正式稿仍有待处理事项")
    for error in errors:
        print(f"ERROR: {error}")
    for warning in warnings:
        print(f"WARN: {warning}")
    if errors:
        return 1
    if args.mode == "final":
        print("PASS: 正式稿文本检查通过，仍须人工审签。")
    else:
        print("草稿检查完成，仅供内部复核，不表示可以外发。")
    return 0


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("docx", type=Path)
    parser.add_argument("--client", required=True)
    parser.add_argument("--product")
    parser.add_argument("--firm", default=FIRM)
    parser.add_argument("--mode", choices=("draft", "test", "final"), default="draft")
    parser.add_argument("--terms-confirmed", action="store_true",
                        help="仅在用户已核准实际商务条件且已逐一核对后使用")
    args = parser.parse_args()
    try:
        lines, logo = read_docx(args.docx)
    except (OSError, BadZipFile, KeyError, ValueError,
            etree.ParseError, RuntimeError) as exc:
        print(f"ERROR: 无法读取 DOCX：{exc}")
        return 2
    return review(args, lines, logo)


if __name__ == "__main__":
    sys.exit(main())
