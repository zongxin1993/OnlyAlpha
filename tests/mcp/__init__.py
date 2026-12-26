"""使用正式 rmcp 客户端和真实回环传输。"""

from pathlib import Path

from support import _backend_checks as backend


def run(*, linux=False) -> int:
    cases = {p.name for p in Path(__file__).parent.glob("test_*") if p.suffix in (".rs", ".py")}
    if cases != {"test_mcp_transport.rs", "test_mcp_publication.rs"}:
        raise ValueError(f"MCP 测试缺失或未登记 {sorted(cases)}")
    if linux:
        return backend.linux_test("storage-admission", {backend.HTTP_PUBLICATION})
    return backend.run_backend_tests("lib", None, lib_cases={
        "http::service::mcp_tests::negotiates_and_filters_the_actual_catalog",
        "http::service::mcp_tests::rejects_invalid_envelopes_before_dispatch",
        "http::service::mcp_tests::default_http_port_accepts_only_the_bound_authority",
        "http::service::mcp_tests::lost_reply_keeps_original_command_without_resubmission",
        "http::service::mcp_tests::disconnect_during_rpc_abandons_only_the_reply",
        "http::service::mcp_tests::bounded_response_accounts_for_escaped_text",
    })
