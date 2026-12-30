//! 在调用方的控制快照内逐项重开原发布。目录不声明当前映像的构建或执行能力。

use onlyalpha_json::{Value, json};
use std::collections::BTreeMap;

use super::{
    AdmissionError as Error, AuthenticatedSubject, CommandId,
    backtest::{pin, text},
    directory::page_rows,
    exact_fields,
    operator::parse_parameters,
    strategy::{callback_factors, factor_error, verify_strategy_origin},
};
use crate::{
    factor_build::{FactorParameter, preview_parameters},
    factor_confirmation::{PublishedFactor, load_confirmed_publication},
    storage::{AuthoritySession, AuthorityTransaction, PostgresSettings},
};

type Result<T> = std::result::Result<T, Error>;

async fn publication(
    authority: &AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    confirmation: Option<&str>,
    publication: Option<&str>,
) -> Result<PublishedFactor> {
    let command = |value: Option<&str>| {
        CommandId::parse(value.ok_or(Error::MissingEvidence)?).map_err(|_| Error::Corrupt)
    };
    load_confirmed_publication(
        authority.sql(),
        subject,
        &command(confirmation)?,
        &command(publication)?,
    )
    .await
    .map_err(factor_error)
}

fn factor_identity(
    subject: &AuthenticatedSubject,
    id: &str,
    revision: &str,
    published: &PublishedFactor,
) -> Result<Value> {
    if published.owner_subject_id() != subject.id() {
        return Err(Error::Denied);
    }
    if published.factor_id() != id || published.revision_fingerprint() != revision {
        return Err(Error::Corrupt);
    }
    Ok(json!({"factor_id":id,"factor_revision_fingerprint":revision}))
}

fn factor_item(
    subject: &AuthenticatedSubject,
    id: &str,
    revision: &str,
    published: &PublishedFactor,
) -> Result<Value> {
    let mut item = factor_identity(subject, id, revision, published)?;
    item["asset_name"] = json!(published.asset_name());
    item["source_sha256"] = json!(published.source_sha256());
    item["factor_confirmation_command_id"] = json!(published.confirmation_command_id().as_str());
    item["factor_publication_command_id"] = json!(published.publication_command_id().as_str());
    Ok(item)
}

// 目录与详情按当前主体定位同一份原发布。保留缺少回执的版本，读取时按缺证处理。
const FACTOR_REVISIONS: &str = r#"SELECT v.revision_fingerprint::text, v.factor_id,
          v.payload->>'confirmation_command_id', o.command_id::text
   FROM public.private_factor_revision v
   LEFT JOIN public.private_factor_authoring_outcome o
     ON o.factor_id=v.factor_id AND o.payload->>'owner'=$1
    AND o.payload->'effect'->>'revision_fingerprint'=v.revision_fingerprint
   WHERE v.payload->>'owner'=$1"#;

pub(super) async fn list_factor_revisions(
    authority: &AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    after: &str,
    limit: i64,
) -> Result<(Vec<Value>, String)> {
    let (rows, fingerprint) = page_rows(
        authority.sql(),
        &format!(r#"{FACTOR_REVISIONS} ORDER BY v.revision_fingerprint COLLATE "C""#),
        &[&subject.id()],
        after,
        limit,
    )
    .await?;
    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        let published = publication(authority, subject, row.get(2), row.get(3)).await?;
        items.push(factor_item(subject, row.get(1), row.get(0), &published)?);
    }
    Ok((items, fingerprint))
}

struct Inspection<'a> {
    subject: &'a AuthenticatedSubject,
    id: &'a str,
    revision: &'a str,
    parameters: BTreeMap<String, FactorParameter>,
}

impl<'a> Inspection<'a> {
    fn parse(subject: &'a AuthenticatedSubject, body: &'a Value) -> Result<Self> {
        if !subject.requires_source_check() {
            return Err(Error::Denied);
        }
        exact_fields(
            body,
            &["factor_id", "factor_revision_fingerprint", "parameters"],
        )?;
        let id = text(&body["factor_id"])?;
        let name = id.strip_prefix("private.factor.").ok_or(Error::Invalid)?;
        if !name.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
            || !name.split(['.', '_', '-']).all(|part| {
                !part.is_empty()
                    && part
                        .bytes()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
            })
        {
            return Err(Error::Invalid);
        }
        Ok(Self {
            subject,
            id,
            revision: pin(&body["factor_revision_fingerprint"])?,
            parameters: parse_parameters(&body["parameters"])?,
        })
    }

    fn response(&self, published: &PublishedFactor) -> Result<Value> {
        let factor = factor_item(self.subject, self.id, self.revision, published)?;
        let preview = preview_parameters(published, &self.parameters)?;
        Ok(json!({
            "factor":factor,
            "parent_revision_fingerprint":published.parent_revision_fingerprint(),
            "parameter_declarations_json":preview.declarations,
            "effective_parameters_json":preview.effective.payload,
            "parameters_fingerprint":preview.effective.fingerprint,
            "graph_fingerprint":preview.graph,
            "warmup_rows":preview.warmup_rows,
        }))
    }
}

pub(super) async fn inspect_factor(
    settings: &PostgresSettings,
    subject: &AuthenticatedSubject,
    body: &Value,
) -> Result<Value> {
    let request = Inspection::parse(subject, body)?;
    let mut session = AuthoritySession::connect(settings).await?;
    let published = session
        .control_snapshot(async |authority| {
            let sql = format!(
                "{FACTOR_REVISIONS} AND v.factor_id=$2 AND v.revision_fingerprint=$3 LIMIT 2"
            );
            let rows = authority
                .sql()
                .query(
                    sql.as_str(),
                    &[&subject.id(), &request.id, &request.revision],
                )
                .await
                .map_err(|_| Error::Unavailable)?;
            match rows.as_slice() {
                [] => Err(Error::MissingEvidence),
                [row] => publication(authority, subject, row.get(2), row.get(3)).await,
                _ => Err(Error::Corrupt),
            }
        })
        .await?;
    request.response(&published)
}

// verify_strategy_origin 已通过 StrategyDefinition 还原原始定义。按别名逐一核对，
// 同一因子版本可以在 fast 和 slow 两个位置使用不同参数。
fn strategy_links(
    subject: &AuthenticatedSubject,
    callback: &Value,
    verified: BTreeMap<&str, PublishedFactor>,
) -> Result<Vec<Value>> {
    let entry = callback["entry_point"].as_str().ok_or(Error::Corrupt)?;
    let aliases = callback_factors(entry).map_err(|_| Error::Corrupt)?;
    exact_fields(&callback["factor_publications"], aliases).map_err(|_| Error::Corrupt)?;
    let factors = callback["definition"]["factors"]
        .as_object()
        .ok_or(Error::Corrupt)?;
    if factors.len() != verified.len() {
        return Err(Error::Corrupt);
    }
    verified
        .into_iter()
        .map(|(alias, published)| {
            let source = &callback["factor_publications"][alias];
            let binding = factors.get(alias).ok_or(Error::Corrupt)?;
            let mut link = factor_identity(
                subject,
                source["factor_id"].as_str().ok_or(Error::Corrupt)?,
                binding["revision"].as_str().ok_or(Error::Corrupt)?,
                &published,
            )?;
            link["alias"] = json!(alias);
            Ok(link)
        })
        .collect()
}

pub(super) async fn list_strategy_revisions(
    authority: &AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    after: &str,
    limit: i64,
) -> Result<(Vec<Value>, String)> {
    let (rows, fingerprint) = page_rows(
        authority.sql(),
        r#"SELECT revision_fingerprint::text, strategy_id
           FROM public.private_strategy_revision WHERE payload->>'owner'=$1
           ORDER BY revision_fingerprint COLLATE "C""#,
        &[&subject.id()],
        after,
        limit,
    )
    .await?;
    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        let mut item = json!({
            "strategy_id":row.get::<_, &str>(1),
            "strategy_revision_fingerprint":row.get::<_, &str>(0),
        });
        let callback = verify_strategy_origin(authority, subject, &item, false).await?;
        let mut verified = BTreeMap::new();
        for (alias, source) in callback["factor_publications"]
            .as_object()
            .ok_or(Error::Corrupt)?
        {
            let published = publication(
                authority,
                subject,
                source["confirmation_command_id"].as_str(),
                source["publication_command_id"].as_str(),
            )
            .await?;
            verified.insert(alias.as_str(), published);
        }
        item["factor_revisions"] = json!(strategy_links(subject, &callback, verified)?);
        item["entry_point"] = json!(callback["entry_point"].as_str().ok_or(Error::Corrupt)?);
        items.push(item);
    }
    Ok((items, fingerprint))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inspection_body(factor: &PublishedFactor, parameters: Value) -> Value {
        json!({"factor_id":factor.factor_id(),
            "factor_revision_fingerprint":factor.revision_fingerprint(),"parameters":parameters})
    }

    #[test]
    fn inspection_requires_bound_credentials_owner_and_exact_version() {
        let pipe = AuthenticatedSubject::from_authenticated_identity("offline").unwrap();
        let factor = PublishedFactor::test_publication("mean", "private source");
        let body = inspection_body(&factor, json!({}));
        assert!(matches!(
            Inspection::parse(&pipe, &body),
            Err(Error::Denied)
        ));
        let other = AuthenticatedSubject::from_authenticated_identity("other")
            .unwrap()
            .with_research_sources(Default::default());
        assert_eq!(
            Inspection::parse(&other, &body).unwrap().response(&factor),
            Err(Error::Denied)
        );
        let user = pipe.with_research_sources(Default::default());
        for (field, value) in [
            ("owner", json!("offline")),
            ("factor_id", json!("private.strategy.mean")),
            ("factor_revision_fingerprint", json!("A".repeat(64))),
            ("parameters", Value::Null),
            ("parameters", json!({"period": {"integer":"3"}})),
        ] {
            let mut invalid = body.clone();
            invalid[field] = value;
            assert!(matches!(
                Inspection::parse(&user, &invalid),
                Err(Error::Invalid)
            ));
        }
        let changed = PublishedFactor::test_publication("mean", "replaced");
        assert_eq!(
            Inspection::parse(&user, &body).unwrap().response(&changed),
            Err(Error::Corrupt)
        );
    }

    #[test]
    fn inspection_matches_sma_build_graph_defaults_and_effective_parameters() {
        let user = AuthenticatedSubject::from_authenticated_identity("offline")
            .unwrap()
            .with_research_sources(Default::default());
        let source = include_str!("../../examples/tb-lib/indicator/sma.json");
        let factor = PublishedFactor::test_publication("sma", source);
        let item = factor_item(
            &user,
            factor.factor_id(),
            factor.revision_fingerprint(),
            &factor,
        )
        .unwrap();
        for (parameters, period) in [
            (json!({}), 30),
            (json!({"period":5}), 5),
            (json!({"period":20}), 20),
        ] {
            let body = inspection_body(&factor, parameters);
            let request = Inspection::parse(&user, &body).unwrap();
            let preview = request.response(&factor).unwrap();
            let plan = crate::factor_build::PreparedBuild::new(
                &"a".repeat(64),
                &factor,
                source,
                &request.parameters,
            )
            .unwrap();
            let effective = format!(r#"{{"period":{period}}}"#);
            assert_eq!(
                preview,
                json!({
                    "factor":item,"parent_revision_fingerprint":null,
                    "parameter_declarations_json":r#"{"period":{"default":30,"maximum":100000,"minimum":1,"type":"integer"}}"#,
                    "effective_parameters_json":effective,
                    "parameters_fingerprint":crate::storage::sha256_hex(effective.as_bytes()),
                    "graph_fingerprint":plan.expression().fingerprint(),
                    "warmup_rows":period-1,
                })
            );
            assert_eq!(
                preview["parameters_fingerprint"],
                plan.binding().parameters_fingerprint()
            );
        }
        for bad in [
            json!({"period":"5"}),
            json!({"period":0}),
            json!({"period":100001}),
            json!({"window":5}),
        ] {
            let body = inspection_body(&factor, bad);
            assert_eq!(
                Inspection::parse(&user, &body).unwrap().response(&factor),
                Err(Error::Invalid)
            );
        }
    }

    #[test]
    fn inspection_keeps_exact_decimals_and_never_exposes_private_source() {
        let user = AuthenticatedSubject::from_authenticated_identity("offline")
            .unwrap()
            .with_research_sources(Default::default());
        let check = |source: &str, parameters| {
            let factor = PublishedFactor::test_publication("scale", source);
            let body = inspection_body(&factor, parameters);
            Inspection::parse(&user, &body)?.response(&factor)
        };
        // 可发布的开盘价因子无需收盘价认证或 READY 记录。
        let plain =
            r#"{"factor_set":"test","factor_set_version":"1","name":"scale","expression":"$open"}"#;
        let preview = check(plain, json!({})).unwrap();
        assert_eq!(preview["parameter_declarations_json"], "{}");
        assert_eq!(preview["effective_parameters_json"], "{}");
        assert_eq!(preview["warmup_rows"], 0);
        assert_eq!(check(plain, json!({"weight":"1"})), Err(Error::Invalid));
        let mut asset = json!({
            "factor_set":"test","factor_set_version":"1","name":"scale","precision":"q28",
            "description":"private note","expression":"$open * :weight",
            "parameters":{"weight":{"type":"decimal","default":"1","minimum":"0","maximum":"2"}}
        });
        let source = onlyalpha_json::compact_text(&asset);
        let preview = check(&source, json!({"weight":"1.00000000000000010"})).unwrap();
        assert_eq!(
            preview["effective_parameters_json"],
            r#"{"weight":"1.0000000000000001"}"#
        );
        assert_eq!(
            preview["parameter_declarations_json"],
            onlyalpha_json::compact_text(&asset["parameters"])
        );
        assert!(!preview.to_string().contains("private note"));
        assert!(!preview.to_string().contains("$open"));
        assert_eq!(check(&source, json!({"weight":1})), Err(Error::Invalid));
        asset["parameters"]["weight"]["expression"] = json!("$open");
        assert_eq!(
            check(&onlyalpha_json::compact_text(&asset), json!({})),
            Err(Error::Corrupt)
        );
    }

    #[test]
    fn factor_catalog_exposes_only_verified_publication_handles() {
        let subject = AuthenticatedSubject::from_authenticated_identity("offline").unwrap();
        let published = PublishedFactor::test_publication("mean", "private source");
        let id = published.factor_id();
        let revision = published.revision_fingerprint();
        assert_eq!(
            factor_item(&subject, id, revision, &published).unwrap(),
            json!({
                "factor_id":"private.factor.mean","asset_name":"mean",
                "factor_revision_fingerprint":revision,
                "factor_confirmation_command_id":"cba193dd-caf1-4132-b358-fe19a36c659a",
                "factor_publication_command_id":"27571d59-290f-41c1-ad0f-f9944b553e21",
                "source_sha256":crate::storage::sha256_hex(b"private source"),
            })
        );
        let other = AuthenticatedSubject::from_authenticated_identity("other").unwrap();
        assert_eq!(
            factor_item(&other, id, revision, &published),
            Err(Error::Denied)
        );
        assert_eq!(
            factor_item(&subject, "private.factor.other", revision, &published),
            Err(Error::Corrupt)
        );
        assert_eq!(
            factor_item(&subject, id, &"0".repeat(64), &published),
            Err(Error::Corrupt)
        );
    }

    #[test]
    fn strategy_catalog_preserves_aliases_and_rejects_missing_or_swapped_bindings() {
        let subject = AuthenticatedSubject::from_authenticated_identity("offline").unwrap();
        let published = PublishedFactor::test_publication("mean", "private source");
        let revision = published.revision_fingerprint();
        let id = published.factor_id();
        let mut callback = json!({
            "entry_point":super::super::strategy::MOVING_AVERAGE_ENTRY,
            "definition":{"factors":{"slow":{"revision":revision},"fast":{"revision":revision}}},
            "factor_publications":{
                "slow":{"factor_id":id,"parameters":{"window":20}},
                "fast":{"factor_id":id,"parameters":{"window":5}}
            }
        });
        let both = || BTreeMap::from([("slow", published.clone()), ("fast", published.clone())]);
        assert_eq!(
            Value::Array(strategy_links(&subject, &callback, both()).unwrap()),
            json!([
                {"alias":"fast","factor_id":id,"factor_revision_fingerprint":revision},
                {"alias":"slow","factor_id":id,"factor_revision_fingerprint":revision},
            ])
        );
        let mut missing = both();
        missing.remove("fast");
        let mut incomplete = callback.clone();
        incomplete["factor_publications"]
            .as_object_mut()
            .unwrap()
            .remove("fast");
        incomplete["definition"]["factors"]
            .as_object_mut()
            .unwrap()
            .remove("fast");
        assert_eq!(
            strategy_links(&subject, &incomplete, missing.clone()),
            Err(Error::Corrupt)
        );
        assert_eq!(
            strategy_links(&subject, &callback, missing),
            Err(Error::Corrupt)
        );
        let mut swapped = both();
        swapped.insert("fast", PublishedFactor::test_publication("mean", "changed"));
        assert_eq!(
            strategy_links(&subject, &callback, swapped),
            Err(Error::Corrupt)
        );
        callback["factor_publications"]["slow"]["factor_id"] = json!("private.factor.other");
        assert_eq!(
            strategy_links(&subject, &callback, both()),
            Err(Error::Corrupt)
        );
    }
}
