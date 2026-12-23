//! Workflow file discovery and loading for the planner.
//!
//! `act-workflow` stays pure, so the filesystem half of Go's
//! `NewWorkflowPlanner` (`pkg/model/planner.go:59-158 @9ae6f10`) lives in this
//! composition-root module: resolving the path, walking directories, reading
//! `.yml`/`.yaml` files, wrapping parse errors, defaulting `file`/`name`, and
//! validating job ids before constructing the planner.
//!
//! Directory traversal is deterministic: non-recursive directory scans sort
//! entry names like Go's `os.ReadDir`; recursive scans follow `filepath.Walk`
//! order (entry names sorted, directories visited depth-first as encountered).
//! Go's debug/warn log lines in this function are deferred until the planner is
//! wired into the CLI logging path.

use act_workflow::{Workflow, WorkflowError, WorkflowPlanner, YamlError, parse_workflow};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::logging::RootLogger;

/// Errors raised while discovering or loading workflow files.
#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    /// The path could not be resolved, inspected, read, or its directory
    /// listing failed.
    #[error(transparent)]
    Io(#[from] io::Error),
    /// A workflow file was empty or contained only whitespace/comments.
    #[error("unable to read workflow '{name}': file is empty: EOF")]
    EmptyWorkflow {
        /// Workflow file basename.
        name: String,
    },
    /// A workflow file failed YAML or schema parsing.
    #[error("workflow is not valid. '{name}': {source}")]
    InvalidWorkflow {
        /// Workflow file basename.
        name: String,
        /// Underlying parse or schema error.
        #[source]
        source: WorkflowError,
    },
    /// Job id validation failed after parsing; the error text already matches
    /// Go `validateJobName` and is not wrapped again.
    #[error(transparent)]
    Validation(#[from] WorkflowError),
}

struct WorkflowFile {
    dir: PathBuf,
    name: OsString,
}

/// Loads workflows from a file, a directory, or a directory tree.
///
/// Only files whose final-dot extension is exactly `.yml` or `.yaml` (case
/// sensitive) are read. Each parsed workflow gets `file = <basename>`, an
/// empty `name` defaults to the basename, and job ids are validated with
/// [`Workflow::validate_job_names`]. `strict` is forwarded to
/// [`parse_workflow`].
///
/// # Errors
///
/// Returns [`LoadError::Io`] for path resolution, metadata, directory read,
/// or file read failures; [`LoadError::EmptyWorkflow`] for an empty file;
/// [`LoadError::InvalidWorkflow`] when parsing or schema validation fails;
/// and [`LoadError::Validation`] when a job id is invalid.
// Mirrors pkg/model/planner.go:59 @9ae6f10: NewWorkflowPlanner.
#[cfg(test)]
pub fn load_workflow_planner(
    path: impl AsRef<Path>,
    no_workflow_recurse: bool,
    strict: bool,
) -> Result<WorkflowPlanner, LoadError> {
    load_workflow_planner_with_logger(path, no_workflow_recurse, strict, None)
}

/// Loads workflows and emits the planner's debug diagnostics.
///
/// Mirrors the `log.Debugf` statements in `NewWorkflowPlanner`
/// (`pkg/model/planner.go:59-158` @9ae6f10) when a logger is supplied.
///
/// # Errors
///
/// Same as [`load_workflow_planner`].
pub(crate) fn load_workflow_planner_with_logger(
    path: impl AsRef<Path>,
    no_workflow_recurse: bool,
    strict: bool,
    logger: Option<&RootLogger>,
) -> Result<WorkflowPlanner, LoadError> {
    let path = std::path::absolute(path.as_ref())?;
    let metadata = fs::metadata(&path)?;

    let files = if metadata.is_dir() {
        if let Some(logger) = logger {
            logger.debug(format!("Loading workflows from '{}'", path.display()));
        }
        if no_workflow_recurse {
            read_dir_sorted(&path)?
                .into_iter()
                .map(|name| WorkflowFile {
                    dir: path.clone(),
                    name,
                })
                .collect()
        } else {
            if let Some(logger) = logger {
                logger.debug("Loading workflows recursively");
            }
            let mut files = Vec::new();
            collect_recursive(&path, &mut files, logger)?;
            files
        }
    } else {
        if let Some(logger) = logger {
            logger.debug(format!("Loading workflow '{}'", path.display()));
        }
        let name = path
            .file_name()
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "workflow path has no file name",
                )
            })?
            .to_os_string();
        let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
        vec![WorkflowFile { dir, name }]
    };

    let mut workflows = Vec::new();
    for file in files {
        if !has_workflow_extension(&file.name) {
            continue;
        }
        let full_path = file.dir.join(&file.name);
        if let Some(logger) = logger {
            logger.debug(format!("Reading workflow '{}'", full_path.display()));
        }
        let contents = fs::read_to_string(&full_path)?;
        workflows.push(parse_loaded_workflow(&file.name, &contents, strict)?);
    }
    Ok(WorkflowPlanner::new(workflows))
}

fn parse_loaded_workflow(
    name: &OsStr,
    contents: &str,
    strict: bool,
) -> Result<Workflow, LoadError> {
    let name = name.to_string_lossy().into_owned();
    match parse_workflow(contents, strict) {
        Ok(mut workflow) => {
            workflow.file.clone_from(&name);
            if workflow.name.is_empty() {
                workflow.name = name;
            }
            workflow.validate_job_names()?;
            Ok(workflow)
        }
        Err(WorkflowError::Yaml(YamlError::EmptyDocument)) => {
            Err(LoadError::EmptyWorkflow { name })
        }
        Err(source) => Err(LoadError::InvalidWorkflow { name, source }),
    }
}

fn read_dir_sorted(dir: &Path) -> io::Result<Vec<OsString>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(dir)? {
        names.push(entry?.file_name());
    }
    names.sort();
    Ok(names)
}

fn collect_recursive(
    dir: &Path,
    files: &mut Vec<WorkflowFile>,
    logger: Option<&RootLogger>,
) -> io::Result<()> {
    for name in read_dir_sorted(dir)? {
        let child = dir.join(&name);
        let file_type = fs::symlink_metadata(&child)?.file_type();
        if file_type.is_dir() {
            collect_recursive(&child, files, logger)?;
        } else {
            if let Some(logger) = logger {
                logger.debug(format!(
                    "Found workflow '{}' in '{}'",
                    name.to_string_lossy(),
                    child.display()
                ));
            }
            files.push(WorkflowFile {
                dir: dir.to_path_buf(),
                name,
            });
        }
    }
    Ok(())
}

// Mirrors filepath.Ext on a single path element: the suffix from the last dot
// is compared case-sensitively with `.yml`/`.yaml`, including dotfiles such as
// `.yml` where Rust's `Path::extension` returns `None`.
fn has_workflow_extension(name: &OsStr) -> bool {
    let Some(name) = name.to_str() else {
        return false;
    };
    match name.rfind('.') {
        Some(index) => matches!(&name[index..], ".yml" | ".yaml"),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use act_workflow::RawValue;

    fn model_fixtures() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/go/pkg/model/testdata")
    }

    fn write_workflow(dir: &Path, relative: &str, name: &str, job: &str) {
        let path = dir.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        fs::write(
            path,
            format!(
                "name: {name}\non: push\njobs:\n  {job}:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo {job}\n"
            ),
        )
        .expect("write workflow");
    }

    // Mirrors pkg/model/planner_test.go:17 @9ae6f10 TestPlanner: every table
    // row loads the same fixture directory with the same expectations.
    #[test]
    fn go_test_planner_table_matches_go() {
        let invalid_one = "workflow is not valid. 'invalid-job-name-1': Job name 'invalid-JOB-Name-v1.2.3-docker_hub' is invalid. Names must start with a letter or '_' and contain only alphanumeric characters, '-', or '_'";
        let invalid_two = "workflow is not valid. 'invalid-job-name-2': Job name '1234invalid-JOB-Name-v123-docker_hub' is invalid. Names must start with a letter or '_' and contain only alphanumeric characters, '-', or '_'";
        let cases = [
            ("invalid-job-name/invalid-1.yml", invalid_one, false),
            ("invalid-job-name/invalid-2.yml", invalid_two, false),
            ("invalid-job-name/valid-1.yml", "", false),
            ("invalid-job-name/valid-2.yml", "", false),
            (
                "empty-workflow",
                "unable to read workflow 'push.yml': file is empty: EOF",
                false,
            ),
            (
                "nested",
                "unable to read workflow 'fail.yml': file is empty: EOF",
                false,
            ),
            ("nested", "", true),
        ];
        for (relative, expected, no_recurse) in cases {
            let result = load_workflow_planner(model_fixtures().join(relative), no_recurse, false);
            if expected.is_empty() {
                assert!(
                    result.is_ok(),
                    "{relative} should load: {:?}",
                    result.err().map(|error| error.to_string())
                );
            } else {
                let error = result
                    .err()
                    .unwrap_or_else(|| panic!("{relative} should fail"));
                assert_eq!(error.to_string(), expected, "{relative}");
            }
        }
    }

    #[test]
    fn single_file_sets_file_and_defaults_name() {
        let file = model_fixtures().join("strategy/push.yml");
        let planner = load_workflow_planner(&file, false, false).expect("load strategy fixture");
        assert_eq!(planner.workflows().len(), 1);
        let workflow = &planner.workflows()[0];
        assert_eq!(workflow.file, "push.yml");
        assert_eq!(workflow.name, "push.yml");
        assert_eq!(workflow.on(), vec!["push".to_owned()]);
        assert_eq!(planner.get_events(), vec!["push".to_owned()]);

        let (plan, error) = planner.plan_event("push");
        assert!(error.is_none());
        assert_eq!(plan.stages.len(), 1);
        assert_eq!(
            plan.stages[0].job_ids(),
            vec![
                "strategy-all".to_owned(),
                "strategy-no-matrix".to_owned(),
                "strategy-only-fail-fast".to_owned(),
                "strategy-only-max-parallel".to_owned(),
            ]
        );
        assert_eq!(plan.max_run_name_len(), 74);
        let matrix_run = plan.stages[0]
            .runs
            .iter()
            .find(|run| run.job_id == "strategy-all")
            .expect("strategy-all run");
        assert_eq!(
            matrix_run.to_string(),
            "${{ matrix.node-version }} | ${{ matrix.site }} | ${{ matrix.datacenter }}"
        );
        let plain_run = plan.stages[0]
            .runs
            .iter()
            .find(|run| run.job_id == "strategy-no-matrix")
            .expect("strategy-no-matrix run");
        assert_eq!(plain_run.to_string(), "strategy-no-matrix");
        let job = plain_run.job().expect("job");
        assert_eq!(job.name, "strategy-no-matrix");
        assert_eq!(job.if_condition, RawValue::String("success()".to_owned()));
    }

    #[test]
    fn single_file_keeps_explicit_name() {
        let file = model_fixtures().join("nested/success.yml");
        let planner = load_workflow_planner(&file, false, false).expect("load success fixture");
        let workflow = &planner.workflows()[0];
        assert_eq!(workflow.file, "success.yml");
        assert_eq!(workflow.name, "Hello World Workflow");
        let (plan, error) = planner.plan_event("push");
        assert!(error.is_none());
        assert_eq!(plan.stages[0].job_ids(), vec!["hello-world".to_owned()]);
        assert_eq!(plan.max_run_name_len(), 15);
    }

    #[test]
    fn directory_no_recurse_and_recursion_ignore_other_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        write_workflow(root, "a.yml", "A", "a");
        fs::write(root.join("broken.txt"), "not: [valid").expect("write txt");
        fs::write(root.join("ignored.YML"), "not: [valid").expect("write uppercase");
        write_workflow(root, "sub/d.yaml", "D", "d");

        let flat = load_workflow_planner(root, true, false).expect("flat load");
        assert_eq!(flat.workflows().len(), 1);
        assert_eq!(flat.workflows()[0].file, "a.yml");
        let (plan, error) = flat.plan_event("push");
        assert!(error.is_none());
        assert_eq!(plan.stages[0].job_ids(), vec!["a".to_owned()]);

        let recursive = load_workflow_planner(root, false, false).expect("recursive load");
        let files: Vec<&str> = recursive
            .workflows()
            .iter()
            .map(|workflow| workflow.file.as_str())
            .collect();
        assert_eq!(files, vec!["a.yml", "d.yaml"]);
        let (plan, error) = recursive.plan_event("push");
        assert!(error.is_none());
        assert_eq!(
            plan.stages[0].job_ids(),
            vec!["a".to_owned(), "d".to_owned()]
        );
    }

    #[test]
    fn nested_fixture_no_recurse_uses_top_level_fixture_only() {
        let planner =
            load_workflow_planner(model_fixtures().join("nested"), true, false).expect("nested");
        assert_eq!(planner.workflows().len(), 1);
        assert_eq!(planner.workflows()[0].file, "success.yml");
        let (plan, error) = planner.plan_event("push");
        assert!(error.is_none());
        assert_eq!(plan.stages[0].job_ids(), vec!["hello-world".to_owned()]);
    }

    // Mirrors filepath.Walk order: entry names sorted, directories entered
    // depth-first as encountered (`a` before `a.yml`).
    #[test]
    fn recursive_traversal_order_matches_go_walk() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        write_workflow(root, "a/x.yml", "X", "x");
        write_workflow(root, "a.yml", "A", "a");
        write_workflow(root, "b.yaml", "B", "b");

        let planner = load_workflow_planner(root, false, false).expect("recursive load");
        let files: Vec<&str> = planner
            .workflows()
            .iter()
            .map(|workflow| workflow.file.as_str())
            .collect();
        assert_eq!(files, vec!["x.yml", "a.yml", "b.yaml"]);
    }

    #[test]
    fn empty_and_whitespace_files_report_eof() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        fs::write(root.join("empty.yml"), "").expect("write empty");
        fs::write(root.join("spaces.yaml"), "  \n\n").expect("write spaces");

        let empty =
            load_workflow_planner(root.join("empty.yml"), false, false).expect_err("empty file");
        assert_eq!(
            empty.to_string(),
            "unable to read workflow 'empty.yml': file is empty: EOF"
        );

        let spaces = load_workflow_planner(root.join("spaces.yaml"), false, false)
            .expect_err("whitespace file");
        assert_eq!(
            spaces.to_string(),
            "unable to read workflow 'spaces.yaml': file is empty: EOF"
        );
    }

    #[test]
    fn invalid_workflow_wraps_parse_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("broken.yml");
        let contents = "on: push\njobs:\n  a: 123\n";
        fs::write(&path, contents).expect("write broken");
        let parse_error = parse_workflow(contents, false).expect_err("fixture must not parse");
        let error = load_workflow_planner(&path, false, false).expect_err("load must fail");
        assert!(matches!(&error, LoadError::InvalidWorkflow { name, .. } if name == "broken.yml"));
        assert_eq!(
            error.to_string(),
            format!("workflow is not valid. 'broken.yml': {parse_error}")
        );
    }

    #[test]
    fn invalid_job_id_uses_basename_when_name_missing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("bad.yml");
        fs::write(
            &path,
            "on: push\njobs:\n  bad.job:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n",
        )
        .expect("write invalid job");
        let error = load_workflow_planner(&path, false, false).expect_err("invalid job id");
        assert_eq!(
            error.to_string(),
            "workflow is not valid. 'bad.yml': Job name 'bad.job' is invalid. Names must start with a letter or '_' and contain only alphanumeric characters, '-', or '_'"
        );
    }

    #[test]
    fn strict_flag_is_forwarded_to_parser() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("custom.yml");
        let contents =
            "on: push2\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";
        fs::write(&path, contents).expect("write custom event");

        load_workflow_planner(&path, false, false).expect("lenient accepts custom event");
        let error = load_workflow_planner(&path, false, true).expect_err("strict rejects");
        assert!(matches!(&error, LoadError::InvalidWorkflow { name, .. } if name == "custom.yml"));
        let text = error.to_string();
        assert!(text.starts_with("workflow is not valid. 'custom.yml': "));
        assert!(text.contains("Actions YAML Strict Schema Validation Error detected:"));
    }

    #[test]
    fn missing_path_returns_io_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("does-not-exist.yml");
        let error = load_workflow_planner(&missing, false, false).expect_err("missing path");
        assert!(matches!(
            error,
            LoadError::Io(ref io_error) if io_error.kind() == io::ErrorKind::NotFound
        ));
    }

    #[test]
    fn directory_without_workflow_files_yields_empty_planner() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("readme.md"), "hello").expect("write readme");
        let planner = load_workflow_planner(dir.path(), false, false).expect("empty planner");
        assert!(planner.workflows().is_empty());
        assert!(planner.get_events().is_empty());
        let (plan, error) = planner.plan_event("push");
        assert!(error.is_none());
        assert!(plan.stages.is_empty());
    }
}
