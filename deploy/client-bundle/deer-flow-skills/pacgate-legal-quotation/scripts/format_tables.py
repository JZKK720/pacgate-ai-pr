"""Set pagination on a working copy with OfficeCLI, then export its preview."""
import argparse
from pathlib import Path
from xml.etree import ElementTree
from zipfile import ZipFile

from office_pair import build_pair


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("source", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--headers", type=int, nargs="+", default=[])
    args = parser.parse_args()
    with ZipFile(args.source) as archive:
        root = ElementTree.fromstring(archive.read("word/document.xml"))
    tables = root.findall("./{*}body/{*}tbl")
    if any(i < 1 or i > len(tables) for i in args.headers):
        parser.error("表格编号超出正文表格范围")
    operations = []
    for i, table in enumerate(tables, 1):
        for j, row in enumerate(table.findall("{*}tr"), 1):
            cells = ["\n".join("".join(p.itertext()) for p in cell.findall("{*}p"))
                     for cell in row.findall("{*}tc")]
            long_row = any(len(text) > 480 or text.count("\n") >= 20 for text in cells)
            props = {"cantSplit": str(not long_row).lower()}
            if j == 1 and i in args.headers:
                props["header"] = "true"
            operations.append(dict(command="set", path=f"/body/tbl[{i}]/tr[{j}]", props=props))
    if not operations:
        operations.append(dict(command="get", path="/body"))
    print(*build_pair(args.source, operations, args.output), sep="\n")


if __name__ == "__main__":
    main()
