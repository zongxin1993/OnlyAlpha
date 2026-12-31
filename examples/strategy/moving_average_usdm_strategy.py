from onlyalpha_strategy import Strategy, strategy


class MovingAverageUsdmStrategy(Strategy):
    @strategy(scope="instrument", trigger="bar_close", factors=("fast", "slow"))
    def on_bar(self, ctx):
        if ctx.open_orders:
            return ctx.hold(reason="average-hold")
        fast, slow = ctx.factors["fast"], ctx.factors["slow"]
        if fast is None or slow is None:
            return ctx.hold(reason="average-hold")
        if fast > slow and ctx.position is None:
            return ctx.contract_limit(
                side="BUY", position_side="LONG", effect="OPEN", reduce_only=False,
                quantity=ctx.params["quantity"], price=ctx.params["buy_limit"],
                time_in_force="GTC", position_mode="NETTING", reason="average-open",
            )
        if fast < slow and ctx.position is not None:
            return ctx.contract_limit(
                side="SELL", position_side="LONG", effect="CLOSE", reduce_only=True,
                quantity=ctx.position.quantity, price=ctx.params["sell_limit"],
                time_in_force="GTC", position_mode="NETTING", reason="average-close",
            )
        return ctx.hold(reason="average-hold")
