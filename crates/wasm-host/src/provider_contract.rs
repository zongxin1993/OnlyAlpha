use crate::{Error, Result};
use std::{collections::BTreeMap, path::Path, sync::OnceLock};
use wasmtime::component::{Component, ResourceType, types::*};
use wit_parser::{
    Handle, PackageId, Resolve, SourceMap, Type as WitType, TypeDefKind, TypeId, WorldItem,
};

static CONTRACT: OnceLock<(Resolve, PackageId)> = OnceLock::new();

#[cfg(test)]
#[path = "tests/provider_component_tests.rs"]
mod tests;

fn provider_contract() -> &'static (Resolve, PackageId) {
    CONTRACT.get_or_init(|| {
        let mut sources = SourceMap::default();
        for (name, source) in [
            (
                "frozen-source.wit",
                include_str!("../../../contracts/wasm/v3/frozen-source.wit"),
            ),
            (
                "authority.wit",
                include_str!("../../../contracts/wasm/v3/authority.wit"),
            ),
            (
                "broker.wit",
                include_str!("../../../contracts/wasm/v3/broker.wit"),
            ),
            (
                "broker-verifier.wit",
                include_str!("../../../contracts/wasm/v3/broker-verifier.wit"),
            ),
            (
                "source.wit",
                include_str!("../../../contracts/wasm/v3/source.wit"),
            ),
            (
                "source-verifier.wit",
                include_str!("../../../contracts/wasm/v3/source-verifier.wit"),
            ),
            (
                "market.wit",
                include_str!("../../../contracts/wasm/v3/market.wit"),
            ),
        ] {
            sources.push(Path::new(name), source);
        }
        let package = match sources.parse() {
            Ok(package) => package,
            Err(_) => unreachable!("bindgen validates the embedded provider package"),
        };
        let mut resolve = Resolve::default();
        let package = resolve
            .push_group(package)
            .expect("embedded provider package");
        (resolve, package)
    })
}

/// Wasmtime's linker checks compatibility. The deployed component must also have the exact
/// interfaces, function signatures, exported types and nominal resource identities of the WIT.
pub(crate) fn verify(component: &Component, world_name: &str) -> Result<()> {
    let (resolve, package) = provider_contract();
    let world = &resolve.worlds[resolve.packages[*package].worlds[world_name]];
    let types = component.component_type();
    let engine = component.engine();
    let mismatch = |detail| Error::ContractExportMismatch {
        expected: format!("onlyalpha:provider/{world_name}@1.0.0"),
        detail,
    };
    let mut interfaces = Vec::new();
    for (items, actual) in [
        (
            &world.imports,
            types.imports(engine).collect::<BTreeMap<_, _>>(),
        ),
        (&world.exports, types.exports(engine).collect()),
    ] {
        if items.len() != actual.len() {
            return Err(mismatch("component interface set differs from WIT".into()));
        }
        for item in items.values() {
            let WorldItem::Interface { id, .. } = item else {
                unreachable!("provider worlds declare named interfaces only");
            };
            let name = resolve.id_of(*id).expect("named WIT interface");
            let Some(ComponentExtern {
                ty: ComponentItem::ComponentInstance(instance),
                external_id: None,
                implements: None,
            }) = actual.get(name.as_str())
            else {
                return Err(mismatch(format!("wrong interface {name}")));
            };
            let mut members = BTreeMap::new();
            for (member, item) in instance.exports(engine) {
                if item.external_id.is_some() || item.implements.is_some() {
                    return Err(mismatch(format!(
                        "unexpected annotation on {name}/{member}"
                    )));
                }
                members.insert(member.to_owned(), item.ty);
            }
            interfaces.push((name, &resolve.interfaces[*id], members));
        }
    }

    let mut resources = BTreeMap::new();
    for (interface_name, expected, actual) in &interfaces {
        if actual.len() != expected.types.len() + expected.functions.len() {
            return Err(mismatch(format!("wrong member count for {interface_name}")));
        }
        for (name, id) in &expected.types {
            if !matches!(resolve.types[*id].kind, TypeDefKind::Resource) {
                continue;
            }
            let Some(ComponentItem::Resource(resource)) = actual.get(name.as_str()) else {
                return Err(mismatch(format!("wrong resource {interface_name}/{name}")));
            };
            if resources.values().any(|known| known == resource) {
                return Err(mismatch(format!("resource alias {interface_name}/{name}")));
            }
            resources.insert(*id, *resource);
        }
    }

    let matcher = Matcher { resolve, resources };
    for (interface_name, expected, actual) in interfaces {
        for (name, id) in &expected.types {
            let present = match actual.get(name.as_str()) {
                Some(ComponentItem::Resource(resource)) => matcher.resource(*id) == Some(resource),
                Some(ComponentItem::Type(ty)) => matcher.matches(WitType::Id(*id), ty),
                _ => false,
            };
            if !present {
                return Err(mismatch(format!("wrong type {interface_name}/{name}")));
            }
        }
        for (name, function) in &expected.functions {
            let present = matches!(actual.get(name.as_str()), Some(ComponentItem::ComponentFunc(ty)) if !ty.async_()
                && ty.params().len() == function.params.len()
                && ty.params().zip(&function.params).all(|((name, ty), param)| {
                    name == param.name && matcher.matches(param.ty, &ty)
                })
                && ty.results().len() == usize::from(function.result.is_some())
                && matcher.optional(function.result, ty.results().next()));
            if !present {
                return Err(mismatch(format!("wrong function {interface_name}/{name}")));
            }
        }
    }
    Ok(())
}

struct Matcher<'a> {
    resolve: &'a Resolve,
    resources: BTreeMap<TypeId, ResourceType>,
}

impl Matcher<'_> {
    fn resource(&self, id: TypeId) -> Option<&ResourceType> {
        match self.resolve.types[id].kind {
            TypeDefKind::Resource => self.resources.get(&id),
            TypeDefKind::Type(WitType::Id(alias)) => self.resource(alias),
            _ => None,
        }
    }

    fn matches(&self, expected: WitType, actual: &Type) -> bool {
        match (expected, actual) {
            (WitType::Bool, Type::Bool)
            | (WitType::U8, Type::U8)
            | (WitType::S8, Type::S8)
            | (WitType::U16, Type::U16)
            | (WitType::S16, Type::S16)
            | (WitType::U32, Type::U32)
            | (WitType::S32, Type::S32)
            | (WitType::U64, Type::U64)
            | (WitType::S64, Type::S64)
            | (WitType::F32, Type::Float32)
            | (WitType::F64, Type::Float64)
            | (WitType::Char, Type::Char)
            | (WitType::String, Type::String) => true,
            (WitType::Id(id), ty) => self.defined(id, ty),
            _ => false,
        }
    }

    fn optional(&self, expected: Option<WitType>, actual: Option<Type>) -> bool {
        match (expected, actual) {
            (Some(expected), Some(actual)) => self.matches(expected, &actual),
            (None, None) => true,
            _ => false,
        }
    }

    fn defined(&self, id: TypeId, actual: &Type) -> bool {
        match (&self.resolve.types[id].kind, actual) {
            (TypeDefKind::Type(expected), ty) => self.matches(*expected, ty),
            (TypeDefKind::Resource, Type::Own(resource)) => self.resource(id) == Some(resource),
            (TypeDefKind::Handle(Handle::Own(id)), Type::Own(resource))
            | (TypeDefKind::Handle(Handle::Borrow(id)), Type::Borrow(resource)) => {
                self.resource(*id) == Some(resource)
            }
            (TypeDefKind::Record(expected), Type::Record(actual)) => {
                actual.fields().len() == expected.fields.len()
                    && actual
                        .fields()
                        .zip(&expected.fields)
                        .all(|(field, expected)| {
                            field.name == expected.name && self.matches(expected.ty, &field.ty)
                        })
            }
            (TypeDefKind::Tuple(expected), Type::Tuple(actual)) => {
                actual.types().len() == expected.types.len()
                    && actual
                        .types()
                        .zip(&expected.types)
                        .all(|(ty, expected)| self.matches(*expected, &ty))
            }
            (TypeDefKind::Variant(expected), Type::Variant(actual)) => {
                actual.cases().len() == expected.cases.len()
                    && actual.cases().zip(&expected.cases).all(|(case, expected)| {
                        case.name == expected.name && self.optional(expected.ty, case.ty)
                    })
            }
            (TypeDefKind::Enum(expected), Type::Enum(actual)) => actual
                .names()
                .eq(expected.cases.iter().map(|case| case.name.as_str())),
            (TypeDefKind::Flags(expected), Type::Flags(actual)) => actual
                .names()
                .eq(expected.flags.iter().map(|flag| flag.name.as_str())),
            (TypeDefKind::List(expected), Type::List(actual)) => {
                self.matches(*expected, &actual.ty())
            }
            (TypeDefKind::Option(expected), Type::Option(actual)) => {
                self.matches(*expected, &actual.ty())
            }
            (TypeDefKind::Result(expected), Type::Result(actual)) => {
                self.optional(expected.ok, actual.ok()) && self.optional(expected.err, actual.err())
            }
            _ => false,
        }
    }
}
