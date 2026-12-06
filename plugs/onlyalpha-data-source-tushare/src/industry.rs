//! Narrow offline decoding of retained Shenwan 2021 industry observations.

use crate::protocol::{self, Error, Result, Table};
use jiff::civil::Date;
use onlyalpha_domain::identifiers::OnlyInstrumentId;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const TAXONOMY_FIELDS: &[&str] = &[
    "index_code",
    "industry_name",
    "parent_code",
    "level",
    "industry_code",
    "is_pub",
    "src",
];
const MEMBER_FIELDS: &[&str] = &[
    "ts_code", "l1_code", "l1_name", "l2_code", "l3_code", "in_date", "out_date", "is_new",
];
pub(crate) const SW2021_LEVEL_ONE_COUNT: usize = 31;
const MEMBER_REQUEST_LIMIT: usize = 2000;

/// One of the explicit selectors supported by the provider member endpoint.
/// The selector does not establish historical coverage.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MembershipSelection {
    Current,
    Historical,
}

impl MembershipSelection {
    pub(crate) const fn flag(self) -> &'static str {
        match self {
            Self::Current => "Y",
            Self::Historical => "N",
        }
    }
}

/// Exact nonsecret request shape for original evidence binding. The owning
/// delivery must also verify the subject is an equity in the frozen catalogue.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum IndustryQuery {
    Sw2021LevelOne,
    Membership {
        instrument: OnlyInstrumentId,
        selection: MembershipSelection,
    },
}

impl IndustryQuery {
    /// The archive compares the original request with this exact shape.
    pub fn request_record(&self) -> Result<Value> {
        match self {
            Self::Sw2021LevelOne => Ok(json!({
                "api_name": "index_classify",
                "params": {"src": "SW2021", "level": "L1"},
                "fields": TAXONOMY_FIELDS.join(",")
            })),
            Self::Membership {
                instrument,
                selection,
            } => Ok(json!({
                "api_name": "index_member_all",
                "params": {"ts_code": equity_symbol(instrument)?, "is_new": selection.flag()},
                "fields": MEMBER_FIELDS.join(",")
            })),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IndustryTaxonomyRow {
    pub index_code: String,
    pub industry_code: String,
    pub name: String,
    /// Whether the publisher releases index market data for this category.
    pub is_published: bool,
}

/// A provider row with civil-date candidates. The publication, acquisition,
/// effective session and source coverage require independent archive evidence.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IndustryMemberRow {
    pub instrument: OnlyInstrumentId,
    pub l1_code: String,
    pub l1_name: String,
    pub l2_code: String,
    pub l3_code: String,
    pub in_date: Date,
    pub out_date: Option<Date>,
    pub selection: MembershipSelection,
}

pub fn parse_industry_taxonomy(raw: &[u8]) -> Result<Vec<IndustryTaxonomyRow>> {
    let table = exact_table(raw, TAXONOMY_FIELDS)?;
    if table.rows.len() > SW2021_LEVEL_ONE_COUNT {
        return Err(Error::TooLarge);
    }
    if table.rows.is_empty() {
        return Err(Error::Empty);
    }
    let mut categories = BTreeSet::new();
    let mut rows = BTreeMap::new();
    for raw in &table.rows {
        if text(raw, "level")? != "L1"
            || text(raw, "parent_code")? != "0"
            || !matches!(text(raw, "src")?, "SW" | "SW2021")
        {
            return Err(Error::Evidence);
        }
        let index_code = index_code(raw, "index_code")?;
        let industry_code = text(raw, "industry_code")?;
        if !six_digits(industry_code) {
            return Err(Error::Shape);
        }
        let is_published = match text(raw, "is_pub")? {
            "0" => false,
            "1" => true,
            _ => return Err(Error::Shape),
        };
        let row = IndustryTaxonomyRow {
            index_code: index_code.to_owned(),
            industry_code: industry_code.to_owned(),
            name: text(raw, "industry_name")?.to_owned(),
            is_published,
        };
        if !categories.insert(industry_code) || rows.insert(index_code, row).is_some() {
            return Err(Error::Conflict);
        }
    }
    Ok(rows.into_values().collect())
}

pub fn parse_industry_members(query: &IndustryQuery, raw: &[u8]) -> Result<Vec<IndustryMemberRow>> {
    let IndustryQuery::Membership {
        instrument,
        selection,
    } = query
    else {
        return Err(Error::Configuration);
    };
    let symbol = equity_symbol(instrument)?;
    let table = exact_table(raw, MEMBER_FIELDS)?;
    // The provider supplies no termination proof at its response cap.
    if table.rows.len() >= MEMBER_REQUEST_LIMIT {
        return Err(Error::TooLarge);
    }
    let mut rows = BTreeMap::new();
    for raw in &table.rows {
        if text(raw, "ts_code")? != symbol {
            return Err(Error::Evidence);
        }
        let selected = match text(raw, "is_new")? {
            "Y" => MembershipSelection::Current,
            "N" => MembershipSelection::Historical,
            _ => return Err(Error::Shape),
        };
        if selected != *selection {
            return Err(Error::Evidence);
        }
        let in_date = protocol::date(text(raw, "in_date")?)?;
        let out_date = match &raw["out_date"] {
            Value::Null => None,
            Value::String(date) if date.is_empty() => None,
            Value::String(date) => Some(protocol::date(date)?),
            _ => return Err(Error::Shape),
        };
        if out_date.is_some_and(|out| out < in_date) {
            return Err(Error::Shape);
        }
        let row = IndustryMemberRow {
            instrument: instrument.clone(),
            l1_code: index_code(raw, "l1_code")?.to_owned(),
            l1_name: text(raw, "l1_name")?.to_owned(),
            l2_code: index_code(raw, "l2_code")?.to_owned(),
            l3_code: index_code(raw, "l3_code")?.to_owned(),
            in_date,
            out_date,
            selection: selected,
        };
        if rows.insert(in_date, row).is_some() {
            return Err(Error::Conflict);
        }
    }
    Ok(rows.into_values().collect())
}

/// Join the member's level-one index identifier to the frozen release's
/// category identifier. Names provide an additional revision-consistency check.
pub fn classify_member<'a>(
    taxonomy: &'a [IndustryTaxonomyRow],
    member: &IndustryMemberRow,
) -> Result<&'a IndustryTaxonomyRow> {
    let mut candidates = taxonomy
        .iter()
        .filter(|category| category.index_code == member.l1_code);
    let category = candidates.next().ok_or(Error::Evidence)?;
    if candidates.next().is_some() {
        return Err(Error::Conflict);
    }
    if category.name != member.l1_name {
        return Err(Error::Evidence);
    }
    Ok(category)
}

fn exact_table(raw: &[u8], fields: &[&str]) -> Result<Table> {
    let table = Table::decode(raw)?;
    table.require(fields)?;
    if table.fields.len() != fields.len() {
        return Err(Error::Shape);
    }
    Ok(table)
}

fn equity_symbol(instrument: &OnlyInstrumentId) -> Result<String> {
    if !matches!(instrument.venue().value(), "XSHG" | "XSHE") {
        return Err(Error::Configuration);
    }
    protocol::symbol(&instrument.to_string())
}

fn six_digits(value: &str) -> bool {
    value.len() == 6 && value.bytes().all(|byte| byte.is_ascii_digit())
}

fn index_code<'a>(row: &'a BTreeMap<String, Value>, field: &str) -> Result<&'a str> {
    let code = text(row, field)?;
    if !code.strip_suffix(".SI").is_some_and(six_digits) {
        return Err(Error::Shape);
    }
    Ok(code)
}

fn text<'a>(row: &'a BTreeMap<String, Value>, field: &str) -> Result<&'a str> {
    let value = protocol::text(row, field)?;
    if value.trim() != value {
        return Err(Error::Shape);
    }
    Ok(value)
}

#[cfg(test)]
#[path = "tests/industry_tests.rs"]
mod tests;
