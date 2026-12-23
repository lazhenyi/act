# Compatibility fixture status (116 directories)

Differential status of the 116 fixture directories under `tests/fixtures/`, captured from Linux/WSL harness runs (sequential, dependency-free parallel, and serial rerun batches with temporary homes and caches) and a Windows host run (`scripts/fixture-differential-windows.ps1`, 5 `windows-*` fixtures).
Summary: DIFF=12, ENV_BLOCKED=9, PASS=92, SUPPORT=3.

| Fixture | Kind | Status | Evidence / difference |
| --- | --- | --- | --- |
| `.github` | support | SUPPORT | shared reusable workflows used by uses-workflow (pull_request local-workflow.yml) and uses-workflow-defaults |
| `GITHUB_ENV-use-in-env-ctx` | workflow | PASS | default:baseline=0/rust=0,123/123L |
| `GITHUB_STATE` | workflow | DIFF | default:baseline=0/rust=0,667/668L; diff:+[push.yml/test-id-collision-bug]   / ; env/state output matches except one extra empty raw-output line in Rust (logging whitespace only) |
| `act-composite-env-test` | workflow | PASS | default:baseline=0/rust=0,16/16L |
| `action-cache-v2-fetch-failure-is-job-error` | workflow | DIFF | default:baseline=1/rust=1,8/8L; diff:-[basic/build] failed to fetch remote action; fetch failure behaves identically (exit 1, same flow); remote fetch error wording differs |
| `actions` | support | SUPPORT | local actions (action1/node12/node16/node20/docker-local/docker-url/composite) used by basic, parallel, local-action-* fixtures |
| `actions-environment-and-context-tests` | workflow | PASS | default:baseline=0/rust=0,72/72L |
| `basic` | workflow | PASS | default:baseline=0/rust=0,185/185L |
| `checkout` | workflow | PASS | default:baseline=0/rust=0,14/14L |
| `commands` | workflow | PASS | default:baseline=0/rust=0,41/41L |
| `composite-fail-with-output` | workflow | PASS | default:baseline=0/rust=0,25/25L |
| `container-hostname` | workflow | PASS | default:baseline=0/rust=0,47/47L |
| `defaults-run` | workflow | PASS | default:baseline=1/rust=1,27/27L |
| `dir with spaces` | workflow | PASS | default:baseline=0/rust=0,9/9L |
| `do-not-leak-step-env-in-composite` | workflow | PASS | default:baseline=0/rust=0,22/22L |
| `docker-action-custom-path` | workflow | PASS | default:baseline=0/rust=0,28/28L |
| `docker-action-host-env` | workflow | PASS | default:baseline=0/rust=0,216/216L |
| `ensure-post-steps` | workflow | PASS | default:baseline=1/rust=1,30/30L |
| `env-and-path` | workflow | PASS | default:baseline=0/rust=0,40/40L |
| `environment-files` | workflow | PASS | default:baseline=0/rust=0,50/50L |
| `environment-files-parser-bug` | workflow | PASS | default:baseline=0/rust=0,13/13L |
| `environment-variables` | workflow | PASS | default:baseline=0/rust=0,18/18L |
| `evalenv` | workflow | PASS | default:baseline=0/rust=0,13/13L |
| `evalmatrix` | workflow | PASS | default:baseline=0/rust=0,64/64L |
| `evalmatrix-merge-array` | workflow | PASS | default:baseline=0/rust=0,27/27L |
| `evalmatrix-merge-map` | workflow | PASS | default:baseline=0/rust=0,9/9L |
| `evalmatrixneeds` | workflow | PASS | default:baseline=0/rust=0,29/29L |
| `evalmatrixneeds2` | workflow | PASS | default:baseline=0/rust=0,33/33L |
| `fail` | workflow | PASS | default:baseline=1/rust=1,14/14L |
| `if-env-act` | workflow | PASS | default:baseline=0/rust=0,10/10L |
| `if-expressions` | workflow | PASS | default:baseline=1/rust=1,19/19L |
| `input-from-cli` | workflow | PASS | default:baseline=0/rust=0,8/8L |
| `inputs-via-env-context` | workflow | PASS | default:baseline=0/rust=0,16/16L |
| `issue-104` | workflow | PASS | default:baseline=0/rust=0,23/23L |
| `issue-1195` | workflow | PASS | default:baseline=0/rust=0,9/9L |
| `issue-122` | workflow | PASS | default:baseline=1/rust=1,35/35L |
| `issue-141` | workflow | ENV_BLOCKED | default:baseline=1/rust=1,28/12L; diff:-[Create cluster using KinD/kind] remote action fetch failed early; requires Kubernetes/kind/Docker-in-Docker (unavailable in rootless WSL); both exit 1 |
| `issue-1595` | planner | PASS | missing:baseline=1/rust=1,1/1L; no-event:baseline=0/rust=0,2/2L; no-first:baseline=1/rust=1,1/1L |
| `issue-597` | workflow | PASS | default:baseline=0/rust=0,30/30L |
| `issue-598` | workflow | PASS | default:baseline=0/rust=0,30/30L |
| `job-container` | workflow | PASS | default:baseline=0/rust=0,30/30L |
| `job-container-invalid-credentials` | workflow | DIFF | default:baseline=1/rust=1,4/3L; diff:-[job-container-invalid-credentials/fail-on-invalid-credentials] 🏁  Job failed; baseline logs Job failed + original credential error; Rust returns generic Job failed |
| `job-container-non-root` | workflow | PASS | default:baseline=0/rust=0,16/16L |
| `job-needs-context-contains-result` | workflow | PASS | default:baseline=0/rust=0,8/8L |
| `job-nil-step` | workflow | PASS | default:baseline=1/rust=1,0/0L |
| `job-status-check` | workflow | PASS | default:baseline=1/rust=1,24/24L |
| `local-action-docker-url` | workflow | PASS | default:baseline=0/rust=0,68/68L |
| `local-action-dockerfile` | workflow | PASS | default:baseline=0/rust=0,53/53L |
| `local-action-js` | workflow | PASS | default:baseline=0/rust=0,60/60L |
| `local-action-via-composite-dockerfile` | workflow | DIFF | default:baseline=0/rust=0,123/119L; diff:-[local-action-dockerfile/test] 'runs-on' key not defined in local-action-dockerfile/test |
| `local-remote-action-overrides` | workflow | PASS | default:baseline=0/rust=0,29/29L |
| `localdockerimagetest_` | support | SUPPORT | local Docker action (Dockerfile only) used by local-action-dockerfile and local-action-via-composite-dockerfile |
| `mask-values` | workflow | PASS | default:baseline=0/rust=0,42/42L |
| `matrix` | workflow | DIFF | default:baseline=0/rust=0,120/120L; diff:-[matrix/PHP macos-latest 4-5 ] ⭐ Run Set up job |
| `matrix-exitcode` | workflow | DIFF | default:baseline=1/rust=1,20/20L; diff:-[test/test-1] 🏁  Job failed; matrix job failure result propagation differs (baseline marks test-1 failed, Rust succeeded) |
| `matrix-include-exclude` | workflow | PASS | default:baseline=0/rust=0,120/120L |
| `matrix-with-user-inclusions` | workflow | PASS | default:baseline=0/rust=0,23/23L |
| `mysql-service-container-with-health-check` | workflow | DIFF | default:baseline=0/rust=1,40/4L; diff:-[service-container/service-container-test]   🐳  docker pull image=mysql:8 platform= username= forcePull=false; --health-* container options unsupported for Rust job containers (baseline supports) |
| `networking` | workflow | ENV_BLOCKED | default:baseline=1/rust=1,91/91L; apt ok; ping/hostname networking requires rootless capabilities unavailable; both exit 1 |
| `nix-prepend-path` | workflow | PASS | default:baseline=0/rust=0,53/53L |
| `no-panic-on-invalid-composite-action` | workflow | PASS | default:baseline=1/rust=1,63/63L |
| `node` | workflow | DIFF | default:baseline=0/rust=0,51/48L; diff:-[NodeJS Test/test]   / (node:<PID>) [DEP0169] DeprecationWarning: `url.parse()` behavior is not standardized and prone; warning lines are absent from the baseline tables; both exit 0; setup-node download/cache log and npm timing differ (toolcache/batch) |
| `non-existent-action` | workflow | PASS | default:baseline=1/rust=1,10/10L |
| `outputs` | workflow | PASS | default:baseline=0/rust=0,40/40L |
| `parallel` | workflow | ENV_BLOCKED | default:baseline=1/rust=1,12/12L; diff:-[basic/build] failed to fetch "https://github.com/actions/hello-world-javascript-action" version "master"; remote hello-world-javascript-action fetch fails transiently; fetch error wording differs |
| `path-handling` | workflow | DIFF | default:baseline=0/rust=1,56/56L; diff:-[path tests/test]   / /opt/hostedtoolcache/node/18.99/x64/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/; PATH entry from GITHUB_PATH lost after remote composite action in Rust |
| `post-step-failure-is-job-failure` | workflow | PASS | default:baseline=1/rust=1,21/21L |
| `pull-request` | workflow | PASS | default:baseline=0/rust=0,77/77L |
| `python` | workflow | ENV_BLOCKED | default:baseline=1/rust=1,15/14L; diff:-[CI/Linting Python Code]   / Cannot find: node in PATH; not in baseline event tables; setup-python@v1.1.1 external download/tooling unavailable; both exit 1 |
| `remote-action-composite-action-ref` | workflow | PASS | default:baseline=0/rust=0,123/123L |
| `remote-action-composite-js-pre-with-defaults` | workflow | PASS | default:baseline=0/rust=0,132/132L |
| `remote-action-docker` | workflow | PASS | default:baseline=0/rust=0,23/23L |
| `remote-action-docker-new-cache` | workflow | PASS | default:baseline=0/rust=0,23/23L |
| `remote-action-js` | workflow | PASS | default:baseline=0/rust=0,29/29L |
| `remote-action-js-node-user` | workflow | PASS | default:baseline=0/rust=0,37/37L |
| `runs-on` | workflow | PASS | default:baseline=0/rust=0,229/229L |
| `secrets` | workflow | PASS | default:baseline=0/rust=0,21/21L |
| `services` | workflow | DIFF | default:baseline=1/rust=1,12/4L; diff:-[services/Reproduction of failing Services interpolation]   🐳  docker pull image=postgres:12 platform= username= forceP; --health-* service options unsupported for Rust containers (baseline supports) |
| `services-empty-image` | workflow | PASS | default:baseline=0/rust=0,18/18L; --health-* service options unsupported for Rust containers (baseline supports) |
| `services-host-network` | workflow | ENV_BLOCKED | default:baseline=1/rust=1,12/11L; diff:-[services-host-network/services-host-network] failed to start container: Error response from daemon: rootlessport liste; host port 8080 conflict in verification environment; both exit 1 |
| `services-with-container` | workflow | ENV_BLOCKED | default:baseline=1/rust=1,12/11L; diff:-[services-with-containers/services-with-containers] failed to start container: Error response from daemon: rootlessport; host port 8080 conflict in verification environment; both exit 1 |
| `set-env-new-env-file-per-step` | workflow | PASS | default:baseline=0/rust=0,12/12L |
| `set-env-step-env-override` | workflow | PASS | default:baseline=0/rust=0,30/30L |
| `shells` | workflow | PASS | defaults:baseline=0/rust=0,46/46L; bash:baseline=0/rust=0,69/69L; sh:baseline=0/rust=0,69/69L; python:baseline=0/rust=0,51/51L; pwsh:baseline=0/rust=0,81/81L; custom:baseline=1/rust=1,0/0L |
| `steps-context` | workflow | PASS | conclusion:baseline=0/rust=0,17/17L; outcome:baseline=0/rust=0,17/17L |
| `stepsummary` | workflow | PASS | default:baseline=0/rust=0,35/35L |
| `uses-action-with-pre-and-post-step` | workflow | PASS | default:baseline=0/rust=0,41/41L |
| `uses-and-run-in-one-step` | workflow | PASS | default:baseline=1/rust=1,0/0L |
| `uses-composite` | workflow | PASS | default:baseline=0/rust=0,150/150L |
| `uses-composite-check-for-input-collision` | workflow | PASS | default:baseline=0/rust=0,40/40L |
| `uses-composite-check-for-input-in-if-uses` | workflow | PASS | default:baseline=0/rust=0,130/130L |
| `uses-composite-check-for-input-shadowing` | workflow | PASS | default:baseline=0/rust=0,40/40L |
| `uses-composite-with-error` | workflow | PASS | default:baseline=1/rust=1,18/18L |
| `uses-composite-with-inputs` | workflow | PASS | default:baseline=1/rust=1,25/25L |
| `uses-composite-with-pre-and-post-steps` | workflow | DIFF | default:baseline=1/rust=1,15/15L; diff:-[uses-composite-with-pre-and-post-steps/test] failed to read 'action.yml' from action './uses-composite-with-pre-and-po; missing local action error text differs for container archive (both exit 1) |
| `uses-docker-url` | workflow | PASS | default:baseline=0/rust=0,35/35L |
| `uses-github-empty` | workflow | PASS | default:baseline=1/rust=1,0/0L |
| `uses-github-full-sha` | workflow | PASS | default:baseline=0/rust=0,23/23L |
| `uses-github-noref` | workflow | PASS | default:baseline=1/rust=1,6/6L |
| `uses-github-path` | workflow | PASS | default:baseline=0/rust=0,29/29L |
| `uses-github-root` | workflow | PASS | default:baseline=0/rust=0,14/14L |
| `uses-github-short-sha` | workflow | ENV_BLOCKED | default:baseline=1/rust=1,12/12L; diff:-[uses-github-root/test] failed to fetch "https://github.com/actions/hello-world-docker-action" version "b136eb8"; remote GitHub action fetch failed identically (exit 1) with differing fetch error wording (external fetch) |
| `uses-nested-composite` | workflow | DIFF | default:baseline=0/rust=0,253/249L; diff:-[uses-nested-composite/test]   / Attempting to download 16...; both exit 0; setup-node cache/toolcache state differed during parallel batch (toolcache reset added to harness) |
| `uses-workflow` | workflow | PASS | push:baseline=0/rust=0,111/111L; pull-request:baseline=0/rust=0,143/143L |
| `uses-workflow-defaults` | workflow | PASS | default:baseline=0/rust=0,39/39L |
| `windows-add-env` | windows | ENV_BLOCKED | windows-latest fixture; executed on Windows host by scripts/fixture-differential-windows.ps1 (missing executable: pwsh) |
| `windows-add-env-powershell-5` | windows | PASS | Windows host parity PASS |
| `windows-prepend-path` | windows | ENV_BLOCKED | windows-latest fixture; executed on Windows host by scripts/fixture-differential-windows.ps1 (missing executable: pwsh) |
| `windows-prepend-path-powershell-5` | windows | PASS | Windows host parity PASS |
| `windows-shell-cmd` | windows | PASS | Windows host parity PASS |
| `workdir` | workflow | PASS | default:baseline=0/rust=0,64/64L |
| `workflow_call_inputs` | workflow | PASS | default:baseline=1/rust=1,0/0L |
| `workflow_dispatch` | workflow | PASS | default:baseline=1/rust=1,0/0L |
| `workflow_dispatch-scalar` | workflow | PASS | default:baseline=1/rust=1,0/0L |
| `workflow_dispatch-scalar-composite-action` | workflow | PASS | default:baseline=1/rust=1,0/0L |
| `workflow_dispatch_no_inputs_mapping` | workflow | PASS | default:baseline=1/rust=1,0/0L |
