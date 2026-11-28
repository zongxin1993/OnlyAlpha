from onlyalpha_strategy import Strategy, strategy


class MovingAverageStrategy(Strategy):
    """每根 Bar 收盘时，根据快慢均线设置当前标的 ctx.instrument 的目标持仓。"""

    # fast、slow 在冻结时分别绑定到 5 期和 20 期收盘价均线。
    @strategy(scope="instrument", trigger="bar_close", factors=("fast", "slow"))
    def on_bar(self, ctx):
        fast = ctx.factors["fast"]
        slow = ctx.factors["slow"]
        if fast is None or slow is None:
            return ctx.hold(reason="均线缺值")
        if fast > slow:
            # 运行配置选定标的，宿主逐标的调用；这里的 100 股只属于本次标的。
            return ctx.target_quantity(100, reason="快线高于慢线")
        if fast < slow:
            return ctx.target_quantity(0, reason="快线低于慢线")
        return ctx.hold(reason="均线持平")
