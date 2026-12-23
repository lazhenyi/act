//! Parity tests for the pure `workflowpattern` port.

use act_workflow::workflow_pattern::{
    EmptyTraceWriter, PatternError, TraceWriter, compile_pattern, compile_patterns, filter,
    pattern_to_regex, skip,
};
use std::cell::RefCell;

// Mirrors pkg/workflowpattern/workflow_pattern_test.go:10 @9ae6f10
// TestMatchPattern: all 64 cases from the Go table in the same order.
#[test]
fn go_test_match_pattern_all_cases() {
    let cases: [(&[&str], &[&str], bool, bool); 64] = [
        (&["*"], &["path/with/slash"], true, false),
        (
            &["path/a", "path/b", "path/c"],
            &["meta", "path/b", "otherfile"],
            false,
            false,
        ),
        (&["path/a", "path/b", "path/c"], &["path/b"], false, true),
        (
            &["path/a", "path/b", "path/c"],
            &["path/c", "path/b"],
            false,
            true,
        ),
        (
            &["path/a", "path/b", "path/c"],
            &["path/c", "path/b", "path/a"],
            false,
            true,
        ),
        (
            &["path/a", "path/b", "path/c"],
            &["path/c", "path/b", "path/d", "path/a"],
            false,
            false,
        ),
        (&[], &[], false, false),
        (&["\\!file"], &["!file"], false, true),
        (
            &["escape\\\\backslash"],
            &["escape\\backslash"],
            false,
            true,
        ),
        (&[".yml"], &["fyml"], true, false),
        (&["feature/*"], &["feature/my-branch"], false, true),
        (&["feature/*"], &["feature/your-branch"], false, true),
        (&["feature/**"], &["feature/beta-a/my-branch"], false, true),
        (&["feature/**"], &["feature/beta-a/my-branch"], false, true),
        (&["feature/**"], &["feature/mona/the/octocat"], false, true),
        (
            &["main", "releases/mona-the-octocat"],
            &["main"],
            false,
            true,
        ),
        (
            &["main", "releases/mona-the-octocat"],
            &["releases/mona-the-octocat"],
            false,
            true,
        ),
        (&["*"], &["main"], false, true),
        (&["*"], &["releases"], false, true),
        (&["**"], &["all/the/branches"], false, true),
        (&["**"], &["every/tag"], false, true),
        (&["*feature"], &["mona-feature"], false, true),
        (&["*feature"], &["feature"], false, true),
        (&["*feature"], &["ver-10-feature"], false, true),
        (&["v2*"], &["v2"], false, true),
        (&["v2*"], &["v2.0"], false, true),
        (&["v2*"], &["v2.9"], false, true),
        (&["v[12].[0-9]+.[0-9]+"], &["v1.10.1"], false, true),
        (&["v[12].[0-9]+.[0-9]+"], &["v2.0.0"], false, true),
        (&["*"], &["README.md"], false, true),
        (&["*"], &["server.rb"], false, true),
        (&["*.jsx?"], &["page.js"], false, true),
        (&["*.jsx?"], &["page.jsx"], false, true),
        (&["**"], &["all/the/files.md"], false, true),
        (&["*.js"], &["app.js"], false, true),
        (&["*.js"], &["index.js"], false, true),
        (&["**.js"], &["index.js"], false, true),
        (&["**.js"], &["js/index.js"], false, true),
        (&["**.js"], &["src/js/app.js"], false, true),
        (&["docs/*"], &["docs/README.md"], false, true),
        (&["docs/*"], &["docs/file.txt"], false, true),
        (&["docs/**"], &["docs/README.md"], false, true),
        (&["docs/**"], &["docs/mona/octocat.txt"], false, true),
        (&["docs/**/*.md"], &["docs/README.md"], false, true),
        (
            &["docs/**/*.md"],
            &["docs/mona/hello-world.md"],
            false,
            true,
        ),
        (&["docs/**/*.md"], &["docs/a/markdown/file.md"], false, true),
        (&["**/docs/**"], &["docs/hello.md"], false, true),
        (&["**/docs/**"], &["dir/docs/my-file.txt"], false, true),
        (&["**/docs/**"], &["space/docs/plan/space.doc"], false, true),
        (&["**/README.md"], &["README.md"], false, true),
        (&["**/README.md"], &["js/README.md"], false, true),
        (&["**/*src/**"], &["a/src/app.js"], false, true),
        (&["**/*src/**"], &["my-src/code/js/app.js"], false, true),
        (&["**/*-post.md"], &["my-post.md"], false, true),
        (&["**/*-post.md"], &["path/their-post.md"], false, true),
        (&["**/migrate-*.sql"], &["migrate-10909.sql"], false, true),
        (&["**/migrate-*.sql"], &["db/migrate-v1.0.sql"], false, true),
        (
            &["**/migrate-*.sql"],
            &["db/sept/migrate-v1.sql"],
            false,
            true,
        ),
        (&["*.md", "!README.md"], &["hello.md"], false, true),
        (&["*.md", "!README.md"], &["README.md"], true, true),
        (&["*.md", "!README.md"], &["docs/hello.md"], true, true),
        (
            &["*.md", "!README.md", "README*"],
            &["hello.md"],
            false,
            true,
        ),
        (
            &["*.md", "!README.md", "README*"],
            &["README.md"],
            false,
            true,
        ),
        (
            &["*.md", "!README.md", "README*"],
            &["README.doc"],
            false,
            true,
        ),
    ];

    for (index, &(patterns, inputs, skip_result, filter_result)) in cases.iter().enumerate() {
        let compiled = compile_patterns(patterns.iter().copied())
            .unwrap_or_else(|error| panic!("case {}: {error}", index + 1));
        let input: Vec<String> = inputs.iter().map(|item| (*item).to_owned()).collect();
        let trace = EmptyTraceWriter;
        assert_eq!(
            skip(&compiled, &input, &trace),
            skip_result,
            "case {} skip patterns={patterns:?} inputs={inputs:?}",
            index + 1
        );
        assert_eq!(
            filter(&compiled, &input, &trace),
            filter_result,
            "case {} filter patterns={patterns:?} inputs={inputs:?}",
            index + 1
        );
    }
}

// Exact regex strings captured from the Go oracle probe for
// PatternToRegex, including Go's QuoteMeta character set.
#[test]
fn pattern_to_regex_matches_go_probe_outputs() {
    let cases = [
        ("*.md", "^[^/]*\\.md$"),
        ("docs/**/*.md", "^docs/(.+/)?[^/]*\\.md$"),
        ("**/docs/**", "^(.+/)?docs/.*$"),
        ("v[12].[0-9]+.[0-9]+", "^v[12]\\.[0-9]+\\.[0-9]+$"),
        ("\\!file", "^!file$"),
        ("a/b?c", "^a/b?c$"),
        ("?ab", "^\\?ab$"),
        ("+ab", "^\\+ab$"),
        ("a.b(c)$", "^a\\.b\\(c\\)\\$$"),
        ("escape\\\\backslash", "^escape\\\\backslash$"),
        ("", "^$"),
    ];
    for (pattern, expected) in cases {
        assert_eq!(
            pattern_to_regex(pattern).unwrap_or_else(|error| panic!("{pattern}: {error}")),
            expected,
            "pattern {pattern:?}"
        );
    }
}

#[test]
fn pattern_errors_match_go_probe_messages_and_sort_positions() {
    let cases = [
        (
            "[]",
            "invalid Pattern '[]': Position: 1 Error: Unexpected empty brackets '[]'",
        ),
        (
            "[a",
            "invalid Pattern '[a': Position: 2 Error: Missing closing bracket ']' after '['",
        ),
        (
            "[z-a]",
            "invalid Pattern '[z-a]': Position: 2 Error: Ranges can only include a-z, A-Z, A-z, and 0-9",
        ),
        (
            "[!]",
            "invalid Pattern '[!]': Position: 1 Error: Ranges can only include a-z, A-Z and 0-9",
        ),
        (
            "abc\\",
            "invalid Pattern 'abc\\': Position: 3 Error: Missing symbol after \\",
        ),
        (
            "[]abc\\",
            "invalid Pattern '[]abc\\': Position: 1 Error: Unexpected empty brackets '[]', Position: 5 Error: Missing symbol after \\",
        ),
        (
            "[z-a][b-a]",
            "invalid Pattern '[z-a][b-a]': Position: 2 Error: Ranges can only include a-z, A-Z, A-z, and 0-9, Position: 7 Error: Ranges can only include a-z, A-Z, A-z, and 0-9",
        ),
        (
            "[-a]",
            "invalid Pattern '[-a]': Position: 1 Error: Invalid range",
        ),
    ];
    for (pattern, expected) in cases {
        let error = pattern_to_regex(pattern).expect_err("pattern must fail");
        assert_eq!(error.to_string(), expected, "pattern {pattern:?}");
        assert!(matches!(error, PatternError::InvalidPattern { .. }));
    }

    let compile_error = compile_pattern("![]").expect_err("negative pattern keeps failing body");
    assert_eq!(
        compile_error.to_string(),
        "invalid Pattern '[]': Position: 1 Error: Unexpected empty brackets '[]'"
    );
    let compile_patterns_error =
        compile_patterns(["*.md", "[a"]).expect_err("second pattern fails");
    assert_eq!(
        compile_patterns_error.to_string(),
        "invalid Pattern '[a': Position: 2 Error: Missing closing bracket ']' after '['"
    );
}

#[test]
fn compile_pattern_exposes_negation_and_matching() {
    let positive = compile_pattern("docs/**").expect("positive pattern");
    assert_eq!(positive.pattern, "docs/**");
    assert!(!positive.negative);
    assert!(positive.regex.is_match("docs/a/b.md"));
    assert!(!positive.regex.is_match("src/docs/a.md"));

    let negative = compile_pattern("!docs/**").expect("negative pattern");
    assert_eq!(negative.pattern, "docs/**");
    assert!(negative.negative);
    assert!(negative.regex.is_match("docs/a/b.md"));

    let double_bang = compile_pattern("!!a").expect("double bang");
    assert_eq!(double_bang.pattern, "!a");
    assert!(double_bang.negative);
    assert!(double_bang.regex.is_match("!a"));

    let empty = compile_pattern("!").expect("bare bang");
    assert_eq!(empty.pattern, "");
    assert!(empty.negative);
    assert!(empty.regex.is_match(""));
    assert!(!empty.regex.is_match("x"));
}

struct CollectorTrace {
    lines: RefCell<Vec<String>>,
}

impl CollectorTrace {
    fn new() -> Self {
        Self {
            lines: RefCell::new(Vec::new()),
        }
    }

    fn lines(&self) -> Vec<String> {
        self.lines.borrow().clone()
    }
}

impl TraceWriter for CollectorTrace {
    fn info(&self, message: &str) {
        self.lines.borrow_mut().push(message.to_owned());
    }
}

#[test]
fn skip_and_filter_emit_go_trace_messages() {
    let compiled = compile_patterns(["*.md", "!README.md"]).expect("patterns");
    let readme = vec!["README.md".to_owned()];
    let trace = CollectorTrace::new();
    assert!(skip(&compiled, &readme, &trace));
    assert_eq!(
        trace.lines(),
        vec![
            "README.md included by pattern *.md".to_owned(),
            "README.md excluded by pattern README.md".to_owned(),
        ]
    );

    let trace = CollectorTrace::new();
    assert!(filter(&compiled, &readme, &trace));
    assert_eq!(
        trace.lines(),
        vec!["README.md ignored by pattern *.md".to_owned()]
    );

    let hello = vec!["hello.md".to_owned()];
    let trace = CollectorTrace::new();
    assert!(!skip(&compiled, &hello, &trace));
    assert_eq!(
        trace.lines(),
        vec!["hello.md included by pattern *.md".to_owned()]
    );

    let trace = CollectorTrace::new();
    assert!(filter(&compiled, &hello, &trace));
    assert_eq!(
        trace.lines(),
        vec!["hello.md ignored by pattern *.md".to_owned()]
    );

    // A negative pattern in Filter matches when the regex does NOT match.
    let filter_mixed = compile_patterns(["*.md", "!README.md", "README*"]).expect("patterns");
    let readme_doc = vec!["README.doc".to_owned()];
    let trace = CollectorTrace::new();
    assert!(filter(&filter_mixed, &readme_doc, &trace));
    assert_eq!(
        trace.lines(),
        vec!["README.doc ignored by pattern README.md".to_owned()]
    );
    let trace = CollectorTrace::new();
    assert!(!skip(&filter_mixed, &readme_doc, &trace));
    assert_eq!(
        trace.lines(),
        vec!["README.doc included by pattern README*".to_owned()]
    );
}

#[test]
fn skip_and_filter_empty_sequence_and_empty_input_match_go() {
    let trace = CollectorTrace::new();
    assert!(!skip(&[], &[], &trace));
    assert!(!filter(&[], &[], &trace));
    assert!(!skip(&[], &["a".to_owned()], &trace));
    assert!(!filter(&[], &["a".to_owned()], &trace));

    let compiled = compile_patterns(["*"]).expect("pattern");
    assert!(skip(&compiled, &[], &trace));
    assert!(filter(&compiled, &[], &trace));
    assert!(trace.lines().is_empty());
}

#[test]
fn negative_only_pattern_behaves_like_go() {
    let compiled = compile_patterns(["!*.md"]).expect("negative");
    let inputs = vec!["a.md".to_owned()];
    let trace = CollectorTrace::new();
    assert!(skip(&compiled, &inputs, &trace));
    assert_eq!(
        trace.lines(),
        vec!["a.md excluded by pattern *.md".to_owned()]
    );

    let trace = CollectorTrace::new();
    assert!(!filter(&compiled, &inputs, &trace));
    // Filter's negative condition is `match == !negative` (false == false),
    // so a matching path is not "ignored" and breaks nothing.
    assert!(trace.lines().is_empty());

    let non_matching = vec!["a.txt".to_owned()];
    let trace = CollectorTrace::new();
    assert!(filter(&compiled, &non_matching, &trace));
    assert_eq!(
        trace.lines(),
        vec!["a.txt ignored by pattern *.md".to_owned()]
    );
}
