# Stateless Predicate comparison diagnostic

> 历史参考。本文对应的 JSON 策略谓词执行链路已退役，当前作者与执行边界见[策略契约](strategy.md)。

> 历史契约。旧 Python Generation 比较服务和 Rust `predicate-diagnostic` 可执行文件均已退役。此文记录原工件和诊断协议，供查阅历史记录。

This Infrastructure diagnostic compares the six stateless Boolean/terminal types in
[Predicate semantics](predicate-semantics.md), six reference plus six fixed-literal [integer comparisons](integer-predicate-semantics.md), and eight [Boolean/string equality types](scalar-equality-semantics.md), semantic version `1`. It is a bounded first consumer of the
[Rust implementation](rust-kernel-development.md), governed by ADR 0117 and ADR 0139. It does not select a Runtime
implementation or provide a human/Agent control API. Python remains the admitted official implementation.

## Inputs, identity and ownership

`OnlyPredicateComparisonService` in the Runtime Generation Manager accepts an existing complete immutable work-binding
Evidence, the canonical Calculation Definition, an ordered tuple of nullable Boolean, integer or valid-UTF-8 string operand tuples matching the exact Definition, and one exact retained
native Distribution Artifact manifest. It neither creates nor changes those authorities. Each observation binds the complete
Definition and fingerprint, all ordered inputs, fresh stateless initial state, nested work ownership, exact Python Generation,
Python implementation fingerprint, native manifest/byte identity, request digest and available native response digest. Diagnostic context schema 4 records `input_encoding`: `NULLABLE_BOOLEAN` keeps JSON Boolean/null, while `INTEGER_DECIMAL_TEXT` records canonical decimal strings/null. `UTF8_HEX` records strings as `utf8:` plus lowercase UTF-8 hex, preserving null as JSON null. Integer inputs and the explicit `literal_configuration.literal` use decimal text; the full Definition and its existing canonical fingerprint remain unchanged. Its bounded integer parameter is captured exactly by Python canonical serialization, never converted through a float. This diagnostic schema is distinct from Calculation semantic version 1 and the unchanged work/Generation identities.

The manager rematerializes the full Definition through a fresh registry containing only the admitted built-in Predicate types.
It requires exact Definition equality and STATELESS capability. Literal admission requires exactly the canonical `literal` and `literal_left` parameters: a non-missing scalar of the declared family within its transport budget, and a plain Boolean position. Boolean literals are plain bool, integer literals plain non-Boolean int, and string literals plain valid-UTF-8 str; no coercion or surrogate replacement occurs. These checks precede Definition fingerprint/context serialization and physical proof. Invalid, unrepresentable or oversized literal configuration returns UNAVAILABLE with null Definition/fingerprint, never a truncated configuration; only an admitted complete Definition can produce MATCH/MISMATCH. While holding the existing work-binding read guard, it verifies
the expected binding, physical hosted Generation seal and exact implementation membership. New-work activation does not rebind
an existing comparison; released work, changed ownership, missing/corrupt proof or unavailable artifacts fail without fallback.
The guard must finish successfully before the observation can remain MATCH or MISMATCH.

The native manifest must satisfy the existing SUPPORT-only artifact Contract. Fetch checks the exact manifest, bytes, size,
SHA-256 and ELF header envelope before execution. Native artifacts stay outside Python Generation wheel closure. The diagnostic
requires the exact declared GNU Linux host target; it never substitutes a different build or latest artifact.

## Private local frame

The `predicate-diagnostic` executable uses bounded ASCII stdin/stdout, not files or a network listener. The current private frame is version 4:

```text
ONLYALPHA_PREDICATE_DIAGNOSTIC_V4<TAB><64 lowercase hex context fingerprint><LF>
# Reference or logical/terminal row:
<ordinal><TAB><type_id><TAB><semantic_version><TAB><operand>[<TAB><operand>]<LF>
# Integer, Boolean or string literal row:
<ordinal><TAB><type_id><TAB><semantic_version><TAB><literal><TAB><literal_left>[<TAB><operand>]<LF>
```

The context fingerprint binds all inputs above, including Generation and work ownership. Ordinals are contiguous canonical
decimal integers starting at zero. Boolean-family operands are exactly `true`, `false`, `null`. Integer refs operands are `null` or canonical decimal integer text (`0` or `-?[1-9][0-9]*`), selected by the declared type family. String tokens are exactly `null` for missing or `utf8:` followed by even-length lowercase hex decoding to valid UTF-8, including `utf8:` for empty text. Literal rows carry one required non-missing scalar token of the declared family followed by exactly `true` or `false` for position, then their one nullable input. The complete echoed row binds both parameters even where different parameters happen to produce equal outputs. Missing/invalid literal or position is a malformed frame, never a nullable scalar. The executable also permits zero/two inputs to report InvalidArity; the service admits exactly one. Boolean values are never integers, and wrong-family Python inputs are rejected rather than coerced. Strings retain embedded NUL/tab/newline, text `null`, case and exact composed/decomposed spelling; no normalization is performed. Integer parsing reuses the Rust library; invalid syntax is a malformed frame, never a missing value or false output. A response echoes the header and every ordered
request row, appending `<TAB>OK<TAB><scalar>` or `<TAB>ERROR<TAB><code>`. Error codes are `UnknownType`, `UnknownVersion`,
`InvalidArity`; rejection is never a nullable scalar. The executable can report zero-operand InvalidArity; the service admits
only correctly typed and sized rows. Type IDs use lowercase ASCII letters, digits, dot and underscore, length 1–192; semantic
versions use ASCII letters, digits, dot, underscore, plus and minus, length 1–32. CR is forbidden and final LF mandatory.
The executable validates the complete frame before emitting output; malformed input exits nonzero without partial success.

The service admits 1–128 rows, at most two operands per row, 64 KiB request and response, and a 64 MiB executable. Each integer operand and required literal has at most 256 decimal digits excluding its sign, solely as a diagnostic transport budget; the Core integer comparison API retains arbitrary digit length. An 851-bit precheck bounds conversion before decimal serialization, so even huge caller integers produce UNAVAILABLE without changing Python's global conversion limit. The entire repeated literal/position configuration counts toward the frame budget. Admission reserves nine output bytes per row before physical proof/execution; a request whose worst-case reply exceeds 64 KiB is UNAVAILABLE without native execution. Both native and Python readers enforce the same scalar grammar and budget. A string operand or literal has at most 4096 UTF-8 bytes (8192 hex digits plus prefix), solely a diagnostic transport cap; the Core borrowed-str API is unchanged. A cheap code-point length check precedes bounded strict UTF-8 encoding, rejecting unpaired surrogates before fingerprint/context capture. Repeated literal bytes count toward the existing whole-frame budget. The reply lexer checks canonical tokens against the row's declared scalar family, including literal and Boolean position; cross-family tokens are malformed UNAVAILABLE, never semantic MISMATCH. It admits canonical Boolean/integer/string echo tokens; byte-exact comparison detects a well-formed changed identity, operand, order, result or rejection.
One comparison slot per Python process is acquired without waiting; busy returns UNAVAILABLE, with no queue or retry.
Native pipe IO and process completion share a three-second deadline. This is a native-process budget, not a promised latency
for physical Generation proof verification. Bounded nonblocking reads/writes prevent pipe deadlock and unbounded output capture.
A crash, nonzero exit, timeout or oversized output terminates/reaps the direct child and closes its pipes.

## Isolation and outcome

Verified native bytes are copied to a Linux memfd sealed against write, resize and seal changes before execution through the
same descriptor, avoiding mutable-path replacement. The child receives only that descriptor and stdin/stdout, an empty temporary
working directory, a minimal language environment and no inherited unrelated descriptors. Stderr is discarded. The executable
is trusted, approved deployment input: this process arrangement is **not an untrusted-code sandbox**, and a matching digest/header
does not certify compiler provenance, admit code or grant authority. The selected binary has no Broker, network or storage API.

An immutable canonical JSON observation has exactly one status:

- MATCH: both executions succeeded with byte-exact echoed context, ordered identities and nullable outputs.
- MISMATCH: a well-formed response differs in context, identity, order, value or rejection.
- UNAVAILABLE: admission/proof cannot complete, input/frame is invalid, capacity is busy, or execution fails.

An exception when the work-binding guard finishes retracts an otherwise matching result to UNAVAILABLE. Missing proof never
becomes equality. Observations are returned to the technical caller; they are not stored as official Research Evidence,
`OnlyCalculationEquivalenceEvidenceV2`, lifecycle facts, Runtime admission or trading output. No comparison result triggers a
Broker submit, formal publication, activation, fallback or retry. The existing generation ledger remains unchanged.

## Validation boundary

The canonical Rust lane tests both profiles against the independently guarded 30-row Boolean, 216-row integer-reference and 408-row integer-literal and 250-row scalar-equality corpora (904 cases, 26 exact types). The helper groups literal cases only by exact type plus literal value and position; no different configuration shares a Definition. It passes the exact Cargo-selected
binary to a hermetic Python integration helper that builds real wheels and a physically sealed Python Generation, binds isolated
test work through the existing registry, and runs the installed Python backend against that actual native executable. Controlled
fixture provenance and test namespaces are explicit; this is technical integration evidence, not a deployed upgrade or business UI
acceptance. Each isolated Python interpreter receives at most 64 exact Definitions while retaining the existing 120-second fixture-process deadline; the full independent corpus is checked across all batches. Deterministic injected native timeout proves child cleanup without waiting for real time advancement.

Contract tests mutate identity, ordering, terminal value, rejection and context; test literal-value/position echo mutations (including unchanged outputs), cross-family and malformed UTF-8 tokens, empty/control/maximum-byte strings, surrogate rejection, oversized configuration before serialization/proof, total repeated-configuration budgets, ownership/Generation/proof failures,
activation with retained work binding, released work, restart binding, malformed frames and separation from certified equivalence
Evidence. This scalar slice contains no Decimal, timestamp, rounding, Order, execution, recovery or UNKNOWN-submit semantics.
Those modules require their own vectors and comparison integration before broader R3 coverage or Kernel equivalence can be claimed.
This is a development-period breaking evolution of the private frame and diagnostic context, not a public Gateway/API change.
All current producer/consumer/tests migrate atomically to V4/schema 4. V1/V2/V3 are refused; no legacy loader or compatibility shim is
added. Exact old native artifacts and all historical work/Generation facts remain retained and unchanged. Selecting an old V1/V2/V3
binary with the current V4 service yields UNAVAILABLE, without substitution or rebinding. Diagnostic observations are not persisted
as formal facts, so no stored-history transformation is introduced.

The local diagnostic frame is scoped to this comparison tool. L4 plugins use an explicitly versioned cross-process contract.


[Python's integer conversion limit](https://docs.python.org/3.12/library/stdtypes.html#integer-string-conversion-length-limitation)
and [CPython issue 136250](https://github.com/python/cpython/issues/136250) motivate bounded admission independent of interpreter
settings. The local digit/bit checks run before context capture; regression inputs exceed 10,000 digits and exhaust the total frame
budget. No global limit relaxation, floating conversion or oversized-value omission may produce MATCH.
