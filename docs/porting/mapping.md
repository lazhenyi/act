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
| `pkg/model/workflow.go:713-762` (`ReadWorkflow`, `GetJob`, `GetJobIDs`, decode helpers) | `crates/act-workflow/src/workflow/mod.rs` (`parse_workflow`, `get_job`, `job_ids`) | Parse only; job-id validation from `pkg/model/planner.go:186-194` stays out of `parse_workflow` and is exposed as `Workflow::validate_job_names` for S05 Planner to call, matching Go's layering. |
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

## Deferred to later steps

- Full schema validation from `pkg/schema` (`schema.go`, `workflow_schema.json`, `action_schema.json`): next schema step after S04. S03 enforces structural decode rules, strict unknown-field rejection, strict event names, step run/uses exclusivity, and job-id grammar only. The schema step reuses `act-expr::{parse_expression_prefix, Expr}` instead of a separate parser.
- Planner (`pkg/model/planner.go`, `TestPlanner`, `TestWorkflow`): S05/S06. S03 exposes model accessors and `Workflow::validate_job_names` whose error text matches `validateJobName`; the planner calls it after `parse_workflow`.
- `${{ insert }}` handling in schema contexts and expression interpolation in the schema scanner: schema step (the expression parser itself is delivered in S04).
- Production `HashFilesSource` adapter backed by the real filesystem (`act-runner` integration step) and the runner's container-based `hashFiles` override.
- `StepResult` / `stepStatus` JSON serialization (`pkg/model/step_result.go`): runner step-result step. The expression-facing `StepStatus`/`StepResult` shapes are already available in `crates/act-expr/src/env.rs`.
- `readEnvsEx` / `readProjectEnvs` and `.env` / YAML secrets/vars/inputs file loading (`cmd/root.go:329-367`, `cmd/project_files.go:39-45`).
- Interactive secret prompting (`cmd/secrets.go:27-35`).
- `GetOutboundIP` interface-enumeration fallback (`pkg/common/outbound_ip.go:21-72`).
- ANSI coloring, `CLICOLOR` handling, and `sanitizeTerminal` in text logs (`pkg/runner/logger.go:323-398`).
- Run behavior behind `--list`, `--graph`, `--validate`, `--bug-report`, `--man-page`, `--watch`, and normal workflow execution.
