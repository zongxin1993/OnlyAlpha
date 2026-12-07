from onlyalpha_strategy import Strategy, StrategyContractError, decimal, strategy


class WeeklyMomentumTop10(Strategy):
    """每周按动量选取十只等权标的，可限制主动换出数量。"""

    # max_replacements 在宿主冻结配置中声明为可选整数，范围为 [0, 10]。
    # 仅在传入时注入，见 Python 策略接口设计 §3.1「周动量冻结参数」。
    @strategy(scope="portfolio", trigger="weekly_close", factors=("momentum",))
    def on_rebalance(self, ctx):
        max_replacements = None
        if "max_replacements" in ctx.params:
            max_replacements = ctx.params["max_replacements"]
            if type(max_replacements) is not int or not 0 <= max_replacements <= 10:
                raise StrategyContractError("max_replacements 必须是 0 到 10 的整数")

        if ctx.portfolio.has_unresolved_orders:
            return ctx.hold_portfolio(reason="存在未完结订单")

        ranked = ctx.universe.rank_by(
            "momentum", descending=True, missing="exclude", tie_break="instrument_id"
        )
        if max_replacements is not None:
            holdings = set(ctx.portfolio.long_instrument_ids)
            if len(holdings) > 10:
                raise StrategyContractError("当前持仓超过十只")
            if not holdings.issubset(ranked):
                return ctx.hold_portfolio(reason="当前持仓缺少候选或动量评分")
        if len(ranked) < 10:
            return ctx.hold_portfolio(reason="有效动量标的不足十只")

        if max_replacements is None:
            selected = ranked[:10]
            reason = "每周动量前十等权"
        else:
            scores = {row.instrument: row.factors["momentum"] for row in ctx.universe.rows}
            weakest_first = [symbol for symbol in reversed(ranked) if symbol in holdings]
            challengers = [symbol for symbol in ranked if symbol not in holdings]
            vacancies = 10 - len(holdings)
            holdings.update(challengers[:vacancies])
            for old, new in zip(
                weakest_first, challengers[vacancies : vacancies + max_replacements]
            ):
                if scores[new] <= scores[old]:
                    break
                holdings.remove(old)
                holdings.add(new)
            selected = [symbol for symbol in ranked if symbol in holdings]
            reason = "每周动量前十等权，限制换仓"

        weights = {symbol: decimal("0.10") for symbol in selected}
        return ctx.target_weights(weights, unlisted="target_zero", reason=reason)
