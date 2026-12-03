//! In-memory WAT guests. Canonical layouts and names come from the published v3 WIT.
use serde_json::{Value, json};
use std::{collections::BTreeSet, fmt::Write, path::Path};
use wit_component::{ComponentEncoder, StringEncoding, embed_component_metadata};
use wit_parser::{
    Function, Int, ManglingAndAbi, Resolve, ResourceIntrinsic, SizeAlign, SourceMap, Type,
    TypeDefKind, WasmExport, WasmExportKind, WasmImport, WorldItem, WorldKey, abi::WasmType,
};

const ABI: ManglingAndAbi = ManglingAndAbi::Standard32;
const HEAP_START: usize = 32 * 1024;
const SOURCE_VERIFIER_WIT: &str =
    include_str!("../../../../../contracts/wasm/v3/source-verifier.wit");
#[path = "../source_stream_tests.rs"]
mod source;
#[path = "broker_stream_wat.rs"]
mod stream_wat;
pub(super) use stream_wat::{
    ACCOUNT, ACCOUNT_PATH, ACCOUNT_ROUTE, ACK, FIRST_DISCOVERY, FOLLOWUP_DISCOVERY, ORDERS,
    ORDERS_PATH, ORDERS_ROUTE, PollBehavior, TOPIC, TRACKED_ORDER, TRACKED_ORDERS, TRACKED_READS,
    TRACKED_TRADES, UPDATE,
};
const VERIFIER: &str = r#"
package onlyalpha:provider@1.0.0;

interface integration-verifier {
    use broker.{command, environment, journal-prefix, discovery, replay-batch, observed-facts,
        scope, active-subscription, read-request, observed-read, synchronization-input,
        synchronization-observation};
    use authority.{method, response, receipt, stream-frame};
    record wire-request {
        method: method, route: string, host: string, port: u16, path: string, query: string,
        body: list<u8>,
    }
    record trade-semantics {
        original: command, target: option<command>, venue-order: option<string>,
        venue-account: u64, environment: environment,
    }
    enum response-proof { received, rejected }
    record recorded-http { request: wire-request, response: response, receipt: receipt }
    record recorded-frame {
        subscription: active-subscription, journal: journal-prefix, frame: stream-frame,
        receipt: receipt,
    }
    check-request: func(wire: wire-request, expected: trade-semantics) -> option<trade-semantics>;
    check-response: func(wire: wire-request, expected: trade-semantics, raw: response)
        -> option<response-proof>;
    check-discovery: func(expected: command, journal: journal-prefix, observations: list<recorded-http>)
        -> option<discovery>;
    check-replay: func(batch: replay-batch, frames: list<recorded-frame>, requests: list<recorded-http>)
        -> option<observed-facts>;
    check-ingress: func(scope: scope, frames: list<recorded-frame>) -> option<observed-facts>;
    check-read: func(scope: scope, request: read-request, observations: list<recorded-http>)
        -> option<observed-read>;
    check-synchronization: func(input: synchronization-input, observations: list<recorded-http>)
        -> option<synchronization-observation>;
}
"#;

pub(super) const PUBLIC_BODY: &str = "account=7&client=runtime-CLIENT-000001&symbol=600000.XSHG&side=BUY&quantity=4&type=LIMIT&price=10.00&tif=DAY";
pub(super) const VENUE_RESPONSE: &[u8] = b"accepted:runtime-CLIENT-000001";

/// Checks this fixture's exact replay cut using the canonical locations from v3 WIT.
fn empty_dispatch_replay(image: &Image<'_>, batch: Type, base: usize, reject: &str) -> String {
    let (frozen, checkpoint) = image.field(batch, "frozen");
    let (journal_length, _) = image.field(checkpoint, "journal-length");
    let (observation_length, _) = image.field(checkpoint, "observation-length");
    let (preceding, _) = image.field(batch, "preceding-observation");
    let (prefixes, _) = image.field(batch, "journal-prefixes");
    let (observations, _) = image.field(batch, "observations");
    let (commands, list) = image.field(batch, "commands");
    let TypeDefKind::List(command) = image.kind(list) else {
        unreachable!()
    };
    let (dispatch, option) = image.field(*command, "dispatched-sequence");
    let sequence = dispatch + image.payload(option);
    let (last, _) = image.field(batch, "final-batch");
    format!(
        r#"
        (if (i64.ne (i64.load offset={journal} (local.get 0)) (i64.const 2)) (then {reject}))
        (if (i64.ne (i64.load offset={recorded} (local.get 0)) (i64.const 0)) (then {reject}))
        (if (i32.load8_u offset={preceding} (local.get 0)) (then {reject}))
        (if (i32.load offset={prefixes} (local.get 0)) (then {reject}))
        (if (i32.load offset={observations} (local.get 0)) (then {reject}))
        (if (i32.ne (i32.load offset={command_count} (local.get 0)) (i32.const 1)) (then {reject}))
        (if (i32.ne (i32.load8_u offset={dispatch} (i32.load offset={commands} (local.get 0))) (i32.const 1)) (then {reject}))
        (if (i64.ne (i64.load offset={sequence} (i32.load offset={commands} (local.get 0))) (i64.const 2)) (then {reject}))
        (if (i32.ne (i32.load8_u offset={last} (local.get 0)) (i32.const 1)) (then {reject}))
    "#,
        journal = base + frozen + journal_length,
        recorded = base + frozen + observation_length,
        preceding = base + preceding,
        prefixes = base + prefixes + 4,
        observations = base + observations + 4,
        command_count = base + commands + 4,
        commands = base + commands,
        last = base + last
    )
}

fn contract() -> (Resolve, wit_parser::PackageId) {
    let mut sources = SourceMap::default();
    for (name, source) in [
        (
            "authority.wit",
            include_str!("../../../../../contracts/wasm/v3/authority.wit"),
        ),
        (
            "broker.wit",
            include_str!("../../../../../contracts/wasm/v3/broker.wit"),
        ),
        (
            "source.wit",
            include_str!("../../../../../contracts/wasm/v3/source.wit"),
        ),
        ("source-verifier.wit", SOURCE_VERIFIER_WIT),
        ("integration-verifier.wit", VERIFIER),
    ] {
        sources.push(Path::new(name), source);
    }
    let mut resolve = Resolve::default();
    let package = resolve.push_group(sources.parse().unwrap()).unwrap();
    (resolve, package)
}

fn flats(types: &[WasmType]) -> String {
    types
        .iter()
        .map(|ty| match ty {
            WasmType::I32 | WasmType::Pointer | WasmType::Length => "i32",
            WasmType::I64 | WasmType::PointerOrI64 => "i64",
            other => panic!("unexpected fixture ABI {other:?}"),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn wasm_type(ty: &WasmType) -> &'static str {
    match ty {
        WasmType::I32 | WasmType::Pointer | WasmType::Length => "i32",
        WasmType::I64 | WasmType::PointerOrI64 => "i64",
        other => panic!("unexpected fixture ABI {other:?}"),
    }
}

fn core_function(out: &mut String, resolve: &Resolve, func: &Function, name: &str, body: &str) {
    let sig = resolve.wasm_signature(ABI.export_variant(), func);
    write!(out, "(func (export {name:?})").unwrap();
    if !sig.params.is_empty() {
        write!(out, " (param {})", flats(&sig.params)).unwrap();
    }
    if !sig.results.is_empty() {
        write!(out, " (result {})", flats(&sig.results)).unwrap();
    }
    writeln!(out, "\n{body})").unwrap();
}

fn bytes_wat(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("\\{byte:02x}")).collect()
}

struct Image<'a> {
    resolve: &'a Resolve,
    layout: SizeAlign,
    bytes: Vec<u8>,
}

impl<'a> Image<'a> {
    fn new(resolve: &'a Resolve) -> Self {
        let mut layout = SizeAlign::default();
        layout.fill(resolve).unwrap();
        Self {
            resolve,
            layout,
            bytes: vec![0; 256],
        }
    }

    fn reserve(&mut self, size: usize, align: usize) -> usize {
        let address = self.bytes.len().next_multiple_of(align);
        self.bytes.resize(address + size, 0);
        address
    }

    fn kind(&self, ty: Type) -> &TypeDefKind {
        let Type::Id(id) = ty else {
            panic!("expected defined fixture type {ty:?}")
        };
        match &self.resolve.types[id].kind {
            TypeDefKind::Type(ty) => self.kind(*ty),
            kind => kind,
        }
    }

    fn size(&self, ty: Type) -> usize {
        self.layout.size(&ty).size_wasm32()
    }

    fn field(&self, ty: Type, name: &str) -> (usize, Type) {
        let TypeDefKind::Record(record) = self.kind(ty) else {
            panic!("expected fixture record")
        };
        record
            .fields
            .iter()
            .zip(
                self.layout
                    .field_offsets(record.fields.iter().map(|f| &f.ty)),
            )
            .find_map(|(field, (offset, ty))| {
                (field.name == name).then_some((offset.size_wasm32(), *ty))
            })
            .unwrap_or_else(|| panic!("unknown fixture field {name}"))
    }

    fn payload(&self, ty: Type) -> usize {
        let offset = match self.kind(ty) {
            TypeDefKind::Variant(v) => self
                .layout
                .payload_offset(v.tag(), v.cases.iter().map(|case| case.ty.as_ref())),
            TypeDefKind::Result(r) => self
                .layout
                .payload_offset(Int::U8, [r.ok.as_ref(), r.err.as_ref()]),
            TypeDefKind::Option(t) => self.layout.payload_offset(Int::U8, [Some(t)]),
            other => panic!("unexpected fixture variant {other:?}"),
        };
        offset.size_wasm32()
    }

    fn case(&self, ty: Type, name: &str) -> (usize, Type) {
        let payload = self.payload(ty);
        let case = match self.kind(ty) {
            TypeDefKind::Variant(v) => v.cases.iter().find(|case| case.name == name).unwrap().ty,
            TypeDefKind::Result(r) if name == "ok" => r.ok,
            TypeDefKind::Option(t) if name == "some" => Some(*t),
            other => panic!("unexpected fixture case {name} in {other:?}"),
        };
        (payload, case.unwrap())
    }

    fn put(&mut self, ty: Type, value: &Value) -> usize {
        let start = self.reserve(self.size(ty), self.layout.align(&ty).align_wasm32());
        self.encode(start, ty, value);
        start
    }

    fn bytes(&mut self, bytes: &[u8]) -> usize {
        let address = self.reserve(bytes.len(), 1);
        self.copy(address, bytes);
        address
    }

    fn copy(&mut self, start: usize, bytes: &[u8]) {
        self.bytes[start..start + bytes.len()].copy_from_slice(bytes);
    }

    fn u32(&mut self, start: usize, n: usize) {
        self.copy(start, &u32::try_from(n).unwrap().to_le_bytes());
    }

    fn sequence(&mut self, start: usize, address: usize, len: usize) {
        self.u32(start, address);
        self.u32(start + 4, len);
    }

    fn encode(&mut self, start: usize, ty: Type, value: &Value) {
        match ty {
            Type::Bool => self.bytes[start] = u8::from(value.as_bool().unwrap()),
            Type::S8 => {
                self.bytes[start] = i8::try_from(value.as_i64().unwrap()).unwrap().to_le_bytes()[0]
            }
            Type::U8 => self.bytes[start] = u8::try_from(value.as_u64().unwrap()).unwrap(),
            Type::U16 => self.copy(
                start,
                &u16::try_from(value.as_u64().unwrap())
                    .unwrap()
                    .to_le_bytes(),
            ),
            Type::U32 => self.u32(start, usize::try_from(value.as_u64().unwrap()).unwrap()),
            Type::S64 => self.copy(start, &value.as_i64().unwrap().to_le_bytes()),
            Type::U64 => self.copy(start, &value.as_u64().unwrap().to_le_bytes()),
            Type::String => {
                let bytes = value.as_str().unwrap().as_bytes();
                let address = self.bytes(bytes);
                self.sequence(start, address, bytes.len());
            }
            Type::Id(id) => match self.resolve.types[id].kind.clone() {
                TypeDefKind::Type(ty) => self.encode(start, ty, value),
                TypeDefKind::Record(record) => {
                    for field in record.fields {
                        let (offset, ty) = self.field(ty, &field.name);
                        self.encode(start + offset, ty, &value[&field.name]);
                    }
                }
                TypeDefKind::Tuple(tuple) => {
                    for ((offset, ty), value) in self
                        .layout
                        .field_offsets(&tuple.types)
                        .into_iter()
                        .zip(value.as_array().unwrap())
                    {
                        self.encode(start + offset.size_wasm32(), *ty, value);
                    }
                }
                TypeDefKind::Enum(enumeration) => {
                    self.bytes[start] = u8::try_from(
                        enumeration
                            .cases
                            .iter()
                            .position(|case| Some(case.name.as_str()) == value.as_str())
                            .unwrap(),
                    )
                    .unwrap();
                }
                TypeDefKind::List(ty) => {
                    let items = value.as_array().unwrap();
                    let stride = self.size(ty);
                    let address =
                        self.reserve(stride * items.len(), self.layout.align(&ty).align_wasm32());
                    self.sequence(start, address, items.len());
                    for (index, item) in items.iter().enumerate() {
                        self.encode(address + index * stride, ty, item);
                    }
                }
                TypeDefKind::Option(inner) => {
                    if !value.is_null() {
                        self.bytes[start] = 1;
                        self.encode(start + self.payload(ty), inner, value);
                    }
                }
                TypeDefKind::Result(result) => {
                    if let Some(inner) = result.ok {
                        self.encode(start + self.payload(ty), inner, value);
                    }
                }
                TypeDefKind::Variant(variant) => {
                    let (name, value) = value.as_object().unwrap().iter().next().unwrap();
                    let (index, case) = variant
                        .cases
                        .iter()
                        .enumerate()
                        .find(|(_, case)| case.name == *name)
                        .unwrap();
                    self.bytes[start] = u8::try_from(index).unwrap();
                    if let Some(inner) = case.ty {
                        self.encode(start + self.payload(ty), inner, value);
                    }
                }
                TypeDefKind::Handle(_) => self.u32(start, 0),
                other => panic!("unexpected fixture memory type {other:?}"),
            },
            other => panic!("unexpected fixture memory primitive {other:?}"),
        }
    }

    fn data(&self) -> String {
        assert!(self.bytes.len() < HEAP_START);
        format!("(data (i32.const 0) \"{}\")", bytes_wat(&self.bytes))
    }
}

fn memory(memory: &str, realloc: &str) -> String {
    format!(
        r#"
        (memory (export {memory:?}) 2)
        (global $heap (mut i32) (i32.const {HEAP_START}))
        (func (export {realloc:?}) (param i32 i32 i32 i32) (result i32)
          (local $start i32)
          (local.set $start
            (i32.and
              (i32.add (global.get $heap) (i32.sub (local.get 2) (i32.const 1)))
              (i32.sub (i32.const 0) (local.get 2))))
          (global.set $heap (i32.add (local.get $start) (local.get 3)))
          (local.get $start))
    "#
    )
}

fn guest_resource_new(
    out: &mut String,
    resolve: &Resolve,
    interface: &WorldKey,
    id: wit_parser::TypeId,
) {
    let (module, intrinsic) = resolve.wasm_import_name(
        ABI,
        WasmImport::ResourceIntrinsic {
            interface: Some(interface),
            resource: id,
            intrinsic: ResourceIntrinsic::ExportedNew,
        },
    );
    let name = resolve.types[id].name.as_deref().unwrap();
    writeln!(
        out,
        "(import {module:?} {intrinsic:?} (func ${name}-new (param i32) (result i32)))"
    )
    .unwrap();
}

pub(super) fn broker(route: &str, body: &str) -> Vec<u8> {
    build_broker(route, body, None, false)
}

pub(super) fn subscription_broker(behavior: PollBehavior) -> Vec<u8> {
    build_broker("submit", PUBLIC_BODY, Some(behavior), false)
}

pub(super) fn tracked_order_broker(route: &str, body: &str) -> Vec<u8> {
    build_broker(route, body, Some(PollBehavior::Receive), true)
}

fn build_broker(route: &str, body: &str, poll: Option<PollBehavior>, tracked: bool) -> Vec<u8> {
    let (resolve, package) = contract();
    let world = resolve.packages[package].worlds["broker-provider"];
    let (key, item) = resolve.worlds[world].exports.iter().next().unwrap();
    let WorldItem::Interface { id, .. } = item else {
        unreachable!()
    };
    let broker = &resolve.interfaces[*id];
    let authority = &resolve.interfaces[resolve.packages[package].interfaces["authority"]];
    let authority_key = resolve.worlds[world].imports.keys().next().unwrap();
    let mut module = String::from("(module\n");
    for id in authority
        .types
        .values()
        .filter(|id| matches!(resolve.types[**id].kind, TypeDefKind::Resource))
    {
        let (namespace, name) = resolve.wasm_import_name(
            ABI,
            WasmImport::ResourceIntrinsic {
                interface: Some(authority_key),
                resource: *id,
                intrinsic: ResourceIntrinsic::ImportedDrop,
            },
        );
        let resource = resolve.types[*id].name.as_deref().unwrap();
        writeln!(
            module,
            "(import {namespace:?} {name:?} (func ${resource}-drop (param i32)))"
        )
        .unwrap();
    }
    for name in ["broker-session", "operation"] {
        guest_resource_new(&mut module, &resolve, key, broker.types[name]);
    }
    module.push_str(&memory(
        &resolve.wasm_export_name(ABI, WasmExport::Memory),
        &resolve.wasm_export_name(ABI, WasmExport::Realloc),
    ));
    let mut image = Image::new(&resolve);
    let mut capabilities = vec!["submit-order", "limit-order"];
    if poll.is_some() {
        capabilities.push("push-order-updates");
    }
    let metadata = image.put(
        broker.functions["metadata"].result.unwrap(),
        &json!({
            "plugin-id": "integration-broker", "implementation": "test-protocol", "version": "1",
            "capabilities": capabilities
        }),
    );
    let create_ty = broker.functions["create"].result.unwrap();
    let create = image.put(create_ty, &Value::Null);
    let own_session = create + image.payload(create_ty);
    let start_func = &broker.functions["[method]broker-session.start-submit"];
    let start_ty = start_func.result.unwrap();
    let started = image.put(start_ty, &Value::Null);
    let own_operation = started + image.payload(start_ty);

    let step = &broker.functions["[method]operation.submit-step"];
    let step_ty = step.result.unwrap();
    let transport = image.put(
        step_ty,
        &json!({"transport": {"id": 23, "effect": {"http": {
            "route": route, "method": "post", "query": [], "body": body.as_bytes()
        }}}}),
    );
    let record = image.put(step_ty, &json!({"record-observation": 23}));
    let (ok, progress) = image.case(step_ty, "ok");
    let (done, result) = image.case(progress, "done");
    let (sent, claim) = image.case(result, "sent");
    let finished = image.reserve(
        image.size(step_ty),
        image.layout.align(&step_ty).align_wasm32(),
    );
    image.bytes[finished + ok] = 3; // progress.done
    image.bytes[finished + ok + done] = 1; // operation-result.sent
    let claim_addr = finished + ok + done + sent;
    let (command_off, command_ty) = image.field(claim, "original");
    let command_size = image.size(command_ty);
    let command_addr = image.reserve(command_size, image.layout.align(&command_ty).align_wasm32());
    let (request_off, request_ty) = image.field(claim, "request-id");
    image.encode(claim_addr + request_off, request_ty, &json!(23));
    let (outcome_off, outcome_ty) = image.field(claim, "outcome");
    let (received, receipt) = image.case(outcome_ty, "received");
    let receipt_addr = claim_addr + outcome_off + received;
    let (sequence_off, _) = image.field(receipt, "sequence");
    let (sha_off, _) = image.field(receipt, "sha256");

    let start_sig = resolve.wasm_signature(ABI.export_variant(), start_func);
    assert!(start_sig.indirect_params);
    let start_fields = image
        .layout
        .field_offsets(start_func.params.iter().map(|p| &p.ty));
    let original = start_fields[1].0.size_wasm32();
    let start_grant = start_fields[2].0.size_wasm32();
    let step_sig = resolve.wasm_signature(ABI.export_variant(), step);
    assert!(!step_sig.indirect_params, "{step_sig:?}");
    let local = |index: usize, ty: &str| {
        let from = wasm_type(&step_sig.params[index]);
        match (from, ty) {
            ("i64", "i32") => format!("(i32.wrap_i64 (local.get {index}))"),
            ("i32", "i64") => format!("(i64.extend_i32_u (local.get {index}))"),
            _ => format!("(local.get {index})"),
        }
    };
    let request_id = local(2, "i32");
    let receipt_sequence = local(3, "i64");
    let receipt_start = local(4, "i32");
    let receipt_length = local(5, "i32");
    let stage = local(1, "i32");
    let step_grant = local(step_sig.params.len() - 1, "i32");
    let restore_func = &broker.functions["[method]broker-session.restore-observations"];
    assert!(
        resolve
            .wasm_signature(ABI.export_variant(), restore_func)
            .indirect_params
    );
    let restore_fields = image
        .layout
        .field_offsets(restore_func.params.iter().map(|p| &p.ty));
    let restore_grant = restore_fields[2].0.size_wasm32();
    let restore_checks = empty_dispatch_replay(
        &image,
        restore_func.params[1].ty,
        restore_fields[1].0.size_wasm32(),
        "unreachable",
    );
    let restored = image.put(
        restore_func.result.unwrap(),
        &json!({"receipts": [], "facts": []}),
    );
    let reconciliation = image.put(
        step_ty,
        &json!({"transport": {"id": 24, "effect": {"http": {
            "route": "reconcile", "method": "get", "query": [], "body": []
        }}}}),
    );
    let stopped = image.put(step_ty, &json!({"stopped": null}));
    module.push_str("(global $restored (mut i32) (i32.const 0))\n");
    let (restore_discovery, start_discovery, step_discovery) = stream_wat::discovery_guest(
        &mut image,
        broker,
        &trade_semantics()["original"],
        command_addr,
        original,
        start_grant,
        restored,
    );
    let read = poll.map(|behavior| {
        module.push_str("(global $reported (mut i32) (i32.const 0))\n");
        stream_wat::read_guest(&mut image, broker, own_operation, started, behavior)
    });
    let (start_sync, reconcile_sync) = poll.map_or((String::new(), String::new()), |_| {
        stream_wat::synchronization_guest(&mut image, broker, own_operation, started, tracked)
    });
    let finished_body = format!(
        r#"
        (if (i32.ne (local.get 0) (i32.const 82)) (then unreachable))
        (call $broker-submit-drop {step_grant})
        (if (i32.eq {stage} (i32.const 0)) (then (return (i32.const {transport}))))
        (if (i32.ne {request_id} (i32.const 23)) (then unreachable))
        (if (i32.eq {stage} (i32.const 1)) (then (return (i32.const {record}))))
        (memory.copy (i32.const {destination}) (i32.const {command_addr}) (i32.const {command_size}))
        (i64.store (i32.const {sequence}) {receipt_sequence})
        (i32.store (i32.const {sha}) {receipt_start})
        (i32.store (i32.const {sha_len}) {receipt_length})
        (i32.const {finished})
    "#,
        destination = claim_addr + command_off,
        sequence = receipt_addr + sequence_off,
        sha = receipt_addr + sha_off,
        sha_len = receipt_addr + sha_off + 4
    );

    for func in broker.functions.values() {
        let export = resolve.wasm_export_name(
            ABI,
            WasmExport::Func {
                interface: Some(key),
                func,
                kind: WasmExportKind::Normal,
            },
        );
        let body = match func.name.as_str() {
            "metadata" => format!("(i32.const {metadata})"),
            "validate-config" | "[method]broker-session.preflight" => "(i32.const 0)".into(),
            "create" => format!(
                "(i32.store (i32.const {own_session}) (call $broker-session-new (i32.const 81))) (i32.const {create})"
            ),
            "[method]broker-session.start-submit" => format!(
                r#"
                (if (i32.ne (i32.load (local.get 0)) (i32.const 81)) (then unreachable))
                (call $broker-submit-drop (i32.load offset={start_grant} (local.get 0)))
                (memory.copy (i32.const {command_addr})
                    (i32.add (local.get 0) (i32.const {original}))
                    (i32.const {command_size}))
                (i32.store (i32.const {own_operation}) (call $operation-new (i32.const 82)))
                (i32.const {started})
            "#
            ),
            "[method]operation.submit-step" => finished_body.clone(),
            "[method]broker-session.start-synchronize" if poll.is_some() => start_sync.clone(),
            "[method]broker-session.start-read" | "[method]operation.read-step" => {
                read.as_ref().map_or_else(
                    || "unreachable".into(),
                    |read| read[func.name.as_str()].clone(),
                )
            }
            "[method]broker-session.restore-observations" => format!(
                r#"
                (call $broker-reconcile-drop (i32.load offset={restore_grant} (local.get 0)))
                {restore_discovery}
                {restore_checks}
                (global.set $restored (i32.const 1))
                (i32.const {restored})
            "#
            ),
            "[method]broker-session.start-reconcile" => format!(
                r#"
                (if (i32.eqz (global.get $restored)) (then unreachable))
                {start_discovery}
                (i32.store (i32.const {own_operation}) (call $operation-new (i32.const 83)))
                (i32.const {started})
            "#
            ),
            "[method]operation.reconcile-step" => format!(
                r#"
                (call $broker-reconcile-drop {step_grant})
                {reconcile_sync}
                (if (i32.ne (local.get 0) (i32.const 83)) (then unreachable))
                {step_discovery}
                (if (result i32) (i32.eqz {stage})
                    (then (i32.const {reconciliation}))
                    (else (i32.const {stopped})))
            "#
            ),
            _ => "unreachable".into(),
        };
        core_function(&mut module, &resolve, func, &export, &body);
        let post = resolve.wasm_export_name(
            ABI,
            WasmExport::Func {
                interface: Some(key),
                func,
                kind: WasmExportKind::PostReturn,
            },
        );
        let sig = resolve.wasm_signature(ABI.export_variant(), func);
        writeln!(
            module,
            "(func (export {post:?}) (param {}))",
            flats(&sig.results)
        )
        .unwrap();
    }
    for name in ["broker-session", "operation"] {
        let destructor = resolve.wasm_export_name(
            ABI,
            WasmExport::ResourceDtor {
                interface: key,
                resource: broker.types[name],
            },
        );
        writeln!(module, "(func (export {destructor:?}) (param i32))").unwrap();
    }
    let initialize = resolve.wasm_export_name(ABI, WasmExport::Initialize);
    writeln!(module, "(func (export {initialize:?}))\n{})", image.data()).unwrap();
    let mut module = wat::parse_str(module).unwrap();
    embed_component_metadata(&mut module, &resolve, world, StringEncoding::UTF8, true).unwrap();
    ComponentEncoder::default()
        .module(&module)
        .unwrap()
        .validate(true)
        .encode()
        .unwrap()
}

fn component_type(
    resolve: &Resolve,
    ty: Type,
    declared: &mut BTreeSet<usize>,
    out: &mut String,
) -> String {
    match ty {
        Type::Bool => "bool".into(),
        Type::U8 => "u8".into(),
        Type::U16 => "u16".into(),
        Type::U32 => "u32".into(),
        Type::U64 => "u64".into(),
        Type::S64 => "s64".into(),
        Type::String => "string".into(),
        Type::Id(id) => {
            let mut nested = |ty| component_type(resolve, ty, declared, out);
            let definition = &resolve.types[id];
            let shape = match &definition.kind {
                TypeDefKind::Type(ty) => return nested(*ty),
                TypeDefKind::List(ty) => return format!("(list {})", nested(*ty)),
                TypeDefKind::Option(ty) => return format!("(option {})", nested(*ty)),
                TypeDefKind::Tuple(tuple) => {
                    let items = tuple.types.iter().map(|ty| nested(*ty)).collect::<Vec<_>>();
                    return format!("(tuple {})", items.join(" "));
                }
                TypeDefKind::Record(record) => {
                    let fields = record
                        .fields
                        .iter()
                        .map(|field| format!("(field {:?} {})", field.name, nested(field.ty)))
                        .collect::<Vec<_>>();
                    format!("(record {})", fields.join(" "))
                }
                TypeDefKind::Variant(variant) => {
                    let cases = variant
                        .cases
                        .iter()
                        .map(|case| match case.ty {
                            Some(ty) => format!("(case {:?} {})", case.name, nested(ty)),
                            None => format!("(case {:?})", case.name),
                        })
                        .collect::<Vec<_>>();
                    format!("(variant {})", cases.join(" "))
                }
                TypeDefKind::Enum(enumeration) => {
                    let cases = enumeration
                        .cases
                        .iter()
                        .map(|case| format!("{:?}", case.name))
                        .collect::<Vec<_>>();
                    format!("(enum {})", cases.join(" "))
                }
                other => panic!("unexpected verifier component type {other:?}"),
            };
            let index = id.index();
            if declared.insert(index) {
                let name = definition.name.as_deref().unwrap();
                writeln!(out, "(type $raw-{index} {shape})\n(export $type-{index} {name:?} (type $raw-{index}))").unwrap();
            }
            format!("$type-{index}")
        }
        other => panic!("unexpected verifier component primitive {other:?}"),
    }
}

fn trade_semantics() -> Value {
    json!({
        "original": {
            "scope": {
                "engine": "engine", "runtime": "runtime", "gateway": "gateway", "account": "account",
                "generation": "a".repeat(64), "runtime-kind": "live"
            },
            "id": "submit", "order": "runtime-ORDER-000001", "client": "runtime-CLIENT-000001",
            "body": {"submit": {
                "id": "request-1", "instrument": "600000.XSHG", "side": "buy",
                "order-type": "LIMIT", "quantity": ["4", 0], "time-in-force": "DAY",
                "account": "account", "offset": "NONE", "price": ["10.00", 2], "stop-price": null,
                "expire-ns": null, "tags": [], "metadata": [],
                "intent": {
                    "side": "buy", "effect": "OPEN", "position-side": "LONG",
                    "position-mode": "NETTING", "close-scope": "ANY", "exposure-constraint": "NONE"
                }
            }}
        },
        "target": null, "venue-order": null, "venue-account": 7, "environment": "spot-testnet"
    })
}

pub(super) fn verifier() -> Vec<u8> {
    build_verifier(false)
}

pub(super) fn build_verifier(tracked: bool) -> Vec<u8> {
    let (resolve, package) = contract();
    let interface =
        &resolve.interfaces[resolve.packages[package].interfaces["integration-verifier"]];
    let request = &interface.functions["check-request"];
    let response = &interface.functions["check-response"];
    let replay = &interface.functions["check-replay"];
    let mut image = Image::new(&resolve);
    let ingress_body =
        stream_wat::ingress_verifier(&mut image, &interface.functions["check-ingress"]);
    let synchronization_body = stream_wat::synchronization_verifier(
        &mut image,
        &interface.functions["check-synchronization"],
        tracked,
    );
    let semantics = trade_semantics();
    let discovery_body = stream_wat::discovery_verifier(
        &mut image,
        &interface.functions["check-discovery"],
        &semantics["original"],
    );
    let accepted = image.put(request.result.unwrap(), &semantics);
    let received = image.put(response.result.unwrap(), &json!("received"));
    let replay_checks =
        empty_dispatch_replay(&image, replay.params[0].ty, 0, "(return (i32.const 0))");
    let replay_fields = image
        .layout
        .field_offsets(replay.params.iter().map(|p| &p.ty));
    assert!(
        resolve
            .wasm_signature(ABI.export_variant(), replay)
            .indirect_params
    );
    let restored = image.put(
        replay.result.unwrap(),
        &json!({"receipts": [], "facts": []}),
    );
    let verified_observations = stream_wat::discovery_replay_verifier(&mut image, replay, restored);
    let raw_addr = image
        .layout
        .field_offsets(response.params.iter().map(|p| &p.ty))[2]
        .0
        .size_wasm32();
    let (status, _) = image.field(response.params[2].ty, "status");
    let (raw, _) = image.field(response.params[2].ty, "bytes");
    let raw_value = image.bytes(VENUE_RESPONSE);
    let raw_len = VENUE_RESPONSE.len();
    let wire = request.params[0].ty;
    let (method, _) = image.field(wire, "method");
    let (port, _) = image.field(wire, "port");
    let (query, _) = image.field(wire, "query");
    let mut checks = format!(
        r#"
        (if (i32.ne (i32.load8_u offset={method} (local.get 0)) (i32.const 1)) (then (return (i32.const 0))))
        (if (i32.ne (i32.load16_u offset={port} (local.get 0)) (i32.const 443)) (then (return (i32.const 0))))
        (if (i32.load offset={query_length} (local.get 0)) (then (return (i32.const 0))))
    "#,
        query_length = query + 4
    );
    for (field, value) in [
        ("route", "submit"),
        ("host", "fixture.invalid"),
        ("path", "/v1/order"),
        ("body", PUBLIC_BODY),
    ] {
        let (offset, _) = image.field(wire, field);
        let expected = image.bytes(value.as_bytes());
        let length = value.len();
        writeln!(checks, r#"
            (if (i32.ne (i32.load offset={length_offset} (local.get 0)) (i32.const {length}))
              (then (return (i32.const 0))))
            (if (i32.eqz (call $equals (i32.load offset={offset} (local.get 0)) (i32.const {expected}) (i32.const {length})))
              (then (return (i32.const 0))))
        "#, length_offset = offset + 4).unwrap();
    }
    let mut core = memory("memory", "realloc");
    writeln!(
        core,
        r#"
        (func $equals (param $actual i32) (param $expected i32) (param $len i32) (result i32)
          (local $i i32)
          (block $done
            (loop $loop
              (br_if $done (i32.eq (local.get $i) (local.get $len)))
              (if (i32.ne
                (i32.load8_u (i32.add (local.get $actual) (local.get $i)))
                (i32.load8_u (i32.add (local.get $expected) (local.get $i))))
                (then (return (i32.const 0))))
              (local.set $i (i32.add (local.get $i) (i32.const 1)))
              (br $loop)))
          (i32.const 1))
        (func $valid-wire (param i32) (result i32)
          {checks}
          (i32.const 1))
        {}
    "#,
        image.data()
    )
    .unwrap();
    let request_body = format!(
        r#"
      (if (result i32) (call $valid-wire (local.get 0))
        (then (i32.const {accepted})) (else (i32.const 0)))
    "#
    );
    let response_body = format!(
        r#"
      (if (i32.eqz (call $valid-wire (local.get 0))) (then (return (i32.const 0))))
      (if (i32.ne (i32.load16_u offset={status} (local.get 0)) (i32.const 200)) (then (return (i32.const 0))))
      (if (i32.ne (i32.load offset={raw_length} (local.get 0)) (i32.const {raw_len})) (then (return (i32.const 0))))
      (if (i32.eqz (call $equals (i32.load offset={raw_start} (local.get 0)) (i32.const {raw_value}) (i32.const {raw_len})))
          (then (return (i32.const 0))))
      (i32.const {received})
    "#,
        status = raw_addr + status,
        raw_start = raw_addr + raw,
        raw_length = raw_addr + raw + 4
    );
    let mut declared = BTreeSet::new();
    let replay_body = format!(
        r#"
        {verified_observations}
        {replay_checks}
        (if (i32.load offset={frames} (local.get 0)) (then (return (i32.const 0))))
        (if (i32.load offset={http} (local.get 0)) (then (return (i32.const 0))))
        (i32.const {restored})
    "#,
        frames = replay_fields[1].0.size_wasm32() + 4,
        http = replay_fields[2].0.size_wasm32() + 4
    );
    let mut types = String::new();
    let mut functions = String::new();
    for f in interface.functions.values() {
        let name = &f.name;
        let body = match name.as_str() {
            "check-request" => &request_body,
            "check-response" => &response_body,
            "check-replay" => &replay_body,
            "check-discovery" => &discovery_body,
            "check-ingress" => &ingress_body,
            "check-synchronization" => &synchronization_body,
            _ => "(i32.const 0)",
        };
        let sig = resolve.wasm_signature(ABI.export_variant(), f);
        assert!(sig.retptr);
        if matches!(name.as_str(), "check-request" | "check-response") {
            assert!(sig.indirect_params);
        }
        core_function(&mut core, &resolve, f, name, body);
        write!(functions, "(func $fn-{name}").unwrap();
        for parameter in &f.params {
            let ty = component_type(&resolve, parameter.ty, &mut declared, &mut types);
            write!(functions, " (param {:?} {ty})", parameter.name).unwrap();
        }
        let result = component_type(&resolve, f.result.unwrap(), &mut declared, &mut types);
        writeln!(functions, " (result {result}) (canon lift (core func $core {name:?}) (memory $memory) (realloc $realloc)))").unwrap();
        writeln!(functions, "(export {name:?} (func $fn-{name}))").unwrap();
    }
    wat::parse_str(format!(
        r#"
      (component
        (core module $impl {core})
        (core instance $core (instantiate $impl))
        (alias core export $core "memory" (core memory $memory))
        (alias core export $core "realloc" (core func $realloc))
        {types}
        {functions})
    "#
    ))
    .unwrap()
}
