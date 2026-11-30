use crate::{
    callback::{StrategyError, StrategyParameter, StrategySchedule},
    definition::{FactorBinding, StrategyDefinition, StrategyInputBinding},
    freeze::{
        ArtifactVerifier, AuthorRevision, BuildEvidence, FreezeError, FreezeInput, FreezeMaterial,
    },
    record::content_fingerprint,
};
use std::{cell::Cell, collections::BTreeMap};

const SOURCE: &[u8] = b"strategy source";
const ARTIFACT: &[u8] = b"strategy component";

struct Fixture {
    author: AuthorRevision,
    build: BuildEvidence,
    factors: BTreeMap<String, FactorBinding>,
}

impl Fixture {
    fn new() -> Self {
        let factor = FactorBinding {
            revision: "b".repeat(64),
            expression_sha256: "c".repeat(64),
        };
        let author = AuthorRevision {
            fingerprint: "a".repeat(64),
            source_sha256: content_fingerprint(SOURCE),
            schedule: StrategySchedule::InstrumentBarClose,
            factor_revisions: BTreeMap::from([("fast".into(), factor.revision.clone())]),
            params: BTreeMap::from([("size".into(), StrategyParameter::Integer(100))]),
            input: StrategyInputBinding {
                universe_sha256: "1".repeat(64),
                bar_semantic_sha256: "2".repeat(64),
                calendar_version: "3".repeat(64),
                visibility_policy_sha256: "4".repeat(64),
            },
        };
        let build = BuildEvidence {
            fingerprint: "d".repeat(64),
            author_revision: author.fingerprint.clone(),
            source_sha256: author.source_sha256.clone(),
            artifact_sha256: content_fingerprint(ARTIFACT),
        };
        Self {
            author,
            build,
            factors: BTreeMap::from([("fast".into(), factor)]),
        }
    }

    fn input(&self) -> FreezeInput<'_> {
        FreezeInput {
            author: &self.author,
            build: &self.build,
            source: SOURCE,
            artifact: ARTIFACT,
            factors: &self.factors,
        }
    }
}

struct Verifier<'a> {
    expected_binding: Option<&'a str>,
    result: Result<&'static str, &'static str>,
    calls: Cell<usize>,
}

impl ArtifactVerifier for Verifier<'_> {
    type Binding = &'static str;
    type Error = &'static str;

    fn verify_artifact(
        &self,
        definition: &StrategyDefinition,
        artifact: &[u8],
        original_binding: Option<&&'static str>,
    ) -> Result<Self::Binding, Self::Error> {
        assert_eq!(original_binding.copied(), self.expected_binding);
        assert_eq!(definition.params()["size"], StrategyParameter::Integer(100));
        assert_eq!(artifact, ARTIFACT);
        self.calls.set(self.calls.get() + 1);
        self.result
    }
}

#[test]
fn same_strategy_definition_can_have_distinct_freeze_provenance() {
    let mut fixture = Fixture::new();
    let verifier = Verifier {
        expected_binding: None,
        result: Ok("binding"),
        calls: Cell::new(0),
    };
    let original = FreezeMaterial::prepare(fixture.input(), &verifier).unwrap();
    fixture.author.fingerprint = "e".repeat(64);
    fixture.build.author_revision = fixture.author.fingerprint.clone();
    fixture.build.fingerprint = "f".repeat(64);
    let second = FreezeMaterial::prepare(fixture.input(), &verifier).unwrap();
    assert_eq!(
        original.definition().fingerprint(),
        second.definition().fingerprint()
    );
    assert_ne!(original.provenance(), second.provenance());

    fixture.factors.get_mut("fast").unwrap().revision = "a".repeat(64);
    fixture
        .author
        .factor_revisions
        .insert("fast".into(), "a".repeat(64));
    let revised = FreezeMaterial::prepare(fixture.input(), &verifier).unwrap();
    assert_ne!(
        second.definition().fingerprint(),
        revised.definition().fingerprint()
    );
}

#[test]
fn inconsistent_inputs_fail_before_host_verification() {
    let mut fixture = Fixture::new();
    let verifier = Verifier {
        expected_binding: None,
        result: Ok("binding"),
        calls: Cell::new(0),
    };
    assert_eq!(
        FreezeMaterial::prepare(
            FreezeInput {
                source: b"changed source",
                ..fixture.input()
            },
            &verifier
        )
        .unwrap_err(),
        FreezeError::SourceMismatch
    );
    assert_eq!(
        FreezeMaterial::prepare(
            FreezeInput {
                artifact: b"changed artifact",
                ..fixture.input()
            },
            &verifier
        )
        .unwrap_err(),
        FreezeError::InvalidDefinition(StrategyError::ArtifactMismatch)
    );
    fixture.build.author_revision = "e".repeat(64);
    assert_eq!(
        FreezeMaterial::prepare(fixture.input(), &verifier).unwrap_err(),
        FreezeError::BuildMismatch
    );
    fixture.build.author_revision = fixture.author.fingerprint.clone();
    let factor = fixture.factors.remove("fast").unwrap();
    assert_eq!(
        FreezeMaterial::prepare(fixture.input(), &verifier).unwrap_err(),
        FreezeError::MissingFactor("fast".into())
    );
    fixture.factors.insert(
        "fast".into(),
        FactorBinding {
            revision: "e".repeat(64),
            ..factor.clone()
        },
    );
    assert_eq!(
        FreezeMaterial::prepare(fixture.input(), &verifier).unwrap_err(),
        FreezeError::FactorMismatch("fast".into())
    );
    fixture.factors.insert("fast".into(), factor.clone());
    fixture.factors.insert("slow".into(), factor);
    assert_eq!(
        FreezeMaterial::prepare(fixture.input(), &verifier).unwrap_err(),
        FreezeError::UnexpectedFactor("slow".into())
    );
    assert_eq!(verifier.calls.get(), 0);
}

#[test]
fn readback_rechecks_original_definition_provenance_and_validation() {
    let mut fixture = Fixture::new();
    let mut verifier = Verifier {
        expected_binding: None,
        result: Ok("original binding"),
        calls: Cell::new(0),
    };
    let original = FreezeMaterial::prepare(fixture.input(), &verifier).unwrap();
    let definition = StrategyDefinition::from_record(&original.definition().to_record()).unwrap();
    let verify = |fixture: &Fixture, verifier: &Verifier<'_>| {
        FreezeMaterial::verify(
            fixture.input(),
            &definition,
            original.provenance(),
            original.validation(),
            verifier,
        )
    };
    verifier.expected_binding = Some("original binding");
    let verified = verify(&fixture, &verifier).unwrap();
    assert_eq!(verified.definition(), original.definition());
    assert_eq!(verified.provenance(), original.provenance());
    assert_eq!(verified.validation(), original.validation());

    verifier.result = Ok("changed binding");
    assert_eq!(
        verify(&fixture, &verifier).unwrap_err(),
        FreezeError::ValidationMismatch
    );
    verifier.result = Err("host refused");
    assert_eq!(
        verify(&fixture, &verifier).unwrap_err(),
        FreezeError::ArtifactVerification("host refused")
    );
    assert_eq!(verifier.calls.get(), 4);
    fixture.factors.get_mut("fast").unwrap().expression_sha256 = "e".repeat(64);
    assert_eq!(
        verify(&fixture, &verifier).unwrap_err(),
        FreezeError::DefinitionMismatch
    );
    fixture.factors.get_mut("fast").unwrap().expression_sha256 = "c".repeat(64);
    fixture.build.fingerprint = "f".repeat(64);
    assert_eq!(
        verify(&fixture, &verifier).unwrap_err(),
        FreezeError::ProvenanceMismatch
    );
    assert_eq!(verifier.calls.get(), 4);
}
