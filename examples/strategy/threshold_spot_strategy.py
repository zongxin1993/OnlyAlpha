from onlyalpha_strategy import Strategy, strategy


class ThresholdSpotStrategy(Strategy):
    @strategy(scope="instrument", trigger="bar_close", factors=("signal",))
    def on_bar(self, ctx):
        signal = ctx.factors["signal"]
        if signal is None:
            return ctx.hold(reason="threshold-hold")
        reverse = ctx.params.get("signal_direction", 1) == -1
        enter = signal < ctx.params["open_threshold"] if reverse else signal > ctx.params["open_threshold"]
        leave = signal > ctx.params["close_threshold"] if reverse else signal < ctx.params["close_threshold"]
        if ctx.open_orders and not ctx.should_observe_exit():
            if (leave and ctx.params.get("cancel_on_reverse", 0) == 1
                    and len(ctx.open_orders) == 1 and ctx.open_orders[0].side == "BUY"):
                return ctx.cancel_entry()
            return ctx.hold(reason="threshold-hold")
        if enter and ctx.position is None:
            quantity = ctx.opening_quantity("target_quantity")
            if reason := ctx.opening_hold_reason(quantity):
                return ctx.hold(reason=reason)
            return ctx.target_quantity(quantity, reason="threshold-open")
        if leave and ctx.position is not None:
            return ctx.target_quantity(0, reason="threshold-close")
        return ctx.hold(reason="threshold-hold")
