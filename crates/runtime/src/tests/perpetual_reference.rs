use super::*;
use onlyalpha_domain::execution_history::EconomicPages;

// 模拟分钟时钟。用全局行号标识原件，前半段 MARK，后半段 INDEX。
fn configuration(count: usize) -> Value {
    let mut config = json!({"perpetual":{}});
    config["perpetual"]["source_rows"] =
        EconomicPages::encode((0..2 * count).map(|row| json!({"facts":[row]})));
    config
}

#[test]
fn prefetch_preserves_minute_visibility_and_role_order_across_page_boundaries() {
    for count in [1, ECONOMIC_PAGE_ROWS * 2, ECONOMIC_PAGE_ROWS * 2 + 3] {
        let mut frames = MinuteFrames::new(Arc::new(configuration(count)), 7, count);
        std::thread::scope(|scope| {
            let worker = frames.prefetch(scope).unwrap();
            for index in 0..count {
                assert_eq!(frames.at(), Some(7 + (index as u64 + 1) * 60_000_000_000));
                assert_eq!(frames.take().unwrap(), [json!(index), json!(count + index)]);
            }
            assert_eq!(frames.at(), None);
            drop(frames);
            worker.join().unwrap();
        });
    }
}

#[test]
fn a_broken_index_page_fails_at_its_first_visible_minute() {
    let count = ECONOMIC_PAGE_ROWS + 3;
    let mut config = configuration(count);
    config["perpetual"]["source_rows"]["pages"][2]["first"] = json!(0);
    let config = Arc::new(config);
    let mut direct = MinuteFrames::new(Arc::clone(&config), 0, count);
    let mut frames = MinuteFrames::new(config, 0, count);
    std::thread::scope(|scope| {
        let worker = frames.prefetch(scope).unwrap();
        for _ in 0..ECONOMIC_PAGE_ROWS - 3 {
            assert_eq!(frames.take().unwrap(), direct.take().unwrap());
        }
        let at = frames.at();
        let expected = direct.take().unwrap_err();
        assert_eq!(expected.0, "BACKTEST_REPLAY_PERPETUAL_REFERENCE_SOURCE");
        assert_eq!(frames.take().unwrap_err().0, expected.0);
        assert_eq!(frames.at(), at);
        drop(frames);
        worker.join().unwrap();
    });
}

#[test]
fn dropping_the_minute_consumer_releases_a_pending_page() {
    std::thread::scope(|scope| {
        let count = ECONOMIC_PAGE_ROWS * 2;
        let mut frames = MinuteFrames::new(Arc::new(configuration(count)), 0, count);
        let worker = frames.prefetch(scope).unwrap();
        assert!(frames.prefetch(scope).is_err());
        frames.take().unwrap();
        drop(frames);
        worker.join().unwrap();
    });
}
