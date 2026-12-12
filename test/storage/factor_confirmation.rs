use std::{fmt::Write, fs::File, io::Read, time::SystemTime};

use onlyalpha::{
    admission::AuthenticatedSubject,
    factor_confirmation::{
        FactorConfirmationError as Error, FactorConfirmationService, ProposalGrant, ProposalOrigin,
        PublishedFactor, StageFactorProposal,
    },
};
use sha2::{Digest, Sha256};

use super::{subject, unique_command};

fn digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

const SOURCE: &str = r#"{"factor_set":"onlyalpha.private","factor_set_version":"1","name":"price_close","description":"Closed price","expression":"$close"}"#;

async fn grant(
    service: &FactorConfirmationService,
    owner: &AuthenticatedSubject,
    limit: u32,
) -> String {
    let grant_id = unique_command();
    let mut secret = [0_u8; 32];
    File::open("/dev/urandom")
        .and_then(|mut input| input.read_exact(&mut secret))
        .expect("无法准备 Agent 凭据");
    let mut credential = format!("oa-proposal-v1.{}.", grant_id.as_str());
    for byte in secret {
        write!(credential, "{byte:02x}").expect("凭据编码失败");
    }
    let expires_at_unix_ms = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
        + 3_600_000;
    service
        .grant(
            owner,
            unique_command(),
            ProposalGrant {
                grant_id,
                service_subject: "storage-agent".to_owned(),
                credential_sha256: digest(credential.as_bytes()),
                proposal_limit: limit,
                expires_at_unix_ms,
            },
        )
        .await
        .expect("正式授权失败");
    credential
}

fn proposal(asset_name: &str, source_text: &str) -> StageFactorProposal {
    let occurrence = digest(unique_command().as_str().as_bytes());
    StageFactorProposal {
        origin: ProposalOrigin {
            session_id: unique_command(),
            event_fingerprint: occurrence.clone(),
            result_fingerprint: occurrence,
            model_revision: "a".repeat(64),
            workflow_fingerprint: "b".repeat(64),
        },
        asset_name: asset_name.to_owned(),
        source_text: source_text.to_owned(),
        display_name: "收盘价".to_owned(),
        usage_summary: "验证只用闭合记录".to_owned(),
        hypothesis: "上一个已闭合时点可观察".to_owned(),
        expected_proposal_fingerprint: None,
        expected_draft_fingerprint: None,
        expected_display_fingerprint: None,
    }
}

pub(super) async fn stage_factor(
    service: &FactorConfirmationService,
    owner: &AuthenticatedSubject,
) -> String {
    let credential = grant(service, owner, 1).await;
    service
        .stage(
            &credential,
            unique_command(),
            proposal("price_close", SOURCE),
        )
        .await
        .expect("正式登记失败")
}

pub(super) async fn publish_test_factor(
    owner: &AuthenticatedSubject,
    asset_name: &str,
    source_json: &str,
) -> PublishedFactor {
    let service = FactorConfirmationService::from_env().expect("无法加载因子确认配置");
    let credential = grant(&service, owner, 1).await;
    let staged = service
        .stage(
            &credential,
            unique_command(),
            proposal(asset_name, source_json),
        )
        .await
        .expect("正式登记失败");
    let confirmed = service
        .confirm(owner, unique_command(), &staged)
        .await
        .expect("正式确认失败");
    let published = service
        .publish_confirmed(owner, unique_command(), &confirmed)
        .await
        .expect("正式发布失败");
    service.close().await.expect("无法释放因子写入会话");
    published
}

#[tokio::test]
async fn storage_factor_confirmation_binds_original_command_and_revision() {
    let service = FactorConfirmationService::from_env().expect("无法加载因子确认配置");
    let owner = subject();
    let other = AuthenticatedSubject::from_authenticated_identity("storage-unrelated-factor-owner")
        .unwrap();
    let staged = stage_factor(&service, &owner).await;
    let confirmation = unique_command();
    assert_eq!(
        service.confirm(&other, unique_command(), &staged).await,
        Err(Error::Denied)
    );
    let (first, concurrent) = tokio::join!(
        service.confirm(&owner, confirmation.clone(), &staged),
        service.confirm(&owner, confirmation.clone(), &staged),
    );
    let confirmed = first.expect("因子确认失败");
    assert_eq!(concurrent.unwrap(), confirmed);
    assert_eq!(confirmed.command_id(), &confirmation);
    assert_eq!(confirmed.proposal_fingerprint(), staged);
    assert_eq!(
        service.confirm(&owner, unique_command(), &staged).await,
        Err(Error::Conflict)
    );
    assert_eq!(
        service
            .confirm(&owner, confirmation.clone(), &"c".repeat(64))
            .await,
        Err(Error::Conflict)
    );
    let independent = FactorConfirmationService::from_env().unwrap();
    assert_eq!(
        independent
            .observe_confirmation(&other, &confirmation)
            .await,
        Err(Error::Denied)
    );
    assert_eq!(
        independent
            .observe_confirmation(&owner, &unique_command())
            .await,
        Err(Error::MissingEvidence)
    );
    assert_eq!(
        independent
            .observe_confirmation(&owner, &confirmation)
            .await
            .unwrap(),
        confirmed
    );
    let publication = unique_command();
    assert_eq!(
        service
            .publish_confirmed(&other, publication.clone(), &confirmed)
            .await,
        Err(Error::Denied)
    );
    let published = service
        .publish_confirmed(&owner, publication.clone(), &confirmed)
        .await
        .expect("因子发布失败");
    assert_eq!(published.factor_id(), confirmed.factor_id());
    assert_eq!(published.confirmation_command_id(), &confirmation);
    assert_eq!(published.source_sha256(), digest(SOURCE.as_bytes()));
    assert_eq!(
        service
            .publish_confirmed(&owner, publication.clone(), &confirmed)
            .await
            .unwrap(),
        published
    );
    assert_eq!(
        service
            .publish_confirmed(&owner, unique_command(), &confirmed)
            .await,
        Err(Error::Conflict)
    );
    assert_eq!(
        independent
            .observe_confirmation(&owner, &confirmation)
            .await
            .unwrap(),
        confirmed
    );
    let unrelated = stage_factor(&service, &owner).await;
    let unrelated_confirmation = service
        .confirm(&owner, unique_command(), &unrelated)
        .await
        .unwrap();
    service.close().await.unwrap();
    assert_eq!(
        independent
            .observe_publication(&owner, &unique_command(), &confirmed)
            .await,
        Err(Error::MissingEvidence)
    );
    assert_eq!(
        independent
            .observe_publication(&owner, &confirmation, &confirmed)
            .await,
        Err(Error::Conflict)
    );
    assert_eq!(
        independent
            .observe_publication(&owner, &publication, &unrelated_confirmation)
            .await,
        Err(Error::Conflict)
    );
    assert_eq!(
        independent
            .observe_publication(&owner, &publication, &confirmed)
            .await
            .unwrap(),
        published
    );
    assert_eq!(
        service
            .publish_confirmed(&owner, publication, &confirmed)
            .await,
        Err(Error::WriterClosed)
    );
}

#[tokio::test]
async fn storage_factor_confirmation_rejects_superseded_input_and_revoked_agent() {
    let service = FactorConfirmationService::from_env().expect("无法加载因子确认配置");
    let owner = subject();
    let credential = grant(&service, &owner, 3).await;
    let first = proposal("price_close", SOURCE);
    let session_id = first.origin.session_id.clone();
    let stage_command = unique_command();
    let staged = service
        .stage(&credential, stage_command, first)
        .await
        .unwrap();
    let mut replacement = proposal("price_close", SOURCE);
    replacement.origin.session_id = session_id.clone();
    replacement.expected_proposal_fingerprint = Some(staged.clone());
    let later = service
        .stage(&credential, unique_command(), replacement)
        .await
        .unwrap();
    assert_eq!(
        service.confirm(&owner, unique_command(), &staged).await,
        Err(Error::Conflict)
    );
    let prior_command = unique_command();
    let prior = service
        .confirm(&owner, prior_command.clone(), &later)
        .await
        .unwrap();
    let mut update = proposal("price_close", SOURCE);
    update.origin.session_id = session_id;
    update.expected_proposal_fingerprint = Some(later);
    update.expected_draft_fingerprint = Some(prior.draft_fingerprint().to_owned());
    update.expected_display_fingerprint = Some(prior.display_fingerprint().to_owned());
    update.display_name = "前一时点收盘价".to_owned();
    update.hypothesis = "修订已确认因子的假设".to_owned();
    let newest = service
        .stage(&credential, unique_command(), update)
        .await
        .unwrap();
    assert_eq!(
        service
            .stage(
                &credential,
                unique_command(),
                proposal("price_close", SOURCE)
            )
            .await,
        Err(Error::GrantExhausted)
    );
    let grant_id =
        onlyalpha::admission::CommandId::parse(credential.split('.').nth(1).unwrap()).unwrap();
    service
        .revoke(&owner, unique_command(), &grant_id)
        .await
        .unwrap();
    assert_eq!(
        service
            .stage(
                &credential,
                unique_command(),
                proposal("price_close", SOURCE)
            )
            .await,
        Err(Error::Denied)
    );
    let confirmed = service
        .confirm(&owner, unique_command(), &newest)
        .await
        .expect("已登记提案不依赖 Agent 在线");
    assert_eq!(confirmed.proposal_fingerprint(), newest);
    assert_ne!(confirmed.draft_fingerprint(), prior.draft_fingerprint());
    assert_ne!(confirmed.display_fingerprint(), prior.display_fingerprint());
    assert_eq!(
        service
            .observe_confirmation(&owner, &prior_command)
            .await
            .unwrap(),
        prior
    );
    assert_eq!(
        service
            .publish_confirmed(&owner, unique_command(), &prior)
            .await,
        Err(Error::Conflict)
    );
    service.close().await.unwrap();
}
