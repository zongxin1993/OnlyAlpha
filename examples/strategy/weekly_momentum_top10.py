from onlyalpha_strategy import Strategy, decimal, strategy


class WeeklyMomentumTop10(Strategy):
    """每周收盘选出动量最高的 10 只股票，每只占组合目标权益的 10%。"""

    @strategy(scope="portfolio", trigger="weekly_close", factors=("momentum",))
    def on_rebalance(self, ctx):
        if ctx.portfolio.has_unresolved_orders:
            return ctx.hold_portfolio(reason="存在未完结订单")

        ranked = ctx.universe.rank_by(
            "momentum", descending=True, missing="exclude", tie_break="instrument_id"
        )
        if len(ranked) < 10:
            return ctx.hold_portfolio(reason="有效动量标的不足十只")

        # 权重表的键就是目标标的 ID，来自本期候选池；本策略组合中榜外标的目标归零。
        weights = {symbol: decimal("0.10") for symbol in ranked[:10]}
        return ctx.target_weights(weights, unlisted="target_zero", reason="每周动量前十等权")
