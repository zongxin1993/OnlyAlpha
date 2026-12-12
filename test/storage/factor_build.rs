use std::collections::BTreeMap;

use onlyalpha::factor_build::{BuildError, FactorBuildService, FactorParameter};
use onlyalpha_json::json;

use super::{factor_confirmation::publish_test_factor, subject, unique_command};

#[cfg(target_os = "macos")]
mod second_artifact;

#[tokio::test]
async fn storage_factor_build_certifies_exact_parameters_and_reads_ready() {
    #[cfg(target_os = "macos")]
    if let Some(original) = second_artifact::original_publication() {
        second_artifact::certify(original).await;
        return;
    }
    let owner = subject();
    let name = asset_name();
    let source = json!({
        "factor_set": "onlyalpha.private",
        "factor_set_version": "1",
        "name": name,
        "description": "Closed price moving average for controlled certification",
        "precision": "q28",
        "parameters": {"period": {"type":"integer", "default":3, "minimum":2, "maximum":4}},
        "expression": "ExactRollingMean($close, :period)",
    })
    .to_string();
    let factor = publish_test_factor(&owner, &name, &source).await;
    let builder = FactorBuildService::from_env().unwrap();
    let reader = FactorBuildService::from_env().unwrap();
    let defaults = BTreeMap::new();
    let two = BTreeMap::from([("period".to_owned(), FactorParameter::Integer(2))]);
    let three = BTreeMap::from([("period".to_owned(), FactorParameter::Integer(3))]);
    let four = BTreeMap::from([("period".to_owned(), FactorParameter::Integer(4))]);
    let invalid = BTreeMap::from([("period".to_owned(), FactorParameter::Integer(5))]);

    assert_eq!(
        reader.ready(&owner, &factor, &defaults).await,
        Err(BuildError::NotReady)
    );
    let (first, repeat) = tokio::join!(
        builder.build(&owner, &factor, &defaults),
        builder.build(&owner, &factor, &defaults),
    );
    let default_ready = first.unwrap();
    assert_eq!(repeat.unwrap(), default_ready);
    assert_eq!(
        reader.ready(&owner, &factor, &defaults).await.unwrap(),
        default_ready
    );
    assert_eq!(
        default_ready.revision_fingerprint(),
        factor.revision_fingerprint()
    );
    assert_eq!(default_ready.source_sha256(), factor.source_sha256());
    assert_eq!(default_ready.request_context(), "DEFAULT");
    assert_eq!(
        reader.ready(&owner, &factor, &two).await,
        Err(BuildError::NotReady)
    );
    assert_eq!(
        builder.build(&owner, &factor, &invalid).await,
        Err(BuildError::InvalidParameters)
    );

    let equal = builder.build(&owner, &factor, &three).await.unwrap();
    assert_eq!(
        equal.parameters_fingerprint(),
        default_ready.parameters_fingerprint()
    );
    assert_eq!(
        equal.certificate_fingerprint(),
        default_ready.certificate_fingerprint()
    );
    assert_eq!(equal.proof_fingerprint(), default_ready.proof_fingerprint());
    assert_ne!(
        equal.requested_parameters_fingerprint(),
        default_ready.requested_parameters_fingerprint()
    );

    let (two_ready, four_ready) = tokio::join!(
        builder.build(&owner, &factor, &two),
        builder.build(&owner, &factor, &four),
    );
    let two_ready = two_ready.unwrap();
    let four_ready = four_ready.unwrap();
    assert_eq!(
        two_ready.program_fingerprint(),
        default_ready.program_fingerprint()
    );
    assert_eq!(
        four_ready.program_fingerprint(),
        default_ready.program_fingerprint()
    );
    assert_ne!(
        two_ready.parameters_fingerprint(),
        four_ready.parameters_fingerprint()
    );
    assert_ne!(
        two_ready.certificate_fingerprint(),
        four_ready.certificate_fingerprint()
    );
    assert_ne!(
        two_ready.proof_fingerprint(),
        four_ready.proof_fingerprint()
    );
    assert_eq!(
        reader.ready(&owner, &factor, &two).await.unwrap(),
        two_ready
    );
    assert_eq!(
        reader.ready(&owner, &factor, &four).await.unwrap(),
        four_ready
    );

    #[cfg(target_os = "macos")]
    {
        second_artifact::run(&factor, &default_ready).await;
        assert_eq!(
            reader.ready(&owner, &factor, &defaults).await.unwrap(),
            default_ready
        );
    }
}

#[tokio::test]
async fn storage_factor_build_rejects_wrong_scope_and_uncertified_formula() {
    let owner = subject();
    let stranger = onlyalpha::admission::AuthenticatedSubject::from_authenticated_identity(
        &format!("builder_observer_{}", unique_command().as_str()),
    )
    .unwrap();
    let certified = asset_name();
    let uncertified = asset_name();
    let factor = publish_test_factor(
        &owner,
        &certified,
        &source(&certified, "Mean($close, 3) - $close"),
    )
    .await;
    let other = publish_test_factor(
        &owner,
        &uncertified,
        &source(&uncertified, "Mean($close, 5)"),
    )
    .await;
    let builder = FactorBuildService::from_env().unwrap();
    let reader = FactorBuildService::from_env().unwrap();
    let defaults = BTreeMap::new();
    assert_eq!(
        builder.build(&stranger, &factor, &defaults).await,
        Err(BuildError::Denied)
    );
    let expected = builder.build(&owner, &factor, &defaults).await.unwrap();
    assert_eq!(
        reader.ready(&owner, &factor, &defaults).await.unwrap(),
        expected
    );
    assert_eq!(
        reader.ready(&stranger, &factor, &defaults).await,
        Err(BuildError::Denied)
    );
    assert_eq!(
        builder.build(&owner, &other, &defaults).await,
        Err(BuildError::UnsupportedCertification)
    );
    assert!(reader.ready(&owner, &other, &defaults).await.is_err());
}

fn asset_name() -> String {
    format!("build_{}", unique_command().as_str().replace('-', ""))
}

fn source(name: &str, expression: &str) -> String {
    json!({
        "factor_set": "onlyalpha.private",
        "factor_set_version": "1",
        "name": name,
        "expression": expression,
    })
    .to_string()
}
