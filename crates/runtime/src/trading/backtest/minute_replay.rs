//! 单标的回放读取。来源负责重开，Runtime 负责验证全局序号、时间和原件身份。
use super::{
    Error, FLAT_ROWS, MINUTE_NS, MarketInput, PAGE, SingleInstrumentReplay, Source, append_values,
    boundary, check_minute_rows, err, hash, minute_input_pin, ohlcv,
};
use crate::{
    Cohort, MarketBar, ResearchPanel,
    trading::backtest::{
        FrozenReplay, ReplayPanel, single_instrument_input_binding, virtual_market_pin,
    },
};
use onlyalpha_domain::{
    calendar::OnlyTradingCalendar,
    identifiers::OnlyInstrumentId,
    market::{OnlyBar, OnlyBarType},
    time::OnlyTimestamp,
};
use onlyalpha_strategy::definition::StrategyInputBinding;
use serde_json::json;
use std::sync::{Arc, Mutex};

type ReadPage<'a> = dyn Fn(usize) -> Result<Vec<OnlyBar>, Error> + Send + Sync + 'a;

/// 按零基页号重开已冻结的原柱。仅接受无预热、按时可见且严格连续的原始分钟柱。
pub struct PagedMinuteReplay<'a> {
    read: Box<ReadPage<'a>>,
    source: Source,
    bar_type: OnlyBarType,
    rows: usize,
    start: i64,
    end: i64,
    page_pins: Vec<String>,
    input_pin: String,
    panel_pin: String,
}

fn read_rows(
    source: &Source,
    bars: Vec<OnlyBar>,
    offset: usize,
    rows: usize,
) -> Result<Vec<MarketInput>, Error> {
    if bars.len() != PAGE.min(rows - offset) {
        return Err(err("SOURCE_COMPLETENESS"));
    }
    let id: Arc<str> = source.id().into();
    let version: Arc<str> = source.record["data_version"]
        .as_str()
        .expect("validated")
        .into();
    bars.into_iter()
        .enumerate()
        .map(|(index, bar)| {
            MarketInput::from_source(
                id.clone(),
                (offset + index) as u64 + 1,
                version.clone(),
                bar,
            )
        })
        .collect()
}

// 与 Inputs 的紧凑 JSON 数组逐字节一致，编码时每次仅持有一行的记录树。
fn page_bytes(rows: &[MarketInput]) -> Result<Vec<u8>, Error> {
    let mut bytes = vec![b'['];
    for (index, row) in rows.iter().enumerate() {
        if index != 0 {
            bytes.push(b',');
        }
        boundary(serde_json::to_writer(&mut bytes, &row.record()))?;
    }
    bytes.push(b']');
    Ok(bytes)
}

impl<'a> PagedMinuteReplay<'a> {
    /// 首次遍历核对冻结窗口。每页 1440 根，末页按剩余行数读取。
    /// 每次重开只交付与首次冻结完全相同的原件，错误立即返回。
    pub fn try_for_window(
        source: Source,
        read: impl Fn(usize) -> Result<Vec<OnlyBar>, Error> + Send + Sync + 'a,
        sample_start: &OnlyTimestamp,
        sample_end: &OnlyTimestamp,
    ) -> Result<Self, Error> {
        let rows = boundary(usize::try_from(
            source.record["rows"].as_u64().expect("validated"),
        ))?;
        let start = boundary(i64::try_from(sample_start.unix_nanos()))?;
        let end = boundary(i64::try_from(sample_end.unix_nanos()))?;
        if rows == 0
            || start < 0
            || start % MINUTE_NS != 0
            || start.checked_add(rows as i64 * MINUTE_NS) != Some(end)
        {
            return Err(err("CALLBACK_SAMPLE_WINDOW"));
        }
        let snapshot = source.record["snapshot"].as_str().expect("validated");
        let mut bar_type = None;
        let mut page_pins = Vec::new();
        let mut panels = Vec::new();
        let mut axis = Vec::new();
        let mut columns = Cohort::new();
        // 小窗仍按紧凑 JSON 对象原字段顺序绑定，逐页交付数组正文，不保留整窗编码。
        let flat = rows <= FLAT_ROWS;
        let original = onlyalpha_domain::execution_history::stream_digest(|writer| {
            if flat {
                boundary(writer.write_all(br#"{"records":["#))?;
            }
            for page in 0..rows.div_ceil(PAGE) {
                let offset = page * PAGE;
                let facts = read_rows(&source, read(page)?, offset, rows)?;
                let first_type = bar_type.get_or_insert_with(|| facts[0].bar().bar_type().clone());
                check_minute_rows(
                    &source,
                    &facts,
                    first_type,
                    start + offset as i64 * MINUTE_NS,
                    offset,
                )?;
                let bytes = page_bytes(&facts)?;
                page_pins.push(onlyalpha_execution::digest(&bytes));
                if flat {
                    if page != 0 {
                        boundary(writer.write_all(b","))?;
                    }
                    boundary(writer.write_all(&bytes[1..bytes.len() - 1]))?;
                }
                for row in &facts {
                    axis.push(OnlyTimestamp::from_datetime(*row.bar().ts_init()));
                    append_values(&mut columns, row.bar())?;
                }
                if !flat || offset + facts.len() == rows {
                    let panel = ResearchPanel::new(
                        snapshot,
                        vec![(
                            first_type.instrument_id().clone(),
                            std::mem::take(&mut axis),
                            std::mem::take(&mut columns),
                        )],
                        0,
                    )?;
                    panels.push(panel.content_digest().to_owned());
                }
            }
            if flat {
                boundary(writer.write_all(br#"],"schema_version":1,"sources":["#))?;
                boundary(serde_json::to_writer(&mut *writer, &source.record))?;
                boundary(writer.write_all(b"]}"))?;
            }
            Ok::<(), Error>(())
        })?;
        let (input_pin, panel_pin) = if flat {
            (original, panels.remove(0))
        } else {
            (
                minute_input_pin(&source, &page_pins),
                hash(&json!(["ONLYALPHA_MINUTE_PANEL_V1", panels])),
            )
        };
        Ok(Self {
            read: Box::new(read),
            source,
            bar_type: bar_type.ok_or_else(|| err("SOURCE_COMPLETENESS"))?,
            rows,
            start,
            end,
            page_pins,
            input_pin,
            panel_pin,
        })
    }

    fn reopen(&self, page: usize) -> Result<Vec<MarketInput>, Error> {
        let expected = self
            .page_pins
            .get(page)
            .ok_or_else(|| err("SOURCE_COMPLETENESS"))?;
        let facts = read_rows(&self.source, (self.read)(page)?, page * PAGE, self.rows)?;
        if &onlyalpha_execution::digest(&page_bytes(&facts)?) != expected {
            return Err(err("MINUTE_PAGE_IDENTITY"));
        }
        Ok(facts)
    }

    pub(in crate::trading::backtest) fn snapshot(&self) -> &str {
        self.source.record["snapshot"].as_str().expect("validated")
    }

    pub(in crate::trading::backtest) fn content_digest(&self) -> &str {
        &self.panel_pin
    }
}

// 封闭实现。外部读取器能提供原始 BAR，不能自报冻结摘要或策略可见性。
mod sealed {
    pub trait Sealed {
        fn view(&self) -> super::MinuteView<'_>;
    }
}

#[derive(Clone, Copy)]
pub enum MinuteView<'a> {
    Flat(&'a SingleInstrumentReplay),
    Paged(&'a PagedMinuteReplay<'a>),
}

impl MinuteView<'_> {
    pub(in crate::trading::backtest) fn bounds(self) -> (i64, i64, i64, Option<[i64; 2]>) {
        match self {
            Self::Flat(r) => (r.initial_ns, r.start_ns, r.end_ns, r.report_window),
            Self::Paged(r) => (r.start, r.start, r.end, Some([r.start, r.end])),
        }
    }

    pub(in crate::trading::backtest) fn venue_pin(self, terminal_at: i64) -> String {
        match self {
            Self::Flat(r) => super::super::virtual_input_fingerprint(
                r.panel.snapshot(),
                r.panel.content_digest(),
                terminal_at,
                &r.inputs,
            ),
            Self::Paged(r) => {
                virtual_market_pin(r.snapshot(), &r.panel_pin, terminal_at, &r.input_pin)
            }
        }
    }
}

impl sealed::Sealed for SingleInstrumentReplay {
    fn view(&self) -> MinuteView<'_> {
        MinuteView::Flat(self)
    }
}

impl sealed::Sealed for PagedMinuteReplay<'_> {
    fn view(&self) -> MinuteView<'_> {
        MinuteView::Paged(self)
    }
}

/// 单标的回放的只读入口。旧面板保留原预热与首次可见时间，分页入口仅接受按时分钟柱。
pub trait MinuteReplay: sealed::Sealed + Send + Sync {
    fn len(&self) -> usize {
        match self.view() {
            MinuteView::Flat(r) => r.inputs.records().len(),
            MinuteView::Paged(r) => r.rows,
        }
    }

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn instrument_id(&self) -> &OnlyInstrumentId {
        match self.view() {
            MinuteView::Flat(r) => &r.panel.instrument_ids()[0],
            MinuteView::Paged(r) => r.bar_type.instrument_id(),
        }
    }

    /// 精确匹配可见时间，返回原窗口中从零开始的序号。
    fn index_of(&self, at: &OnlyTimestamp) -> Option<usize> {
        match self.view() {
            MinuteView::Flat(r) => r.panel.timestamps().binary_search(at).ok(),
            MinuteView::Paged(r) => {
                let at = i64::try_from(at.unix_nanos()).ok()?;
                if at <= r.start || at > r.end || at % MINUTE_NS != 0 {
                    return None;
                }
                Some(((at - r.start) / MINUTE_NS - 1) as usize)
            }
        }
    }

    fn strategy_input(
        &self,
        calendar: &OnlyTradingCalendar,
    ) -> Result<StrategyInputBinding, Error> {
        match self.view() {
            MinuteView::Flat(r) => r.strategy_input(calendar),
            MinuteView::Paged(r) => single_instrument_input_binding(
                r.bar_type.instrument_id(),
                r.bar_type.semantic(),
                calendar,
            ),
        }
    }

    /// 仅已有完整面板的输入可走要求整窗切片的接口，禁止隐式展开分页原件。
    fn flat(&self) -> Result<&SingleInstrumentReplay, Error> {
        match self.view() {
            MinuteView::Flat(r) => Ok(r),
            MinuteView::Paged(_) => Err(err("FLAT_INPUT_REQUIRED")),
        }
    }

    /// 仅为因子、策略的只读核验重开行情，不能取得永续策略装配证明。
    fn verification_replay(&self) -> Result<FrozenReplay<'_>, Error> {
        match self.view() {
            MinuteView::Flat(r) => {
                FrozenReplay::new(r.panel(), r.panel.snapshot(), r.panel.content_digest())
            }
            MinuteView::Paged(r) => Ok(FrozenReplay {
                panel: ReplayPanel::Minute {
                    bars: SharedMinuteCursor::new(r),
                    terminal_at: r.end,
                    last: None,
                },
                next_row: 0,
                verified_perpetual_strategy: None,
            }),
        }
    }

    /// 读取首轮冻结时按完整输入生成的面板身份。
    fn panel_content_digest(&self) -> &str {
        match self.view() {
            MinuteView::Flat(r) => r.panel.content_digest(),
            MinuteView::Paged(r) => &r.panel_pin,
        }
    }

    fn cursor(&self) -> MinuteReplayCursor<'_> {
        MinuteReplayCursor {
            source: self.view(),
            page: None,
        }
    }
}

impl MinuteReplay for SingleInstrumentReplay {}
impl MinuteReplay for PagedMinuteReplay<'_> {}

/// 独立游标，最多保留一页。返回的引用与游标的当前借用同寿命。
pub struct MinuteReplayCursor<'a> {
    source: MinuteView<'a>,
    page: Option<(usize, Vec<MarketInput>)>,
}

impl MinuteReplayCursor<'_> {
    pub fn get(&mut self, index: usize) -> Result<&MarketInput, Error> {
        let missing = || err("SOURCE_COMPLETENESS");
        match self.source {
            MinuteView::Flat(r) => r.inputs.records().get(index).ok_or_else(missing),
            MinuteView::Paged(r) => {
                if index >= r.rows {
                    return Err(missing());
                }
                let page = index / PAGE;
                if self.page.as_ref().is_none_or(|(n, _)| *n != page) {
                    self.page = None;
                    self.page = Some((page, r.reopen(page)?));
                }
                self.page
                    .as_ref()
                    .and_then(|(_, rows)| rows.get(index % PAGE))
                    .ok_or_else(missing)
            }
        }
    }
}

/// 事件端口与模拟场所共享同一份已核对的当前页，策略只收到当前柱的截面。
#[derive(Clone)]
pub(in crate::trading::backtest) struct SharedMinuteCursor<'a> {
    pub(in crate::trading::backtest) replay: &'a PagedMinuteReplay<'a>,
    cursor: Arc<Mutex<MinuteReplayCursor<'a>>>,
}

impl<'a> SharedMinuteCursor<'a> {
    pub(in crate::trading::backtest) fn new(replay: &'a PagedMinuteReplay<'a>) -> Self {
        Self {
            replay,
            cursor: Arc::new(Mutex::new(replay.cursor())),
        }
    }

    pub(in crate::trading::backtest) fn with_row<T>(
        &self,
        index: usize,
        consume: impl FnOnce(&MarketInput) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let mut cursor = self.cursor.lock().map_err(|_| err("MINUTE_CURSOR"))?;
        consume(cursor.get(index)?)
    }

    pub(in crate::trading::backtest) fn market(&self, index: usize) -> Result<MarketBar, Error> {
        self.with_row(index, |row| {
            let bar = row.bar();
            let fields = ohlcv(bar)
                .into_iter()
                .map(|(field, raw)| {
                    Ok((field.to_owned(), Some(boundary(raw.to_string().parse())?)))
                })
                .collect::<Result<_, Error>>()?;
            Ok(MarketBar {
                timestamp: OnlyTimestamp::from_datetime(*bar.ts_init()),
                instruments: vec![bar.instrument_id().clone()],
                source: None,
                cohort: vec![fields],
            })
        })
    }
}
