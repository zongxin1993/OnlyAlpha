from onlyalpha_strategy import Strategy, strategy


class ThresholdSpotStrategy(Strategy):
    @strategy(scope="instrument", trigger="bar_close", factors=("signal",))
    def on_bar(self, ctx):
        if ctx.open_orders:
            return ctx.hold(reason="threshold-hold")
        signal = ctx.factors["signal"]
        if signal is None:
            return ctx.hold(reason="threshold-hold")
        reverse = ctx.params.get("signal_direction", 1) == -1
        enter = signal < ctx.params["open_threshold"] if reverse else signal > ctx.params["open_threshold"]
        leave = signal > ctx.params["close_threshold"] if reverse else signal < ctx.params["close_threshold"]
        if enter and ctx.position is None:
            return ctx.target_quantity(ctx.params["target_quantity"], reason="threshold-open")
        if leave and ctx.position is not None:
            return ctx.target_quantity(0, reason="threshold-close")
        return ctx.hold(reason="threshold-hold")
