"""仅验证对外 HTTP/OpenAPI 接口。"""

import argparse
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "tests"))
from api import run


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--linux", action="store_true", help="在独立配对中验收双市场研究和回测、回执找回、正式统计与重启查回")
    return run(linux=parser.parse_args().linux)


if __name__ == "__main__":
    raise SystemExit(main())
