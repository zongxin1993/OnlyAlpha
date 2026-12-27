"""HTTP/OpenAPI 实际监听、导出和产品客户端。"""

from pathlib import Path
from support import _backend_checks as backend


def run(*, linux=False) -> int:
    cases = {p.name for p in Path(__file__).parent.glob("test_*") if p.suffix in (".rs", ".py")}
    if cases != {"test_http_transport.rs", "test_http_publication.rs"}:
        raise ValueError(f"HTTP 测试缺失或未登记 {sorted(cases)}")
    if linux:
        return backend.linux_test("storage-admission", {backend.HTTP_PUBLICATION})
    tests = {
        "http::client::tests::submission_timeout_keeps_the_original_outcome_unknown",
        "http::service::tests::listens_once_and_rejects_invalid_wire_requests",
        "http::service::tests::strict_grants_and_exact_protocol_values",
    }
    return (backend.run_backend_tests("lib", None, lib_cases=tests)
            or backend.run_backend_tests("api", None, functional=True))
