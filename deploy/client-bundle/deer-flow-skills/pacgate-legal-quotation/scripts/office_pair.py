"""Build a private Word and HTML pair. Existing output names are never reused."""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile


def office(*args, **kwargs):
    return subprocess.run(["officecli", *args], check=True, **kwargs)


def build_pair(template, operations, output):
    output = Path(output)
    if output.suffix.lower() != ".docx" or not operations:
        raise ValueError("需要 .docx 输出和非空排版操作")
    dest = output.parent
    preview = output.with_suffix(".html")
    dest.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=dest) as tmp:
        work = Path(tmp)
        doc = work / output.name
        shutil.copyfile(template, doc)
        batch = work / "operations.json"
        batch.write_text(json.dumps(operations, ensure_ascii=False), encoding="utf-8")
        result = office("batch", doc, "--input", batch, "--json", stdout=subprocess.PIPE)
        receipt = json.loads(result.stdout)
        summary = receipt["data"]["summary"]
        if not receipt["success"] or summary["succeeded"] != len(operations):
            raise ValueError("OfficeCLI 未完整执行排版批次")
        if any(item.get("warnings") for item in receipt["data"]["results"]):
            raise ValueError("OfficeCLI 返回属性警告，请复核批次")
        office("validate", doc)
        html = work / preview.name
        with html.open("wb") as stream:
            office("view", doc, "html", stdout=stream)
        if b"</html>" not in html.read_bytes().lower():
            raise ValueError("OfficeCLI 未返回完整 HTML")
        # Reserve both names exclusively before exposing either artifact to the host.
        os.link(doc, output)
        try:
            os.link(html, preview)
        except BaseException:
            output.unlink()
            raise
    return output, preview


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("template", type=Path)
    parser.add_argument("batch", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    print(*build_pair(args.template, json.loads(args.batch.read_text()), args.output), sep="\n")
