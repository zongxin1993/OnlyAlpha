use std::collections::BTreeMap;

use onlyalpha_json::Value;
use tokio_postgres::{Row, Transaction, types::FromSql};

use crate::{
    factor_build::{
        BuildError, BuildState, FactorParameter, PreparedBuild, ReadyFactorBinding, SOURCE_LIMIT,
    },
    factor_confirmation::PublishedFactor,
    publication::Error as PublicationError,
    storage::{AuthoritySession, PostgresSettings},
};

const SELECT_REQUEST: &str = "
    SELECT state, requested_parameters_payload, build_environment_fingerprint, failure_code
    FROM public.factor_build_request
    WHERE revision_fingerprint = $1 AND requested_parameters_fingerprint = $2
      AND request_context = $3";

const SELECT_READY: &str = "
    SELECT r.factor_id, r.source_sha256, b.state, b.requested_parameters_payload,
           b.build_environment_fingerprint, b.program_fingerprint, b.certificate_fingerprint,
           p.source_sha256, p.payload, c.revision_fingerprint, c.program_fingerprint,
           c.source_sha256, c.parameters_fingerprint, c.parameters_payload, c.payload,
           a.proof_fingerprint, a.payload, b.failure_code
    FROM public.private_factor_revision r
    JOIN public.factor_build_request b ON b.revision_fingerprint = r.revision_fingerprint
    LEFT JOIN public.factor_built_program p ON p.program_fingerprint = b.program_fingerprint
    LEFT JOIN public.factor_parameter_certificate c ON c.certificate_fingerprint = b.certificate_fingerprint
    LEFT JOIN public.calculation_build_proof a ON a.build_key = $4
    WHERE r.revision_fingerprint = $1 AND b.requested_parameters_fingerprint = $2
      AND b.request_context = $3";

pub(crate) async fn build_factor(
    settings: &PostgresSettings,
    artifact: &str,
    factor: &PublishedFactor,
    overrides: &BTreeMap<String, FactorParameter>,
) -> Result<(), BuildError> {
    let mut session = AuthoritySession::connect_builder(settings).await?;
    let outcome = session
        .durable(async |authority| {
            let tx = authority.sql();
            // Only the verified Builder credential reads the original, immutable
            // source column. The supplied handle pins the publication and subject.
            let revision = tx
                .query_opt(
                    "SELECT factor_id, source_sha256,
                    CASE WHEN octet_length(source_text) <= $2 THEN source_text END,
                    payload->>'owner', payload->>'confirmation_command_id',
                    payload->>'proposal_fingerprint', payload->>'asset_name',
                    payload->>'canonical_expression', payload->>'expression_fingerprint'
             FROM public.private_factor_revision WHERE revision_fingerprint = $1",
                    &[&factor.revision_fingerprint(), &(SOURCE_LIMIT as i32)],
                )
                .await
                .map_err(|_| BuildError::Unavailable)?
                .ok_or(BuildError::Denied)?;
            if value::<&str>(&revision, 0)? != factor.factor_id()
                || value::<&str>(&revision, 1)? != factor.source_sha256()
                || value::<&str>(&revision, 3)? != factor.owner_subject_id()
                || value::<&str>(&revision, 4)? != factor.confirmation_command_id().as_str()
                || value::<&str>(&revision, 5)? != factor.proposal_fingerprint()
                || value::<&str>(&revision, 6)? != factor.asset_name()
            {
                return Err(BuildError::Corrupt);
            }
            let build = PreparedBuild::new(artifact, factor, value(&revision, 2)?, overrides)?;
            build.verify_frozen_expression(value(&revision, 7)?, value(&revision, 8)?)?;
            publish(tx, &build).await
        })
        .await?;
    match outcome {
        BuildOutcome::Ready => Ok(()),
        BuildOutcome::Failed => Err(BuildError::CertificationFailed),
    }
}

enum BuildOutcome {
    Ready,
    Failed,
}

async fn request_context<'a>(
    tx: &Transaction<'_>,
    build: &'a PreparedBuild,
    writable: bool,
) -> Result<&'a str, BuildError> {
    if !build.requests_default {
        return Ok(&build.environment);
    }
    let sql = if writable {
        format!("{SELECT_REQUEST} FOR UPDATE")
    } else {
        SELECT_REQUEST.to_owned()
    };
    let original = tx
        .query_opt(
            &sql,
            &[
                &build.binding().revision_fingerprint(),
                &build.request.fingerprint,
                &"DEFAULT",
            ],
        )
        .await
        .map_err(|_| BuildError::Unavailable)?
        .ok_or(BuildError::Corrupt)?;
    if value::<&str>(&original, 1)? != build.request.payload {
        return Err(BuildError::Corrupt);
    }
    match (
        value::<&str>(&original, 0)?,
        value::<Option<&str>>(&original, 2)?,
    ) {
        ("BUILDING", None) => Ok("DEFAULT"),
        ("READY" | "FAILED", Some(environment)) if environment == build.environment => {
            Ok("DEFAULT")
        }
        ("READY" | "FAILED", Some(_)) => Ok(&build.environment),
        _ => Err(BuildError::Corrupt),
    }
}

async fn publish(tx: &Transaction<'_>, build: &PreparedBuild) -> Result<BuildOutcome, BuildError> {
    let binding = build.binding();
    let revision = binding.revision_fingerprint();
    let requested = binding.requested_parameters_fingerprint();
    let context = request_context(tx, build, true).await?;
    if context != "DEFAULT" {
        tx.execute(
            "INSERT INTO public.factor_build_request
                (revision_fingerprint, requested_parameters_fingerprint,
                 requested_parameters_payload, request_context, state)
             VALUES ($1, $2, $3, $4, 'BUILDING')
             ON CONFLICT (revision_fingerprint, requested_parameters_fingerprint, request_context) DO NOTHING",
            &[&revision, &requested, &build.request.payload, &context],
        ).await.map_err(|_| BuildError::Unavailable)?;
    }
    let request = tx
        .query_opt(
            &format!("{SELECT_REQUEST} FOR UPDATE"),
            &[&revision, &requested, &context],
        )
        .await
        .map_err(|_| BuildError::Unavailable)?
        .ok_or(BuildError::Corrupt)?;
    if value::<&str>(&request, 1)? != build.request.payload {
        return Err(BuildError::Corrupt);
    }
    match request_state(
        value(&request, 0)?,
        value(&request, 2)?,
        value(&request, 3)?,
        &build.environment,
    )? {
        BuildState::Ready => {
            verify_ready(tx, build, context).await?;
            return Ok(BuildOutcome::Ready);
        }
        BuildState::Failed => return Ok(BuildOutcome::Failed),
        BuildState::Building => {}
        BuildState::NotObserved => return Err(BuildError::Corrupt),
    }

    if let Err(error) = build.certify() {
        if error != BuildError::CertificationFailed {
            return Err(error);
        }
        affected(
            tx.execute(
                "UPDATE public.factor_build_request
             SET state = 'FAILED', build_environment_fingerprint = $4,
                 failure_code = 'FACTOR_CERTIFICATION_FAILED', finished_at = clock_timestamp()
             WHERE revision_fingerprint = $1 AND requested_parameters_fingerprint = $2
               AND request_context = $3 AND state = 'BUILDING'",
                &[&revision, &requested, &context, &build.environment],
            )
            .await
            .map_err(|_| BuildError::Unavailable)?,
        )?;
        return Ok(BuildOutcome::Failed);
    }

    tx.execute(
        "INSERT INTO public.factor_built_program (program_fingerprint, source_sha256, payload)
         VALUES ($1, $2, $3) ON CONFLICT (program_fingerprint) DO NOTHING",
        &[
            &build.program.fingerprint,
            &binding.source_sha256(),
            &build.program.payload,
        ],
    )
    .await
    .map_err(|_| BuildError::Unavailable)?;
    tx.execute(
        "INSERT INTO public.calculation_build_proof (build_key, proof_fingerprint, payload)
         VALUES ($1, $2, $3) ON CONFLICT (build_key) DO NOTHING",
        &[
            &build.build_key,
            &build.proof.fingerprint,
            &build.proof.payload,
        ],
    )
    .await
    .map_err(|_| BuildError::Unavailable)?;
    tx.execute(
        "INSERT INTO public.factor_parameter_certificate
            (certificate_fingerprint, revision_fingerprint, program_fingerprint,
             source_sha256, parameters_fingerprint, parameters_payload, payload)
         VALUES ($1, $2, $3, $4, $5, $6, $7) ON CONFLICT (certificate_fingerprint) DO NOTHING",
        &[
            &build.certificate.fingerprint,
            &revision,
            &build.program.fingerprint,
            &binding.source_sha256(),
            &build.parameters.fingerprint,
            &build.parameters.payload,
            &build.certificate.payload,
        ],
    )
    .await
    .map_err(|_| BuildError::Unavailable)?;
    affected(
        tx.execute(
            "UPDATE public.factor_build_request
         SET state = 'READY', build_environment_fingerprint = $4, program_fingerprint = $5,
             certificate_fingerprint = $6, finished_at = clock_timestamp()
         WHERE revision_fingerprint = $1 AND requested_parameters_fingerprint = $2
           AND request_context = $3 AND state = 'BUILDING'",
            &[
                &revision,
                &requested,
                &context,
                &build.environment,
                &build.program.fingerprint,
                &build.certificate.fingerprint,
            ],
        )
        .await
        .map_err(|_| BuildError::Unavailable)?,
    )?;
    verify_ready(tx, build, context).await?;
    Ok(BuildOutcome::Ready)
}

/// 只接收已由发布读取端完整复核的研究绑定。原证书不可变，不按当前构建环境找替代品。
pub(crate) async fn research_parameters(
    settings: &PostgresSettings,
    binding: &Value,
) -> Result<String, PublicationError> {
    let [factor] = binding["factor_bindings"]
        .as_array()
        .ok_or(PublicationError::Integrity)?
        .as_slice()
    else {
        return Err(PublicationError::Integrity);
    };
    let certificate = factor["certificate"]
        .as_str()
        .filter(|pin| onlyalpha_wasm_host::is_valid_sha256_hex(pin))
        .ok_or(PublicationError::Integrity)?;
    if binding["kind"] != "RESEARCH"
        || binding["authoring_generation"]["ready"]["certificate_fingerprint"] != certificate
    {
        return Err(PublicationError::Integrity);
    }
    AuthoritySession::connect_reader(settings)
        .await?
        .snapshot(async |authority| {
            let row = authority
                .sql()
                .query_opt(
                    "SELECT revision_fingerprint, program_fingerprint, source_sha256,
                            parameters_fingerprint, payload, parameters_payload
                     FROM public.factor_parameter_certificate WHERE certificate_fingerprint=$1",
                    &[&certificate],
                )
                .await
                .map_err(super::publication::Error::from)?
                .ok_or(PublicationError::MissingEvidence)?;
            let field = |i: usize| {
                row.try_get::<_, &str>(i)
                    .map_err(|_| PublicationError::Integrity)
            };
            crate::factor_build::certificate_parameters(
                factor,
                &binding["authoring_generation"],
                [field(0)?, field(1)?, field(2)?, field(3)?],
                field(4)?,
                field(5)?,
            )
            .ok_or(PublicationError::Integrity)
        })
        .await
}

pub(crate) async fn read_build_state(
    settings: &PostgresSettings,
    build: &PreparedBuild,
) -> Result<BuildState, BuildError> {
    AuthoritySession::connect_reader(settings)
        .await?
        .snapshot(async |authority| {
            let tx = authority.sql();
            let context = request_context(tx, build, false).await?;
            verified_state(tx, build, context).await
        })
        .await
}

pub(crate) async fn read_ready_factor(
    settings: &PostgresSettings,
    build: &PreparedBuild,
) -> Result<ReadyFactorBinding, BuildError> {
    let mut session = AuthoritySession::connect_reader(settings).await?;
    session
        .snapshot(async |authority| read_binding(authority.sql(), build).await)
        .await
}

/// All aliases in a callback must have complete READY evidence in the same
/// independent reader snapshot. Keep the exact plans used for verification.
pub(crate) async fn read_ready_factors(
    settings: &PostgresSettings,
    plans: BTreeMap<String, PreparedBuild>,
) -> Result<BTreeMap<String, (ReadyFactorBinding, PreparedBuild)>, BuildError> {
    AuthoritySession::connect_reader(settings)
        .await?
        .snapshot(async |authority| {
            let mut verified = BTreeMap::new();
            for (alias, plan) in plans {
                let ready = read_binding(authority.sql(), &plan).await?;
                verified.insert(alias, (ready, plan));
            }
            Ok(verified)
        })
        .await
}

async fn read_binding(
    tx: &Transaction<'_>,
    build: &PreparedBuild,
) -> Result<ReadyFactorBinding, BuildError> {
    let context = request_context(tx, build, false).await?;
    verify_ready(tx, build, context).await?;
    Ok(build.ready_for_context(context))
}

async fn verify_ready(
    tx: &Transaction<'_>,
    build: &PreparedBuild,
    context: &str,
) -> Result<(), BuildError> {
    match verified_state(tx, build, context).await? {
        BuildState::Ready => Ok(()),
        _ => Err(BuildError::NotReady),
    }
}

fn request_state(
    state: &str,
    environment: Option<&str>,
    failure: Option<&str>,
    expected: &str,
) -> Result<BuildState, BuildError> {
    match (state, environment, failure) {
        ("BUILDING", None, None) => Ok(BuildState::Building),
        ("FAILED", Some(env), Some("FACTOR_CERTIFICATION_FAILED")) if env == expected => {
            Ok(BuildState::Failed)
        }
        ("READY", Some(env), None) if env == expected => Ok(BuildState::Ready),
        _ => Err(BuildError::Corrupt),
    }
}

async fn verified_state(
    tx: &Transaction<'_>,
    build: &PreparedBuild,
    context: &str,
) -> Result<BuildState, BuildError> {
    let binding = build.binding();
    let Some(actual) = tx
        .query_opt(
            SELECT_READY,
            &[
                &binding.revision_fingerprint(),
                &binding.requested_parameters_fingerprint(),
                &context,
                &build.build_key,
            ],
        )
        .await
        .map_err(|_| BuildError::Unavailable)?
    else {
        return Ok(BuildState::NotObserved);
    };
    if value::<&str>(&actual, 0)? != binding.factor_id()
        || value::<&str>(&actual, 1)? != binding.source_sha256()
        || value::<&str>(&actual, 3)? != build.request.payload
    {
        return Err(BuildError::Corrupt);
    }
    let state = request_state(
        value(&actual, 2)?,
        value(&actual, 4)?,
        value(&actual, 17)?,
        &build.environment,
    )?;
    if state != BuildState::Ready {
        return Ok(state);
    }
    let exact = [
        build.environment.as_str(),
        &build.program.fingerprint,
        &build.certificate.fingerprint,
        binding.source_sha256(),
        &build.program.payload,
        binding.revision_fingerprint(),
        &build.program.fingerprint,
        binding.source_sha256(),
        &build.parameters.fingerprint,
        &build.parameters.payload,
        &build.certificate.payload,
        &build.proof.fingerprint,
        &build.proof.payload,
    ];
    for (index, expected) in exact.iter().enumerate() {
        if value::<Option<&str>>(&actual, index + 4)? != Some(*expected) {
            return Err(BuildError::Corrupt);
        }
    }
    Ok(BuildState::Ready)
}

#[test]
fn build_observation_checks_environment_and_failure_identity() {
    let inspect = |s, e, f| request_state(s, e, f, "current");
    let failed = Some("FACTOR_CERTIFICATION_FAILED");
    assert_eq!(inspect("BUILDING", None, None), Ok(BuildState::Building));
    assert_eq!(
        inspect("READY", Some("current"), None),
        Ok(BuildState::Ready)
    );
    assert_eq!(
        inspect("FAILED", Some("current"), failed),
        Ok(BuildState::Failed)
    );
    for bad in [
        inspect("BUILDING", Some("current"), None),
        inspect("READY", Some("other"), None),
        inspect("READY", Some("current"), failed),
        inspect("FAILED", Some("other"), failed),
        inspect("FAILED", Some("current"), Some("OTHER")),
        inspect("FAILED", Some("current"), None),
    ] {
        assert_eq!(bad, Err(BuildError::Corrupt));
    }
}

fn affected(count: u64) -> Result<(), BuildError> {
    if count != 1 {
        return Err(BuildError::Corrupt);
    }
    Ok(())
}

fn value<'a, T: FromSql<'a>>(row: &'a Row, index: usize) -> Result<T, BuildError> {
    row.try_get(index).map_err(|_| BuildError::Corrupt)
}
