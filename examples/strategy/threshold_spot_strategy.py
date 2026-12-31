from onlyalpha_strategy import Strategy, strategy


class ThresholdSpotStrategy(Strategy):
    @strategy(scope="instrument", trigger="bar_close", factors=("signal",))
    def on_bar(self, ctx):
        if ctx.open_orders:
            return ctx.hold(reason="threshold-hold")
        signal = ctx.factors["signal"]
        if signal is None:
            return ctx.hold(reason="threshold-hold")
        if signal > ctx.params["open_threshold"] and ctx.position is None:
            return ctx.target_quantity(ctx.params["target_quantity"], reason="threshold-open")
        if signal < ctx.params["close_threshold"] and ctx.position is not None:
            return ctx.target_quantity(0, reason="threshold-close")
        return ctx.hold(reason="threshold-hold")
