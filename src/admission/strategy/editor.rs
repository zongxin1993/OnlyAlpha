//! 作者按策略 ID 取回本人最新一稿，或从指定发布版本生成可重新预检的计划。
use super::*;
use crate::admission::{directory, strategy_view};

pub(super) fn verify_target(callback: &Value, definition: &StrategyDefinition) -> Result<()> {
    // 只有产品入口接收 StrategyTarget。部署回调的输入由调用方提供，不从摘要猜标的。
    if let Some(target) = callback.get("author_target") {
        exact_fields(target, &["entry_point", "market", "instrument_id"])?;
        if callback["entry_point"] != target["entry_point"]
            || definition.input()
                != &market_input(
                    text(&target["entry_point"])?,
                    text(&target["market"])?,
                    text(&target["instrument_id"])?,
                )?
        {
            return Err(Error::Conflict);
        }
    }
    Ok(())
}

pub(super) fn editable(callback: &Value) -> Result<Value> {
    let target = callback.get("author_target").ok_or(Error::Conflict)?;
    let definition = callback_definition(callback).map_err(|_| Error::Corrupt)?;
    let entry = text(&callback["entry_point"])?;
    let mut parameters = public_parameters(&definition)?;
    let mut factors = json!({});
    let mut blend = Value::Null;
    if is_blend(entry) {
        blend = json!({"blend_id":callback["blend_id"],"revision_fingerprint":callback["blend_revision_fingerprint"]});
        parameters
            .as_object_mut()
            .ok_or(Error::Corrupt)?
            .retain(|k, _| !k.starts_with("weight_q18_"));
    } else {
        for alias in definition.factors().keys() {
            let p = &callback["factor_publications"][alias];
            factors[alias] = json!({"factor_confirmation_command_id":p["confirmation_command_id"],
                "factor_publication_command_id":p["publication_command_id"],"parameters":p["parameters"]});
        }
    }
    let mut plan =
        json!({"target":target,"strategy_parameters":parameters,"factors":factors,"blend":blend});
    validate_strategy_plan(&plan).map_err(|_| Error::Corrupt)?;
    // 原保存请求的显式参数和省略值必须可区分。发布定义中的默认值不能倒填进计划。
    for f in plan["factors"]
        .as_object_mut()
        .ok_or(Error::Corrupt)?
        .values_mut()
    {
        for value in f["parameters"]
            .as_object_mut()
            .ok_or(Error::Corrupt)?
            .values_mut()
        {
            *value = match &*value {
                Value::String(v) => json!({"decimal":v}),
                v if v.is_u64() => json!({"integer":v.to_string()}),
                _ => return Err(Error::Corrupt),
            };
        }
    }
    plan["target"]["market"] = match text(&target["market"])? {
        "SPOT" => json!("BINANCE_SPOT"),
        "USDM" => json!("BINANCE_USDM"),
        _ => return Err(Error::Corrupt),
    };
    Ok(plan)
}

fn differences(left: &Value, right: &Value) -> Result<Value> {
    fn changed(a: &Value, b: &Value) -> Result<Vec<String>> {
        let left = a.as_object().ok_or(Error::Corrupt)?;
        let right = b.as_object().ok_or(Error::Corrupt)?;
        Ok(left
            .keys()
            .chain(right.keys())
            .filter(|name| a[*name] != b[*name])
            .cloned()
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect())
    }
    Ok(
        json!({"target_changed":left["target"]!=right["target"],"blend_changed":left["blend"]!=right["blend"],
        "configuration_changes":super::configuration_changes(&left["strategy_parameters"],&right["strategy_parameters"]),
        "changed_parameters":changed(&left["strategy_parameters"],&right["strategy_parameters"])?,
        "changed_factors":changed(&left["factors"],&right["factors"])?,"left":left,"right":right}),
    )
}

// 与查回原保存命令相同，返回前还要按当前凭据重开研究来源。目录逐项检查，版本比较覆盖两端。
pub(super) fn blend_references<'a>(op: &str, view: &'a Value) -> Result<Vec<&'a Value>> {
    let rows: Vec<_> = match op {
        "list_strategy_drafts" | "strategy_revision_history" => view["items"]
            .as_array()
            .ok_or(Error::Corrupt)?
            .iter()
            .collect(),
        "current_strategy_draft" => vec![&view["plan"]],
        "copy_strategy_revision" => vec![view],
        "compare_strategy_revisions" => vec![&view["left"], &view["right"]],
        _ => return Err(Error::Denied),
    };
    let mut refs = Vec::new();
    for row in rows {
        let reference = row.get("blend").ok_or(Error::Corrupt)?;
        if !reference.is_null() && !refs.contains(&reference) {
            crate::admission::blend::validate("inspect_research_blend", reference)
                .map_err(|_| Error::Corrupt)?;
            refs.push(reference);
        }
    }
    Ok(refs)
}

async fn current(
    authority: &AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    id: &str,
) -> Result<Value> {
    let tx = authority.sql();
    let state = history::authoring_state(tx, subject, id)
        .await?
        .ok_or(Error::Denied)?;
    weighted::reopen(tx, subject, &state.draft["callback"]).await?;
    strategy_view::load_record(authority, subject, &state.draft).await?;
    state.observation(state.draft.clone(), &state.digest)
}

pub(in crate::admission) async fn list(
    authority: &AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    after: &str,
    limit: i64,
) -> Result<(Vec<Value>, String)> {
    // 发布会改变当前稿的状态。指针变化也要使旧游标失效，避免两页混用不同快照。
    let (rows,version)=directory::page_rows(authority.sql(),r#"
        SELECT CASE WHEN a.current_revision_fingerprint IS DISTINCT FROM d.base_revision_fingerprint
                 THEN a.current_revision_fingerprint ELSE o.payload->'result'->>'draft_fingerprint' END COLLATE "C" AS anchor,
               d.strategy_id
        FROM public.private_strategy_draft d
        LEFT JOIN public.private_strategy_asset a USING(strategy_id)
        LEFT JOIN public.private_strategy_authoring_outcome o ON o.command_id::text=d.payload->>'save_command_id' AND o.owner=$1 AND o.strategy_id=d.strategy_id
        WHERE d.payload->>'owner'=$1 AND d.payload->'callback' ? 'author_target' ORDER BY anchor"#,&[&subject.id()],after,limit).await?;
    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        let observation = current(authority, subject, row.get(1)).await?;
        let item = product::status(observation)?;
        let key = if item["is_unpublished_current_draft"] == true {
            &item["draft_fingerprint"]
        } else {
            &item["current_revision_fingerprint"]
        };
        if key != row.get::<_, &str>(0) {
            return Err(Error::Corrupt);
        }
        items.push(item);
    }
    Ok((items, version))
}

async fn published(
    authority: &AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    id: &str,
    hash: &Value,
) -> Result<Value> {
    let record = original_revision(authority.sql(), subject, id, pin(hash)?).await?;
    strategy_view::load_record(authority, subject, &record).await?;
    editable(&record["callback"])
}

pub(super) async fn read(
    settings: &PostgresSettings,
    subject: &AuthenticatedSubject,
    op: &str,
    body: &Value,
) -> Result<Value> {
    if op == "list_strategy_drafts" {
        return directory::list(settings, subject, op, body).await;
    }
    let id = strategy_id(&body["strategy_id"])?;
    AuthoritySession::connect(settings)
        .await?
        .control_snapshot(async |authority| match op {
            "current_strategy_draft" => {
                exact_fields(body, &["strategy_id"])?;
                let observation = current(authority, subject, id).await?;
                let plan = editable(&observation["draft"]["callback"])?;
                Ok(json!({"status":product::status(observation)?,"plan":plan}))
            }
            "strategy_revision_history" => history::page(authority, subject, id, body).await,
            "copy_strategy_revision" => {
                exact_fields(body, &["strategy_id", "strategy_revision_fingerprint"])?;
                published(
                    authority,
                    subject,
                    id,
                    &body["strategy_revision_fingerprint"],
                )
                .await
            }
            "compare_strategy_revisions" => {
                exact_fields(
                    body,
                    &[
                        "strategy_id",
                        "left_revision_fingerprint",
                        "right_revision_fingerprint",
                    ],
                )?;
                let left =
                    published(authority, subject, id, &body["left_revision_fingerprint"]).await?;
                let right =
                    published(authority, subject, id, &body["right_revision_fingerprint"]).await?;
                differences(&left, &right)
            }
            _ => Err(Error::Denied),
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn editor_checks_all_blend_sources_before_delivery() {
        let a =
            json!({"blend":{"blend_id":"private.blend.a","revision_fingerprint":"a".repeat(64)}});
        let b =
            json!({"blend":{"blend_id":"private.blend.b","revision_fingerprint":"b".repeat(64)}});
        let mut page = json!({"items":[a,{"blend":null},b,a]});
        assert_eq!(
            blend_references("list_strategy_drafts", &page).unwrap(),
            [&a["blend"], &b["blend"]]
        );
        assert_eq!(
            blend_references("strategy_revision_history", &page).unwrap(),
            [&a["blend"], &b["blend"]]
        );
        let pair = json!({"left":a,"right":b});
        assert_eq!(
            blend_references("compare_strategy_revisions", &pair).unwrap(),
            [&a["blend"], &b["blend"]]
        );
        assert_eq!(
            blend_references("current_strategy_draft", &json!({"plan":a})).unwrap(),
            [&a["blend"]]
        );
        assert_eq!(
            blend_references("copy_strategy_revision", &b).unwrap(),
            [&b["blend"]]
        );
        page["items"][2] = json!({});
        assert_eq!(
            blend_references("list_strategy_drafts", &page),
            Err(Error::Corrupt)
        );
    }

    #[test]
    fn editable_plan_preserves_omitted_parameters_and_rejects_other_instruments() {
        let (mut plan, published) = product::tests::inputs();
        let build = |plan: &Value| {
            product::assemble(
                plan,
                json!({"entry_point":MOVING_AVERAGE_ENTRY,"artifact_sha256":"a".repeat(64)}),
                &plan["factors"],
                None,
                &published,
            )
            .unwrap()
        };
        plan["factors"]["fast"]["parameters"] = json!({});
        let mut callback = build(&plan);
        let a = editable(&callback).unwrap();
        assert_eq!(a["factors"]["fast"]["parameters"], json!({}));
        assert_eq!(a["target"]["market"], "BINANCE_SPOT");
        assert!(a.get("definition").is_none() && a.get("callback").is_none());
        callback["author_target"]["instrument_id"] = json!("ETHUSDT.BINANCE");
        assert_eq!(editable(&callback), Err(Error::Corrupt));
        plan["factors"]["fast"]["parameters"] = json!({"period":30});
        plan["strategy_parameters"]["buy_limit"] = json!({"decimal":"57800"});
        let b = editable(&build(&plan)).unwrap();
        assert_eq!(
            b["factors"]["fast"]["parameters"]["period"],
            json!({"integer":"30"})
        );
        let diff = differences(&a, &b).unwrap();
        assert_eq!(diff["changed_factors"], json!(["fast"]));
        assert_eq!(diff["changed_parameters"], json!(["buy_limit"]));
        assert_eq!(diff["target_changed"], false);
    }
}
