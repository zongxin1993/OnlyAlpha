//! Canonical ABI bodies for the Broker subscription, poll and synchronization fixture.
//! Constituent guest and verifier exports for the Broker fixtures.
use super::*;
use std::collections::BTreeMap;
use wit_parser::Interface;

pub(crate) const TOPIC: &[u8] = b"subscribe:spot";
pub(crate) const ACK: &[u8] = b"subscribed:spot";
pub(crate) const UPDATE: &[u8] = b"heartbeat:spot";
pub(crate) const ACCOUNT: &[u8] = br#"{"account":7,"canTrade":true}"#;
pub(crate) const ORDERS: &[u8] = b"[]";

#[derive(Clone, Copy)]
pub(crate) enum PollBehavior {
    Receive,
    FinishWithoutReading,
}

fn record_type(image: &Image<'_>, wrapper: Type, cases: &[&str]) -> (usize, Type) {
    let mut offset = 0;
    let mut ty = wrapper;
    for case in cases {
        let (payload, inner) = image.case(ty, case);
        offset += payload;
        ty = inner;
    }
    (offset, ty)
}

fn list_item(image: &Image<'_>, list: Type) -> Type {
    let TypeDefKind::List(item) = image.kind(list) else {
        panic!("expected fixture list")
    };
    *item
}

/// Canonical ABI layout of the indirectly passed broker operation arguments.
pub(super) struct StepArgs {
    pub operation: String,
    pub stage: String,
    pub request_id: String,
    pub grant: String,
    pub receipt: usize,
    pub outcome: String,
}
fn load(offset: usize, opcode: &str) -> String {
    format!("({opcode} offset={offset} (local.get 0))")
}
impl StepArgs {
    pub(super) fn new(image: &Image<'_>, step: &Function) -> Self {
        assert!(
            image
                .resolve
                .wasm_signature(ABI.export_variant(), step)
                .indirect_params
        );
        let fields = image
            .layout
            .field_offsets(step.params.iter().map(|p| &p.ty));
        let input = fields[1].0.size_wasm32();
        let ty = step.params[1].ty;
        let (payload, recorded) = image.case(ty, "recorded");
        let (_, transport) = image.case(ty, "transport");
        let id = image.field(recorded, "request-id").0;
        assert_eq!(id, image.field(transport, "id").0);
        Self {
            operation: load(fields[0].0.size_wasm32(), "i32.load"),
            stage: load(input, "i32.load8_u"),
            request_id: load(input + payload + id, "i32.load"),
            grant: load(fields[2].0.size_wasm32(), "i32.load"),
            receipt: input + payload + image.field(recorded, "receipt").0,
            outcome: load(
                input + payload + image.field(transport, "outcome").0,
                "i32.load8_u",
            ),
        }
    }
    pub(super) fn copy_receipt(&self, dest: usize, size: usize) -> String {
        format!(
            "(memory.copy (i32.const {dest}) (i32.add (local.get 0) (i32.const {})) (i32.const {size}))",
            self.receipt
        )
    }
}
fn singleton_receipts(image: &mut Image<'_>, list_header: usize, list_type: Type) -> (usize, Type) {
    let receipt = list_item(image, list_type);
    let body = image.reserve(
        image.size(receipt),
        image.layout.align(&receipt).align_wasm32(),
    );
    image.sequence(list_header, body, 1);
    (body, receipt)
}

pub(super) fn read_guest(
    image: &mut Image<'_>,
    broker: &Interface,
    own_operation: usize,
    started: usize,
    behavior: PollBehavior,
) -> BTreeMap<&'static str, String> {
    let start = &broker.functions["[method]broker-session.start-read"];
    let start_sig = image.resolve.wasm_signature(ABI.export_variant(), start);
    assert!(start_sig.indirect_params);
    let fields = image
        .layout
        .field_offsets(start.params.iter().map(|p| &p.ty));
    let session = load(fields[0].0.size_wasm32(), "i32.load");
    let request = load(fields[1].0.size_wasm32(), "i32.load8_u");
    let grant = load(fields.last().unwrap().0.size_wasm32(), "i32.load");
    let start_body = format!(
        r#"
        (if (i32.ne {session} (i32.const 81)) (then unreachable))
        (call $broker-read-drop {grant})
        (global.set $reported (i32.const 0))
        (i32.store (i32.const {own_operation}) (call $operation-new {request}))
        (i32.const {started})
    "#
    );

    let step = &broker.functions["[method]operation.read-step"];
    let args = StepArgs::new(image, step);
    let ty = step.result.unwrap();
    let open = image.put(
        ty,
        &json!({"transport": {"id":31, "effect":{"open-stream":["events", TOPIC]}}}),
    );
    let ack = image.put(
        ty,
        &json!({"transport":{"id":32,"effect":{"receive-stream":0}}}),
    );
    let poll = image.put(
        ty,
        &json!({"transport":{"id":33,"effect":{"receive-stream":0}}}),
    );
    let record_ack = image.put(ty, &json!({"record-observation":32}));
    let record_poll = image.put(ty, &json!({"record-observation":33}));
    let done =
        || json!({"done": {"reading": {"evidence": {"venue":[]}, "value":{"finished":null}}}});
    let empty = image.put(ty, &done());
    let complete = image.put(ty, &done());
    let facts = image.put(ty, &json!({"facts":{"receipts":[], "facts":[]}}));
    let (read_base, observed_read) = record_type(image, ty, &["ok", "done", "reading"]);
    let (evidence, proof) = image.field(observed_read, "evidence");
    let (venue, receipts) = image.case(proof, "venue");
    let (receipt, receipt_ty) =
        singleton_receipts(image, complete + read_base + evidence + venue, receipts);
    let (facts_base, observed_facts) = record_type(image, ty, &["ok", "facts"]);
    let (fact_receipts, list) = image.field(observed_facts, "receipts");
    image.sequence(facts + facts_base + fact_receipts, receipt, 1);
    assert_eq!(list_item(image, list), receipt_ty);
    let write_receipt = args.copy_receipt(receipt, image.size(receipt_ty));
    let stage = &args.stage;
    let id = &args.request_id;
    let grant = &args.grant;
    let operation = &args.operation;
    let first_poll = match behavior {
        PollBehavior::Receive => poll,
        PollBehavior::FinishWithoutReading => empty,
    };
    let step_body = format!(
        r#"
        (call $broker-read-drop {grant})
        (if (i32.eq {operation} (i32.const 9)) (then
          (if (i32.eqz {stage}) (then (return (i32.const {open}))))
          (if (i32.eq {stage} (i32.const 1)) (then
            (if (i32.eq {id} (i32.const 31)) (then (return (i32.const {ack}))))
            (if (i32.eq {id} (i32.const 32)) (then (return (i32.const {record_ack}))))
            unreachable))
          {write_receipt}
          (return (i32.const {complete}))))
        (if (i32.ne {operation} (i32.const 10)) (then unreachable))
        (if (global.get $reported) (then
          (if {stage} (then unreachable))
          (return (i32.const {complete}))))
        (if (i32.eqz {stage}) (then (return (i32.const {first_poll}))))
        (if (i32.eq {stage} (i32.const 1)) (then (return (i32.const {record_poll}))))
        {write_receipt}
        (global.set $reported (i32.const 1))
        (i32.const {facts})
    "#
    );
    BTreeMap::from([
        ("[method]broker-session.start-read", start_body),
        ("[method]operation.read-step", step_body),
    ])
}

pub(super) fn ingress_verifier(image: &mut Image<'_>, verify: &Function) -> String {
    let signature = image.resolve.wasm_signature(ABI.export_variant(), verify);
    let frames_ty = verify.params[1].ty;
    let row = list_item(image, frames_ty);
    let (frame, frame_ty) = image.field(row, "frame");
    let (kind, _) = image.field(frame_ty, "kind");
    let (bytes, _) = image.field(frame_ty, "bytes");
    let (receipt, _) = image.field(row, "receipt");
    let ack = image.bytes(ACK);
    let update = image.bytes(UPDATE);
    let result = verify.result.unwrap();
    let accepted = image.put(result, &json!({"receipts":[],"facts":[]}));
    let (base, facts) = record_type(image, result, &["some"]);
    let (list, _) = image.field(facts, "receipts");
    let destination = accepted + base + list;
    let length = destination + 4;
    assert!(signature.indirect_params);
    let frames = image
        .layout
        .field_offsets(verify.params.iter().map(|p| &p.ty))[1]
        .0
        .size_wasm32();
    let ptr_expr = load(frames, "i32.load");
    let len_expr = load(frames + 4, "i32.load");
    let ack_len = ACK.len();
    let update_len = UPDATE.len();
    let kind = frame + kind;
    let bytes_ptr = frame + bytes;
    let bytes_len = bytes_ptr + 4;
    format!(
        r#"
        (local $row i32) (local $bytes i32) (local $length i32)
        (if (i32.ne {len_expr} (i32.const 1)) (then (return (i32.const 0))))
        (local.set $row {ptr_expr})
        (if (i32.load8_u offset={kind} (local.get $row)) (then (return (i32.const 0))))
        (local.set $bytes (i32.load offset={bytes_ptr} (local.get $row)))
        (local.set $length (i32.load offset={bytes_len} (local.get $row)))
        (if (i32.eqz (i32.or
          (i32.and (i32.eq (local.get $length) (i32.const {ack_len}))
            (call $equals (local.get $bytes) (i32.const {ack}) (i32.const {ack_len})))
          (i32.and (i32.eq (local.get $length) (i32.const {update_len}))
            (call $equals (local.get $bytes) (i32.const {update}) (i32.const {update_len})))))
          (then (return (i32.const 0))))
        (i32.store (i32.const {destination}) (i32.add (local.get $row) (i32.const {receipt})))
        (i32.store (i32.const {length}) (i32.const 1))
        (i32.const {accepted})
    "#
    )
}

pub(crate) const ACCOUNT_ROUTE: &str = "sync-account";
pub(crate) const ORDERS_ROUTE: &str = "sync-orders";
pub(crate) const ACCOUNT_PATH: &str = "/v1/account";
pub(crate) const ORDERS_PATH: &str = "/v1/open-orders";

pub(crate) const TRACKED_ORDER: &[u8] = b"runtime-CLIENT-000001:venue-order-1:accepted:21:0";
pub(crate) const TRACKED_ORDERS: &[u8] = b"open:runtime-CLIENT-000001:venue-order-1:accepted:21:0";
pub(crate) const TRACKED_TRADES: &[u8] = b"runtime-CLIENT-000001:trades:complete:[]";

const EMPTY_READS: &[(&str, &str, &[u8])] = &[
    (ACCOUNT_ROUTE, ACCOUNT_PATH, ACCOUNT),
    (ORDERS_ROUTE, ORDERS_PATH, ORDERS),
];
pub(crate) const TRACKED_READS: &[(&str, &str, &[u8])] = &[
    (ACCOUNT_ROUTE, ACCOUNT_PATH, ACCOUNT),
    (ORDERS_ROUTE, ORDERS_PATH, TRACKED_ORDERS),
    (
        "sync-order",
        "/v1/order/runtime-CLIENT-000001",
        TRACKED_ORDER,
    ),
    (
        "sync-trades",
        "/v1/trades/runtime-CLIENT-000001",
        TRACKED_TRADES,
    ),
    (
        "sync-order",
        "/v1/order/runtime-CLIENT-000001",
        TRACKED_ORDER,
    ),
];

fn sync_result(tracked: bool) -> Value {
    let empty_receipt = json!({"sequence":0, "sha256":""});
    let mut result = json!({
        "input": {
            "checkpoint": {"binding":"", "journal-length":0, "journal-sha256":"",
                "observation-length":0, "observation-sha256":""},
            "subscription": {"request":"", "subscription":0, "epoch":0,
                "evidence":empty_receipt},
            "commands":[]
        },
        "account":{"evidence":empty_receipt, "venue-account":7,
            "can-trade":true, "permissions":["spot"]},
        "open-orders-evidence":[], "open-orders":[], "orders":[]
    });
    if tracked {
        let original = &trade_semantics()["original"];
        let discovery = discovery_result(original, true);
        let view = &discovery["presence"]["present"];
        result["open-orders"] = json!([view]);
        result["orders"] = json!([{
            "original": original,
            "first": {"evidence":empty_receipt, "view":view},
            "last": {"evidence":empty_receipt, "view":view},
            "trade-evidence":[], "facts":discovery["facts"]
        }]);
    }
    result
}

struct SyncLayout {
    input: usize,
    input_size: usize,
    receipt_type: Type,
    receipts: Vec<usize>,
}

fn synchronization_result_layout(
    image: &mut Image<'_>,
    dest: usize,
    result: Type,
    tracked: bool,
) -> SyncLayout {
    let (input, input_ty) = image.field(result, "input");
    let (account, account_ty) = image.field(result, "account");
    let (account_evidence, receipt_type) = image.field(account_ty, "evidence");
    let (orders, list) = image.field(result, "open-orders-evidence");
    let (order_evidence, _) = singleton_receipts(image, dest + orders, list);
    let mut receipts = vec![dest + account + account_evidence, order_evidence];
    if tracked {
        let (orders, list_ty) = image.field(result, "orders");
        let order_ty = list_item(image, list_ty);
        let header = dest + orders;
        let order =
            u32::from_le_bytes(image.bytes[header..header + 4].try_into().unwrap()) as usize;
        let (first, order_proof) = image.field(order_ty, "first");
        let (evidence, _) = image.field(order_proof, "evidence");
        let (last, _) = image.field(order_ty, "last");
        let (trades, trades_ty) = image.field(order_ty, "trade-evidence");
        let (trade_evidence, _) = singleton_receipts(image, order + trades, trades_ty);
        receipts.extend([
            order + first + evidence,
            trade_evidence,
            order + last + evidence,
        ]);
    }
    SyncLayout {
        input: dest + input,
        input_size: image.size(input_ty),
        receipt_type,
        receipts,
    }
}

pub(super) fn synchronization_guest(
    image: &mut Image<'_>,
    broker: &Interface,
    own_operation: usize,
    started: usize,
    tracked: bool,
) -> (String, String) {
    let start = &broker.functions["[method]broker-session.start-synchronize"];
    let start_sig = image.resolve.wasm_signature(ABI.export_variant(), start);
    assert!(start_sig.indirect_params);
    let fields = image
        .layout
        .field_offsets(start.params.iter().map(|p| &p.ty));
    let input_start = fields[1].0.size_wasm32();
    let grant = fields[2].0.size_wasm32();
    let step = &broker.functions["[method]operation.reconcile-step"];
    let args = StepArgs::new(image, step);
    let ty = step.result.unwrap();
    let result = image.put(ty, &json!({"done":{"synchronized":sync_result(tracked)}}));
    let (proof, proof_ty) = record_type(image, ty, &["ok", "done", "synchronized"]);
    let layout = synchronization_result_layout(image, result + proof, proof_ty, tracked);
    let begin = format!(
        r#"
        (call $broker-reconcile-drop (i32.load offset={grant} (local.get 0)))
        (memory.copy (i32.const {input_dest})
            (i32.add (local.get 0) (i32.const {input_start})) (i32.const {input_size}))
        (i32.store (i32.const {own_operation}) (call $operation-new (i32.const 84)))
        (i32.const {started})
    "#,
        input_dest = layout.input,
        input_size = layout.input_size
    );
    let stage = &args.stage;
    let id = &args.request_id;
    let reads = if tracked { TRACKED_READS } else { EMPTY_READS };
    let mut next = result;
    let mut steps = String::new();
    for (index, (route, _, _)) in reads.iter().enumerate().rev() {
        let request_id = 40 + index;
        let request = image.put(
            ty,
            &json!({"transport":{"id":request_id,"effect":{"http":{
                "route":route,"method":"get","query":[],"body":[]
            }}}}),
        );
        let record = image.put(ty, &json!({"record-observation":request_id}));
        let save = args.copy_receipt(layout.receipts[index], image.size(layout.receipt_type));
        writeln!(
            steps,
            r#"
          (if (i32.eq {id} (i32.const {request_id})) (then
            (if (i32.eq {stage} (i32.const 1)) (then (return (i32.const {record}))))
            {save}
            (return (i32.const {next}))))"#
        )
        .unwrap();
        next = request;
    }
    let operation = &args.operation;
    let step = format!(
        r#"
        (if (i32.eq {operation} (i32.const 84)) (then
          (if (i32.eqz {stage}) (then (return (i32.const {next}))))
          {steps}
          unreachable))
    "#
    );
    (begin, step)
}

fn exact_wire_payload(image: &mut Image<'_>, row: Type, path: &str, bytes: &[u8]) -> String {
    let (request, request_ty) = image.field(row, "request");
    let (raw, response_ty) = image.field(row, "response");
    let (method, _) = image.field(request_ty, "method");
    let (wire_path, _) = image.field(request_ty, "path");
    let (query, _) = image.field(request_ty, "query");
    let (body, _) = image.field(request_ty, "body");
    let (status, _) = image.field(response_ty, "status");
    let (response_bytes, _) = image.field(response_ty, "bytes");
    let method = request + method;
    let wire_path = request + wire_path;
    let query_len = request + query + 4;
    let body_len = request + body + 4;
    let status = raw + status;
    let response_bytes = raw + response_bytes;
    let path_len = path.len();
    let response_len = bytes.len();
    let expected_path = image.bytes(path.as_bytes());
    let expected_response = image.bytes(bytes);
    format!(
        r#"
        (if (i32.load8_u offset={method} (local.get $row)) (then (return (i32.const 0))))
        (if (i32.load offset={query_len} (local.get $row)) (then (return (i32.const 0))))
        (if (i32.load offset={body_len} (local.get $row)) (then (return (i32.const 0))))
        (if (i32.ne (i32.load16_u offset={status} (local.get $row)) (i32.const 200)) (then (return (i32.const 0))))
        (if (i32.ne (i32.load offset={wire_length} (local.get $row)) (i32.const {path_len})) (then (return (i32.const 0))))
        (if (i32.ne (i32.load offset={response_length} (local.get $row)) (i32.const {response_len})) (then (return (i32.const 0))))
        (if (i32.eqz (call $equals (i32.load offset={wire_path} (local.get $row))
          (i32.const {expected_path}) (i32.const {path_len}))) (then (return (i32.const 0))))
        (if (i32.eqz (call $equals (i32.load offset={response_bytes} (local.get $row))
          (i32.const {expected_response}) (i32.const {response_len}))) (then (return (i32.const 0))))
    "#,
        wire_length = wire_path + 4,
        response_length = response_bytes + 4
    )
}

pub(super) fn synchronization_verifier(
    image: &mut Image<'_>,
    verify: &Function,
    tracked: bool,
) -> String {
    let signature = image.resolve.wasm_signature(ABI.export_variant(), verify);
    assert!(signature.indirect_params);
    let ty = verify.result.unwrap();
    let accepted = image.put(ty, &sync_result(tracked));
    let (proof, proof_ty) = record_type(image, ty, &["some"]);
    let layout = synchronization_result_layout(image, accepted + proof, proof_ty, tracked);
    let records = image
        .layout
        .field_offsets(verify.params.iter().map(|p| &p.ty))[1]
        .0
        .size_wasm32();
    let row = list_item(image, verify.params[1].ty);
    let stride = image.size(row);
    let receipt_size = image.size(layout.receipt_type);
    let (receipt, _) = image.field(row, "receipt");
    let reads = if tracked { TRACKED_READS } else { EMPTY_READS };
    let mut checks = String::new();
    for ((_, path, bytes), dest) in reads.iter().zip(&layout.receipts) {
        let wire = exact_wire_payload(image, row, path, bytes);
        writeln!(checks, r#"
          {wire}
          (memory.copy (i32.const {dest}) (i32.add (local.get $row) (i32.const {receipt})) (i32.const {receipt_size}))
          (local.set $row (i32.add (local.get $row) (i32.const {stride})))"#).unwrap();
    }
    format!(
        r#"
        (local $row i32)
        (if (i32.ne (i32.load offset={count} (local.get 0)) (i32.const {expected_count})) (then (return (i32.const 0))))
        (local.set $row (i32.load offset={records} (local.get 0)))
        {checks}
        (memory.copy (i32.const {input}) (local.get 0) (i32.const {input_size}))
        (i32.const {accepted})
    "#,
        count = records + 4,
        expected_count = reads.len(),
        input = layout.input,
        input_size = layout.input_size
    )
}

pub(crate) const DISCOVERY_PATH: &str = "/v1/reconcile/runtime-CLIENT-000001";
pub(crate) const FIRST_DISCOVERY: &[u8] = b"present:new";
pub(crate) const FOLLOWUP_DISCOVERY: &[u8] = b"present:known";

fn discovery_result(original: &Value, new_fact: bool) -> Value {
    let order = &original["order"];
    let venue = "venue-order-1";
    let facts = if new_fact {
        vec![json!({
            "scope": original["scope"], "session":"discovery", "update-id":"accepted-1",
            "source-sequence":"2", "event-ns":"21", "init-ns":"21",
            "correlation":order, "causation":original["id"], "quality":[],
            "body":{"accepted":{"order":order, "venue-order":venue}}
        })]
    } else {
        vec![]
    };
    json!({
        "original": original, "journal":{"length":0, "sha256":""}, "receipts":[],
        "as-of":if new_fact {21} else {22}, "economic-through-ns":null,
        "presence":{"present":{
            "scope":original["scope"], "order":order, "client":original["client"],
            "venue-order":venue, "original":original["body"]["submit"],
            "filled":"0", "status":"accepted"
        }},
        "facts":facts
    })
}

struct DiscoveryOutput {
    output: usize,
    command: usize,
    command_size: usize,
    journal: usize,
    journal_size: usize,
    receipt: usize,
    receipt_ty: Type,
}

fn discovery_output(
    image: &mut Image<'_>,
    outer: Type,
    cases: &[&str],
    value: &Value,
) -> DiscoveryOutput {
    let output = image.put(outer, value);
    let (base, result) = record_type(image, outer, cases);
    let base = output + base;
    let (command, command_ty) = image.field(result, "original");
    let (journal, journal_ty) = image.field(result, "journal");
    let (receipts, list) = image.field(result, "receipts");
    let (receipt, receipt_ty) = singleton_receipts(image, base + receipts, list);
    DiscoveryOutput {
        output,
        command: base + command,
        command_size: image.size(command_ty),
        journal: base + journal,
        journal_size: image.size(journal_ty),
        receipt,
        receipt_ty,
    }
}

impl DiscoveryOutput {
    fn copy_inputs(&self, command: &str, journal: &str) -> String {
        format!(
            r#"
            (memory.copy (i32.const {command_dest}) {command} (i32.const {command_size}))
            (memory.copy (i32.const {journal_dest}) {journal} (i32.const {journal_size}))
        "#,
            command_dest = self.command,
            command_size = self.command_size,
            journal_dest = self.journal,
            journal_size = self.journal_size
        )
    }
}

pub(super) fn discovery_guest(
    image: &mut Image<'_>,
    broker: &Interface,
    original: &Value,
    command_addr: usize,
    original_offset: usize,
    grant_offset: usize,
    restored: usize,
) -> (String, String, String) {
    let restore = &broker.functions["[method]broker-session.restore-observations"];
    let batch = restore.params[1].ty;
    let fields = image
        .layout
        .field_offsets(restore.params.iter().map(|p| &p.ty));
    let batch_addr = fields[1].0.size_wasm32();
    let (frozen, checkpoint) = image.field(batch, "frozen");
    let frozen = batch_addr + frozen;
    let (journal_length, _) = image.field(checkpoint, "journal-length");
    let (journal_hash, _) = image.field(checkpoint, "journal-sha256");
    let (observations, _) = image.field(batch, "observations");
    let observation_count = batch_addr + observations + 4;
    let step = &broker.functions["[method]operation.reconcile-step"];
    let args = StepArgs::new(image, step);
    let ty = step.result.unwrap();
    let first = discovery_output(
        image,
        ty,
        &["ok", "done", "discovered"],
        &json!({"done":{"discovered":discovery_result(original, true)}}),
    );
    let follow = discovery_output(
        image,
        ty,
        &["ok", "done", "discovered"],
        &json!({"done":{"discovered":discovery_result(original, false)}}),
    );
    let record = image.put(ty, &json!({"record-observation":24}));
    let stage = &args.stage;
    let transport_response = &args.outcome;
    let first_receipt = args.copy_receipt(first.receipt, image.size(first.receipt_ty));
    let follow_receipt = args.copy_receipt(follow.receipt, image.size(follow.receipt_ty));
    let copy = |out: &DiscoveryOutput| {
        out.copy_inputs(&format!("(i32.const {command_addr})"), "(i32.const 128)")
    };
    let replay = format!(
        r#"
        (i64.store (i32.const 128) (i64.load offset={journal_length} (local.get 0)))
        (memory.copy (i32.const 136) (i32.add (local.get 0) (i32.const {journal_hash})) (i32.const 8))
    "#,
        journal_length = frozen + journal_length,
        journal_hash = frozen + journal_hash
    );
    let step = format!(
        r#"
        (if (i32.eq {stage} (i32.const 1)) (then
            (if (i32.eqz {transport_response}) (then (return (i32.const {record}))))))
        (if (i32.eq {stage} (i32.const 2)) (then
            (if (i64.eq (i64.load (i32.const 128)) (i64.const 2)) (then
                {first_receipt} {first_input}
                (return (i32.const {first_output}))))
            {follow_receipt} {follow_input}
            (return (i32.const {follow_output}))))
    "#,
        first_input = copy(&first),
        follow_input = copy(&follow),
        first_output = first.output,
        follow_output = follow.output
    );
    let start = format!(
        r#"
        (call $broker-reconcile-drop (i32.load offset={grant_offset} (local.get 0)))
        (memory.copy (i32.const {command_addr})
            (i32.add (local.get 0) (i32.const {original_offset})) (i32.const {command_size}))
    "#,
        command_size = first.command_size
    );
    let restore_or_save = format!(
        r#"
        {replay}
        (if (i32.load offset={observation_count} (local.get 0)) (then
            (global.set $restored (i32.const 1))
            (return (i32.const {restored}))))
    "#
    );
    (restore_or_save, start, step)
}

pub(super) fn discovery_verifier(
    image: &mut Image<'_>,
    verify: &Function,
    original: &Value,
) -> String {
    let sig = image.resolve.wasm_signature(ABI.export_variant(), verify);
    assert!(sig.indirect_params);
    let fields = image
        .layout
        .field_offsets(verify.params.iter().map(|p| &p.ty));
    let journal = fields[1].0.size_wasm32();
    let records = fields[2].0.size_wasm32();
    let row = list_item(image, verify.params[2].ty);
    let ty = verify.result.unwrap();
    let first = discovery_output(image, ty, &["some"], &discovery_result(original, true));
    let follow = discovery_output(image, ty, &["some"], &discovery_result(original, false));
    let (receipt, _) = image.field(row, "receipt");
    let (raw, response_ty) = image.field(row, "response");
    let raw_count = raw + image.field(response_ty, "bytes").0 + 4;
    let first_checks = exact_wire_payload(image, row, DISCOVERY_PATH, FIRST_DISCOVERY);
    let follow_checks = exact_wire_payload(image, row, DISCOVERY_PATH, FOLLOWUP_DISCOVERY);
    let copy = |out: &DiscoveryOutput| {
        let inputs = out.copy_inputs(
            "(local.get 0)",
            &format!("(i32.add (local.get 0) (i32.const {journal}))"),
        );
        format!(
            r#"
            {inputs}
            (memory.copy (i32.const {out_receipt}) (i32.add (local.get $row) (i32.const {receipt})) (i32.const {receipt_size}))
            (return (i32.const {output}))
        "#,
            out_receipt = out.receipt,
            receipt_size = image.size(out.receipt_ty),
            output = out.output
        )
    };
    format!(
        r#"
        (local $row i32)
        (if (i32.ne (i32.load offset={count} (local.get 0)) (i32.const 1)) (then (return (i32.const 0))))
        (local.set $row (i32.load offset={records} (local.get 0)))
        (if (i32.eq (i32.load offset={raw_count} (local.get $row)) (i32.const {first_len})) (then
          {first_checks} {first_result}))
        {follow_checks}
        {follow_result}
    "#,
        count = records + 4,
        first_len = FIRST_DISCOVERY.len(),
        first_result = copy(&first),
        follow_result = copy(&follow)
    )
}

pub(super) fn discovery_replay_verifier(
    image: &mut Image<'_>,
    verify: &Function,
    restored: usize,
) -> String {
    let fields = image
        .layout
        .field_offsets(verify.params.iter().map(|p| &p.ty));
    let observations = fields[2].0.size_wasm32();
    let frames = fields[1].0.size_wasm32() + 4;
    let row = list_item(image, verify.params[2].ty);
    let (raw, response_ty) = image.field(row, "response");
    let raw_count = raw + image.field(response_ty, "bytes").0 + 4;
    let frame_row = list_item(image, verify.params[1].ty);
    let (frame, frame_ty) = image.field(frame_row, "frame");
    let (kind, _) = image.field(frame_ty, "kind");
    let (bytes, _) = image.field(frame_ty, "bytes");
    let update = image.bytes(UPDATE);
    let first_checks = exact_wire_payload(image, row, DISCOVERY_PATH, FIRST_DISCOVERY);
    let follow_checks = exact_wire_payload(image, row, DISCOVERY_PATH, FOLLOWUP_DISCOVERY);
    format!(
        r#"
        (local $row i32)
        (if (i32.eq (i32.load offset={frames} (local.get 0)) (i32.const 1)) (then
          (if (i32.load offset={count} (local.get 0)) (then (return (i32.const 0))))
          (local.set $row (i32.load offset={frame_list} (local.get 0)))
          (if (i32.load8_u offset={frame_kind} (local.get $row)) (then (return (i32.const 0))))
          (if (i32.ne (i32.load offset={byte_count} (local.get $row)) (i32.const {update_len}))
            (then (return (i32.const 0))))
          (if (i32.eqz (call $equals (i32.load offset={byte_ptr} (local.get $row))
                (i32.const {update}) (i32.const {update_len}))) (then (return (i32.const 0))))
          (return (i32.const {restored}))))
        (if (i32.eq (i32.load offset={count} (local.get 0)) (i32.const 1)) (then
          (if (i32.load offset={frames} (local.get 0)) (then (return (i32.const 0))))
          (local.set $row (i32.load offset={observations} (local.get 0)))
          (if (i32.eq (i32.load offset={raw_count} (local.get $row)) (i32.const {first_len})) (then
            {first_checks} (return (i32.const {restored}))))
          {follow_checks}
          (return (i32.const {restored}))))
    "#,
        frame_list = frames - 4,
        frame_kind = frame + kind,
        byte_ptr = frame + bytes,
        byte_count = frame + bytes + 4,
        update_len = UPDATE.len(),
        count = observations + 4,
        first_len = FIRST_DISCOVERY.len()
    )
}
