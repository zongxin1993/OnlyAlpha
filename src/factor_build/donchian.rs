//! 唐奇安通道的完整原件。周期在组上绑定，每个成员仍独立发布。
use super::*;
use onlyalpha_calculation::factor_expr::{BoundFactorGroup, FactorGroup};

const GROUP: &str = include_str!("../../examples/tb-lib/indicator/donchian.group.json");
pub(crate) const MEMBERS: [(&str, &str); 3] = [
    (
        "donchian_upper.json",
        include_str!("../../examples/tb-lib/indicator/donchian_upper.json"),
    ),
    (
        "donchian_middle.json",
        include_str!("../../examples/tb-lib/indicator/donchian_middle.json"),
    ),
    (
        "donchian_lower.json",
        include_str!("../../examples/tb-lib/indicator/donchian_lower.json"),
    ),
];

pub(super) fn bind_member(
    name: &str,
    allowed: &BTreeSet<String>,
    overrides: &BTreeMap<String, FactorParameter>,
) -> Result<BoundFactorAsset, BuildError> {
    let group = FactorGroup::from_json("donchian.group.json", GROUP, &MEMBERS)
        .map_err(|_| BuildError::Corrupt)?;
    let request = FactorBindingRequest::group("onlyalpha.talib.indicators", "1", "donchian")
        .with_parameters(overrides.clone());
    let bound: BoundFactorGroup = group
        .bind_with_dependencies(&request, &[], Some(allowed))
        .map_err(|_| BuildError::InvalidParameters)?;
    BoundFactorAsset::from_group_member(&bound, name).map_err(|_| BuildError::Corrupt)
}
pub(super) fn declaration(name: &str, raw: &str) -> Result<Option<Value>, BuildError> {
    group_declaration(name, raw, GROUP, &MEMBERS)
}
#[cfg(test)]
#[test]
fn certify_channel_members_and_reject_modified_source() {
    for (file, raw) in MEMBERS {
        let name = file.strip_suffix(".json").unwrap();
        let published = PublishedFactor::test_publication(name, raw);
        for period in [2, 20] {
            let params = BTreeMap::from([("period".into(), FactorParameter::Integer(period))]);
            let build = PreparedBuild::new(&"a".repeat(64), &published, raw, &params).unwrap();
            assert_eq!(build.expression().minimum_observations(), period as usize);
            build
                .certify()
                .unwrap_or_else(|e| panic!("{name}({period}): {e:?}"));
        }
        assert!(DeclaredAsset::read(name, &raw.replace("#", "#bad")).is_err());
    }
}
