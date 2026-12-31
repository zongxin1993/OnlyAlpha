from onlyalpha_strategy import Strategy, strategy, weighted_aliases


class WeightedSpotStrategy(Strategy):
    @strategy(scope="instrument", trigger="bar_close", factors=weighted_aliases)
    def on_bar(self, ctx):
        if ctx.open_orders:
            return ctx.hold(reason="blend-hold")
        signal = ctx.weighted_signal()
        if signal is None:
            return ctx.hold(reason="blend-hold")
        opening = ctx.params.get("open_threshold", 0)
        closing = ctx.params.get("close_threshold", 0)
        reverse = ctx.params.get("signal_direction", 1) == -1
        enter = signal < opening if reverse else signal > opening
        exit_long = signal > closing if reverse else signal < closing
        if enter and ctx.position is None:
            return ctx.target_quantity(ctx.params["target_quantity"], reason="blend-open")
        if exit_long and ctx.position is not None:
            return ctx.target_quantity(0, reason="blend-close")
        return ctx.hold(reason="blend-hold")
