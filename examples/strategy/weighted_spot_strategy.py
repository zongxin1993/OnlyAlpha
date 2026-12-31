from onlyalpha_strategy import Strategy, strategy, weighted_aliases


class WeightedSpotStrategy(Strategy):
    @strategy(scope="instrument", trigger="bar_close", factors=weighted_aliases)
    def on_bar(self, ctx):
        if ctx.open_orders:
            return ctx.hold(reason="blend-hold")
        signal = ctx.weighted_signal()
        if signal is None or signal == 0:
            return ctx.hold(reason="blend-hold")
        if signal > 0 and ctx.position is None:
            return ctx.target_quantity(ctx.params["target_quantity"], reason="blend-open")
        if signal < 0 and ctx.position is not None:
            return ctx.target_quantity(0, reason="blend-close")
        return ctx.hold(reason="blend-hold")
