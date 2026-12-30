//! 在调用方的控制快照内逐项重开原发布。目录不声明当前映像的构建或执行能力。

use onlyalpha_json::{Value, json};
use std::collections::BTreeMap;

use super::{
    AdmissionError as Error, AuthenticatedSubject, CommandId,
    directory::page_rows,
    exact_fields,
    strategy::{callback_factors, factor_error, verify_strategy_origin},
};
use crate::{
    factor_confirmation::{PublishedFactor, load_confirmed_publication},
    storage::AuthorityTransaction,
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

pub(super) async fn list_factor_revisions(
    authority: &AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    after: &str,
    limit: i64,
) -> Result<(Vec<Value>, String)> {
    // 保留缺少发布回执的版本，在读到该项时拒绝整页，避免把缺证误报成空目录。
    let (rows, fingerprint) = page_rows(
        authority.sql(),
        r#"SELECT v.revision_fingerprint::text, v.factor_id, v.payload->>'confirmation_command_id',
                  o.command_id::text
           FROM public.private_factor_revision v
           LEFT JOIN public.private_factor_authoring_outcome o
             ON o.factor_id=v.factor_id AND o.payload->>'owner'=$1
            AND o.payload->'effect'->>'revision_fingerprint'=v.revision_fingerprint
           WHERE v.payload->>'owner'=$1
           ORDER BY v.revision_fingerprint COLLATE "C""#,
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
