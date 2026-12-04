//! 市场无关的投资标的池。市场可交易状态与账户权限由各自的所属模块提供。
mod history;
mod rules;

pub use history::{
    Adjustment, AdjustmentRevision, Anchor, Coverage, MembershipEvidence, SourceEvidence, Universe,
    VerifiedMembership,
};
pub use rules::*;

use onlyalpha_domain::{identifiers::OnlyInstrumentId, time::OnlyTimestamp};
use sha2::{Digest, Sha256};
use std::fmt;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UniverseError {
    Unknown {
        effective_at: OnlyTimestamp,
        known_at: OnlyTimestamp,
    },
    Invalid(&'static str),
    Conflict {
        batch_id: String,
    },
}

impl fmt::Display for UniverseError {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown {
                effective_at,
                known_at,
            } => write!(
                output,
                "UNKNOWN universe coverage at {} with cutoff {}",
                effective_at.unix_nanos(),
                known_at.unix_nanos(),
            ),
            Self::Invalid(reason) => output.write_str(reason),
            Self::Conflict { batch_id } => {
                write!(output, "conflicting universe adjustment: {batch_id}")
            }
        }
    }
}

impl std::error::Error for UniverseError {}

fn normalize(members: &mut Vec<OnlyInstrumentId>) {
    members.sort_by_cached_key(ToString::to_string);
    members.dedup();
}

struct Identity(Sha256);

impl Identity {
    fn new(scope: &str) -> Self {
        let mut result = Self(Sha256::new());
        result.text(scope);
        result
    }

    fn text(&mut self, value: &str) {
        self.count(value.len() as u64);
        self.0.update(value.as_bytes());
    }

    fn timestamp(&mut self, value: &OnlyTimestamp) {
        self.text(&value.unix_nanos().to_string());
    }

    fn count(&mut self, value: u64) {
        self.0.update(value.to_be_bytes());
    }

    fn members(&mut self, members: &[OnlyInstrumentId]) {
        self.count(members.len() as u64);
        for member in members {
            self.text(&member.to_string());
        }
    }

    fn finish(self) -> String {
        self.0
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }
}

#[cfg(test)]
#[path = "tests/history.rs"]
mod history_tests;
#[cfg(test)]
#[path = "tests/rules.rs"]
mod rules_tests;
