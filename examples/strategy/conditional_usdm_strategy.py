from onlyalpha_strategy import Strategy, strategy, condition_aliases


class ConditionalUsdmStrategy(Strategy):
    @strategy(scope="instrument", trigger="bar_close", factors=condition_aliases)
    def on_bar(self, ctx):
        # 宿主统一处理日内限制、连亏暂停、时段撤单和分档止盈。减仓在途时仍传递清仓信号。
        # 风险倍数由宿主按初始止损解释。take_profit_r_milli 为 3000 时，收盘达到 3R 请求清仓。
        # 例如 stop_loss_bps=200、profit_lock_trigger_r_milli=2000、profit_lock_r_milli=500，达到 2R 后锁定 0.5R。
        # 配置初始止损后，progress_check_bars=10、progress_min_r_milli=500 表示第 10 根仍未达到 0.5R 时退出。
        # 配有初始止损时，stop_cooldown_bars=10、recovery_r_milli=500 表示止损清仓后等待 10 根且收盘恢复 0.5R。
        # stop_size_bps=5000 时，宿主将止损后的下一轮开仓规模降至 50%，再与连亏、权益回撤和试探上限取最小比例。
        # 在回撤档位上配 drawdown_reduce_bps=300、drawdown_reduce_close_bps=3000。
        # 再配 second_drawdown_reduce_bps=500、second_drawdown_reduce_close_bps=6000 和 drawdown_exit_bps=800。
        # daily_loss_trigger_bps=100、daily_loss_size_bps=7500 时，当日亏损 1% 后新开仓按 75% 计算。
        # daily_drawdown_trigger_bps=200、daily_drawdown_size_bps=5000 时，日内回撤 2% 后上限为 50%。
        # daily_loss_restore_bps=30、daily_loss_restore_confirm_bars=2 时，亏损收窄至 0.3% 且权益不降，连续两根退一档。
        # 二档用 second_daily_loss_restore_bps。日内回撤按 daily_drawdown 前缀另设恢复线和确认根数。
        # daily_loss_reduce_bps=100、daily_loss_reduce_close_bps=3000 时日亏损 1% 减仓 30%。
        # second_daily_loss_reduce_bps=200、second_daily_loss_reduce_close_bps=6000 时累计减仓 60%。
        # 按当日最高权益计算时改用 daily_drawdown_reduce_bps 和 daily_drawdown_reduce_close_bps。
        # max_daily_loss_bps=300、exit_on_daily_loss=1 时按 UTC 日初权益亏损 3% 清仓。
        # max_daily_drawdown_bps=500、exit_on_daily_drawdown=1 时按日内最高权益回撤 5% 清仓。
        # 回撤 3% 时卖基准仓位的 30%，5% 时累计卖 60%，8% 时清仓。跳档时宿主只发一笔减仓单。
        enter, leave = ctx.evaluate_conditions()
        if ctx.open_orders and not ctx.should_observe_exit():
            if (leave and ctx.params.get("cancel_on_reverse", 0) == 1
                    and len(ctx.open_orders) == 1 and ctx.open_orders[0].side == "BUY"):
                return ctx.cancel_entry()
            return ctx.hold(reason="condition-hold")
        if enter and ctx.position is None:
            if reason := ctx.opening_block():
                return ctx.hold(reason=reason)
            quantity = ctx.opening_quantity("quantity")
            if reason := ctx.opening_hold_reason(quantity):
                return ctx.hold(reason=reason)
            return ctx.contract_limit(
                side="BUY", position_side="LONG", effect="OPEN", reduce_only=False,
                quantity=quantity, price=ctx.limit_price("BUY"),
                time_in_force="GTC", position_mode="NETTING", reason="condition-open",
            )
        if leave and ctx.position is not None:
            return ctx.contract_limit(
                side="SELL", position_side="LONG", effect="CLOSE", reduce_only=True,
                quantity=ctx.position.quantity, price=ctx.limit_price("SELL"),
                time_in_force="GTC", position_mode="NETTING", reason="condition-close",
            )
        return ctx.hold(reason="condition-hold")
