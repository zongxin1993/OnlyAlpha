use super::*;

fn query(selection: MembershipSelection) -> IndustryQuery {
    IndustryQuery::Membership {
        instrument: "000001.XSHE".parse().unwrap(),
        selection,
    }
}

fn table(fields: &[&str], rows: Vec<Value>) -> Vec<u8> {
    onlyalpha_json::compact_bytes(&json!({
        "code": 0, "data": { "fields": fields, "items": rows }
    }))
}

fn taxonomy_row() -> Value {
    json!(["801780.SI", "银行", "0", "L1", "480000", "1", "SW"])
}

fn member_row() -> Value {
    json!([
        "000001.SZ",
        "801780.SI",
        "银行",
        "801782.SI",
        "850913.SI",
        "20211213",
        "20231129",
        "N"
    ])
}

#[test]
fn freezes_explicit_sw2021_and_security_selectors_without_enabling_transport() {
    assert_eq!(
        IndustryQuery::Sw2021LevelOne.request_record().unwrap(),
        json!({
            "api_name": "index_classify",
            "params": { "src": "SW2021", "level": "L1" },
            "fields": "index_code,industry_name,parent_code,level,industry_code,is_pub,src"
        })
    );
    for (selection, flag) in [
        (MembershipSelection::Current, "Y"),
        (MembershipSelection::Historical, "N"),
    ] {
        assert_eq!(
            query(selection).request_record().unwrap(),
            json!({
                "api_name": "index_member_all",
                "params": { "ts_code": "000001.SZ", "is_new": flag },
                "fields": "ts_code,l1_code,l1_name,l2_code,l3_code,in_date,out_date,is_new"
            })
        );
    }
    let beijing = IndustryQuery::Membership {
        instrument: "430047.XBSE".parse().unwrap(),
        selection: MembershipSelection::Current,
    };
    assert_eq!(beijing.request_record(), Err(Error::Configuration));
    for api in ["index_classify", "index_member_all"] {
        assert_eq!(
            protocol::Query::new(api, BTreeMap::new(), "ts_code"),
            Err(Error::Configuration)
        );
    }
}

#[test]
fn pairs_member_index_code_with_distinct_taxonomy_industry_code() {
    let taxonomy = parse_industry_taxonomy(&table(TAXONOMY_FIELDS, vec![taxonomy_row()])).unwrap();
    let member = parse_industry_members(
        &query(MembershipSelection::Historical),
        &table(MEMBER_FIELDS, vec![member_row()]),
    )
    .unwrap()
    .pop()
    .unwrap();
    assert_eq!(member.instrument.to_string(), "000001.XSHE");
    assert_eq!(member.l2_code, "801782.SI");
    assert_eq!(member.l3_code, "850913.SI");
    assert_eq!(member.in_date.to_string(), "2021-12-13");
    assert_eq!(member.out_date.unwrap().to_string(), "2023-11-29");

    let industry = classify_member(&taxonomy, &member).unwrap();
    assert_eq!(industry.index_code, "801780.SI");
    assert_eq!(industry.industry_code, "480000");
    assert_eq!(industry.name, "银行");
    assert!(industry.is_published);

    let mut unpublished = taxonomy_row();
    unpublished[5] = json!("0");
    let taxonomy = parse_industry_taxonomy(&table(TAXONOMY_FIELDS, vec![unpublished])).unwrap();
    assert!(!classify_member(&taxonomy, &member).unwrap().is_published);
}

#[test]
fn rejects_foreign_instrument_selection_and_invalid_dates() {
    for (column, cell, error) in [
        (0, json!("600000.SH"), Error::Evidence),
        (7, json!("Y"), Error::Evidence),
        (7, json!("unknown"), Error::Shape),
        (5, json!("20230229"), Error::Shape),
        (6, json!("20211212"), Error::Shape),
        (6, json!(20231129), Error::Shape),
    ] {
        let mut row = member_row();
        row[column] = cell;
        assert_eq!(
            parse_industry_members(
                &query(MembershipSelection::Historical),
                &table(MEMBER_FIELDS, vec![row]),
            ),
            Err(error)
        );
    }

    let mut row = member_row();
    row[6] = Value::Null;
    row[7] = json!("Y");
    let raw = table(MEMBER_FIELDS, vec![row]);
    let rows = parse_industry_members(&query(MembershipSelection::Current), &raw).unwrap();
    assert_eq!(rows[0].out_date, None);
}

#[test]
fn rejects_wrong_taxonomy_version_level_and_parent() {
    for (column, cell, error) in [
        (6, json!("SW2014"), Error::Evidence),
        (3, json!("L2"), Error::Evidence),
        (2, json!("801010.SI"), Error::Evidence),
        (0, json!("801780.SH"), Error::Shape),
        (4, json!("480000.SI"), Error::Shape),
    ] {
        let mut row = taxonomy_row();
        row[column] = cell;
        assert_eq!(
            parse_industry_taxonomy(&table(TAXONOMY_FIELDS, vec![row])),
            Err(error)
        );
    }
}

#[test]
fn rejects_ambiguous_or_foreign_classification() {
    let mut duplicate_category = taxonomy_row();
    duplicate_category[0] = json!("801790.SI");
    assert_eq!(
        parse_industry_taxonomy(&table(
            TAXONOMY_FIELDS,
            vec![taxonomy_row(), duplicate_category]
        )),
        Err(Error::Conflict)
    );
    let taxonomy = parse_industry_taxonomy(&table(TAXONOMY_FIELDS, vec![taxonomy_row()])).unwrap();
    let mut member = member_row();
    member[2] = json!("非银金融");
    let rows = parse_industry_members(
        &query(MembershipSelection::Historical),
        &table(MEMBER_FIELDS, vec![member]),
    )
    .unwrap();
    assert_eq!(classify_member(&taxonomy, &rows[0]), Err(Error::Evidence));
}

#[test]
fn refuses_rows_at_the_provider_limit_and_duplicate_membership_slots() {
    let selected = query(MembershipSelection::Historical);
    let saturated = table(MEMBER_FIELDS, vec![member_row(); 2000]);
    assert_eq!(
        parse_industry_members(&selected, &saturated),
        Err(Error::TooLarge)
    );
    let mut duplicate = member_row();
    duplicate[6] = json!("20231229");
    assert_eq!(
        parse_industry_members(
            &selected,
            &table(MEMBER_FIELDS, vec![member_row(), duplicate]),
        ),
        Err(Error::Conflict)
    );
}

#[test]
fn respects_table_failures_and_orders_normalized_rows() {
    let selected = query(MembershipSelection::Historical);
    assert_eq!(
        parse_industry_members(&selected, br#"{"code":2002,"data":null}"#),
        Err(Error::Permission)
    );
    let mut later = member_row();
    later[5] = json!("20231130");
    later[6] = json!("20241129");
    let forward = table(MEMBER_FIELDS, vec![member_row(), later.clone()]);
    let reverse = table(MEMBER_FIELDS, vec![later, member_row()]);
    assert_eq!(
        parse_industry_members(&selected, &forward).unwrap(),
        parse_industry_members(&selected, &reverse).unwrap()
    );
    assert!(
        parse_industry_members(&selected, &table(MEMBER_FIELDS, vec![]))
            .unwrap()
            .is_empty()
    );
}
