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
            return ctx.target_quantity(ctx.params["target_quantity"], reason="快线高于慢线")
        if fast < slow:
            return ctx.target_quantity(0, reason="快线低于慢线")
        return ctx.hold(reason="均线持平")
