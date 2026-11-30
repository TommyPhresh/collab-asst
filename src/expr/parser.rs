//! Parser: turns tokens to [`ExprAST`]
//!
//! Grammar in reverse-precedence order:
//! ```text
//! expr := postfix (('+' | '-') postfix)*
//! postfix := primary ('.' IDENT)*
//! primary := IDENT '(' args? ')'
//!          | IDENT | DURATION | TIME
//!          | '(' expr ')'
//! args := expr (',' expr)* ','?
//! ```
//! Binary operators go through a small Pratt loop (`expr_bp`),
//! so adding `*` or comparisons later means only adding an entry.

use std::fmt;
use thiserror::Error;

use super::ast::{BinOp, ExprAST, ExprKind};
use super::lexer::{lex, LexError, Span, Token, TokenKind};

/// Deepest allowable nesting of parentheses.
pub const MAX_DEPTH: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ParseError {
    #[error(transparent)]
    Lex(#[from] LexError),
    #[error("expected {expected}, found {found}")]
    Unexpected {
        expected: Expected,
        found: TokenKind,
        span: Span,
    },
    #[error("only names can be called")]
    NotCallable { span: Span },
    #[error("expression nested deeper than {MAX_DEPTH} levels")]
    TooDeep { span: Span },
}

impl ParseError {
    pub fn span(&self) -> Span {
        match self {
            ParseError::Lex(e) => e.span(),
            ParseError::Unexpected { span, .. }
            | ParseError::NotCallable { span }
            | ParseError::TooDeep { span } => span.clone(),
        }
    }
}

/// What the parser was looking for when it failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Expected {
    Operand,
    FieldName,
    CloseParen,
    ArgSeparator,
    OperatorOrEnd,
}

impl fmt::Display for Expected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Expected::Operand => "a name, duration, time, or `(`",
            Expected::FieldName => "a field name after `.`",
            Expected::CloseParen => "`)`",
            Expected::ArgSeparator => "`,` or `)`",
            Expected::OperatorOrEnd => "`+`, `-`, `.`, or end of expression",
        })
    }
}

/// Lex and parse a complete expression.
pub fn parse(src: &str) -> Result<ExprAST, ParseError> {
    let tokens = lex(src)?;
    let mut p = Parser { tokens, pos: 0, depth: 0 };
    let e = p.expr_bp(0)?;
    match p.peek().kind {
        TokenKind::Eof => Ok(e),
        _ => Err(p.unexpected(Expected::OperatorOrEnd)),
    }
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    depth: usize,
}

impl Parser {
    fn peek(&self) -> &Token {
        &self.tokens[self.pos]
    }

    fn bump(&mut self) -> Token {
        let t = self.tokens[self.pos].clone();
        if t.kind != TokenKind::Eof {
            self.pos += 1;
        }
        t
    }

    fn consume(&mut self, kind: &TokenKind) -> Option<Token> {
        (&self.peek().kind == kind).then(|| self.bump())
    }

    fn unexpected(&self, expected: Expected) -> ParseError {
        let t = self.peek();
        ParseError::Unexpected { expected, found: t.kind.clone(), span: t.span.clone() }
    }

    fn enter(&mut self, span: &Span) -> Result<(), ParseError> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(ParseError::TooDeep { span: span.clone() });
        }
        Ok(())
    }

    fn leave(&mut self) {
        self.depth -= 1;
    }

    /// Pratt loop to parse operators whose left binding power is above `min_bp`.
    fn expr_bp(&mut self, min_bp: u8) -> Result<ExprAST, ParseError> {
        let mut lhs = self.postfix()?;
        while let Some((op,l_bp,r_bp)) = infix(&self.peek().kind) {
            if l_bp < min_bp {
                break;
            }
            self.bump();
            let rhs = self.expr_bp(r_bp)?;
            let span = lhs.span.start..rhs.span.end;
            lhs = ExprAST {
                kind: ExprKind::Binary { op, lhs: Box::new(lhs), rhs: Box::new(rhs) },
                span,
            };
        }
        Ok(lhs)
    }

    fn postfix(&mut self) -> Result<ExprAST, ParseError> {
        let mut e = self.primary()?;
        loop {
            match self.peek().kind {
                TokenKind::Dot => {
                    self.bump();
                    if !matches!(self.peek().kind, TokenKind::Ident(_)) {
                        return Err(self.unexpected(Expected::FieldName));
                    }
                    let t = self.bump();
                    let TokenKind::Ident(name) = t.kind else { unreachable!("checked above") };
                    let span = e.span.start..t.span.end;
                    e = ExprAST {
                        kind: ExprKind::Field { base: Box::new(e), name, name_span: t.span },
                        span,
                    };
                }
                TokenKind::LParen => {
                    return Err(ParseError::NotCallable { span: e.span.start..self.peek().span.end });
                }
                _ => return Ok(e),
            }
        }
    }

    fn primary(&mut self) -> Result<ExprAST, ParseError> {
        if !matches!(
            self.peek().kind,
            TokenKind::Duration(_) | TokenKind::Time(_) | TokenKind::Ident(_) | TokenKind::LParen
        ) {
            return Err(self.unexpected(Expected::Operand));
        }
        let t = self.bump();
        let kind = match t.kind {
            TokenKind::Duration(d) => ExprKind::Duration(d),
            TokenKind::Time(tm) => ExprKind::Time(tm),
            TokenKind::Ident(name) => {
                if self.peek().kind == TokenKind::LParen {
                    return self.call(name, t.span);
                }
                ExprKind::Var(name)
            }
            TokenKind::LParen => {
                self.enter(&t.span)?;
                let mut inner = self.expr_bp(0)?;
                let close = self.consume(&TokenKind::RParen).ok_or_else(|| self.unexpected(Expected::CloseParen))?;
                self.leave();
                inner.span = t.span.start..close.span.end;
                return Ok(inner);
            }
            _ => unreachable!("checked above"),
        };
        Ok(ExprAST { kind, span: t.span })
    }

    fn call(&mut self, name: String, name_span: Span) -> Result<ExprAST, ParseError> {
        let open = self.bump();
        self.enter(&open.span)?;
        let mut args = Vec::new();
        let close = loop {
            if let Some(close) = self.consume(&TokenKind::RParen) {
                break close;
            }
            args.push(self.expr_bp(0)?);
            if self.consume(&TokenKind::Comma).is_none() {
                break self.consume(&TokenKind::RParen).ok_or_else(|| self.unexpected(Expected::ArgSeparator))?;
            }
        };
        self.leave();
        Ok(ExprAST {
            span: name_span.start..close.span.end,
            kind: ExprKind::Call { name, name_span, args },
        })
    }
}

fn infix(kind: &TokenKind) -> Option<(BinOp, u8, u8)> {
    match kind {
        TokenKind::Plus => Some((BinOp::Add, 1, 2)),
        TokenKind::Minus => Some((BinOp::Sub, 1, 2)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(src: &str) -> String {
        parse(src).unwrap_or_else(|e| panic!("{src:?}: {e}")).to_string()
    }

    fn err(src: &str) -> ParseError {
        parse(src).expect_err(src)
    }

    #[test]
    fn real_expressions() {
        assert_eq!(
            p("first_commitment - prep.max - commute(mode).max"),
            "first_commitment - prep.max - commute(mode).max"
        );
        assert_eq!(p("wake_at - target"), "wake_at - target");
        assert_eq!(p("bedtime"), "bedtime");
    }

    #[test]
    fn left_associative() {
        let e = parse("a - b - c").unwrap();
        let ExprKind::Binary { op: BinOp::Sub, lhs, rhs } = &e.kind else { panic!() };
        assert!(matches!(lhs.kind, ExprKind::Binary { op: BinOp::Sub, .. }), "(a - b) - c");
        assert!(matches!(&rhs.kind, ExprKind::Var(n) if n == "c"));
    }

    #[test]
    fn parentheses() {
        assert_eq!(p("a - (b - c)"), "a - (b - c)");
        assert_eq!(p("(a - b) - c"), "a - b - c");
        assert_eq!(p("((a))"), "a");
        assert_eq!(p("(a + b).max"), "(a + b).max");
    }

    #[test]
    fn calls() {
        assert_eq!(p("f()"), "f()");
        assert_eq!(p("f(a,b)"), "f(a, b)");
        assert_eq!(p("f(a, b,)"), "f(a, b)");
        assert_eq!(p("f(g(x).y, 8h - 1h)"), "f(g(x).y, 8h - 1h)");
        assert_eq!(p("commute(mode).max.min"), "commute(mode).max.min");
    }

    #[test]
    fn literals() {
        assert_eq!(p("07:30 + 1h30m"), "07:30 + 1h30m");
        assert_eq!(p("90m"), "1h30m");
    }

    #[test]
    fn spans() {
        let src = "first_commitment - commute(mode).max";
        let e = parse(src).unwrap();
        assert_eq!(e.span, 0..src.len());
        let ExprKind::Binary { rhs, .. } = &e.kind else { panic!() };
        assert_eq!(&src[rhs.span.clone()], "commute(mode).max");
        let ExprKind::Field { base, name_span, .. } = &rhs.kind else { panic!() };
        assert_eq!(&src[name_span.clone()], "max");
        assert_eq!(&src[base.span.clone()], "commute(mode)");

        let src = "a - (b + c)";
        let ExprKind::Binary { rhs, .. } = parse(src).unwrap().kind else { panic!() };
        assert_eq!(&src[rhs.span.clone()], "(b + c)");
    }

    #[test]
    fn round_trip_shape() {
        for src in [
            "a - (b - c) + d",
            "f(a, (b + c).x, 07:30) - 1w2d",
            "(a + b).c.d - e(f)",
        ] {
            let e1 = parse(src).unwrap();
            let e2 = parse(&e1.to_string()).unwrap();
            assert!(e1.same_shape(&e2), "{src:?} -> {e1}");
        }
    }

    #[test]
    fn unexpected_tokens() {
        use Expected::*;
        for (src,want,at) in [
            ("", Operand, 0..0),
            ("a -", Operand, 3..3),
            ("- a", Operand, 0..1),
            ("a b", OperatorOrEnd, 2..3),
            ("a.", FieldName, 2..2),
            ("a.8h", FieldName, 2..4),
            ("(a", CloseParen, 2..2),
            ("(a b)", CloseParen, 3..4),
            ("f(a b)", ArgSeparator, 4..5),
            ("f(a", ArgSeparator, 3..3),
            ("f(,)", Operand, 2..3),
            ("a)", OperatorOrEnd, 1..2),
            ("a + + b", Operand, 4..5),
        ] {
            match err(src) {
                ParseError::Unexpected { expected, span, .. } => {
                    assert_eq!(expected, want, "{src:?}");
                    assert_eq!(span, at, "{src:?}");
                }
                other => panic!("{src:?}: {other:?}"),
            }
        }
    }

    #[test]
    fn not_callable() {
        for src in ["a.b(c)", "(f)(x)", "8h(x)"] {
            assert!(matches!(err(src), ParseError::NotCallable { .. }), "{src:?}");
        }
    }

    #[test]
    fn lex_errors_pass_through() {
        assert!(matches!(err("a * b"), ParseError::Lex(LexError::UnexpectedChar { ch: '*', .. })));
        assert_eq!(err("a - 7h30").span(), 4..8);
    }

    #[test]
    fn depth_limit() {
        let ok = format!("{}a{}", "(".repeat(MAX_DEPTH), ")".repeat(MAX_DEPTH));
        assert!(parse(&ok).is_ok());
        let deep = format!("{}a{}", "(".repeat(MAX_DEPTH + 1), ")".repeat(MAX_DEPTH + 1));
        assert!(matches!(parse(&deep), Err(ParseError::TooDeep { .. })));
        let calls = format!("{}x{}", "f(".repeat(MAX_DEPTH + 1), ")".repeat(MAX_DEPTH + 1));
        assert!(matches!(parse(&calls), Err(ParseError::TooDeep { .. })));
    }

    #[test]
    fn error_messages_read_well() {
        assert_eq!(err("a b").to_string(), "expected `+`, `-`, `.`, or end of expression, found identifier `b`");
        assert_eq!(err("(a").to_string(), "expected `)`, found end of expression");
    }

    #[test]
    fn all_real_config_expressions_parse() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("data/life.yaml");
        let life = crate::config::life::Life::load(&path).unwrap().life;
        for e in [&life.sleep.wake_at, &life.sleep.bedtime, &life.friends.nights_out.end_by] {
            parse(&e.0).unwrap_or_else(|err| panic!("{:?}: {err}", e.0));
        }
    }
}
