from onlyalpha_strategy import Strategy, strategy


class ThresholdUsdmStrategy(Strategy):
    @strategy(scope="instrument", trigger="bar_close", factors=("signal",))
    def on_bar(self, ctx):
        if ctx.open_orders:
            return ctx.hold(reason="threshold-hold")
        signal = ctx.factors["signal"]
        if signal is None:
            return ctx.hold(reason="threshold-hold")
        if signal > ctx.params["open_threshold"] and ctx.position is None:
            return ctx.contract_limit(
                side="BUY", position_side="LONG", effect="OPEN", reduce_only=False,
                quantity=ctx.params["quantity"], price=ctx.params["buy_limit"],
                time_in_force="GTC", position_mode="NETTING", reason="threshold-open",
            )
        if signal < ctx.params["close_threshold"] and ctx.position is not None:
            return ctx.contract_limit(
                side="SELL", position_side="LONG", effect="CLOSE", reduce_only=True,
                quantity=ctx.position.quantity, price=ctx.params["sell_limit"],
                time_in_force="GTC", position_mode="NETTING", reason="threshold-close",
            )
        return ctx.hold(reason="threshold-hold")
