"""按问题选择已知缺陷、故障恢复及必要的正常对照。"""

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "tests"))
from issue import main


if __name__ == "__main__":
    raise SystemExit(main())
