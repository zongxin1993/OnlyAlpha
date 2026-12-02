//! Compiled authoring metadata and executable public-configuration validation.
//! This projection grants no Probe, Source, runtime or execution permission.
use super::{Category, Descriptor, Error, capability, nonblank, object, read, sorted, stable};
use onlyalpha_json::Document;
use serde_json::value::RawValue;

/// The independent plugin declaration dimensions represented by an Integration
/// Type. Full runtime factory installation remains a separate owning proof.
pub struct PluginProjection {
    category: Category,
    implementation_id: String,
    implementation_version: String,
    public_api_version: String,
    capabilities: Vec<String>,
}
impl PluginProjection {
    pub fn new(
        category: Category,
        implementation_id: &str,
        implementation_version: &str,
        public_api_version: &str,
        capabilities: Vec<String>,
    ) -> Result<Self, Error> {
        if !matches!(category, Category::DataSource | Category::Broker | Category::AgentProvider)
            || !stable(implementation_id)
            || !nonblank(implementation_version)
            // 原声明继续按对应 minor 准入。1.2 增加配置枚举限定的 Probe 默认证券。
            || !matches!(public_api_version, "1.0" | "1.1" | "1.2")
            || !sorted(&capabilities)
            || capabilities.iter().any(|value| !capability(value))
        {
            return Err(Error::Type);
        }
        Ok(Self {
            category,
            implementation_id: implementation_id.into(),
            implementation_version: implementation_version.into(),
            public_api_version: public_api_version.into(),
            capabilities,
        })
    }
}

/// Constructed by node composition from real compiled plugin functions, never
/// deserialized from an HTTP request. Function addresses are not durable identity.
pub struct Registration {
    descriptor: Descriptor,
    validator: fn(&RawValue, usize) -> Result<(), Error>,
}
impl Registration {
    pub fn new(
        plugin: PluginProjection,
        descriptor: Descriptor,
        validator: fn(&RawValue, usize) -> Result<(), Error>,
    ) -> Result<Self, Error> {
        let fields = object(descriptor.document())?;
        if plugin.category != descriptor.category()
            || plugin.implementation_id != read::<String>(&fields, "implementation_id")?
            || plugin.implementation_version != read::<String>(&fields, "implementation_version")?
            || plugin.public_api_version != read::<String>(&fields, "public_api_version")?
            || plugin.capabilities != read::<Vec<String>>(&fields, "capabilities")?
        {
            return Err(Error::Type);
        }
        Ok(Self {
            descriptor,
            validator,
        })
    }
    pub fn descriptor(&self) -> &Descriptor {
        &self.descriptor
    }
    /// Validate a partial public candidate. Completeness, default filling and
    /// immutable publication stay with the canonical publication producer.
    pub fn validate_public_configuration(
        &self,
        input: &RawValue,
        work: usize,
    ) -> Result<(), Error> {
        let document = parse_configuration_object(input, work)?;
        let values = document
            .raw_object_fields()
            .map_err(|error| super::json_contract::parse_error(error, Error::Configuration))?;
        for (key, value) in values {
            let index = self
                .descriptor
                .fields()
                .binary_search_by(|field| field.id().cmp(&key))
                .map_err(|_| Error::Configuration)?;
            let field = &self.descriptor.fields()[index];
            if field.secret() || !field.accepts(value) {
                return Err(Error::Configuration);
            }
        }
        (self.validator)(input, work)
    }
}
/// 严格读取公开配置对象。具体字段、凭据权限与组合由 Registration 和插件校验。
pub fn parse_configuration_object(input: &RawValue, work: usize) -> Result<Document, Error> {
    let document =
        onlyalpha_json::parse(input.get().as_bytes(), &super::json_contract::limits(work))
            .map_err(|error| super::json_contract::parse_error(error, Error::Configuration))?;
    if !document.value().is_object() {
        return Err(Error::Configuration);
    }
    Ok(document)
}
