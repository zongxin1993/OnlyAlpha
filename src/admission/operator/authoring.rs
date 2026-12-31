//! 因子提案只接受 HTTP 身份层授予的专用能力。普通操作员和通用作业权限不参与分权。
use super::*;
use crate::{
    admission::{
        application::Operation,
        backtest::{pin, text},
    },
    factor_confirmation::{
        ConfirmedFactor, ProposalGrant, ProposalKey, ProposalOrigin, PublishedFactor,
        StageFactorProposal,
    },
};

#[derive(Clone, Copy)]
pub(crate) enum Actor<'a> {
    Owner,
    Proposer(&'a ProposalKey),
    BuildRequester,
    StrategyAuthor,
}

impl Actor<'_> {
    pub(crate) fn check(self, op: &str) -> Result<Operation, AdmissionError> {
        match (self, op) {
            (Self::StrategyAuthor, "save_strategy_draft" | "publish_strategy_revision") => {
                Ok(Operation::Update)
            }
            (
                Self::StrategyAuthor,
                "list_strategy_templates"
                | "strategy_from_template"
                | "describe_strategy"
                | "preview_strategy"
                | "list_strategy_drafts"
                | "strategy_from_research"
                | "strategy_revision_history"
                | "current_strategy_draft"
                | "copy_strategy_revision"
                | "compare_strategy_revisions"
                | "observe_strategy_draft"
                | "observe_strategy_revision",
            ) => Ok(Operation::Observe),
            (Self::BuildRequester, "request_factor_build") => Ok(Operation::Update),
            (Self::BuildRequester, "factor_build_status") => Ok(Operation::Observe),
            (
                Self::Owner,
                "grant_factor_proposals"
                | "revoke_factor_grant"
                | "confirm_factor_proposal"
                | "publish_factor",
            )
            | (Self::Proposer(_), "stage_factor_proposal") => Ok(Operation::Update),
            (
                Self::Owner,
                "observe_factor_grant"
                | "review_factor_proposal"
                | "observe_factor_confirmation"
                | "observe_factor_publication",
            )
            | (Self::Proposer(_), "read_factor_bases" | "observe_factor_proposal") => {
                Ok(Operation::Observe)
            }
            _ => Err(AdmissionError::Denied),
        }
    }
}

fn expected(value: &Value) -> Result<Option<String>, AdmissionError> {
    if value.is_null() {
        Ok(None)
    } else {
        Ok(Some(pin(value)?.to_owned()))
    }
}

fn stage_input(body: &Value) -> Result<StageFactorProposal, AdmissionError> {
    let origin = &body["origin"];
    let candidate = &body["candidate"];
    Ok(StageFactorProposal {
        origin: ProposalOrigin {
            session_id: command(&origin["session_id"])?,
            event_fingerprint: pin(&origin["event_fingerprint"])?.to_owned(),
            result_fingerprint: pin(&origin["result_fingerprint"])?.to_owned(),
            workflow_fingerprint: pin(&origin["workflow_fingerprint"])?.to_owned(),
            model_revision: pin(&origin["model_revision"])?.to_owned(),
        },
        asset_name: text(&candidate["asset_name"])?.to_owned(),
        source_text: candidate["source_text"]
            .as_str()
            .ok_or(AdmissionError::Invalid)?
            .to_owned(),
        display_name: text(&candidate["name"])?.to_owned(),
        usage_summary: candidate["purpose"]
            .as_str()
            .ok_or(AdmissionError::Invalid)?
            .to_owned(),
        hypothesis: candidate["hypothesis"]
            .as_str()
            .ok_or(AdmissionError::Invalid)?
            .to_owned(),
        expected_proposal_fingerprint: expected(&body["expected_proposal_fingerprint"])?,
        expected_revision_fingerprint: expected(&body["expected_revision_fingerprint"])?,
        expected_draft_fingerprint: expected(&body["expected_draft_fingerprint"])?,
        expected_display_fingerprint: expected(&body["expected_display_fingerprint"])?,
    })
}

fn grant_input(body: &Value) -> Result<ProposalGrant, AdmissionError> {
    let raw = text(&body["expires_at_unix_ms"])?;
    let expires = raw
        .parse::<i64>()
        .ok()
        .filter(|n| *n > 0 && n.to_string() == raw)
        .ok_or(AdmissionError::Invalid)?;
    Ok(ProposalGrant {
        grant_id: command(&body["grant_id"])?,
        service_subject: text(&body["service_subject"])?.to_owned(),
        credential_sha256: pin(&body["credential_sha256"])?.to_owned(),
        proposal_limit: body["proposal_limit"]
            .as_u64()
            .and_then(|n| n.try_into().ok())
            .ok_or(AdmissionError::Invalid)?,
        expires_at_unix_ms: expires,
    })
}

// 只传递供人工核对的正式字段。当前读取基线不能覆盖提案当时的基线。
fn review(original: &Value) -> Value {
    let preview = &original["preview"];
    let draft = &preview["draft"];
    json!({
        "command_id":original["command_id"], "proposal_fingerprint":original["proposal_fingerprint"],
        "service_subject":original["service_subject"], "factor_id":original["factor_id"],
        "origin":original["origin"],
        "candidate":{"asset_name":draft["asset_name"],"source_text":draft["source_text"],
            "name":preview["name"],"purpose":preview["purpose"],"hypothesis":preview["hypothesis"]},
        "source_sha256":draft["source_sha256"], "canonical_expression":draft["canonical_expression"],
        "expression_fingerprint":draft["expression_fingerprint"],"allowed_inputs":draft["allowed_inputs"],
        "draft_fingerprint":preview["draft_fingerprint"],
        "bases":{"factor_id":original["factor_id"],"expected_proposal_fingerprint":original["supersedes"],
            "expected_revision_fingerprint":draft["base_revision_fingerprint"],
            "expected_draft_fingerprint":original["expected_draft_fingerprint"],
            "expected_display_fingerprint":original["expected_display_fingerprint"]},
        "current_bases":original["current_bases"]
    })
}

fn confirmation(factor: &ConfirmedFactor) -> Value {
    json!({"command_id":factor.command_id().as_str(),"factor_id":factor.factor_id(),
        "proposal_fingerprint":factor.proposal_fingerprint(),"draft_fingerprint":factor.draft_fingerprint(),
        "display_fingerprint":factor.display_fingerprint()})
}

fn publication(factor: &PublishedFactor) -> Value {
    json!({"command_id":factor.publication_command_id().as_str(),"factor_id":factor.factor_id(),
        "confirmation_command_id":factor.confirmation_command_id().as_str(),
        "proposal_fingerprint":factor.proposal_fingerprint(),"revision_fingerprint":factor.revision_fingerprint(),
        "parent_revision_fingerprint":factor.parent_revision_fingerprint(),"source_sha256":factor.source_sha256()})
}

fn check_publication(body: &Value, accepted: Value) -> Result<(), AdmissionError> {
    if accepted
        != json!({"command_id":body["confirmation_command_id"],"factor_id":body["factor_id"],
        "proposal_fingerprint":body["proposal_fingerprint"],"draft_fingerprint":body["draft_fingerprint"],
        "display_fingerprint":body["display_fingerprint"]})
    {
        return Err(AdmissionError::Conflict);
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn assert_proposal_review(mut original: Value, stage: &Value) {
    // 使用正式提案服务编译的原件，模拟读回时已经出现下一份提案。
    original["proposal_fingerprint"] = json!("d".repeat(64));
    original["current_bases"] = json!({"factor_id":original["factor_id"],
        "expected_proposal_fingerprint":"f".repeat(64),
        "expected_revision_fingerprint":null,"expected_draft_fingerprint":null,
        "expected_display_fingerprint":null});
    let view = review(&original);
    assert_eq!(view["candidate"], stage["candidate"]);
    assert_eq!(view["origin"], stage["origin"]);
    assert_eq!(view["current_bases"], original["current_bases"]);
    assert!(view.get("owner").is_none() && view.get("grant_fingerprint").is_none());
    let mut wire = stage.clone();
    for field in [
        "expected_proposal_fingerprint",
        "expected_revision_fingerprint",
        "expected_draft_fingerprint",
        "expected_display_fingerprint",
    ] {
        assert_eq!(view["bases"][field], stage[field]);
        wire[field] = view["bases"][field].clone();
    }
    let input = stage_input(&wire).unwrap();
    assert_eq!(
        input.source_text,
        view["candidate"]["source_text"].as_str().unwrap()
    );
    assert_eq!(
        input.expected_revision_fingerprint.as_deref(),
        stage["expected_revision_fingerprint"].as_str()
    );
}

#[test]
fn publication_requires_the_exact_human_confirmation() {
    let accepted = json!({"command_id":"cba193dd-caf1-4132-b358-fe19a36c659a",
        "factor_id":"private.factor.sma","proposal_fingerprint":"a".repeat(64),
        "draft_fingerprint":"b".repeat(64),"display_fingerprint":"c".repeat(64)});
    let mut body = accepted.clone();
    body["confirmation_command_id"] = accepted["command_id"].clone();
    body["command_id"] = json!("27571d59-290f-41c1-ad0f-f9944b553e21");
    assert!(check_publication(&body, accepted.clone()).is_ok());
    for field in [
        "confirmation_command_id",
        "factor_id",
        "proposal_fingerprint",
        "draft_fingerprint",
        "display_fingerprint",
    ] {
        let mut changed = body.clone();
        changed[field] = json!("e".repeat(64));
        assert!(
            matches!(
                check_publication(&changed, accepted.clone()),
                Err(AdmissionError::Conflict)
            ),
            "{field}"
        );
    }
}

impl AdmissionOperator {
    pub(in crate::admission) async fn author(
        &self,
        actor: Actor<'_>,
        op: &str,
        body: &Value,
    ) -> Result<Value, AdmissionError> {
        let action = actor.check(op)?;
        if !self.subject.requires_source_check() {
            return Err(AdmissionError::Denied);
        }
        if action == Operation::Update {
            self.write_ready?;
            diagnostic::business(self.settings.semantic_store(), self.subject.id())?;
        }
        let factors = &self.factors;
        let subject = &self.subject;
        if let (Actor::Proposer(key), "read_factor_bases") = (actor, op) {
            return Ok(factors
                .edit_bases(key, subject.id(), &command(&body["session_id"])?)
                .await?);
        }
        let id = command(&body["command_id"])?;
        match (actor, op) {
            (Actor::Proposer(key), "stage_factor_proposal" | "observe_factor_proposal") => {
                let pin = if op == "stage_factor_proposal" {
                    factors
                        .stage_scoped(key, subject.id(), id.clone(), stage_input(body)?)
                        .await?
                } else {
                    factors.observe_stage(key, subject.id(), &id).await?
                };
                Ok(json!({"command_id":id.as_str(),"proposal_fingerprint":pin}))
            }
            (Actor::Owner, "grant_factor_proposals") => {
                let input = grant_input(body)?;
                let result = factors.grant(subject, id.clone(), input).await?;
                Ok(
                    json!({"command_id":id.as_str(),"grant_id":body["grant_id"],"grant_fingerprint":result}),
                )
            }
            (Actor::Owner, "revoke_factor_grant") => {
                let grant = command(&body["grant_id"])?;
                factors.revoke(subject, id.clone(), &grant).await?;
                Ok(json!({"command_id":id.as_str(),"grant_id":grant.as_str()}))
            }
            (Actor::Owner, "observe_factor_grant") => {
                let revoke = match text(&body["action"])? {
                    "GRANT" => false,
                    "REVOKE" => true,
                    _ => return Err(AdmissionError::Invalid),
                };
                Ok(factors.observe_grant(subject, &id, revoke).await?)
            }
            (Actor::Owner, "review_factor_proposal") => {
                Ok(review(&factors.review_stage(subject, &id).await?))
            }
            (Actor::Owner, "confirm_factor_proposal") => Ok(confirmation(
                &factors
                    .confirm(subject, id, pin(&body["proposal_fingerprint"])?)
                    .await?,
            )),
            (Actor::Owner, "observe_factor_confirmation") => Ok(confirmation(
                &factors.observe_confirmation(subject, &id).await?,
            )),
            (Actor::Owner, "publish_factor" | "observe_factor_publication") => {
                let original = command(&body["confirmation_command_id"])?;
                let confirmed = factors.observe_confirmation(subject, &original).await?;
                let published = if op == "publish_factor" {
                    check_publication(body, confirmation(&confirmed))?;
                    factors.publish_confirmed(subject, id, &confirmed).await?
                } else {
                    factors
                        .observe_publication(subject, &id, &confirmed)
                        .await?
                };
                Ok(publication(&published))
            }
            _ => Err(AdmissionError::Denied),
        }
    }
}
