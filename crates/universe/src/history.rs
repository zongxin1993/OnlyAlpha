use super::{Identity, UniverseError, normalize};
use onlyalpha_domain::{identifiers::OnlyInstrumentId, time::OnlyTimestamp};
use std::collections::{BTreeMap, HashSet};

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct SourceEvidence {
    pub source: String,
    pub version: String,
    pub reference: String,
}

impl SourceEvidence {
    pub(super) fn validate(&self) -> Result<(), UniverseError> {
        if [&self.source, &self.version, &self.reference]
            .into_iter()
            .any(|value| value.trim().is_empty())
        {
            return Err(UniverseError::Invalid("empty source evidence"));
        }
        Ok(())
    }

    pub(super) fn encode(&self, hash: &mut Identity) {
        hash.text(&self.source);
        hash.text(&self.version);
        hash.text(&self.reference);
    }
}

/// 装配方核验的起点完整名单。生效时间与取得名单的时间分别记录。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Anchor {
    pub pool_id: String,
    pub effective_at: OnlyTimestamp,
    pub available_at: OnlyTimestamp,
    pub members: Vec<OnlyInstrumentId>,
    pub evidence: SourceEvidence,
}

/// 装配方已核验的来源完整性。有效时段和可见截止范围均两端包含。
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Coverage {
    pub effective_from: OnlyTimestamp,
    pub effective_through: OnlyTimestamp,
    pub known_from: OnlyTimestamp,
    pub known_through: OnlyTimestamp,
    pub evidence: SourceEvidence,
}

impl Coverage {
    fn encode(&self, hash: &mut Identity) {
        hash.timestamp(&self.effective_from);
        hash.timestamp(&self.effective_through);
        hash.timestamp(&self.known_from);
        hash.timestamp(&self.known_through);
        self.evidence.encode(hash);
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Adjustment {
    Change {
        added: Vec<OnlyInstrumentId>,
        removed: Vec<OnlyInstrumentId>,
    },
    Withdrawn,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AdjustmentRevision {
    pub batch_id: String,
    pub revision_id: String,
    pub predecessor: Option<String>,
    pub effective_at: OnlyTimestamp,
    pub available_at: OnlyTimestamp,
    /// 同一生效时点有多批且影响同一标的时，必须提供来源可核验的顺序。
    pub sequence: Option<u64>,
    pub adjustment: Adjustment,
    pub evidence: SourceEvidence,
}

impl AdjustmentRevision {
    fn encode(&self, hash: &mut Identity) {
        hash.text(&self.batch_id);
        hash.text(&self.revision_id);
        hash.text(self.predecessor.as_deref().unwrap_or_default());
        hash.timestamp(&self.effective_at);
        hash.timestamp(&self.available_at);
        match self.sequence {
            Some(sequence) => {
                hash.count(1);
                hash.count(sequence);
            }
            None => hash.count(0),
        }
        match &self.adjustment {
            Adjustment::Change { added, removed } => {
                hash.count(1);
                hash.members(added);
                hash.members(removed);
            }
            Adjustment::Withdrawn => hash.count(0),
        }
        self.evidence.encode(hash);
    }

    fn conflict(&self) -> UniverseError {
        UniverseError::Conflict {
            batch_id: self.batch_id.clone(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MembershipEvidence {
    pub anchor: Option<SourceEvidence>,
    pub coverage: Vec<Coverage>,
    pub revisions: Vec<AdjustmentRevision>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerifiedMembership {
    members: Vec<OnlyInstrumentId>,
    fingerprint: String,
    proof_fingerprint: String,
    evidence: MembershipEvidence,
}

impl VerifiedMembership {
    pub fn members(&self) -> &[OnlyInstrumentId] {
        &self.members
    }

    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// 绑定查询时点、可知截止及本次使用的覆盖证据。
    pub fn proof_fingerprint(&self) -> &str {
        &self.proof_fingerprint
    }

    pub fn evidence(&self) -> &MembershipEvidence {
        &self.evidence
    }
}

#[derive(Clone, Debug)]
struct History {
    anchor: Anchor,
    coverage: Vec<Coverage>,
    chains: Vec<Vec<AdjustmentRevision>>,
}

#[derive(Clone, Debug)]
enum Definition {
    Fixed(Vec<OnlyInstrumentId>),
    Historical(Box<History>),
}

#[derive(Clone, Debug)]
pub struct Universe {
    fingerprint: String,
    definition: Definition,
}

impl Universe {
    /// 创建由调用者显式指定的常量名单，无历史可知性声明。
    pub fn fixed(members: impl IntoIterator<Item = OnlyInstrumentId>) -> Self {
        let mut members: Vec<_> = members.into_iter().collect();
        normalize(&mut members);
        let mut hash = Identity::new("onlyalpha/universe/fixed/1");
        hash.members(&members);
        Self {
            fingerprint: hash.finish(),
            definition: Definition::Fixed(members),
        }
    }

    pub fn historical(
        mut anchor: Anchor,
        mut coverage: Vec<Coverage>,
        revisions: impl IntoIterator<Item = AdjustmentRevision>,
    ) -> Result<Self, UniverseError> {
        if anchor.pool_id.trim().is_empty() {
            return Err(UniverseError::Invalid("empty universe identity"));
        }
        anchor.evidence.validate()?;
        normalize(&mut anchor.members);
        for proof in &coverage {
            proof.evidence.validate()?;
            if proof.effective_from > proof.effective_through
                || proof.known_from > proof.known_through
                || proof.evidence.source != anchor.evidence.source
            {
                return Err(UniverseError::Invalid("invalid universe coverage"));
            }
        }
        coverage.sort();
        coverage.dedup();
        let chains = build_chains(&anchor, revisions)?;
        let mut hash = anchor_identity(&anchor, "onlyalpha/universe/history/1");
        hash.count(coverage.len() as u64);
        for proof in &coverage {
            proof.encode(&mut hash);
        }
        hash.count(chains.len() as u64);
        for chain in &chains {
            hash.count(chain.len() as u64);
            for revision in chain {
                revision.encode(&mut hash);
            }
        }
        Ok(Self {
            fingerprint: hash.finish(),
            definition: Definition::Historical(Box::new(History {
                anchor,
                coverage,
                chains,
            })),
        })
    }

    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    pub fn is_historical(&self) -> bool {
        matches!(&self.definition, Definition::Historical(_))
    }

    pub fn members_at(
        &self,
        effective_at: &OnlyTimestamp,
        known_at: &OnlyTimestamp,
    ) -> Result<VerifiedMembership, UniverseError> {
        match &self.definition {
            Definition::Fixed(members) => Ok(VerifiedMembership {
                members: members.clone(),
                fingerprint: self.fingerprint.clone(),
                proof_fingerprint: point_proof(&self.fingerprint, effective_at, known_at, &[]),
                evidence: MembershipEvidence {
                    anchor: None,
                    coverage: Vec::new(),
                    revisions: Vec::new(),
                },
            }),
            Definition::Historical(history) => history.members_at(effective_at, known_at),
        }
    }
}

fn point_proof(
    members: &str,
    effective_at: &OnlyTimestamp,
    known_at: &OnlyTimestamp,
    coverage: &[Coverage],
) -> String {
    let mut hash = Identity::new("onlyalpha/universe/membership-proof/1");
    hash.text(members);
    hash.timestamp(effective_at);
    hash.timestamp(known_at);
    hash.count(coverage.len() as u64);
    for proof in coverage {
        hash.timestamp(&proof.effective_from);
        hash.timestamp(&proof.effective_through);
        proof.evidence.encode(&mut hash);
    }
    hash.finish()
}

fn anchor_identity(anchor: &Anchor, scope: &str) -> Identity {
    let mut hash = Identity::new(scope);
    hash.text(&anchor.pool_id);
    hash.timestamp(&anchor.effective_at);
    hash.timestamp(&anchor.available_at);
    hash.members(&anchor.members);
    anchor.evidence.encode(&mut hash);
    hash
}

fn build_chains(
    anchor: &Anchor,
    revisions: impl IntoIterator<Item = AdjustmentRevision>,
) -> Result<Vec<Vec<AdjustmentRevision>>, UniverseError> {
    let mut batches: BTreeMap<String, BTreeMap<String, AdjustmentRevision>> = BTreeMap::new();
    for mut revision in revisions {
        revision.evidence.validate()?;
        if revision.evidence.source != anchor.evidence.source
            || revision.effective_at <= anchor.effective_at
            || revision.batch_id.trim().is_empty()
            || revision.revision_id.trim().is_empty()
            || revision
                .predecessor
                .as_ref()
                .is_some_and(|id| id.trim().is_empty())
        {
            return Err(revision.conflict());
        }
        if let Adjustment::Change { added, removed } = &mut revision.adjustment {
            normalize(added);
            normalize(removed);
            let added: HashSet<_> = added.iter().collect();
            if removed.iter().any(|member| added.contains(member)) {
                return Err(revision.conflict());
            }
        }
        let batch = batches.entry(revision.batch_id.clone()).or_default();
        if let Some(known) = batch.get(&revision.revision_id) {
            if known != &revision {
                return Err(revision.conflict());
            }
        } else {
            batch.insert(revision.revision_id.clone(), revision);
        }
    }
    let mut chains = Vec::with_capacity(batches.len());
    for (batch_id, revisions) in batches {
        let conflict = || UniverseError::Conflict {
            batch_id: batch_id.clone(),
        };
        let mut children = BTreeMap::new();
        for revision in revisions.into_values() {
            if children
                .insert(revision.predecessor.clone(), revision)
                .is_some()
            {
                return Err(conflict());
            }
        }
        let mut chain: Vec<AdjustmentRevision> = Vec::with_capacity(children.len());
        let mut previous_id = None;
        while let Some(revision) = children.remove(&previous_id) {
            match chain.last() {
                Some(prior)
                    if revision.available_at < prior.available_at
                        || (revision.adjustment == Adjustment::Withdrawn
                            && revision.effective_at != prior.effective_at) =>
                {
                    return Err(conflict());
                }
                None if revision.adjustment == Adjustment::Withdrawn => return Err(conflict()),
                _ => {}
            }
            previous_id = Some(revision.revision_id.clone());
            chain.push(revision);
        }
        if chain.is_empty() || !children.is_empty() {
            return Err(conflict());
        }
        chains.push(chain);
    }
    Ok(chains)
}

impl History {
    fn covered(
        &self,
        effective_at: &OnlyTimestamp,
        known_at: &OnlyTimestamp,
    ) -> Option<Vec<Coverage>> {
        if effective_at < &self.anchor.effective_at || known_at < &self.anchor.available_at {
            return None;
        }
        let mut frontier = &self.anchor.effective_at;
        let mut evidence = Vec::new();
        for proof in &self.coverage {
            if &proof.effective_from > frontier
                && (evidence.is_empty()
                    || proof.effective_from.unix_nanos() > &(frontier.unix_nanos() + 1_u8))
            {
                break;
            }
            if known_at < &proof.known_from
                || known_at > &proof.known_through
                || &proof.effective_through < frontier
            {
                continue;
            }
            if &proof.effective_through == frontier && !evidence.is_empty() {
                continue;
            }
            let mut used = proof.clone();
            used.effective_from = proof.effective_from.clone().max(frontier.clone());
            used.effective_through = proof.effective_through.clone().min(effective_at.clone());
            used.known_from = known_at.clone();
            used.known_through = known_at.clone();
            frontier = &proof.effective_through;
            evidence.push(used);
            if frontier >= effective_at {
                return Some(evidence);
            }
        }
        None
    }

    fn members_at(
        &self,
        effective_at: &OnlyTimestamp,
        known_at: &OnlyTimestamp,
    ) -> Result<VerifiedMembership, UniverseError> {
        let coverage =
            self.covered(effective_at, known_at)
                .ok_or_else(|| UniverseError::Unknown {
                    effective_at: effective_at.clone(),
                    known_at: known_at.clone(),
                })?;
        let mut members: BTreeMap<_, _> = self
            .anchor
            .members
            .iter()
            .cloned()
            .map(|member| (member.to_string(), member))
            .collect();
        let mut visible = Vec::new();
        for chain in &self.chains {
            let available = chain.partition_point(|revision| &revision.available_at <= known_at);
            let eligible = &chain[..available];
            if eligible
                .iter()
                .any(|revision| &revision.effective_at <= effective_at)
            {
                visible.push(&eligible[eligible.len() - 1]);
            }
        }
        visible.sort_by(|left, right| {
            (&left.effective_at, left.sequence, &left.batch_id).cmp(&(
                &right.effective_at,
                right.sequence,
                &right.batch_id,
            ))
        });
        let mut touched = BTreeMap::new();
        for revision in &visible {
            if &revision.effective_at > effective_at {
                continue;
            }
            let Adjustment::Change { added, removed } = &revision.adjustment else {
                continue;
            };
            for member in added.iter().chain(removed) {
                let key = (&revision.effective_at, member.to_string());
                if let Some(previous) = touched.insert(key, revision.sequence)
                    && (previous.is_none()
                        || revision.sequence.is_none()
                        || previous == revision.sequence)
                {
                    return Err(revision.conflict());
                }
            }
            for member in removed {
                if members.remove(&member.to_string()).is_none() {
                    return Err(revision.conflict());
                }
            }
            for member in added {
                if members.insert(member.to_string(), member.clone()).is_some() {
                    return Err(revision.conflict());
                }
            }
        }
        let members: Vec<_> = members.into_values().collect();
        let mut hash = anchor_identity(&self.anchor, "onlyalpha/universe/membership/1");
        hash.count(visible.len() as u64);
        for revision in &visible {
            revision.encode(&mut hash);
        }
        hash.members(&members);
        let fingerprint = hash.finish();
        let proof_fingerprint = point_proof(&fingerprint, effective_at, known_at, &coverage);
        Ok(VerifiedMembership {
            members,
            fingerprint,
            proof_fingerprint,
            evidence: MembershipEvidence {
                anchor: Some(self.anchor.evidence.clone()),
                coverage,
                revisions: visible.into_iter().cloned().collect(),
            },
        })
    }
}
