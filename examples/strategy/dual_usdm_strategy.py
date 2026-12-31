from onlyalpha_strategy import Strategy, strategy


class DualUsdmStrategy(Strategy):
    @strategy(scope="instrument", trigger="bar_close", factors=("entry_signal", "exit_signal"))
    def on_bar(self, ctx):
        entry = ctx.factors["entry_signal"]
        exit_signal = ctx.factors["exit_signal"]
        if exit_signal is None:
            return ctx.hold(reason="dual-hold")
        enter = entry is not None and (
            entry > ctx.params["open_threshold"] if ctx.params["entry_direction"] == 1
            else entry < ctx.params["open_threshold"]
        )
        leave = (
            exit_signal > ctx.params["close_threshold"] if ctx.params["exit_direction"] == 1
            else exit_signal < ctx.params["close_threshold"]
        )
        if ctx.open_orders and not ctx.should_observe_exit():
            if (leave and ctx.params.get("cancel_on_reverse", 0) == 1
                    and len(ctx.open_orders) == 1 and ctx.open_orders[0].side == "BUY"):
                return ctx.cancel_entry()
            return ctx.hold(reason="dual-hold")
        if enter and ctx.position is None:
            quantity = ctx.opening_quantity("quantity")
            if reason := ctx.opening_hold_reason(quantity):
                return ctx.hold(reason=reason)
            return ctx.contract_limit(
                side="BUY", position_side="LONG", effect="OPEN", reduce_only=False,
                quantity=quantity, price=ctx.limit_price("BUY"),
                time_in_force="GTC", position_mode="NETTING", reason="dual-open",
            )
        if leave and ctx.position is not None:
            return ctx.contract_limit(
                side="SELL", position_side="LONG", effect="CLOSE", reduce_only=True,
                quantity=ctx.position.quantity, price=ctx.limit_price("SELL"),
                time_in_force="GTC", position_mode="NETTING", reason="dual-close",
            )
        return ctx.hold(reason="dual-hold")
