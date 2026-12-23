//! Parser, lexer, and AST API coverage beyond the ported Go tables.
//!
//! These tests pin operator precedence and associativity, string and number
//! literal rules, `${{`/`}}` handling, syntax-error positions and messages,
//! and the AST query helpers consumed by S05 schema validation.

use act_expr::{
    CompareOp, Expr, ExprKind, LiteralKind, LogicalOp, ParseError, Position, parse_expression,
    parse_expression_prefix,
};

fn parse(input: &str) -> Expr {
    parse_expression(input).unwrap_or_else(|err| panic!("expected {input:?} to parse, got {err}"))
}

fn parse_err(input: &str) -> ParseError {
    match parse_expression(input) {
        Ok(expr) => panic!("expected {input:?} to fail, parsed {expr:?}"),
        Err(err) => err,
    }
}

#[test]
fn literals_and_escapes() {
    assert_eq!(
        parse("'it''s foo'"),
        Expr::String {
            value: "it's foo".to_string(),
            span: Position::START,
        }
    );
    assert_eq!(
        parse("''"),
        Expr::String {
            value: String::new(),
            span: Position::START,
        }
    );
    assert_eq!(
        parse("'a''b''c'"),
        Expr::String {
            value: "a'b'c".to_string(),
            span: Position::START,
        }
    );
    assert_eq!(
        parse("null"),
        Expr::Null {
            span: Position::START
        }
    );
    assert_eq!(
        parse("true"),
        Expr::Bool {
            value: true,
            span: Position::START
        }
    );
    assert_eq!(
        parse("false"),
        Expr::Bool {
            value: false,
            span: Position::START
        }
    );
}

#[test]
fn keywords_are_case_sensitive() {
    // actionlint only treats lowercase true/false/null as literals; other
    // spellings are variable names, lowercased in the AST.
    assert_eq!(
        parse("TRUE"),
        Expr::Variable {
            name: "true".to_string(),
            span: Position::START,
        }
    );
    assert_eq!(parse("NULL").kind(), ExprKind::Variable);
    assert_eq!(
        parse("False"),
        Expr::Variable {
            name: "false".to_string(),
            span: Position::START,
        }
    );
}

#[test]
fn number_literal_formats() {
    assert_eq!(
        parse("123"),
        Expr::Int {
            value: 123,
            span: Position::START
        }
    );
    assert_eq!(
        parse("0xff"),
        Expr::Int {
            value: 255,
            span: Position::START
        }
    );
    assert_eq!(
        parse("-0x10"),
        Expr::Int {
            value: -16,
            span: Position::START
        }
    );
    assert_eq!(
        parse("0x7fffffff"),
        Expr::Int {
            value: 2_147_483_647,
            span: Position::START
        }
    );
    assert_eq!(
        parse("-2147483648"),
        Expr::Int {
            value: -2_147_483_648,
            span: Position::START
        }
    );
    assert_eq!(parse("-9.7").kind(), ExprKind::Float);
    assert_eq!(
        parse("-2.99e-2"),
        Expr::Float {
            value: -2.99e-2,
            span: Position::START
        }
    );
    assert_eq!(parse("1E2").kind(), ExprKind::Float);

    assert_eq!(
        parse_err("2147483648").message(),
        "parsing invalid integer literal \"2147483648\": strconv.ParseInt: parsing \"2147483648\": value out of range"
    );
    assert_eq!(
        parse_err("-2147483649").message(),
        "parsing invalid integer literal \"-2147483649\": strconv.ParseInt: parsing \"-2147483649\": value out of range"
    );
    assert_eq!(
        parse_err("1e400").message(),
        "parsing invalid float literal \"1e400\": strconv.ParseFloat: parsing \"1e400\": value out of range"
    );
    // actionlint rejects leading plus and exponent plus signs.
    assert!(
        parse_err("1e+2")
            .message()
            .starts_with("got unexpected character '+' while lexing exponent part of float number")
    );
    assert!(
        parse_err("1.")
            .message()
            .starts_with("got unexpected character '}' while lexing fraction part of float number")
    );
    assert!(
        parse_err("01")
            .message()
            .starts_with("got unexpected character '1' while lexing character following number 0")
    );
    // A single leading zero is allowed in a hex literal but not two.
    assert!(parse_err("0x00").message().starts_with(
        "got unexpected character '0' while lexing character following hex integer 0x0"
    ));
    assert_eq!(parse("0x0").kind(), ExprKind::Int);
}

#[test]
fn operator_precedence_and_associativity() {
    // && binds tighter than ||.
    let expr = parse("true || false && false");
    let Expr::Logical {
        op: LogicalOp::Or,
        left,
        right,
    } = expr
    else {
        panic!("expected || at the root");
    };
    assert!(matches!(*left, Expr::Bool { value: true, .. }));
    assert!(matches!(
        *right,
        Expr::Logical {
            op: LogicalOp::And,
            ..
        }
    ));

    // || is right-associative: a || (b || c).
    let expr = parse("a || b || c");
    let Expr::Logical {
        op: LogicalOp::Or,
        right,
        ..
    } = expr
    else {
        panic!("expected || at the root");
    };
    assert!(matches!(
        *right,
        Expr::Logical {
            op: LogicalOp::Or,
            ..
        }
    ));

    let expr = parse("a && b || c");
    assert!(matches!(
        expr,
        Expr::Logical {
            op: LogicalOp::Or,
            ..
        }
    ));
    let Expr::Logical { left, .. } = expr else {
        unreachable!();
    };
    assert!(matches!(
        *left,
        Expr::Logical {
            op: LogicalOp::And,
            ..
        }
    ));

    // Comparisons are right-associative: 1 < (2 == true).
    let expr = parse("1 < 2 == true");
    let Expr::Compare {
        op: CompareOp::Less,
        right,
        ..
    } = expr
    else {
        panic!("expected < at the root");
    };
    assert!(matches!(
        *right,
        Expr::Compare {
            op: CompareOp::Eq,
            ..
        }
    ));

    // Prefix ! binds tighter than comparison.
    let expr = parse("!true == false");
    let Expr::Compare {
        op: CompareOp::Eq,
        left,
        ..
    } = expr
    else {
        panic!("expected == at the root");
    };
    assert!(matches!(*left, Expr::Not { .. }));

    // ! is right-associative with itself.
    let expr = parse("!!true");
    let Expr::Not { operand, .. } = expr else {
        panic!("expected nested !");
    };
    assert!(matches!(*operand, Expr::Not { .. }));
}

#[test]
fn postfix_chains_and_function_calls() {
    let expr = parse("github.event.commits[0].author.username");
    assert_eq!(expr.kind(), ExprKind::ObjectDeref);
    // First token position is preserved through dereferences.
    assert_eq!(expr.span(), Position::START);

    let expr = parse("a.b[0].c");
    assert!(matches!(expr, Expr::ObjectDeref { .. }));

    let expr = parse("github.event.commits.*.author");
    assert!(matches!(expr, Expr::ObjectDeref { .. }));
    let Expr::ObjectDeref { receiver, property } = expr else {
        unreachable!();
    };
    assert_eq!(property, "author");
    assert!(matches!(*receiver, Expr::ArrayDeref { .. }));

    let expr = parse("contains(format('{0}', github.actor), 'x')");
    let Expr::FuncCall { callee, args, .. } = expr else {
        panic!("expected function call");
    };
    assert_eq!(callee, "contains");
    assert_eq!(args.len(), 2);
    assert!(matches!(args[0], Expr::FuncCall { .. }));

    // Index expressions accept any logical-or expression.
    let expr = parse("a[b || c]");
    let Expr::IndexAccess { index, .. } = expr else {
        panic!("expected index access");
    };
    assert!(matches!(
        *index,
        Expr::Logical {
            op: LogicalOp::Or,
            ..
        }
    ));

    // Empty argument list.
    let expr = parse("success()");
    let Expr::FuncCall { callee, args, .. } = expr else {
        panic!("expected call");
    };
    assert_eq!(callee, "success");
    assert!(args.is_empty());
}

#[test]
fn dollar_brace_prefix_and_terminator() {
    let bare = parse("github.action");
    assert_eq!(parse("${{github.action }}"), bare);
    // Whitespace after the stripped prefix shifts spans but not the shape.
    let spaced = parse("${{ github.action }}");
    assert_eq!(spaced.kind(), bare.kind());
    assert_eq!(spaced.variables()[0].name, "github");

    // Text after the first `}}` is ignored, as in Go Evaluate.
    assert_eq!(parse("github.action }} trailing text"), bare);

    // A `}}` inside a string literal does not end the expression.
    let (expr, consumed) =
        parse_expression_prefix("format('x}}y') }} trailing").expect("prefix parses");
    assert!(matches!(
        expr,
        Expr::FuncCall {
            ref callee,
            ..
        } if callee == "format"
    ));
    // "format('x}}y') }}" is 17 bytes; " trailing" is left untouched.
    assert_eq!(consumed, 17);

    let (expr, consumed) = parse_expression_prefix(" ab.c }} tail").expect("prefix parses");
    assert_eq!(consumed, 8);
    assert!(matches!(expr, Expr::ObjectDeref { .. }));

    // Without a `}}` terminator the lexer hits EOF like actionlint.
    let err = parse_expression_prefix("true").unwrap_err();
    assert_eq!(err.message(), "unexpected EOF while lexing expression");
    assert_eq!(err.offset(), 4);
}

#[test]
fn empty_and_malformed_inputs_report_structured_errors() {
    let err = parse_err("");
    assert_eq!(
        err.message(),
        "unexpected end of input while parsing variable access, function call, null, bool, int, float or string. expecting \"IDENT\", \"(\", \"INTEGER\", \"FLOAT\", \"STRING\""
    );
    assert_eq!(err.offset(), 0);
    assert_eq!(err.line(), 1);
    assert_eq!(err.column(), 1);
    assert_eq!(err.to_string(), format!("1:1:0: {}", err.message()));

    let err = parse_err("${{");
    assert_eq!(err.message(), parse_err("").message());

    let err = parse_err("(");
    assert_eq!(
        err.message(),
        "unexpected end of input while parsing variable access, function call, null, bool, int, float or string. expecting \"IDENT\", \"(\", \"INTEGER\", \"FLOAT\", \"STRING\""
    );

    let err = parse_err("(1");
    assert_eq!(
        err.message(),
        "unexpected end of input while parsing closing ')' of nested expression (...). expecting \")\""
    );

    let err = parse_err("a[1");
    assert_eq!(
        err.message(),
        "unexpected end of input while parsing closing bracket ']' for index access. expecting \"]\""
    );

    let err = parse_err("a.");
    assert_eq!(
        err.message(),
        "unexpected end of input while parsing object property dereference like 'a.b' or array element dereference like 'a.*'. expecting \"IDENT\", \"*\""
    );

    let err = parse_err("true false");
    assert_eq!(
        err.message(),
        "parser did not reach end of input after parsing the expression. 1 remaining token(s) in the input: \"IDENT\""
    );

    let err = parse_err("1 2 3");
    assert_eq!(
        err.message(),
        "parser did not reach end of input after parsing the expression. 2 remaining token(s) in the input: \"INTEGER\", \"INTEGER\""
    );

    let err = parse_err(")");
    assert_eq!(
        err.message(),
        "unexpected token \")\" while parsing variable access, function call, null, bool, int, float or string. expecting \"IDENT\", \"(\", \"INTEGER\", \"FLOAT\", \"STRING\""
    );

    let err = parse_err("1 + 2");
    assert!(
        err.message()
            .starts_with("got unexpected character '+' while lexing expression, expecting ")
    );
    // "  1 + 2": '+' is at byte offset 4, line 1, column 5.
    let err = parse_err("  1 + 2");
    assert_eq!(err.offset(), 4);
    assert_eq!(err.line(), 1);
    assert_eq!(err.column(), 5);

    let err = parse_err("true\n+");
    assert_eq!(err.line(), 2);
    assert_eq!(err.column(), 1);

    let err = parse_err("\"double\"");
    assert!(err.message().contains(
        "do you mean string literals? only single quotes are available for string delimiter"
    ));

    let err = parse_err("'unterminated");
    assert_eq!(
        err.message(),
        "got unexpected EOF while lexing end of string literal, expecting '''"
    );

    let err = parse_err("a & b");
    assert_eq!(
        err.message(),
        "got unexpected character ' ' while lexing && operator, expecting '&'"
    );

    let err = parse_err("a = b");
    assert_eq!(
        err.message(),
        "got unexpected character ' ' while lexing == operator, expecting '='"
    );

    // `Evaluate` appends `}}`, so a single brace followed by a space still
    // completes the terminator.
    assert_eq!(
        parse("true }"),
        Expr::Bool {
            value: true,
            span: Position::START,
        }
    );
    // A prefix parse requires the source to supply both braces itself.
    let err = parse_expression_prefix("true }").unwrap_err();
    assert_eq!(
        err.message(),
        "got unexpected EOF while lexing end marker }}, expecting '}'"
    );
}

#[test]
fn malformed_inputs_never_panic() {
    for input in [
        "",
        " ",
        "${{",
        "}}}",
        "}}",
        "!(",
        "a[",
        "a]",
        "'",
        "''''",
        "a..b",
        "a.*",
        "a.*.",
        "format(",
        "format(,)",
        "format(1,)",
        "1e",
        "1e-",
        "-",
        "--1",
        "0x",
        "0x-1",
        "!",
        "||",
        "&&",
        "a ||",
        "a &&",
        "a <",
        "a ==",
        "中文",
        "a.中文",
        "a[中文]",
    ] {
        let _ = parse_expression(input);
        let _ = parse_expression_prefix(input);
    }
}

#[test]
fn ast_query_helpers_for_schema_validation() {
    let expr = parse("contains(format('{0}', github.actor), 'x') || startsWith(env.X, 'y')");

    let calls = expr.function_calls();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0].callee, "contains");
    assert_eq!(calls[0].arg_count, 2);
    assert_eq!(calls[1].callee, "format");
    assert_eq!(calls[1].arg_count, 2);
    assert_eq!(calls[2].callee, "startsWith");
    assert_eq!(calls[2].arg_count, 2);

    let variables = expr.variables();
    let names: Vec<&str> = variables.iter().map(|v| v.name).collect();
    assert_eq!(names, vec!["github", "env"]);
    assert_eq!(
        variables[0].span,
        Position {
            offset: 23,
            line: 1,
            column: 24,
        }
    );

    // Callee spelling is preserved; variables are lowercased.
    let uppercase = parse("Contains(1, 2) && GITHUB.ACTION == 'push'");
    let calls = uppercase.function_calls();
    assert_eq!(calls[0].callee, "Contains");
    assert_eq!(calls[0].arg_count, 2);
    let variable_expr = parse("GITHUB.ACTION == 'push'");
    let names: Vec<&str> = variable_expr.variables().iter().map(|v| v.name).collect();
    assert_eq!(names, vec!["github"]);

    // Top-level literal kinds used by schema.checkSingleExpression.
    assert_eq!(parse("1").literal_kind(), Some(LiteralKind::Int));
    assert_eq!(parse("1.5").literal_kind(), Some(LiteralKind::Float));
    assert_eq!(parse("'x'").literal_kind(), Some(LiteralKind::String));
    assert_eq!(parse("(42)").literal_kind(), Some(LiteralKind::Int));
    assert_eq!(parse("true").literal_kind(), None);
    assert_eq!(parse("contains('a', 'b')").literal_kind(), None);
}

#[test]
fn visit_order_matches_actionlint() {
    // IndexAccess visits the index before the operand (actionlint comment:
    // needed for UntrustedInputChecker).
    let mut visiting = Vec::new();
    parse("a[b]").visit(&mut |node, entering| {
        if entering && let Expr::Variable { name, .. } = node {
            visiting.push(name.clone());
        }
    });
    assert_eq!(visiting, vec!["b", "a"]);

    // Enter and exit calls pair up for every node.
    let expr = parse("contains(a.b[0], c) && !d");
    let mut enters = 0;
    let mut exits = 0;
    expr.visit(&mut |_, entering| {
        if entering {
            enters += 1;
        } else {
            exits += 1;
        }
    });
    assert_eq!(enters, exits);
    assert!(enters > 4);
}

#[test]
fn spans_and_kinds() {
    let expr = parse("  github.actor");
    assert_eq!(expr.kind(), ExprKind::ObjectDeref);
    assert_eq!(
        expr.span(),
        Position {
            offset: 2,
            line: 1,
            column: 3,
        }
    );

    let expr = parse("1");
    assert_eq!(expr.kind(), ExprKind::Int);
    assert_eq!(parse("1.5").kind(), ExprKind::Float);
    assert_eq!(parse("'s'").kind(), ExprKind::String);
}
