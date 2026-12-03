use crate::{
    Document, JsonError, JsonLimits, SchemaLimits, SchemaResource, ValidationIssue, Value, parse,
};
use std::collections::BTreeMap;

const DIALECT: &str = "https://json-schema.org/draft/2020-12/schema";
const BUNDLED_META_SCHEMAS: [&str; 5] = [
    DIALECT,
    "https://json-schema.org/draft/2019-09/schema",
    "http://json-schema.org/draft-07/schema",
    "http://json-schema.org/draft-06/schema",
    "http://json-schema.org/draft-04/schema",
];
const META_SCHEMA_IMPORTS: &str = "https://json-schema.invalid/onlyalpha/bundled-meta-schemas";

fn is_bundled_meta_schema(uri: &str) -> bool {
    BUNDLED_META_SCHEMAS.contains(&uri)
        || uri.starts_with("https://json-schema.org/draft/2020-12/meta/")
        || uri.starts_with("https://json-schema.org/draft/2019-09/meta/")
}

// 目录准入使用标准 schema 导航，不解释 enum/const/default 中的数据。
fn inspect<'a>(
    node: &'a Value,
    base: &jsonschema::Uri<String>,
    root: bool,
    identities: &mut BTreeMap<String, &'a Value>,
    nodes: &mut Vec<(jsonschema::Uri<String>, &'a Value)>,
) -> Result<(), JsonError> {
    if node
        .get("$schema")
        .is_some_and(|v| v.as_str() != Some(DIALECT))
    {
        return Err(JsonError::SchemaInvalid);
    }
    let current = match node.get("$id").and_then(Value::as_str) {
        Some(id) => jsonschema::uri::resolve_against(&base.borrow(), id)
            .map_err(|_| JsonError::SchemaInvalid)?,
        None => base.clone(),
    };
    if current.has_fragment()
        || current.as_str() == META_SCHEMA_IMPORTS
        || is_bundled_meta_schema(current.as_str())
    {
        return Err(JsonError::SchemaInvalid);
    }
    fn register<'a>(
        identities: &mut BTreeMap<String, &'a Value>,
        id: String,
        node: &'a Value,
    ) -> Result<(), JsonError> {
        if identities
            .insert(id, node)
            .is_some_and(|previous| !std::ptr::eq(previous, node))
        {
            return Err(JsonError::SchemaInvalid);
        }
        Ok(())
    }
    if root || node.get("$id").is_some() {
        register(identities, current.as_str().to_owned(), node)?;
    }
    for key in ["$anchor", "$dynamicAnchor"] {
        if let Some(anchor) = node.get(key).and_then(Value::as_str) {
            register(identities, format!("{}#{anchor}", current.as_str()), node)?;
        }
    }
    if let Some(vocabularies) = node.get("$vocabulary").and_then(Value::as_object) {
        for (id, required) in vocabularies {
            // OnlyAlpha 目录准入约束，不把 schema 自身当成自定义元 schema。
            if required == &Value::Bool(true)
                && !matches!(
                    id.as_str(),
                    "https://json-schema.org/draft/2020-12/vocab/core"
                        | "https://json-schema.org/draft/2020-12/vocab/applicator"
                        | "https://json-schema.org/draft/2020-12/vocab/unevaluated"
                        | "https://json-schema.org/draft/2020-12/vocab/validation"
                        | "https://json-schema.org/draft/2020-12/vocab/meta-data"
                        | "https://json-schema.org/draft/2020-12/vocab/format-annotation"
                        | "https://json-schema.org/draft/2020-12/vocab/format-assertion"
                        | "https://json-schema.org/draft/2020-12/vocab/content"
                )
            {
                return Err(JsonError::SchemaInvalid);
            }
        }
    }
    for child in jsonschema::Draft::Draft202012.subresources_of(node) {
        inspect(child, &current, false, identities, nodes)?;
    }
    nodes.push((current, node));
    Ok(())
}

fn execution_error(kind: &jsonschema::error::ValidationErrorKind) -> Option<JsonError> {
    use jsonschema::error::ValidationErrorKind as Kind;
    match kind {
        Kind::BacktrackLimitExceeded { .. } => Some(JsonError::ResourceLimit),
        Kind::Referencing(_) => Some(JsonError::Unavailable),
        Kind::AnyOf { context }
        | Kind::OneOfNotValid { context }
        | Kind::OneOfMultipleValid { context } => context
            .iter()
            .flatten()
            .find_map(|error| execution_error(error.kind())),
        Kind::PropertyNames { error } => execution_error(error.kind()),
        _ => None,
    }
}

struct NoExternal;
impl jsonschema::Retrieve for NoExternal {
    fn retrieve(
        &self,
        _uri: &jsonschema::Uri<String>,
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        Err(std::io::Error::other("external schema retrieval disabled").into())
    }
}

pub struct SchemaCatalog {
    validators: BTreeMap<String, jsonschema::Validator>,
}
impl SchemaCatalog {
    pub fn compile(
        resources: &[SchemaResource<'_>],
        limits: &SchemaLimits,
    ) -> Result<Self, JsonError> {
        if resources.len() > limits.max_resources || limits.document.max_abs_exponent.is_none() {
            return Err(JsonError::ResourceLimit);
        }
        let mut total = 0usize;
        let mut documents = BTreeMap::new();
        for resource in resources {
            total = total
                .checked_add(resource.json.len())
                .and_then(|n| n.checked_add(resource.id.len()))
                .ok_or(JsonError::ResourceLimit)?;
            if total > limits.max_total_bytes || resource.id.len() > limits.document.max_input_bytes
            {
                return Err(JsonError::ResourceLimit);
            }
            let document = parse(resource.json.as_bytes(), &limits.document)?;
            if resource.id.is_empty() || documents.contains_key(resource.id) {
                return Err(JsonError::SchemaInvalid);
            }
            if document.value().is_object()
                && (document.value()["$schema"].as_str() != Some(DIALECT)
                    || document.value()["$id"].as_str() != Some(resource.id))
            {
                return Err(JsonError::SchemaInvalid);
            }
            jsonschema::draft202012::meta::validate(document.value())
                .map_err(|_| JsonError::SchemaInvalid)?;
            documents.insert(resource.id.to_owned(), document);
        }
        let mut identities = BTreeMap::new();
        let mut nodes = Vec::new();
        for (id, document) in &documents {
            let base = jsonschema::Uri::parse(id.as_str())
                .map_err(|_| JsonError::SchemaInvalid)?
                .normalize();
            inspect(document.value(), &base, true, &mut identities, &mut nodes)?;
        }
        // 固定版注册表不会为 URN 或仅含 $dynamicRef 的资源自动装配内置元 schema。
        let meta_imports = BUNDLED_META_SCHEMAS.map(|id| crate::json!({"$ref": id}));
        let mut builder = jsonschema::Registry::new()
            .retrieve_known_draft_meta_schemas(false)
            .retriever(NoExternal)
            .add(META_SCHEMA_IMPORTS, crate::json!({"allOf": meta_imports}))
            .map_err(|_| JsonError::SchemaInvalid)?;
        for (id, document) in &documents {
            builder = builder
                .add(id, document.value().clone())
                .map_err(|_| JsonError::SchemaInvalid)?;
        }
        let registry = builder.prepare().map_err(|_| JsonError::SchemaInvalid)?;
        let options = jsonschema::draft202012::options()
            .with_registry(&registry)
            .offline()
            .should_validate_formats(true)
            .should_ignore_unknown_formats(false)
            .with_pattern_options(
                jsonschema::PatternOptions::fancy_regex()
                    .size_limit(limits.max_regex_bytes)
                    .dfa_size_limit(limits.max_regex_bytes)
                    .backtrack_limit(limits.max_regex_backtracks),
            );
        for (base, node) in nodes {
            let resolver = registry.resolver(base);
            for key in ["$ref", "$dynamicRef"] {
                if let Some(reference) = node.get(key).and_then(Value::as_str) {
                    // 目录核对静态目标，实际的动态作用域由标准校验器处理。
                    let resolved = resolver
                        .lookup(reference)
                        .map_err(|_| JsonError::SchemaInvalid)?;
                    if resolved.resolver().base_uri().as_str() == META_SCHEMA_IMPORTS
                        || !matches!(resolved.contents(), Value::Bool(_) | Value::Object(_))
                    {
                        return Err(JsonError::SchemaInvalid);
                    }
                }
            }
            if let Some(format) = node.get("format") {
                options
                    .build(&crate::json!({"format": format}))
                    .map_err(|_| JsonError::SchemaInvalid)?;
            }
        }
        let mut validators = BTreeMap::new();
        for (id, document) in &documents {
            let validator = options
                .build(document.value())
                .map_err(|_| JsonError::SchemaInvalid)?;
            validators.insert(id.clone(), validator);
        }
        Ok(Self { validators })
    }

    pub fn validate(&self, id: &str, value: &Value, limits: &JsonLimits) -> Result<(), JsonError> {
        let validator = self.validators.get(id).ok_or(JsonError::SchemaMissing)?;
        crate::parse::check_value(value, limits, None)?;
        crate::encode::check_input_size(value, limits.max_input_bytes)?;
        Self::validate_instance(validator, value, limits)
    }

    fn validate_instance(
        validator: &jsonschema::Validator,
        value: &Value,
        limits: &JsonLimits,
    ) -> Result<(), JsonError> {
        if limits.max_errors == 0 || limits.max_abs_exponent.is_none() {
            return Err(JsonError::ResourceLimit);
        }
        let mut errors = validator.iter_errors(value);
        let mut issues = Vec::new();
        for error in errors.by_ref().take(limits.max_errors) {
            if let Some(error) = execution_error(error.kind()) {
                return Err(error);
            }
            issues.push(ValidationIssue {
                instance_path: error
                    .instance_path()
                    .to_string()
                    .chars()
                    .take(256)
                    .collect(),
                schema_path: error.schema_path().to_string().chars().take(256).collect(),
            });
        }
        if issues.is_empty() {
            Ok(())
        } else {
            Err(JsonError::SchemaViolation {
                issues,
                truncated: errors.next().is_some(),
            })
        }
    }

    pub fn parse_and_validate(
        &self,
        id: &str,
        input: &[u8],
        limits: &JsonLimits,
    ) -> Result<Document, JsonError> {
        let document = parse(input, limits)?;
        let validator = self.validators.get(id).ok_or(JsonError::SchemaMissing)?;
        Self::validate_instance(validator, document.value(), limits)?;
        Ok(document)
    }
}
