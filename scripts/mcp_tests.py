"""仅验证对外 MCP 接口。"""

import argparse
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "tests"))
from mcp import run


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--linux", action="store_true", help="在独立配对上联合验证 HTTP、MCP、CLI 和原发布")
    return run(linux=parser.parse_args().linux)


if __name__ == "__main__":
    raise SystemExit(main())
