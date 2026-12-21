from __future__ import annotations

from .offline import reject

from support._backend_checks import (
    SECOND, cargo_deadline, cargo_overhead,
)


def check_cargo_deadline():
    limits = (SECOND,) * 4
    # IO-5 逐一使首停、动作和总时窗成为最早的截止，等于截止也必须拒绝。
    for cutoff, window, earliest in ((30, 60, 11), (8, 60, 8), (30, 10, 7)):
        timing = dict(stopped=SECOND, cutoff=cutoff * SECOND, window=window * SECOND)
        edge = earliest * SECOND
        if cargo_deadline(edge - 1, (), limits, **timing) != edge:
            raise ValueError("首停或更早的截止被重算")
        for at in (edge, edge + 1):
            reject("达到截止", cargo_deadline, at, (), limits, **timing)
    if (cargo_deadline(0, (SECOND,), limits) != 3586 * SECOND
            or cargo_overhead(per_pair=100, per_frame=100, other=10)
            != (1643082, 413504, 1622147072, 1625717768)):
        raise ValueError("长编译时间或传输预算不符")
    reject("达到截止", cargo_deadline, 3585 * SECOND, (SECOND,), limits)
    reject("达到截止", cargo_deadline, 11 * SECOND, (), limits, stopped=SECOND)
