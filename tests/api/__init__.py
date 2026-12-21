"""HTTP/OpenAPI 协议用例。"""

from pathlib import Path

from support import run_protocol


def run() -> int:
    return run_protocol(Path(__file__).resolve().parent, "HTTP/OpenAPI")
