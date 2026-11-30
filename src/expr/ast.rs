//! Defines syntax tree for config expressions.

use std::fmt;

use super::lexer::Span;
use crate::config::units::{Duration, TimeOfDay};

/// An expression node with byte span passed thru its source
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExprAST {
    pub kind: ExprKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExprKind {
    Var(String),
    Duration(Duration),
    Time(TimeOfDay),
    Binary {
        op: BinOp,
        lhs: Box<ExprAST>,
        rhs: Box<ExprAST>,
    },
    Field {
        base: Box<ExprAST>,
        name: String,
        name_span: Span,
    },
    Call {
        name: String,
        name_span: Span,
        args: Vec<ExprAST>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
}

impl BinOp {
    pub fn symbol(self) -> &'static str {
        match self {
            BinOp::Add => "+",
            BinOp::Sub => "-",
        }
    }
}

impl ExprAST {
    pub fn same_shape(&self, other: &ExprAST) -> bool {
        use ExprKind::*;
        match (&self.kind, &other.kind) {
            (Var(a), Var(b)) => a == b,
            (Duration(a), Duration(b)) => a == b,
            (Time(a), Time(b)) => a == b,
            (Binary { op: o1, lhs: l1, rhs: r1 }, Binary { op: o2, lhs: l2, rhs: r2 }) => {
                o1 == o2 && l1.same_shape(l2) && r1.same_shape(r2)
            }
            (Field { base: b1, name: n1, .. }, Field { base: b2, name: n2, .. }) => {
                n1 == n2 && b1.same_shape(b2)
            }
            (Call { name: n1, args: a1, .. }, Call { name: n2, args: a2, .. }) => {
                n1 == n2 && a1.len() == a2.len() && a1.iter().zip(a2).all(|(x,y)| x.same_shape(y))
            }
            _ => false,
        }
    }
}

impl fmt::Display for ExprAST {
    /// Canonical form. Defined as single spaces around parens,
    /// and parens only where needed. Also result of parse.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            ExprKind::Var(n) => f.write_str(n),
            ExprKind::Duration(d) => write!(f, "{d}"),
            ExprKind::Time(t) => write!(f, "{t}"),
            ExprKind::Binary { op, lhs, rhs } => {
                write!(f, "{lhs} {} ", op.symbol())?;
                if matches!(rhs.kind, ExprKind::Binary { .. }) {
                    write!(f, "({rhs})")
                } else {
                    write!(f, "{rhs}")
                }
            }
            ExprKind::Field { base, name, .. } => {
                if matches!(base.kind, ExprKind::Binary { .. }) {
                    write!(f, "({base}).{name}")
                } else {
                    write!(f, "{base}.{name}")
                }
            }
            ExprKind::Call { name, args, .. } => {
                write!(f, "{name}(")?;
                for (i,a) in args.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{a}")?;
                }
                f.write_str(")")
            }
        }
    }
}

