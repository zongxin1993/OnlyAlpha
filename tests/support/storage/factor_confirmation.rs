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
        expected_revision_fingerprint: None,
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

include!("../../issue/test_storage_factor_confirmation.rs");
