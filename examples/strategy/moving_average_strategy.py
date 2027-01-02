from onlyalpha_strategy import Strategy, strategy


class MovingAverageStrategy(Strategy):
    """每根 Bar 收盘时，根据快慢均线设置当前标的 ctx.instrument 的目标持仓。"""

    # 示例取 5 期和 20 期收盘均线。分钟回测可分别绑定 SMA 或 EMA。
    @strategy(scope="instrument", trigger="bar_close", factors=("fast", "slow"))
    def on_bar(self, ctx):
        fast = ctx.factors["fast"]
        slow = ctx.factors["slow"]
        if fast is None or slow is None:
            return ctx.hold(reason="均线缺值")
        if fast > slow:
            if ("partial_close_bps" in ctx.params or ctx.dynamic_size("target_quantity")
                    or any(name in ctx.params for name in (
                        "stop_size_bps", "take_profit_size_bps", "protection_size_bps",
                        "time_size_bps", "signal_size_bps", "loss_size_bps", "drawdown_size_bps",
                        "daily_loss_size_bps", "daily_drawdown_size_bps",
                        "daily_loss_reduce_bps", "daily_drawdown_reduce_bps",
                    ))):
                if ctx.position is not None:
                    return ctx.target_quantity(ctx.position.quantity, reason="快线高于慢线")
                if ctx.open_orders:
                    return ctx.hold(reason="买单在途")
            quantity = ctx.opening_quantity("target_quantity")
            if reason := ctx.opening_hold_reason(quantity):
                return ctx.hold(reason=reason)
            return ctx.target_quantity(quantity, reason="快线高于慢线")
        if fast < slow:
            return ctx.target_quantity(0, reason="快线低于慢线")
        return ctx.hold(reason="均线持平")
