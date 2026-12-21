from __future__ import annotations

from .offline import reject
from uuid import uuid4
import json

from support._backend_checks import (
    INVALID_INSTALLATIONS, deployment_choice, fixture_integer, source_arguments,
)


def check_deployment_source_arguments():
    actor = "onlyalpha-storage-operator"
    peer = "onlyalpha-storage-observer-" + str(uuid4())
    grant = ["grant-backtest-source", str(uuid4()), actor, str(uuid4()), "a" * 64,
             "binance.spot.market_data.live", "GLOBAL", "BTCUSDT.BINANCE"]
    local = [str(uuid4()), "b" * 64, "onlyalpha.local", "FROZEN", "BTCUSDT.BINANCE"]
    context = {"peer_subject": peer, "local": dict(zip(
        ("integration_id", "integration_revision_fingerprint", "source_id", "environment", "instrument_id"), local))}
    release = ["issue-backtest-release", "c" * 64]
    for args in (grant, ["revoke-backtest-source", grant[1], peer, *local], release):
        source_arguments(context, release[1], "issuer", args)
    for index, value in enumerate(("psql", "not-a-command", "admin", "../", "z" * 64, "other", "SPOT", "*")):
        altered = list(grant)
        altered[index] = value
        reject("签发", source_arguments, context, release[1], "issuer", altered)
    reject("签发", source_arguments, context, release[1], "issuer", grant + ["other"])
    reject("签发", source_arguments, context, "d" * 64, "issuer", release)
    reject("签发", source_arguments, context, release[1], "withhold", grant)
    for invalid in (False, 0, -1, "1", 2147483648, "1; SELECT 1"):
        reject("会话", fixture_integer, invalid)
    template = json.dumps({"artifact_sha256": "a", "configuration": {"captured_at_ns": 100},
                           "execution_market": {"artifact_sha256": "b", "budget": {"max_tables": 1}},
                           "simulation": {"fee_rate": "0.001"}})
    decisions = {json.dumps(deployment_choice(template, "unique", variant), sort_keys=True)
                 for variant in ("issuer", *INVALID_INSTALLATIONS)}
    if len(decisions) != 9:
        raise ValueError("签发反例重复或变异未生效")
    reject("未登记", deployment_choice, template, "unique", "other")
