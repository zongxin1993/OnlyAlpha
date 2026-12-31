from onlyalpha_strategy import Strategy, strategy, weighted_aliases


class WeightedUsdmStrategy(Strategy):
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
            quantity = ctx.opening_quantity("quantity")
            if reason := ctx.opening_hold_reason(quantity):
                return ctx.hold(reason=reason)
            return ctx.contract_limit(
                side="BUY", position_side="LONG", effect="OPEN", reduce_only=False,
                quantity=quantity, price=ctx.limit_price("BUY"),
                time_in_force="GTC", position_mode="NETTING", reason="blend-open",
            )
        if exit_long and ctx.position is not None:
            return ctx.contract_limit(
                side="SELL", position_side="LONG", effect="CLOSE", reduce_only=True,
                quantity=ctx.position.quantity, price=ctx.limit_price("SELL"),
                time_in_force="GTC", position_mode="NETTING", reason="blend-close",
            )
        return ctx.hold(reason="blend-hold")
