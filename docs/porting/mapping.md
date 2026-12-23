# Go-to-Rust porting map

Reference: `nektos/act` at commit `9ae6f10002ba61c3af7112d2a2df1458e22d872a`
(version `0.2.91`). Paths on the left are relative to the Go repository;
paths on the right are relative to this workspace.

## Step S02: CLI surface, `.actrc`, logging skeleton, masking

| Go source | Rust target | Notes |
| --- | --- | --- |
| `cmd/root.go:37-137` (`Flag`, `createRootCommand`, flag definitions) | `crates/act-cli/src/options.rs`, `crates/act-cli/src/options_table.rs` | 68 pflag options (including `help` and `version`) generated from the Go oracle `--list-options` output; clap builder consumes the same table. Single root command, no subcommands. |
| `cmd/root.go:140-161,274-298` (`configLocations`, `args`, `readArgsFile`) | `crates/act-core/src/config/paths.rs`, `crates/act-core/src/config/args_file.rs`, `crates/act-cli/src/actrc.rs` | Config locations `[xdg, ~/.actrc, ./.actrc]`; line trim, environment expansion, first-whitespace split. CLI wrapper computes platform paths from the process environment. |
| `cmd/root.go:264-272` (`listOptions`) | `crates/act-cli/src/options.rs` (`list_options_json`) | JSON array with `{name, default, type, description}` in pflag lexicographic order. Runtime defaults for cache paths and outbound IP are resolved from the host. |
| `cmd/root.go:316-327` (`parseEnvs`) | `crates/act-core/src/config/values.rs` (`Assignment`, `parse_assignments`, `parse_envs`) | Bare keys keep their missing-value state as `Assignment::MissingValue`; `parse_envs` maps them to `""` like Go. Used for `--env` and `--input`. |
| `cmd/root.go:369-384` (`parseMatrix`) | `crates/act-core/src/config/values.rs` (`parse_matrix`) | Splits on the first `:`; invalid entries return `MatrixParseError` instead of exiting the process. |
| `cmd/actrc.go:18-100` (project allowlist and checkers) | `crates/act-core/src/config/args_file.rs` (`PROJECT_ACTRC_FLAGS`, checkers), `crates/act-core/src/config/host_platform.rs` | Untrusted project `.actrc` allowlist, platform host check, assignment check, local-path check. |
| `cmd/actrc.go:102-148` (`actrcArgs`, `isUserConfigFile`, `trustProjectActrc`) | `crates/act-core/src/config/args_file.rs` (`actrc_args`, `trust_project_actrc`) | Same-file check via `ConfigFs::same_file`; trust scan runs over user args and CLI args only; Go `strconv.ParseBool` literals supported. |
| `cmd/actrc.go:150-418` (project line parser and shorthand clusters) | `crates/act-core/src/config/args_file.rs` (`read_project_args_file`, `parse_project_line` and helpers) | Structured `ActrcWarning` values are rendered by `crates/act-cli/src/actrc.rs`. |
| `cmd/project_files.go:12-37` (`escapesWorkdir`) | `crates/act-core/src/config/args_file.rs` (`escapes_workdir`, `is_local_path`) | Injected `ConfigFs` replaces process cwd; `StdFs` wraps `std::fs`. `readProjectEnvs` file loading is not part of S02. |
| `cmd/input.go` (`Input` struct, field names) | `crates/act-cli/src/options.rs` | Option metadata mirrors the flag-bound fields; the full configuration assembly is a later step. |
| `cmd/platforms.go` (`newPlatforms`) | `crates/act-core/src/config/values.rs` (`default_platforms`, `parse_platforms`, `platforms_with_defaults`) | Default images and lowercase-key overrides. |
| `cmd/secrets.go` (`newSecrets`) | `crates/act-core/src/config/values.rs` (`resolve_secrets`, `SecretResolution`) | Uppercased keys, host environment fallback for bare keys, Go duplicate-check formula; missing values are recorded in `missing` instead of prompting (interactive terminal reading is deferred). |
| `cmd/dir.go` (`UserHomeDir`, `CacheHomeDir`) | `crates/act-core/src/config/paths.rs` (`user_home_dir`, `cache_home_dir`) | `XDG_CACHE_HOME` or `~/.cache` even on Windows, matching Go. |
| `cmd/root_test.go:158-197` (`TestReadArgsFile`) | `crates/act-core/tests/actrc.rs` (`read_args_file_simple`, `read_args_file_env_expansion`, `read_args_file_split_keeps_remainder`, `read_args_file_without_split_keeps_every_expanded_line`) | Fixture contents inlined; injected environment map. |
| `cmd/actrc_test.go` (all tests) | `crates/act-core/tests/actrc.rs`, `crates/act-cli/src/actrc.rs` (clap end-to-end assertions) | See mapping table in the S02 delivery report. |
| `pkg/common/host_platform.go` and test | `crates/act-core/src/config/host_platform.rs` | Unicode trim plus simple case folding including U+017F long s. |
| `pkg/common/outbound_ip.go` | `crates/act-core/src/net.rs` | UDP route lookup ported; interface-enumeration fallback is not ported yet. |
| `pkg/runner/logger.go:1-143` (levels, job fields) | `crates/act-core/src/logging.rs` | `LogLevel`, `Timestamp`, `LogEvent`, `EventSink`. Levels serialize to logrus names; `LogLevel::Warn` serializes as `"warning"`. |
| `pkg/runner/logger.go:147-294` (masking) | `crates/act-core/src/mask.rs` (`mask_values`), `crates/act-cli/src/format.rs` (field masking) | Dedup, empty skip, length-descending + lexicographic tie-break, single-pass `***` replacement; strings inside structured/matrix values are masked. |
| `pkg/runner/logger.go:305-398` (`jobLogFormatter` non-colored path, `isColored`) | `crates/act-cli/src/format.rs` (`TextFormatter`), `crates/act-cli/src/format.rs` (`JsonFormatter`) | Plain text format, `--log-prefix-job-id`, `[DEBUG] `, `*DRYRUN*`, raw-output gutter; ANSI colors and `sanitizeTerminal` are deferred to the log-parity step. |

## Step S03: workflow and action YAML models and parsing

| Go source | Rust target | Notes |
| --- | --- | --- |
| `pkg/model/workflow.go:19-104` (`Workflow`, `On`, `OnEvent`, `UnmarshalYAML`, `WorkflowStrict`) | `crates/act-workflow/src/workflow/mod.rs`, `crates/act-workflow/src/workflow/parse.rs` | Pure `parse_workflow(input, strict) -> Result<Workflow, WorkflowError>`. `RawOn` becomes `RawValue`; `on()`/`on_event()` helpers mirror Go accessors. |
| `pkg/model/workflow.go:105-193` (`WorkflowDispatch*`, `WorkflowCall*`, config methods) | `crates/act-workflow/src/workflow/mod.rs`, `crates/act-workflow/src/workflow/parse.rs` | `workflow_dispatch_config()` / `workflow_call_config()` mirror the Go shapes; `WorkflowCallInput.default` stays a raw value. |
| `pkg/model/workflow.go:195-398` (`Job`, `Strategy`, `Defaults`, `ContainerSpec`, `Container`, `Needs`, `RunsOn`, `Secrets`, `Matrix`, `GetMatrixes`) | `crates/act-workflow/src/workflow/mod.rs`, `crates/act-workflow/src/workflow/parse.rs` | Full job surface; `matrixes()` reproduces Cartesian product, exclude validation, include merging, and default `max-parallel`/`fail-fast`. Added `permissions`, `concurrency`, `environment`, `continue-on-error` fields expected by the schema surface. |
| `pkg/model/workflow.go:500-552` (`JobType`, `Job.Type`) | `crates/act-workflow/src/workflow/mod.rs` (`JobType`, `Job::job_type`) | Same local/remote path rules and error text. |
| `pkg/model/workflow.go:554-711` (`ContainerSpec`, `Step`, `ShellCommand`, `StepType`, `Step.Type`) | `crates/act-workflow/src/workflow/mod.rs` | `shell_command()`, `step_type()`, `display_name()`, `get_env()`, `env_map()`. |
| `pkg/model/workflow.go:713-762` (`ReadWorkflow`, `GetJob`, `GetJobIDs`, decode helpers) | `crates/act-workflow/src/workflow/mod.rs` (`parse_workflow`, `get_job`, `job_ids`) | Parse only; job-id validation from `pkg/model/planner.go:186-194` stays out of `parse_workflow` and is exposed as `Workflow::validate_job_names` for the planner step to call, matching Go's layering. |
| `pkg/model/anchors.go` (`resolveAliases`) | `crates/act-workflow/src/yaml/anchors.rs`, `crates/act-workflow/src/yaml/parser.rs` | `saphyr-parser` event AST keeps anchor targets; unresolved alias and circular-alias checks match Go; `<<` merge keys expand in the value decoder. |
| `pkg/model/workflow_test.go` (all workflow cases) | `crates/act-workflow/tests/workflow.rs` | 19 Go test scenarios mapped one-to-one plus fixture/strict/merge-key coverage. |
| `pkg/model/anchors_test.go` | `crates/act-workflow/src/yaml/anchors.rs` unit tests | `test_verify_nil_alias_error`, `test_verify_no_recursion`. |
| `pkg/model/action.go` (`Action`, `ActionRuns`, `ActionRunsUsing`, `Input`, `Output`, `ReadAction`) | `crates/act-workflow/src/action/mod.rs`, `crates/act-workflow/src/action/parse.rs` | Pure `parse_action`; case-insensitive `runs.using` with Go error text; `pre-if`/`post-if` default to `always()`. |
| `pkg/model/action.go` fixtures | `crates/act-workflow/tests/action.rs` | Node, Docker, and Composite action fixtures under `tests/fixtures/go/pkg/runner/testdata/`. |
| `pkg/model/step_result.go` (`stepStatus`, `StepResult`) | Deferred to runner step-result step | JSON status enum used at runtime, not needed for YAML model parsing. |

## Step S04: GitHub Actions expression engine

Plan order was adjusted so the expression engine lands before schema
validation, because `pkg/schema/schema.go` parses expressions with actionlint
and reuses the same syntax/AST surface.

| Go source | Rust target | Notes |
| --- | --- | --- |
| actionlint v1.7.7 `expr_lexer.go`, `expr_parser.go`, `expr_ast.go` (grammar and AST used by `pkg/exprparser`) | `crates/act-expr/src/lexer.rs`, `crates/act-expr/src/parser.rs`, `crates/act-expr/src/ast.rs` | Pure-Rust lexer/parser with actionlint-compatible node set, precedence/associativity, literal rules, and diagnostics. `parse_expression` mirrors Go `Evaluate` preprocessing (`${{` trim, appended `}}`); `parse_expression_prefix` returns consumed bytes for the S05 schema interpolation scanner. AST exposes `Expr::visit`, `function_calls`, `variables`, `literal_kind`. |
| `pkg/exprparser/interpreter.go:14-33` (`EvaluationEnvironment`, `Needs`) | `crates/act-expr/src/env.rs` | `EvalEnvironment`, `GithubContext`, `JobContext`, `StepResult`/`StepStatus`, `Needs`, `WorkflowCallResult` as pure data. `Jobs` is `Option` to mirror the nil `*map` availability check; the Go `HashFiles` callback is replaced by `HashFilesSource` on `Config`. |
| `pkg/exprparser/interpreter.go:35-118` (`Config`, `DefaultStatusCheck`, `Evaluate`) | `crates/act-expr/src/env.rs`, `crates/act-expr/src/eval.rs` | `Config` fields `working_dir`/`context`/`run`; `DefaultStatusCheck` injection wraps `<check>() && <expr>` only when no status call exists; empty input becomes `success()`. Job-level `Config.Run` is `JobRunStatus` (`results`, `current_job_needs`, `needs`). |
| `pkg/exprparser/interpreter.go:120-345` (node dispatch, variables, index/object/array deref, `getPropertyValue*`) | `crates/act-expr/src/eval.rs`, `crates/act-expr/src/value.rs` | `Value` enum distinguishes `Int`/`Float`/`Object`/`Struct`/`Pointer` (Go struct semantics: missing field yields `""`, map missing key yields `null`, dereferenced map only descends into struct/pointer values). `Struct`/`Pointer` carry Go type names so Go's `IsTruthy` (structs/pointers falsy) and `reflect.Value.String()` coercion (`<*model.GithubContext Value>`, `<exprparser.Needs Value>`) match the oracle, including typed nil pointers and pointer-to-map `jobs`. Case-insensitive context keys and properties use Go `EqualFold`-style folding. |
| `pkg/exprparser/interpreter.go:355-609` (not, comparisons, coercion, `IsTruthy`, `getSafeValue`, logical operators) | `crates/act-expr/src/eval.rs`, `crates/act-expr/src/value.rs` | Exact Go coercion order, string re-evaluation in `coerceToNumber`, case-insensitive string compare, `null` equals anything-null rule, `&&`/`||` return operands, float zero normalized to int zero, Go `%.15G` formatting. |
| `pkg/exprparser/interpreter.go:611-655` (`evaluateFuncCall` dispatch) | `crates/act-expr/src/functions.rs` | Case-insensitive callee dispatch after eager argument evaluation; unknown function keeps Go's `TODO: '<name>' not implemented` text. |
| `pkg/exprparser/functions.go:22-59` (`contains`, `startsWith`, `endsWith`) | `crates/act-expr/src/functions.rs` | Array `contains` uses `compareValues` equality; string-family functions coerce and lowercase both operands. |
| `pkg/exprparser/functions.go:67-138` (`format`) | `crates/act-expr/src/functions.rs` | Same state machine, int32 placeholder index parsing, and error wording. |
| `pkg/exprparser/functions.go:140-181` (`join`, `toJSON`, `fromJSON`) | `crates/act-expr/src/functions.rs`, `crates/act-expr/src/json.rs`, `crates/act-expr/src/value.rs` | Hand-written `json.MarshalIndent(value, "", "  ")` equivalent (sorted map keys, HTML/U+2028 escapes, Go float format, 2-space indent). `fromJSON` decodes via `serde_json` with Go-style numbers (all `float64`) and translated diagnostics. |
| `pkg/exprparser/functions.go:183-241` (`hashFiles`) | `crates/act-expr/src/functions.rs`, `crates/act-expr/src/gitignore.rs`, `crates/act-expr/src/sha256.rs`, `crates/act-expr/src/env.rs` | `./`/`!./` cleanup, go-git v5 gitignore pattern matching and walk-order hashing ported as pure logic. I/O goes through the `HashFilesSource` trait (`walk`/`read`); production filesystem adapter is deferred to the `act-runner` integration step. |
| `pkg/exprparser/functions.go:244-295` (transitive needs, `always`, `success`, `failure`, `cancelled`) | `crates/act-expr/src/functions.rs` | Step context reads `job.status`; job context expands transitive needs from `JobRunStatus` with a cycle guard. |
| `pkg/exprparser/functions_test.go` (9 tests, 76 cases) | `crates/act-expr/tests/functions.rs` | `TestFunctionContains`, `StartsWith`, `EndsWith`, `Join`, `ToJSON`, `FromJSON`, `HashFiles` (fixture adapter), `Format`, `TestMapContains`. |
| `pkg/exprparser/interpreter_test.go` (5 tests, 356 cases) | `crates/act-expr/tests/interpreter.rs` | `TestLiterals`, `TestOperators`, `TestOperatorsCompare`, `TestOperatorsBooleanEvaluation`, `TestContexts`. |
| — (parser/AST/status/edge coverage) | `crates/act-expr/tests/parser.rs`, `crates/act-expr/tests/extras.rs` | Lexer/parser precedence, errors with positions, AST query helpers for S05, default status-check injection, job/step status functions, synthetic `hashFiles` port cases, Go JSON comparison cases. |

## Step S05: GitHub Actions YAML schema validation

The embedded schema assets are byte-identical copies from the Go repository at
commit `9ae6f10`:

| Asset | Source | Bytes | SHA-256 |
| --- | --- | --- | --- |
| `crates/act-workflow/assets/workflow_schema.json` | `pkg/schema/workflow_schema.json` | 86187 | `FA2818694ABED4E3EDB131DDD817E8F1EFB1BABB96515FBB2A0B7073BCBE2181` |
| `crates/act-workflow/assets/action_schema.json` | `pkg/schema/action_schema.json` | 5716 | `E716689128023B6B247D5F8C79C8D57387004D82D07F15064520BE5A129C4C52` |

| Go source | Rust target | Notes |
| --- | --- | --- |
| `pkg/schema/schema.go:23-50` (`Schema`, `GetDefinition` built-ins `any`/`sequence`/`mapping`/`number`/`string`/`boolean`/`null`) | `crates/act-workflow/src/schema/mod.rs` (`Schema::load`, `Schema::definition`) | Built-in fallback table built at load time; unknown names yield a zero definition whose scalar validation ends in `unsupported operation`, matching Go. |
| `pkg/schema/schema.go:52-111` (`Definition`, `MappingDefinition`, `MappingProperty.UnmarshalJSON`, `StringDefinition`, `GetWorkflowSchema`, `GetActionSchema`) | `crates/act-workflow/src/schema/mod.rs` (`Definition`, `MappingDefinition`, `MappingProperty` custom `Deserialize`, `StringDefinition`, `Schema::workflow/action`) | JSON loaded with `serde_json` from `include_str!` assets. `MappingProperty` accepts either a bare definition name or `{type, required}`. `loose-key-type` and `required` are parsed for parity but never enforced because Go `schema.go` never reads them. |
| `pkg/schema/schema.go:113-235` (`Node`, `FunctionInfo`, `checkSingleExpression`, `GetFunctions`, `checkExpression`, `AddFunction`) | `crates/act-workflow/src/schema/mod.rs` (`Validator::check_single_expression`, `get_functions`, `check_expression`, `parse_context_function`) | Reuses `act-expr::{parse_expression_prefix, Expr, LiteralKind}`; scans every `${{` in scalar/key strings; built-in function limits and context `name(min,max\|MAX)` specs; case-insensitive callee/variable matching; actionlint-compatible parse errors, missing/extra parameter text, unknown function/variable text, and `expressions are not allowed here`. |
| `pkg/schema/schema.go:237-306` (`UnmarshalYAML`, `checkString`) | `crates/act-workflow/src/schema/mod.rs` (`Validator::validate`, `check_string`) | Expression scan short-circuits type checks; dispatch order Mapping → Sequence → OneOf → scalar; String constant and `is-expression` parsing via `parse_expression_prefix(val + "}}")`. |
| `pkg/schema/schema.go:308-405` (`checkOneOf`, `getStringKind`, `checkSequence`, `formatLocation`, `checkMapping`) | `crates/act-workflow/src/schema/mod.rs` (`check_one_of`, `kind_name`, `check_sequence`, `location`, `check_mapping`) | Context accumulation matches Go's `parent ++ child definition context`; mapping key insert directive (`\${{\s*insert\s*}}`) allowed only when context is non-empty; loose-value-type fallback; per-node errors joined with `\n` like Go `errors.Join`; `Line: X Column Y: ` prefixes match yaml.v3 positions. |
| `pkg/schema/schema.go` scalar decode of `number`/`boolean`/`null` via yaml.v3 | `crates/act-workflow/src/schema/mod.rs` (`check_number`, `check_boolean`, `check_null`, `resolve_scalar`, `cannot_decode_scalar`, `resolve_implicit_scalar`, `resolve_plain_non_map`, `parse_go_int`, `uint8_accepts_float`, `is_valid_timestamp`, `days_in_month`, scalar decode error formatting) | Reproduces go-yaml v3 scalar resolution (`true/false`, null forms, Go signed/unsigned integer/float syntax, YAML 1.1 bool compatibility for `yes`/`on`, `uint8` range/truncation rules for `null`), explicit tag compatibility errors (`yaml: cannot decode ...`), and its `yaml: unmarshal errors:\n  line N: cannot unmarshal ...` messages. Explicit `!!float` converts signed int/int64 to float64 but rejects `uint64` values like `18446744073709551615`; timestamps follow `allowedTimestampFormats` including comma fractional separators and Go's timezone bounds (offset hour <= 24, minute <= 60). |
| `pkg/schema/workflow_schema.json`, `pkg/schema/action_schema.json` | `crates/act-workflow/assets/workflow_schema.json`, `crates/act-workflow/assets/action_schema.json` | Byte-identical `@9ae6f10` assets embedded with `include_str!`; no runtime filesystem access. |
| `pkg/schema/schema_test.go` (4 tests) | `crates/act-workflow/tests/schema.rs` (`additional_functions`, `additional_functions_failure`, `additional_functions_steps`, `additional_functions_steps_expr_syntax`) plus unit tests in `schema/mod.rs` | Equivalent coverage through `parse_workflow(..., true)` / `Schema::validate_workflow(..., true)` and internal definition tests for built-ins, allowed-values, context function regex, insert regex. |
| `pkg/model/workflow.go:71-103` (`Workflow.UnmarshalYAML`, `WorkflowStrict.UnmarshalYAML`) | `crates/act-workflow/src/workflow/parse.rs` (`parse_workflow_impl`), `crates/act-workflow/src/workflow/mod.rs` (`WorkflowError`) | Resolve aliases first, validate `workflow-root`/`workflow-root-strict`, wrap failures with Go's `Actions YAML [Strict ]Schema Validation Error detected:` suffix, then decode. S03 handwritten unknown-field/event checks were removed; see test adjustments below. |
| `pkg/model/action.go:102-117` (`Action.UnmarshalYAML`) | `crates/act-workflow/src/action/parse.rs` (`parse_action_impl`), `crates/act-workflow/src/action/mod.rs` (`ActionError::Schema`) | Validate `action-root` before decoding; aliases remain unresolved during schema validation as in Go (the Go `resolveAliases` call is commented out). |
| `pkg/model/anchors.go` behavior relative to schema | `crates/act-workflow/src/yaml/ast.rs`, `crates/act-workflow/src/yaml/parser.rs` | Each arena node keeps Go-compatible 1-based line/column from saphyr markers; workflow schema follows alias targets like Go's in-place `resolveAliases`, while action schema sees raw alias nodes. Merge keys (`<<`) remain visible to the schema and are rejected as unknown properties, matching Go `ReadWorkflow`. |
| `pkg/model/workflow_test.go` fixture expectations affected by schema | `crates/act-workflow/tests/workflow.rs`, `crates/act-workflow/tests/action.rs` | Go oracle probes drove updates: unknown fields fail in lenient and strict modes; merge-key workflows fail schema; extended workflow moved `shell`/`working-directory` to a `run` step and `services.redis` to mapping form; composite inline action drops schema-forbidden `pre-if`/`post-if`; steps without `run`/`uses` parse successfully in both action and workflow models and classify as `StepType::Invalid` (`"invalid"`), while steps with both are rejected by schema like Go. |
| `pkg/model/workflow.go:691` (`Step.Type`) with schema decode | `crates/act-workflow/src/workflow/parse.rs` (`decode_step`), `crates/act-workflow/src/workflow/mod.rs` (`Step::step_type`, `StepType::Invalid`) | Decode accepts any step shape; `step_type()` returns `invalid` for neither/both `run`/`uses` like Go. |

### Known differences between Rust parsing and Go `ReadWorkflow`/`ReadAction`

- `parse_action` validates `action-root` like Go, but its
  decode pass still rejects metadata without `runs` (`ActionError::Expected
  { field: "runs", expected: "a mapping" }`) and without `runs.using`
  (`ActionError::MissingRunsUsing`). Go `ReadAction` returns a zero-valued
  `Action`/`ActionRuns` (empty `Using`) with `nil` error for those inputs;
  `Schema::validate_action` already accepts them like Go.
- Steps without `run` or `uses`: both `parse_action` and `parse_workflow` now
  accept them like Go, and `Step::step_type()` reports `StepType::Invalid`
  (`"invalid"`) matching Go `Step.Type()`. Steps with both `run` and `uses`
  fail schema validation (one-of `run-step`/`uses-step`) like Go.
- YAML scalar decode (explicit tags `!!bool`/`!!int`/`!!float`/`!!null`/
  `!!timestamp`/`!!str`, go-yaml `yaml: cannot decode ...` errors), the schema
  `null` definition (`*byte`/`uint8` range and float truncation rules; floats
  truncate toward zero so `-0.5` passes and `-1.0`/`256.0` fail), explicit
  `!!float` integer boundaries (signed `i64` converts, `u64` values remain
  `!!int` and fail), and timestamp recognition (`allowedTimestampFormats`
  validation including `.`/`,` fractional separators and offset bounds
  `hour <= 24`, `minute <= 60`) are aligned with go-yaml v3 for the probed
  boundaries via tests in `crates/act-workflow/tests/schema.rs` and
  `crates/act-workflow/src/schema/mod.rs`. Remaining unprobed edges: explicit
  `!!binary` base64 validation errors and custom non-standard tags are
  approximated.
- Empty YAML input: `YamlError::EmptyDocument` renders `EOF`, matching Go
  `ReadWorkflow`/`ReadAction` for empty/whitespace input. Document-marker-only
  inputs (`---`, `---\n`, `--- \n`, `---\n# comment\n`) return a zero-valued
  `Workflow`/`Action` with `nil` error in Go; Rust's YAML arena builds an
  implicit empty scalar, so schema validation returns
  `Line: N Column 1: Expected a mapping got scalar` (workflow adds the schema
  suffix; action has no suffix), where N is the line of the implicit scalar
  (2, 2, 2, 3 respectively). An indented `"  ---"` is a scalar in both Go and
  Rust: schema error `Line: 1 Column 3: Expected a mapping got scalar`.

## Step S06: planner, workflow patterns, and workflow loader

| Go source | Rust target | Notes |
| --- | --- | --- |
| `pkg/model/planner.go:16-51` (`WorkflowPlanner`, `Plan`, `Stage`, `Run`, `Run.String`, `Run.Job`) | `crates/act-workflow/src/planner.rs` | `Plan { stages }`, `Stage { runs }`, `Run { workflow: Arc<Workflow>, job_id }`. `Run::job()` returns `Option<Cow<Job>>` with Go `GetJob` defaults (empty `name` → job id, empty `if` → `success()`) without mutating the shared workflow; `Display`/`name()` mirror `Run.String()`. Explicit `if: null` keeps `RawValue::Null` plus `Job::if_condition_explicit = true` and `Job::if_value() == "null"`, matching Go `yaml.Node.Value = "null"` (not defaulted), while only a missing `if` (Go `Value == ""`) defaults to `success()`. |
| `pkg/model/planner.go:59-158` (`NewWorkflowPlanner` file discovery/load) | `crates/act-cli/src/workflow_loader.rs` (`load_workflow_planner`) | `act-workflow` stays pure; absolute path + stat, sorted directory scan (non-recursive), `filepath.Walk`-ordered recursive scan, case-sensitive `.yml`/`.yaml`, `workflow.file` basename, empty `name` default, strict pass-through, error wrapping (`unable to read workflow '<name>': file is empty: EOF`, `workflow is not valid. '<name>': ...`), job-id validation through `Workflow::validate_job_names`. |
| `pkg/model/planner.go:160-184` (`NewSingleWorkflowPlanner`) | Deferred | Stream-based single-workflow constructor is not exposed yet; file loading covers the requested path and the same parse/default/validate steps live in `parse_loaded_workflow`. |
| `pkg/model/planner.go:186-194` (`validateJobName`) | `crates/act-workflow/src/workflow/mod.rs` (`Workflow::validate_job_names`), called from `workflow_loader.rs` | Error text matches Go; the loader returns validation errors transparently without double-wrapping. |
| `pkg/model/planner.go:201-271` (`PlanEvent`, `PlanJob`, `PlanAll`) | `crates/act-workflow/src/planner.rs` (`WorkflowPlanner::plan_event`, `plan_job`, `plan_all`) | Returns `(Plan, Option<PlannerError>)`: failing workflows record `last_err` while other workflows still merge; empty planner yields an empty plan without error; workflows without events are skipped by `plan_event`; unknown job ids yield no stages and no error like Go. Go `log.Debug`/`log.Warn` calls are deferred to the CLI logging integration. |
| `pkg/model/planner.go:274-301` (`GetEvents`) | `crates/act-workflow/src/planner.rs` (`WorkflowPlanner::get_events`) | Faithful port including the overlap quirk (a workflow partially overlapping existing events contributes no new events) and final lexical sort. |
| `pkg/model/planner.go:304-341` (`MaxRunNameLen`, `Stage.GetJobIDs`, `mergeStages`) | `crates/act-workflow/src/planner.rs` (`Plan::max_run_name_len`, `Stage::job_ids`, `Plan::merge_stages`) | Byte-length of run labels; index-aligned merge keeps existing runs first and appends new runs. |
| `pkg/model/planner.go:343-399` (`createStages`, `listInStages`) | `crates/act-workflow/src/planner.rs` (`create_stages`) | Dependency closure over existing jobs, stage rounds by dependency depth, error `unable to build dependency graph for <name> (<file>)` for cycles and missing needs. Deterministic `BTreeMap`/`BTreeSet` ordering replaces Go map iteration: stage membership matches Go and runs within a stage sort by job id. |
| `pkg/model/planner_test.go:17-41` (`TestPlanner`) | `crates/act-cli/src/workflow_loader.rs` tests (`go_test_planner_table_matches_go`) | All 7 fixture rows match Go error text and load outcomes. |
| `pkg/model/planner_test.go:43-58` (`TestWorkflow`) | `crates/act-workflow/tests/planner.rs` (`go_test_workflow_create_stages_valid_job`) | Plus multi-workflow merge, partial failures, `plan_job`, `plan_all`, `get_events`, defaults, and determinism tests. |
| `pkg/workflowpattern/workflow_pattern.go:9-35` (`WorkflowPattern`, `CompilePattern`) | `crates/act-workflow/src/workflow_pattern.rs` (`WorkflowPattern`, `compile_pattern`) | `!` prefix sets `negative` and strips only the first `!`; regex compiled with the `regex` crate. |
| `pkg/workflowpattern/workflow_pattern.go:38-136` (`PatternToRegex`) | `crates/act-workflow/src/workflow_pattern.rs` (`pattern_to_regex`) | All branches aligned: `*`, `**/`, `**`, `+`/`?`, `[...]` classes/ranges, `\` escapes, Go `QuoteMeta` character set (`$ ( ) * + . ? [ \ ] ^ { | }`), and error messages/byte positions. Multi-error messages sort positions ascending; Go iterated a map so its order was random. |
| `pkg/workflowpattern/workflow_pattern.go:138-200` (`CompilePatterns`, `Skip`, `Filter`) | `crates/act-workflow/src/workflow_pattern.rs` (`compile_patterns`, `skip`, `filter`) | Empty sequence returns false; trace text `%s included/excluded by pattern %s` and `%s ignored by pattern %s` preserved; Filter's `match == !negative` rule preserved. |
| `pkg/workflowpattern/trace_writer.go` (`TraceWriter`, `EmptyTraceWriter`, `StdOutTraceWriter`) | `crates/act-workflow/src/workflow_pattern.rs` (`TraceWriter`, `EmptyTraceWriter`) | Pure crate defines the trait and no-op writer; `StdOutTraceWriter` (stdout printing) deferred to `act-cli`. |
| `pkg/workflowpattern/workflow_pattern_test.go:10-414` (`TestMatchPattern`, 64 cases) | `crates/act-workflow/tests/workflow_pattern.rs` (`go_test_match_pattern_all_cases`) | All 64 table cases plus regex string, error message/position, trace, and empty-input boundary tests. |

## Deferred to later steps

- `NewSingleWorkflowPlanner` (`pkg/model/planner.go:160-184`) and workflow-loader/planner debug and warn logging (`log.Debugf`/`log.Warn` in `planner.go` and `NewWorkflowPlanner`); the loader module is not yet wired into `--list`, `--graph`, or `--validate`.
- `StdOutTraceWriter` (`pkg/workflowpattern/trace_writer.go:14-18`) in the CLI logging surface; pattern trace lines are only collected through `TraceWriter` in library tests.
- Production `HashFilesSource` adapter backed by the real filesystem (`act-runner` integration step) and the runner's container-based `hashFiles` override.
- `StepResult` / `stepStatus` JSON serialization (`pkg/model/step_result.go`): runner step-result step. The expression-facing `StepStatus`/`StepResult` shapes are already available in `crates/act-expr/src/env.rs`.
- `readEnvsEx` / `readProjectEnvs` and `.env` / YAML secrets/vars/inputs file loading (`cmd/root.go:329-367`, `cmd/project_files.go:39-45`).
- Interactive secret prompting (`cmd/secrets.go:27-35`).
- `GetOutboundIP` interface-enumeration fallback (`pkg/common/outbound_ip.go:21-72`).
- ANSI coloring, `CLICOLOR` handling, and `sanitizeTerminal` in text logs (`pkg/runner/logger.go:323-398`).
- Run behavior behind `--list`, `--graph`, `--validate`, `--bug-report`, `--man-page`, `--watch`, and normal workflow execution.
