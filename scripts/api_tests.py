"""仅验证对外 HTTP/OpenAPI 接口。"""

import argparse
import sys


def main() -> int:
    argparse.ArgumentParser(description=__doc__, allow_abbrev=False).parse_args()
    print("HTTP/OpenAPI 未就绪，执行 0 项", file=sys.stderr)
    return 3


if __name__ == "__main__":
    raise SystemExit(main())
