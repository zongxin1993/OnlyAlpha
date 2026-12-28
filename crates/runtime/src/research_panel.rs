//! 冻结研究切片。来源快照由 Dataset Store 负责，内容摘要标识本次实际消费的面板。
use super::{Cohort, error};
use onlyalpha_domain::{identifiers::OnlyInstrumentId, time::OnlyTimestamp};
use onlyalpha_execution::{Error, digest};
use onlyalpha_operators::algebra::MAX_CELLS;
use onlyalpha_research_statistics::{panel_content_digest, panel_with_membership_digest};
use onlyalpha_universe::Universe;
use std::collections::HashMap;
use std::sync::Arc;

/// 标的按 `SYMBOL.VENUE` 文本顺序排列，所有列共用同一条严格递增的事件时间轴。
#[derive(Clone, Debug)]
pub struct ResearchPanel {
    snapshot: String,
    content_digest: String,
    instrument_ids: Vec<OnlyInstrumentId>,
    timestamps: Vec<OnlyTimestamp>,
    instruments: Vec<Cohort>,
    warmup: usize,
    membership: Option<ResearchMembership>,
}

#[derive(Clone, Debug)]
struct ResearchMembership {
    digest: String,
    row_digests: Arc<[String]>,
    rows: Vec<Vec<bool>>,
    universe: String,
    calendar: String,
    visibility: String,
    exact_event_cutoff: bool,
}

impl ResearchPanel {
    /// `snapshot` 是正式数据集快照的 SHA-256 指纹。每只标的须传入自身的实际时间轴。
    /// `warmup` 是首个纳入统计的行索引，预热行保留在求值输入中。
    pub fn new(
        snapshot: &str,
        mut instruments: Vec<(OnlyInstrumentId, Vec<OnlyTimestamp>, Cohort)>,
        warmup: usize,
    ) -> Result<Self, Error> {
        if !sha256_text(snapshot) {
            return Err(error("RESEARCH_PANEL_SNAPSHOT"));
        }
        instruments.sort_by_cached_key(|(id, _, _)| id.to_string());
        if instruments.windows(2).any(|pair| pair[0].0 == pair[1].0) {
            return Err(error("RESEARCH_PANEL_DUPLICATE_INSTRUMENT"));
        }
        let Some((_, timestamps, first)) = instruments.first() else {
            return Err(error("RESEARCH_PANEL_EMPTY"));
        };
        if first.is_empty() {
            return Err(error("RESEARCH_PANEL_NO_FIELDS"));
        }
        if timestamps.is_empty()
            || timestamps
                .iter()
                .any(|t| i64::try_from(t.unix_nanos()).is_err())
            || timestamps.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err(error("RESEARCH_PANEL_TIME_AXIS"));
        }
        if warmup >= timestamps.len() {
            return Err(error("RESEARCH_PANEL_WARMUP"));
        }
        if timestamps
            .len()
            .saturating_mul(instruments.len())
            .saturating_mul(first.len())
            > MAX_CELLS
        {
            return Err(error("RESEARCH_RESOURCE_BUDGET"));
        }
        if first
            .keys()
            .any(|name| name.len() > onlyalpha_calculation::factor_expr::MAX_IDENT_LEN)
        {
            return Err(error("RESEARCH_PANEL_SCHEMA"));
        }
        for (_, axis, cohort) in &instruments {
            if axis != timestamps {
                return Err(error("RESEARCH_PANEL_TIME_AXIS"));
            }
            if cohort.keys().ne(first.keys()) {
                return Err(error("RESEARCH_PANEL_SCHEMA"));
            }
            if cohort.values().any(|column| column.len() != axis.len()) {
                return Err(error("RESEARCH_PANEL_LENGTH"));
            }
        }

        let timestamps = std::mem::take(&mut instruments[0].1);
        let (instrument_ids, instruments): (Vec<_>, Vec<_>) = instruments
            .into_iter()
            .map(|(id, _, cohort)| (id, cohort))
            .unzip();
        let content_digest =
            panel_content_digest(&instrument_ids, &timestamps, &instruments, warmup, None)?;
        Ok(Self {
            snapshot: snapshot.to_owned(),
            content_digest,
            instrument_ids,
            timestamps,
            instruments,
            warmup,
            membership: None,
        })
    }

    // 单标的分钟回放按固定的原件页复用面板核验。研究向量预算仍只对一页生效。
    // 摘要不随执行步长改变，跨页时间与来源由 Inputs 在同一次装配中独立核对。
    pub(crate) fn minute_replay(
        snapshot: &str,
        id: OnlyInstrumentId,
        axis: Vec<OnlyTimestamp>,
        columns: Cohort,
    ) -> Result<Self, Error> {
        if !sha256_text(snapshot)
            || axis.is_empty()
            || axis.windows(2).any(|p| p[0] >= p[1])
            || columns.values().any(|column| column.len() != axis.len())
        {
            return Err(error("RESEARCH_PANEL_TIME_AXIS"));
        }
        let mut pins = Vec::new();
        let mut offset = 0;
        for times in axis.chunks(1440) {
            let end = offset + times.len();
            let page = columns
                .iter()
                .map(|(name, column)| (name.clone(), column[offset..end].to_vec()))
                .collect();
            pins.push(panel_content_digest(
                std::slice::from_ref(&id),
                times,
                &[page],
                0,
                None,
            )?);
            offset = end;
        }
        let content_digest = digest(&onlyalpha_json::compact_bytes(&serde_json::json!([
            "ONLYALPHA_MINUTE_PANEL_V1",
            pins
        ])));
        Ok(Self {
            snapshot: snapshot.to_owned(),
            content_digest,
            instrument_ids: vec![id],
            timestamps: axis,
            instruments: vec![columns],
            warmup: 0,
            membership: None,
        })
    }

    /// 根据已冻结的历史和每行可见截止解析成员，并绑定消费的成员证据。
    /// `known_at` 对应已排序的面板时点，必须单调且不晚于对应时点。
    /// 日历及可见性规则摘要由装配方核验，成员资格和行情缺测分别表达。
    pub fn with_universe(
        mut self,
        universe: &Universe,
        known_at: &[OnlyTimestamp],
        calendar_fingerprint: &str,
        visibility_fingerprint: &str,
    ) -> Result<Self, Error> {
        if self.membership.is_some() {
            return Err(error("RESEARCH_PANEL_MEMBERSHIP_ALREADY_BOUND"));
        }
        if !sha256_text(calendar_fingerprint) || !sha256_text(visibility_fingerprint) {
            return Err(error("RESEARCH_PANEL_MEMBERSHIP_POLICY"));
        }
        if known_at.len() != self.timestamps.len()
            || known_at.windows(2).any(|pair| pair[0] > pair[1])
            || known_at
                .iter()
                .zip(&self.timestamps)
                .any(|(cut, at)| cut > at)
        {
            return Err(error("RESEARCH_PANEL_MEMBERSHIP_TIME_AXIS"));
        }
        let positions: HashMap<_, _> = self
            .instrument_ids
            .iter()
            .enumerate()
            .map(|(index, instrument)| (instrument, index))
            .collect();
        let mut binding = b"onlyalpha.research.membership.v1\0".to_vec();
        push_text(&mut binding, self.snapshot());
        push_text(&mut binding, self.content_digest());
        push_text(&mut binding, universe.fingerprint());
        push_text(&mut binding, calendar_fingerprint);
        push_text(&mut binding, visibility_fingerprint);
        let mut row_identity = b"onlyalpha.research.membership-row.v1\0".to_vec();
        push_text(&mut row_identity, calendar_fingerprint);
        push_text(&mut row_identity, visibility_fingerprint);
        let row_context_len = row_identity.len();
        let mut row_digests = Vec::with_capacity(known_at.len());
        let mut rows = Vec::with_capacity(known_at.len());
        for (effective_at, cut) in self.timestamps.iter().zip(known_at) {
            let members = universe
                .members_at(effective_at, cut)
                .map_err(|failure| Error(format!("RESEARCH_PANEL_MEMBERSHIP: {failure}")))?;
            row_identity.truncate(row_context_len);
            push_text(&mut row_identity, &effective_at.unix_nanos().to_string());
            push_text(&mut row_identity, &cut.unix_nanos().to_string());
            push_text(&mut row_identity, members.fingerprint());
            push_text(&mut row_identity, members.proof_fingerprint());
            row_identity.extend_from_slice(&(members.members().len() as u64).to_be_bytes());
            let mut row = vec![false; self.instrument_count()];
            for member in members.members() {
                let index = positions
                    .get(member)
                    .ok_or_else(|| error("RESEARCH_PANEL_MEMBER_OUTSIDE_AXIS"))?;
                row[*index] = true;
                push_text(&mut row_identity, &member.to_string());
            }
            let row_digest = digest(&row_identity);
            push_text(&mut binding, &row_digest);
            binding.extend(row.iter().map(|&member| u8::from(member)));
            row_digests.push(row_digest);
            rows.push(row);
        }
        let membership_digest = digest(&binding);
        self.content_digest =
            panel_with_membership_digest(self.content_digest(), &membership_digest)?;
        self.membership = Some(ResearchMembership {
            digest: membership_digest,
            row_digests: row_digests.into(),
            rows,
            universe: universe.fingerprint().into(),
            calendar: calendar_fingerprint.into(),
            visibility: visibility_fingerprint.into(),
            exact_event_cutoff: known_at == self.timestamps,
        });
        Ok(self)
    }

    /// 冻结的池、可见性和逐时点成员证据摘要。
    pub fn membership_digest(&self) -> Option<&str> {
        self.membership
            .as_ref()
            .map(|membership| membership.digest.as_str())
    }

    pub(crate) fn matches_trading_membership(
        &self,
        input: &onlyalpha_strategy::definition::StrategyInputBinding,
    ) -> bool {
        self.membership.as_ref().is_none_or(|membership| {
            membership.exact_event_cutoff
                && membership.universe == input.universe_sha256
                && membership.calendar == input.calendar_version
                && membership.visibility == input.visibility_policy_sha256
        })
    }

    pub(super) fn membership_rows(&self) -> Option<&[Vec<bool>]> {
        self.membership
            .as_ref()
            .map(|membership| membership.rows.as_slice())
    }

    pub(super) fn membership_row_digests(&self) -> Option<Arc<[String]>> {
        self.membership
            .as_ref()
            .map(|membership| Arc::clone(&membership.row_digests))
    }

    /// 将独立提供的预期指纹与构造时从冻结数据算出的内容摘要精确比对。
    pub fn verify_content(&self, expected: &str) -> Result<(), Error> {
        if self.content_digest != expected {
            return Err(error("RESEARCH_PANEL_CONTENT_MISMATCH"));
        }
        Ok(())
    }

    pub fn instrument_ids(&self) -> &[OnlyInstrumentId] {
        &self.instrument_ids
    }

    pub fn timestamps(&self) -> &[OnlyTimestamp] {
        &self.timestamps
    }

    pub fn instruments(&self) -> &[Cohort] {
        &self.instruments
    }

    pub fn periods(&self) -> usize {
        self.timestamps.len()
    }

    pub fn instrument_count(&self) -> usize {
        self.instrument_ids.len()
    }

    pub fn warmup(&self) -> usize {
        self.warmup
    }

    pub fn snapshot(&self) -> &str {
        &self.snapshot
    }

    pub fn content_digest(&self) -> &str {
        &self.content_digest
    }
}

fn sha256_text(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn push_text(bytes: &mut Vec<u8>, value: &str) {
    bytes.extend_from_slice(&(value.len() as u64).to_be_bytes());
    bytes.extend_from_slice(value.as_bytes());
}
