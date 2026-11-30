use crate::{
    callback::{StrategyError, StrategyParameter, StrategySchedule},
    definition::{FactorBinding, StrategyDefinition, StrategyInputBinding, is_digest},
    record::content_fingerprint,
};
use std::{collections::BTreeMap, fmt};

pub struct AuthorRevision {
    pub fingerprint: String,
    pub source_sha256: String,
    pub schedule: StrategySchedule,
    pub factor_revisions: BTreeMap<String, String>,
    pub params: BTreeMap<String, StrategyParameter>,
    pub input: StrategyInputBinding,
}

pub struct BuildEvidence {
    pub fingerprint: String,
    pub author_revision: String,
    pub source_sha256: String,
    pub artifact_sha256: String,
}

pub struct FreezeInput<'a> {
    pub author: &'a AuthorRevision,
    pub build: &'a BuildEvidence,
    pub source: &'a [u8],
    pub artifact: &'a [u8],
    pub factors: &'a BTreeMap<String, FactorBinding>,
}

pub trait ArtifactVerifier {
    type Binding: Eq;
    type Error;

    fn verify_artifact(
        &self,
        definition: &StrategyDefinition,
        artifact: &[u8],
        original_binding: Option<&Self::Binding>,
    ) -> Result<Self::Binding, Self::Error>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FreezeProvenance {
    pub author_revision: String,
    pub source_sha256: String,
    pub build_fingerprint: String,
}

#[derive(Debug)]
pub struct FreezeMaterial<B> {
    definition: StrategyDefinition,
    provenance: FreezeProvenance,
    validation: B,
}

impl<B: Eq> FreezeMaterial<B> {
    pub fn prepare<V: ArtifactVerifier<Binding = B>>(
        input: FreezeInput<'_>,
        verifier: &V,
    ) -> Result<Self, FreezeError<V::Error>> {
        let (definition, provenance) = input.resolve()?;
        let validation = verifier
            .verify_artifact(&definition, input.artifact, None)
            .map_err(FreezeError::ArtifactVerification)?;
        Ok(Self {
            definition,
            provenance,
            validation,
        })
    }

    pub fn verify<V: ArtifactVerifier<Binding = B>>(
        input: FreezeInput<'_>,
        original_definition: &StrategyDefinition,
        original_provenance: &FreezeProvenance,
        original_validation: &B,
        verifier: &V,
    ) -> Result<Self, FreezeError<V::Error>> {
        let (definition, provenance) = input.resolve()?;
        if definition != *original_definition {
            return Err(FreezeError::DefinitionMismatch);
        }
        if provenance != *original_provenance {
            return Err(FreezeError::ProvenanceMismatch);
        }
        let validation = verifier
            .verify_artifact(&definition, input.artifact, Some(original_validation))
            .map_err(FreezeError::ArtifactVerification)?;
        if validation != *original_validation {
            return Err(FreezeError::ValidationMismatch);
        }
        Ok(Self {
            definition,
            provenance,
            validation,
        })
    }

    pub fn definition(&self) -> &StrategyDefinition {
        &self.definition
    }

    pub fn provenance(&self) -> &FreezeProvenance {
        &self.provenance
    }

    pub fn validation(&self) -> &B {
        &self.validation
    }
}

impl FreezeInput<'_> {
    fn resolve<E>(&self) -> Result<(StrategyDefinition, FreezeProvenance), FreezeError<E>> {
        let author = self.author;
        let build = self.build;
        if ![
            &author.fingerprint,
            &author.source_sha256,
            &build.fingerprint,
            &build.author_revision,
            &build.source_sha256,
        ]
        .into_iter()
        .all(|value| is_digest(value))
        {
            return Err(FreezeError::InvalidProvenance);
        }
        if build.author_revision != author.fingerprint
            || build.source_sha256 != author.source_sha256
        {
            return Err(FreezeError::BuildMismatch);
        }
        if content_fingerprint(self.source) != author.source_sha256 {
            return Err(FreezeError::SourceMismatch);
        }
        for (alias, revision) in &author.factor_revisions {
            let factor = self
                .factors
                .get(alias)
                .ok_or_else(|| FreezeError::MissingFactor(alias.clone()))?;
            if &factor.revision != revision {
                return Err(FreezeError::FactorMismatch(alias.clone()));
            }
        }
        if let Some(alias) = self
            .factors
            .keys()
            .find(|alias| !author.factor_revisions.contains_key(*alias))
        {
            return Err(FreezeError::UnexpectedFactor(alias.clone()));
        }
        let definition = StrategyDefinition::new(
            author.schedule,
            build.artifact_sha256.clone(),
            self.factors.clone(),
            author.params.clone(),
            author.input.clone(),
        )
        .map_err(FreezeError::InvalidDefinition)?;
        definition
            .verify_artifact(self.artifact)
            .map_err(FreezeError::InvalidDefinition)?;
        Ok((
            definition,
            FreezeProvenance {
                author_revision: author.fingerprint.clone(),
                source_sha256: author.source_sha256.clone(),
                build_fingerprint: build.fingerprint.clone(),
            },
        ))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum FreezeError<E> {
    InvalidProvenance,
    BuildMismatch,
    SourceMismatch,
    MissingFactor(String),
    UnexpectedFactor(String),
    FactorMismatch(String),
    InvalidDefinition(StrategyError),
    DefinitionMismatch,
    ProvenanceMismatch,
    ArtifactVerification(E),
    ValidationMismatch,
}

impl<E: fmt::Display> fmt::Display for FreezeError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidProvenance => f.write_str("invalid freeze provenance digest"),
            Self::BuildMismatch => f.write_str("build evidence does not match the author revision"),
            Self::SourceMismatch => f.write_str("source bytes do not match the author revision"),
            Self::MissingFactor(alias) => write!(f, "missing factor evidence for {alias}"),
            Self::UnexpectedFactor(alias) => write!(f, "unexpected factor evidence for {alias}"),
            Self::FactorMismatch(alias) => write!(f, "factor revision mismatch for {alias}"),
            Self::InvalidDefinition(error) => error.fmt(f),
            Self::DefinitionMismatch => {
                f.write_str("strategy definition does not match the original freeze")
            }
            Self::ProvenanceMismatch => {
                f.write_str("provenance does not match the original freeze")
            }
            Self::ArtifactVerification(error) => write!(f, "artifact verification failed: {error}"),
            Self::ValidationMismatch => {
                f.write_str("artifact validation does not match the original freeze")
            }
        }
    }
}

impl<E: std::error::Error + 'static> std::error::Error for FreezeError<E> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidDefinition(error) => Some(error),
            Self::ArtifactVerification(error) => Some(error),
            _ => None,
        }
    }
}
