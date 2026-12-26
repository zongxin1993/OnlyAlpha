//! 从原作者发布和只读构建证明还原手工策略，冻结和重开共用同一份材料。
use super::*;
use onlyalpha_calculation::factor_expr::{FactorExpr, Instruction};
use onlyalpha_strategy::freeze::{
    ArtifactVerifier, AuthorRevision, BuildEvidence, FreezeInput, FreezeMaterial, FreezeProvenance,
};

pub(crate) struct ManualStrategy {
    namespace: String,
    origin: Value,
    definition: StrategyDefinition,
    factors: Value,
    evidence: Value,
    source: Vec<u8>,
    artifact: Vec<u8>,
    author: AuthorRevision,
    build: BuildEvidence,
}

impl VerifiedFactor {
    fn evidence(&self, entry: &str, publication: &Value) -> Result<Value> {
        let ready = &self.ready;
        let plan = &self.plan;
        let expr = plan.expression();
        // 分钟入口的原始输入在核对发布时已经校验，不得伪造额外的算子节点。
        let nodes = if entry == MOVING_AVERAGE_ENTRY {
            let [
                Instruction::Input(field),
                Instruction::Op { kernel, inputs, .. },
            ] = expr.instructions()
            else {
                return Err(Error::MissingEvidence);
            };
            let replay = FactorExpr::compile(expr.canonical()).map_err(|_| Error::Conflict)?;
            if field != "close"
                || inputs.as_slice() != [0]
                || replay.fingerprint() != expr.fingerprint()
                || !matches!(expr.minimum_observations(), 2..=4)
            {
                return Err(Error::MissingEvidence);
            }
            json!([{"index":0,"field":field},
                {"index":1,"type_id":kernel.operator().type_id(),"inputs":inputs,
                    "window":expr.minimum_observations()}])
        } else {
            json!([{"index":0,"field":"close"}])
        };
        if plan.parameters.fingerprint != ready.parameters_fingerprint()
            || plan.request.fingerprint != ready.requested_parameters_fingerprint()
            || plan.program.fingerprint != ready.program_fingerprint()
            || plan.proof.fingerprint != ready.proof_fingerprint()
            || plan.certificate.fingerprint != ready.certificate_fingerprint()
        {
            return Err(Error::Corrupt);
        }
        let parameters = decode(&plan.parameters.payload)?;
        let certificate = decode(&plan.certificate.payload)?;
        Ok(json!({
            "publication":publication,"revision":ready.revision_fingerprint(),
            "source_sha256":ready.source_sha256(),"program_fingerprint":ready.program_fingerprint(),
            "parameters":parameters,"parameters_fingerprint":ready.parameters_fingerprint(),
            "requested_parameters_fingerprint":ready.requested_parameters_fingerprint(),
            "request_context":ready.request_context(),"build_key":plan.build_key,
            "builder_artifact":ready.builder_artifact(),"primitive_artifact":ready.primitive_artifact(),
            "interface_fingerprint":ready.interface_fingerprint(),
            "certificate_fingerprint":ready.certificate_fingerprint(),
            "proof_fingerprint":ready.proof_fingerprint(),
            "case_suite_fingerprint":certificate["case_suite_fingerprint"],
            "bound_program":certificate["bound_program"],
            "nodes":nodes,
        }))
    }
}

pub(crate) async fn manual_strategy(
    tx: &Transaction<'_>,
    subject: &AuthenticatedSubject,
    origin: &Value,
) -> Result<ManualStrategy> {
    assemble(tx, subject, origin, None).await
}

/// Use only the original, verified installation for a historical decision.
/// Reading a grant cannot install a callback in the observer's executable.
pub(crate) async fn historical_strategy(
    tx: &Transaction<'_>,
    subject: &AuthenticatedSubject,
    origin: &Value,
    installed: &Value,
    build: &Value,
) -> Result<ManualStrategy> {
    assemble(tx, subject, origin, Some((installed, build))).await
}

async fn assemble(
    tx: &Transaction<'_>,
    subject: &AuthenticatedSubject,
    origin: &Value,
    history: Option<(&Value, &Value)>,
) -> Result<ManualStrategy> {
    exact_fields(
        origin,
        &["kind", "strategy_id", "strategy_revision_fingerprint"],
    )?;
    if origin["kind"] != "MANUAL_STRATEGY" {
        return Err(Error::MissingEvidence);
    }
    let revision = pin(&origin["strategy_revision_fingerprint"])?;
    let record =
        original_revision(tx, subject, strategy_id(&origin["strategy_id"])?, revision).await?;
    let callback = &record["callback"];
    let entry = text(&callback["entry_point"])?;
    let aliases = callback_factors(entry)?;
    let definition =
        StrategyDefinition::from_record(&callback["definition"]).map_err(|_| Error::Corrupt)?;
    let (artifact, descriptor, loaded) = match history {
        Some((installed, build)) => {
            let artifact = text(&build["artifact_manifest"])?.as_bytes().to_vec();
            let manifest = parse_record(&artifact, LIMIT).map_err(|_| Error::Corrupt)?;
            if manifest
                != json!({
                    "kind":"NATIVE_INSTRUMENT_ARTIFACT_V1",
                    "executable_sha256":installed["loaded_image"]["artifact_sha256"],
                    "entry_point":entry,
                })
            {
                return Err(Error::Conflict);
            }
            definition
                .verify_artifact(&artifact)
                .map_err(|_| Error::Conflict)?;
            definition
                .verify_declaration(
                    onlyalpha_strategy::callback::StrategySchedule::InstrumentBarClose,
                    aliases.to_vec(),
                )
                .map_err(|_| Error::Conflict)?;
            let descriptor = callback_descriptor(installed, entry, &artifact)?;
            (artifact, descriptor, None)
        }
        None => {
            let native = native_callback()?;
            let artifact = native
                .registry
                .artifact_manifest(entry)
                .map_err(|_| Error::Corrupt)?;
            let descriptor = callback_descriptor(&native.installed, entry, &artifact)?;
            (artifact, descriptor, Some(native.registry))
        }
    };
    let verified = verify_published_factors(tx, subject, callback, &descriptor, loaded).await?;
    let mut factors = json!({});
    let mut proofs = json!({});
    for (alias, factor) in &verified {
        factors[alias] = json!({"revision":factor.ready.revision_fingerprint(),
            "expression":factor.plan.expression().canonical()});
        proofs[alias] = factor.evidence(entry, &callback["factor_publications"][alias])?;
    }
    let window = |alias: &str| {
        verified
            .get(alias)
            .map(|factor| factor.plan.expression().minimum_observations())
            .ok_or(Error::Corrupt)
    };
    if entry == MOVING_AVERAGE_ENTRY && window("fast")? >= window("slow")? {
        return Err(Error::Conflict);
    }
    let (source, source_sha256) = canonical(&record)?;
    let author = AuthorRevision {
        fingerprint: revision.into(),
        source_sha256: source_sha256.clone(),
        schedule: definition.schedule(),
        factor_revisions: verified
            .iter()
            .map(|(alias, factor)| (alias.clone(), factor.ready.revision_fingerprint().into()))
            .collect(),
        params: definition.params().clone(),
        input: definition.input().clone(),
    };
    let evidence = json!({
        "schema_version":1,"contract":"ONLYALPHA_MANUAL_CALLBACK_BUILD_V1",
        "author_revision":revision,"source_sha256":source_sha256,"native":descriptor,
        "artifact_manifest":std::str::from_utf8(&artifact).map_err(|_|Error::Corrupt)?,
        "strategy_fingerprint":definition.fingerprint(),"factors":proofs,
    });
    let build = BuildEvidence {
        fingerprint: canonical(&evidence)?.1,
        author_revision: revision.into(),
        source_sha256,
        artifact_sha256: sha256_hex(&artifact),
    };
    Ok(ManualStrategy {
        namespace: PostgresSettings::from_env()
            .map_err(Error::Configuration)?
            .semantic_store()
            .into(),
        origin: origin.clone(),
        definition,
        factors,
        evidence,
        source: source.into_bytes(),
        artifact,
        author,
        build,
    })
}

struct NativeVerifier<'a> {
    definition: &'a StrategyDefinition,
    artifact: &'a [u8],
    validation: &'a str,
}

impl ArtifactVerifier for NativeVerifier<'_> {
    type Binding = String;
    type Error = Error;

    fn verify_artifact(
        &self,
        definition: &StrategyDefinition,
        artifact: &[u8],
        original_binding: Option<&String>,
    ) -> Result<String> {
        if definition != self.definition
            || self.artifact != artifact
            || original_binding.is_some_and(|original| original != self.validation)
            || !onlyalpha_wasm_host::is_valid_sha256_hex(self.validation)
        {
            return Err(Error::Conflict);
        }
        definition
            .verify_artifact(artifact)
            .map_err(|_| Error::Conflict)?;
        Ok(self.validation.into())
    }
}

impl ManualStrategy {
    pub(crate) fn definition(&self) -> Value {
        self.definition.to_record()
    }

    pub(crate) fn factors(&self) -> Value {
        self.factors.clone()
    }

    pub(crate) fn evidence(&self) -> Value {
        self.evidence.clone()
    }

    fn input(&self) -> FreezeInput<'_> {
        FreezeInput {
            author: &self.author,
            build: &self.build,
            source: &self.source,
            artifact: &self.artifact,
            factors: self.definition.factors(),
        }
    }

    fn record(&self, material: &FreezeMaterial<String>) -> Result<Value> {
        let provenance = material.provenance();
        let mut record = json!({
            "schema_version":1,"contract":"ONLYALPHA_MANUAL_CALLBACK_SOURCE_V1",
            "namespace":self.namespace,"origin":self.origin,
            "strategy_fingerprint":material.definition().fingerprint(),
            "author_revision":provenance.author_revision,"source_sha256":provenance.source_sha256,
            "build_fingerprint":provenance.build_fingerprint,"validation_fingerprint":material.validation(),
        });
        record["source_fingerprint"] = json!(canonical(&record)?.1);
        canonical(&record)?;
        Ok(record)
    }

    pub(crate) fn freeze(&self, validation_fingerprint: &str) -> Result<Value> {
        let verifier = NativeVerifier {
            definition: &self.definition,
            artifact: &self.artifact,
            validation: validation_fingerprint,
        };
        let material =
            FreezeMaterial::prepare(self.input(), &verifier).map_err(|_| Error::Conflict)?;
        self.record(&material)
    }

    pub(crate) fn verify_freeze(&self, validation_fingerprint: &str, source: &Value) -> Result<()> {
        let original = FreezeProvenance {
            author_revision: pin(&source["author_revision"])?.into(),
            source_sha256: pin(&source["source_sha256"])?.into(),
            build_fingerprint: pin(&source["build_fingerprint"])?.into(),
        };
        let verifier = NativeVerifier {
            definition: &self.definition,
            artifact: &self.artifact,
            validation: validation_fingerprint,
        };
        let material = FreezeMaterial::verify(
            self.input(),
            &self.definition,
            &original,
            &pin(&source["validation_fingerprint"])?.to_owned(),
            &verifier,
        )
        .map_err(|_| Error::Corrupt)?;
        if self.record(&material)? != *source {
            return Err(Error::Corrupt);
        }
        Ok(())
    }
}
