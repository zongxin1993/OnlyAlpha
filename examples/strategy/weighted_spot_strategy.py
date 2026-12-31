from onlyalpha_strategy import Strategy, strategy, weighted_aliases


class WeightedSpotStrategy(Strategy):
    @strategy(scope="instrument", trigger="bar_close", factors=weighted_aliases)
    def on_bar(self, ctx):
        signal = ctx.weighted_signal()
        if signal is None:
            return ctx.hold(reason="blend-hold")
        opening = ctx.params.get("open_threshold", 0)
        closing = ctx.params.get("close_threshold", 0)
        reverse = ctx.params.get("signal_direction", 1) == -1
        enter = signal < opening if reverse else signal > opening
        exit_long = signal > closing if reverse else signal < closing
        if ctx.open_orders and not ctx.should_observe_exit():
            if (exit_long and ctx.params.get("cancel_on_reverse", 0) == 1
                    and len(ctx.open_orders) == 1 and ctx.open_orders[0].side == "BUY"):
                return ctx.cancel_entry()
            return ctx.hold(reason="blend-hold")
        if enter and ctx.position is None:
            quantity = ctx.opening_quantity("target_quantity")
            if reason := ctx.opening_hold_reason(quantity):
                return ctx.hold(reason=reason)
            return ctx.target_quantity(quantity, reason="blend-open")
        if exit_long and ctx.position is not None:
            return ctx.target_quantity(0, reason="blend-close")
        return ctx.hold(reason="blend-hold")
