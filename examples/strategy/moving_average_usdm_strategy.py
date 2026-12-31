from onlyalpha_strategy import Strategy, strategy


class MovingAverageUsdmStrategy(Strategy):
    @strategy(scope="instrument", trigger="bar_close", factors=("fast", "slow"))
    def on_bar(self, ctx):
        fast, slow = ctx.factors["fast"], ctx.factors["slow"]
        if fast is None or slow is None:
            return ctx.hold(reason="average-hold")
        if ctx.open_orders and not ctx.should_observe_exit():
            if (fast < slow and ctx.params.get("cancel_on_reverse", 0) == 1
                    and len(ctx.open_orders) == 1 and ctx.open_orders[0].side == "BUY"):
                return ctx.cancel_entry()
            return ctx.hold(reason="average-hold")
        if fast > slow and ctx.position is None:
            quantity = ctx.opening_quantity("quantity")
            if reason := ctx.opening_hold_reason(quantity):
                return ctx.hold(reason=reason)
            return ctx.contract_limit(
                side="BUY", position_side="LONG", effect="OPEN", reduce_only=False,
                quantity=quantity, price=ctx.limit_price("BUY"),
                time_in_force="GTC", position_mode="NETTING", reason="average-open",
            )
        if fast < slow and ctx.position is not None:
            return ctx.contract_limit(
                side="SELL", position_side="LONG", effect="CLOSE", reduce_only=True,
                quantity=ctx.position.quantity, price=ctx.limit_price("SELL"),
                time_in_force="GTC", position_mode="NETTING", reason="average-close",
            )
        return ctx.hold(reason="average-hold")
