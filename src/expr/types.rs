//! Type checker. Decides whether a parsed expression means anything
//! and what its return type should be.
//!
//! # Types
//!
//! | Type | Definition | Examples |
//! | --- | --- | --- |
//! | `Time` | a point in time | `07:30`, `first_commitment` |
//! | `Duration` | some length of time | `8h`, `target` |
//! | `Range` | a `{min,max}` pair of durations | `prep`, `commute(mode)` |
//! | `Mode` | a travel mode | `mode`, `bike`, `walk`, `drive` |
//!
//! # Expected Result Types
//!
//! | Expression Type | Result Type | Reason |
//! | --- | --- | --- |
//! | `Time + Duration` | `Time` | will result in some later point in time |
//! | `Duration + Time` | `Time` | same, addition is commutative |
//! | `Time - Duration` | `Time` | will result in some earlier point in time |
//! | `Time - Time` | `Duration` | gap between points in time is a number of minutes |
//! | `Duration +/- Duration` | `Duration` | sum/difference of minutes is minutes |
//! | `Range.min/.max` | `Duration` | one end of the range is a duration |
//! | `commute(Mode)` | `Range` | that mode's range of possible travel times |
//!
//! Every other expression type will result in an error, i.e. `Time + Time`,
//! `Duration - Time`, math on a `Range` without specifying `min` or `max`,
//! math on a `Mode`.
//!
//! # Keyword Definitions
//!
//! Keywords can be defined by expressions or raw values, i.e. `wake_at = first_commitment - prep.max - commute(Mode).max`.
//! [`check_definitions`] orders each keyword so each definition is checked AFTER the keywords that comprise it.
//! It checks for keyword existence/spelling, cycles (`wake_at` in `bedtime`'s definition, and then `bedtime`
//! also being in `wake_at`'s definition), and expected vs actual result type.

use std::collections::HashMap;
use std::fmt;
use thiserror::Error;

use super::ast::{BinOp, ExprAST, ExprKind};
use super::lexer::Span;
use super::parser::{parse, ParseError};
use crate::config::life::Life;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Type {
    Time,
    Duration,
    Range,
    Mode,
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Type::Time => "Time",
            Type::Duration => "Duration",
            Type::Range => "Range",
            Type::Mode => "Mode",
        })
    }
}

/// What a keyword means
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Symbol {
    Value(Type),
    Func{ params: Vec<Type>, ret: Type },
}

impl fmt::Display for Symbol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Symbol::Value(t) => write!(f, "{t}"),
            Symbol::Func { params, ret } => {
                f.write_str("fn(")?;
                for (i,p) in params.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{p}")?;
                }
                write!(f, ") -> {ret}")
            }
        }
    }
}

/// Set of keywords available for use in expressions
#[derive(Debug, Clone, Default)]
pub struct Env {
    symbols: HashMap<String, Symbol>,
}

impl Env {
    pub fn new() -> Self {
        Self::default()
    }

    /// Either inserts new keyword into `Env` or return its existing definition.
    pub fn define(&mut self, name: impl Into<String>, sym: Symbol) -> Option<Symbol> {
        self.symbols.insert(name.into(), sym)
    }

    pub fn get(&self, name: &str) -> Option<&Symbol> {
        self.symbols.get(name)
    }

    /// Names known to the scheduler, as well as names from `life`.
    ///
    /// | Name | Meaning |
    /// | --- | --- |
    /// | `first_commitment` | start of the day's first thing |
    /// | `mode` | day's travel mode |
    /// | `prep` | prep time in minutes |
    /// | `commute` | `fn(Mode) -> Range` |
    /// | `target` | `sleep.target` |
    /// | each commute mode | some `Mode` constant |
    ///
    /// Defined names are auto-added by [`check_definitions`].
    pub fn from_life(life: &Life) -> Self {
        let mut env = Env::new();
        for mode in life.logistics.commute.modes.keys() {
            env.define(mode.clone(), Symbol::Value(Type::Mode));
        }
        env.define("first_commitment", Symbol::Value(Type::Time));
        env.define("mode", Symbol::Value(Type::Mode));
        env.define("prep", Symbol::Value(Type::Range));
        env.define("target", Symbol::Value(Type::Duration));
        env.define("commute", Symbol::Func { params: vec![Type::Mode], ret: Type::Range });
        env
    }

    /// Defined name closest to incorrect/typo name.
    fn suggest(&self, name: &str) -> Option<String> {
        let max = (name.len() / 3).max(1);
        self.symbols
            .keys()
            .map(|k| (edit_distance(name,k), k))
            .filter(|&(d,_)| d <= max)
            .min_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)))
            .map(|(_, k)| k.clone())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{kind}")]
pub struct TypeError {
    pub kind: TypeErrorKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum TypeErrorKind {
    #[error("unknown name `{name}`{}", suggestion.as_ref().map(|s| format!(" (did you mean `{s}`?")).unwrap_or_default())]
    UnknownName { name: String, suggestion: Option<String> },
    #[error("cannot compute {lhs} {} {rhs}{}", op.symbol(), hint(*op, *lhs, *rhs))]
    BadOperands { op: BinOp, lhs: Type, rhs: Type },
    #[error("{ty} has no field `{field}`{}", if *ty == Type::Range { "(expected `min` or `max`)" } else { "" })]
    NoField { ty: Type, field: String },
    #[error("`{name}` is {ty}, not a function")]
    NotAFunction { name: String, ty: Type },
    #[error("`{name}` is a function. Try calling it as `{name}(...)`")]
    FunctionAsValue { name: String },
    #[error("`{name}` takes {expected} argument(s), got {found}")]
    Arity { name: String, expected: usize, found: usize },
    #[error("argument {} of `{name}` must be {expected}, got {found}", index + 1)]
    ArgType { name: String, index: usize, expected: Type, found: Type },
}

/// Extra guidance on operand mistakes
fn hint(op: BinOp, lhs: Type, rhs: Type) -> &'static str {
    match (op, lhs, rhs) {
        (BinOp::Add, Type::Time, Type::Time) => " (adding two times is meaningless)",
        (BinOp::Sub, Type::Duration, Type::Time) => " (a duration minus a time. try swapping the operands?)",
        (_, Type::Range, _) | (_, _, Type::Range) => " (pick an end with `.min` or `.max`)",
        _ => "",
    }
}

/// Type of `e` in `env` or the first error found
/// (which would be the first error in the innermost expression).
pub fn check(e: &ExprAST, env: &Env) -> Result<Type, TypeError> {
    let err = |kind| TypeError { kind, span: e.span.clone() };
    match &e.kind {
        ExprKind::Duration(_) => Ok(Type::Duration),
        ExprKind::Time(_) => Ok(Type::Time),
        ExprKind::Var(name) => match env.get(name) {
            Some(Symbol::Value(t)) => Ok(*t),
            Some(Symbol::Func { .. }) => Err(err(TypeErrorKind::FunctionAsValue { name: name.clone() })),
            None => Err(err(TypeErrorKind::UnknownName { name: name.clone(), suggestion: env.suggest(name) })),
        },
        ExprKind::Binary { op, lhs, rhs } => {
            let (l,r) = (check(lhs, env)?, check(rhs, env)?);
            binary(*op, l, r).ok_or_else(|| err(TypeErrorKind::BadOperands { op: *op, lhs: l, rhs: r }))
        }
        ExprKind::Field { base, name, name_span } => {
            let ty = check(base, env)?;
            match (ty, name.as_str()) {
                (Type::Range, "min" | "max") => Ok(Type::Duration),
                _ => Err(TypeError {
                    kind: TypeErrorKind::NoField { ty, field: name.clone() },
                    span: name_span.clone(),
                }),
            }
        }
        ExprKind::Call { name, name_span, args } => {
            let name_err = |kind| TypeError { kind, span: name_span.clone() };
            let (params,ret) = match env.get(name) {
                Some(Symbol::Func { params, ret }) => (params, *ret),
                Some(Symbol::Value(ty)) => {
                    return Err(name_err(TypeErrorKind::NotAFunction{ name: name.clone(), ty: *ty }));
                }
                None => {
                    return Err(name_err(TypeErrorKind::UnknownName {
                        name: name.clone(),
                        suggestion: env.suggest(name),
                    }));
                }
            };
            if args.len() != params.len() {
                return Err(err(TypeErrorKind::Arity {
                    name: name.clone(),
                    expected: params.len(),
                    found: args.len(),
                }));
            }
            for (index, (arg, &expected)) in args.iter().zip(params).enumerate() {
                let found = check(arg, env)?;
                if found != expected {
                    return Err(TypeError {
                        kind: TypeErrorKind::ArgType { name: name.clone(), index, expected, found },
                        span: arg.span.clone(),
                    });
                }
            }
            Ok(ret)
        }
    }
}

/// Typing table for `+` and `-`. `None` means an error.
fn binary(op: BinOp, l: Type, r: Type) -> Option<Type> {
    use BinOp::*;
    use Type::*;
    match (op,l,r) {
        (Add, Time, Duration) | (Add, Duration, Time) | (Sub, Time, Duration) => Some(Time),
        (Sub, Time, Time) => Some(Duration),
        (Add | Sub, Duration, Duration) => Some(Duration),
        _ => None,
    }
}

/// One config field
#[derive(Debug, Clone)]
pub struct Def<'a> {
    pub path: &'a str,
    pub name: Option<&'a str>,
    pub src: &'a str,
    pub expect: Type,
}

/// Validated definition tree and type
#[derive(Debug, Clone)]
pub struct Checked {
    pub path: String,
    pub ast: ExprAST,
    pub ty: Type,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum DefErrorKind {
    #[error(transparent)]
    Parse(#[from] ParseError),
    #[error(transparent)]
    Type(#[from] TypeError),
    #[error("must be {expected}, but this is {found}")]
    Mismatch { expected: Type, found: Type, span: Span },
    #[error("definition cycle: {}", .cycle.join(" -> "))]
    Cycle { cycle: Vec<String>, span: Span },
    #[error("`{name}` is defined twice")]
    Duplicate { name: String },
    #[error("`{name}` is already a built-in name")]
    ShadowsBuiltIn { name: String },
}

/// Error in a definition and its context
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{path}: {kind}")]
pub struct DefError {
    pub path: String,
    pub src: String,
    pub kind: DefErrorKind,
}

impl DefError {
    /// byte span of the problem
    pub fn span(&self) -> Option<Span> {
        match &self.kind {
            DefErrorKind::Parse(e) => Some(e.span()),
            DefErrorKind::Type(e) => Some(e.span.clone()),
            DefErrorKind::Mismatch { span, .. } | DefErrorKind::Cycle { span, .. } => Some(span.clone()),
            DefErrorKind::Duplicate { .. } | DefErrorKind::ShadowsBuiltIn { .. } => None,
        }
    }

    /// Multiline error message with source and caret under the problem byte span
    ///
    /// ```text
    /// sleep.bedtime: cannot compute Time + Time (adding two times is meaningless; did you mean `-`?)
    /// wake_at + first_commitment
    /// ^^^^^^^^^^^^^^^^^^^^^^^^^^
    /// ```
    pub fn render(&self) -> String {
        let mut out = self.to_string();
        if let Some(span) = self.span() {
            let col = self.src[..span.start].chars().count();
            let width = self.src[span.clone()].chars().count().max(1);
            out.push_str(&format!("\n  {}\n  {}{}", self.src, " ".repeat(col), "^".repeat(width)));
        }
        out
    }
}

/// Parse and check every definition, adding each named one to `env` as it passes.
///
/// Definitions are checked in dependency order. Returns every error found. A
/// definition that fails or depends on one that failed is omitted from `env`,
/// and doesn't produce errors in its dependents.
pub fn check_definitions(defs: &[Def], env: &mut Env) -> Result<Vec<Checked>, Vec<DefError>> {
    let mut errors = Vec::new();
    let mk = |d: &Def, kind| DefError { path: d.path.to_owned(), src: d.src.to_owned(), kind };
    // Unique names not already in `Env`
    let mut by_name: HashMap<&str, usize> = HashMap::new();
    for (i,d) in defs.iter().enumerate() {
        if let Some(n) = d.name {
            if env.get(n).is_some() {
                errors.push(mk(d, DefErrorKind::ShadowsBuiltIn { name: n.to_owned() }));
            } else if by_name.insert(n,i).is_some() {
                errors.push(mk(d, DefErrorKind::Duplicate { name: n.to_owned() }));
            }
        }
    }

    let mut asts: Vec<Option<ExprAST>> = Vec::with_capacity(defs.len());
    for d in defs {
        match parse(d.src) {
            Ok(a) => asts.push(Some(a)),
            Err(e) => {
                errors.push(mk(d, DefErrorKind::Parse(e)));
                asts.push(None);
            }
        }
    }

    // Edges of syntax dependency graph
    let deps: Vec<Vec<(usize, Span)>> = asts
        .iter()
        .map(|a| {
            let mut uses = Vec::new();
            if let Some(a) = a {
                collect_names(a, &mut |name, span| {
                    if let Some(&j) = by_name.get(name)
                      && !uses.iter().any(|(k,_)| *k == j) {
                          uses.push((j, span.clone()));
                      }
                });
            }
            uses
        })
        .collect();

    // For cycle detection: DFS order 
    let order = match topo_order(&deps) {
        Ok(order) => order,
        Err(cycle) => {
            let (first,span) = (cycle[0], deps[cycle[0]].iter().find(|(j,_)| *j == cycle[1]).unwrap().1.clone());
            let names = cycle.iter().map(|&i| defs[i].name.unwrap_or(defs[i].path).to_owned()).collect();
            errors.push(mk(&defs[first], DefErrorKind::Cycle { cycle: names, span }));
            return Err(errors);
        }
    };

    // Inside-out check, so innermost dependency will produce error;
    // its parents' errors are omitted for redundancy.
    let mut failed = vec![false; defs.len()];
    let mut checked: Vec<Option<Checked>> = vec![None; defs.len()];
    for i in order {
        let d = &defs[i];
        let Some(ast) = &asts[i] else {
            failed[i] = true;
            continue;
        };
        if deps[i].iter().any(|(j, _)| failed[*j]) {
            failed[i] = true;
            continue;
        }
        match check(ast, env) {
            Ok(ty) if ty == d.expect => {
                if let Some(n) = d.name
                  && by_name.get(n) == Some(&i) {
                      env.define(n, Symbol::Value(ty));
                  }
                  checked[i] = Some(Checked { path: d.path.to_owned(), ast: ast.clone(), ty });
            }
            Ok(found) => {
                failed[i] = true;
                errors.push(mk(d, DefErrorKind::Mismatch { expected: d.expect, found, span: ast.span.clone() }));
            }
            Err(e) => {
                failed[i] = true;
                errors.push(mk(d, DefErrorKind::Type(e)));
            }
        }
    }

    if errors.is_empty() {
        Ok(checked.into_iter().map(|c| c.expect("no errors")).collect())
    } else {
        Err(errors)
    }
}

/// Every expression field from `data/life.yaml` mapped to its correct result type
pub fn life_defs(life: &Life) -> Vec<Def<'_>> {
    vec![
        Def { path: "sleep.wake_at", name: Some("wake_at"), src: &life.sleep.wake_at.0, expect: Type::Time },
        Def { path: "sleep.bedtime", name: Some("bedtime"), src: &life.sleep.bedtime.0, expect: Type::Time },
        Def {
            path: "friends.nights_out.end_by",
            name: None,
            src: &life.friends.nights_out.end_by.0,
            expect: Type::Time,
        },
    ]
}

/// Entry point for `check`
pub fn check_life(life: &Life) -> Result<Vec<Checked>, Vec<DefError>> {
    let mut env = Env::from_life(life);
    check_definitions(&life_defs(life), &mut env)
}

/// Calls `f` for every name the expression `e` refers to
fn collect_names(e: &ExprAST, f: &mut impl FnMut(&str, &Span)) {
    match &e.kind {
        ExprKind::Var(n) => f(n, &e.span),
        ExprKind::Duration(_) | ExprKind::Time(_) => {}
        ExprKind::Binary { lhs, rhs, .. } => {
            collect_names(lhs, f);
            collect_names(rhs, f);
        }
        ExprKind::Field { base, .. } => collect_names(base, f),
        ExprKind::Call { name, name_span, args } => {
            f(name, name_span);
            for a in args {
                collect_names(a, f);
            }
        }
    }
}

/// Post-order depth-first search over `deps`. Returns indices with
/// every dependency placed before its dependents or any discovered cycles.
fn topo_order(deps: &[Vec<(usize, Span)>]) -> Result<Vec<usize>, Vec<usize>> {
    #[derive(Clone, Copy, PartialEq)]
    enum State {
        New,
        OnStack,
        Done,
    }
    fn visit(
        i: usize,
        deps: &[Vec<(usize, Span)>],
        state: &mut [State],
        stack: &mut Vec<usize>,
        out: &mut Vec<usize>,
    ) -> Result<(), Vec<usize>> {
        state[i] = State::OnStack;
        stack.push(i);
        for &(j,_) in &deps[i] {
            match state[j] {
                State::Done => {}
                State::OnStack => {
                    let from = stack.iter().position(|&k| k == j).expect("on stack");
                    let mut cycle = stack[from..].to_vec();
                    cycle.push(j);
                    return Err(cycle);
                }
                State::New => visit(j, deps, state, stack, out)?,
            }
        }
        stack.pop();
        state[i] = State::Done;
        out.push(i);
        Ok(())
    }

    let mut state = vec![State::New; deps.len()];
    let (mut stack, mut out) = (Vec::new(), Vec::with_capacity(deps.len()));
    for i in 0..deps.len() {
        if state[i] == State::New {
            visit(i, deps, &mut state, &mut stack, &mut out)?;
        }
    }
    Ok(out)
}

/// Levenshtein distance over characters
fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i,ca) in a.chars().enumerate() {
        let mut cur = vec![i+1; b.len() + 1];
        for (j,&cb) in b.iter().enumerate() {
            cur[j+1] = (prev[j] + usize::from(ca != cb)).min(prev[j+1] + 1).min(cur[j] + 1);
        }
        prev = cur;
    }
    prev[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env() -> Env {
        let mut env = Env::new();
        for m in ["bike", "drive"] {
            env.define(m, Symbol::Value(Type::Mode));
        }
        env.define("first_commitment", Symbol::Value(Type::Time));
        env.define("mode", Symbol::Value(Type::Mode));
        env.define("prep", Symbol::Value(Type::Range));
        env.define("target", Symbol::Value(Type::Duration));
        env.define("commute", Symbol::Func { params: vec![Type::Mode], ret: Type::Range });
        env
    }

    fn ty(src: &str) -> Result<Type, TypeErrorKind> {
        check(&parse(src).unwrap(), &env()).map_err(|e| e.kind)
    }

    fn def<'a> (path: &'a str, name: Option<&'a str>, src: &'a str) -> Def<'a> {
        Def { path, name, src, expect: Type::Time }
    }

    #[test]
    fn real_expressions() {
        assert_eq!(ty("first_commitment - prep.max - commute(mode).max"), Ok(Type::Time));
        assert_eq!(ty("commute(bike).min"), Ok(Type::Duration));
    }

    #[test]
    fn math_table() {
        use Type::*;
        for (src,want) in [
            ("07:30 + 1h", Ok(Time)),
            ("1h + 07:30", Ok(Time)),
            ("07:30 - 1h", Ok(Time)),
            ("first_commitment - 07:30", Ok(Duration)),
            ("8h - 1h + 30m", Ok(Duration)),
            ("07:30 - (first_commitment - 06:00)", Ok(Time)),
        ] {
            assert_eq!(ty(src), want, "{src}");
        }
        for (src, op, l, r) in [
            ("07:30 + 08:00", BinOp::Add, Time, Time),
            ("1h - 07:30", BinOp::Sub, Duration, Time),
            ("prep + 1h", BinOp::Add, Range, Duration),
            ("mode + 1h", BinOp::Add, Mode, Duration),
        ] {
            assert_eq!(ty(src), Err(TypeErrorKind::BadOperands { op, lhs: l, rhs: r }), "{src}");
        }
    }

    #[test]
    fn fields() {
        assert_eq!(ty("prep.min"), Ok(Type::Duration));
        assert_eq!(ty("prep.avg"), Err(TypeErrorKind::NoField { ty: Type::Range, field: "avg".into() }));
        assert_eq!(ty("target.max"), Err(TypeErrorKind::NoField { ty: Type::Duration, field: "max".into() }));
        assert_eq!(ty("prep.max.min"), Err(TypeErrorKind::NoField { ty: Type::Duration, field: "min".into() }));
    }

    #[test]
    fn calls() {
        assert!(matches!(ty("commute()"), Err(TypeErrorKind::Arity { expected: 1, found: 0, .. })));
        assert!(matches!(ty("commute(mode, mode)"), Err(TypeErrorKind::Arity { found: 2, .. })));
        assert_eq!(
            ty("commute(8h)"),
            Err(TypeErrorKind::ArgType { name: "commute".into(), index: 0, expected: Type::Mode, found: Type::Duration })
        );
        assert_eq!(ty("prep(mode)"), Err(TypeErrorKind::NotAFunction { name: "prep".into(), ty: Type::Range }));
        assert_eq!(ty("commute - 1h"), Err(TypeErrorKind::FunctionAsValue { name: "commute".into() }));
    }

    #[test]
    fn unknown_name_suggest() {
        assert_eq!(
            ty("first_comitment - 1h"),
            Err(TypeErrorKind::UnknownName { name: "first_comitment".into(), suggestion: Some("first_commitment".into()) })
        );
        assert_eq!(
            ty("comute(mode)"),
            Err(TypeErrorKind::UnknownName { name: "comute".into(), suggestion: Some("commute".into()) })
        );
        assert_eq!(ty("zzz"), Err(TypeErrorKind::UnknownName { name: "zzz".into(), suggestion: None }));
    }

    #[test]
    fn error_spans() {
        let src = "first_commitment + 07:30";
        let e = check(&parse(src).unwrap(), &env()).unwrap_err();
        assert_eq!(e.span, 0..src.len());
        let src = "commute(8h).max";
        let e = check(&parse(src).unwrap(), &env()).unwrap_err();
        assert_eq!(&src[e.span], "8h");
        let src = "prep.avg";
        let e = check(&parse(src).unwrap(), &env()).unwrap_err();
        assert_eq!(&src[e.span], "avg");
    }

    #[test]
    fn definitions_in_any_order() {
        let defs = [
            def("sleep.bedtime", Some("bedtime"), "wake_at - target"),
            def("sleep.wake_at", Some("wake_at"), "first_commitment - prep.max"),
            def("friends.end_by", None, "bedtime"),
        ];
        let mut env = env();
        let out = check_definitions(&defs, &mut env).unwrap();
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].path, "sleep.bedtime");
        assert_eq!(env.get("bedtime"), Some(&Symbol::Value(Type::Time)));
    }

    #[test]
    fn cycles_are_reported() {
        let defs = [
            def("sleep.wake_at", Some("wake_at"), "bedtime + 8h"),
            def("sleep.bedtime", Some("bedtime"), "wake_at - target"),
        ];
        let errs = check_definitions(&defs, &mut env()).unwrap_err();
        assert_eq!(errs.len(), 1);
        match &errs[0].kind {
            DefErrorKind::Cycle { cycle, span } => {
                assert_eq!(cycle, &["wake_at", "bedtime", "wake_at"]);
                assert_eq!(&defs[0].src[span.clone()], "bedtime");
            }
            other => panic!("{other:?}"),
        }
        let selfref = [def("sleep.wake_at", Some("wake_at"), "wake_at")];
        assert!(matches!(
            &check_definitions(&selfref, &mut env()).unwrap_err()[0].kind,
            DefErrorKind::Cycle { cycle, .. } if cycle == &["wake_at", "wake_at"]
        ));
    }

    #[test]
    fn mismatch_and_no_cascade() {
        let defs = [
            def("sleep.wake_at", Some("wake_at"), "target"),
            def("sleep.bedtime", Some("bedtime"), "wake_at - target"),
        ];
        let errs = check_definitions(&defs, &mut env()).unwrap_err();
        assert_eq!(errs.len(), 1, "bedtime's failure repeats wake_at's: {errs:?}");
        assert!(matches!(errs[0].kind, DefErrorKind::Mismatch { expected: Type::Time, found: Type::Duration, .. }));
    }

    #[test]
    fn collects_independent_errors() {
        let defs = [
            def("a", Some("a"), "07:30 + 08:00"),
            def("b", Some("b"), "nope"),
            def("c", None, "1h +"),
        ];
        let errs = check_definitions(&defs, &mut env()).unwrap_err();
        assert_eq!(errs.len(), 3, "{errs:?}");
    }

    #[test]
    fn names_cannot_collide() {
        let shadow = [def("x", Some("target"), "07:30")];
        assert!(matches!(
            check_definitions(&shadow, &mut env()).unwrap_err()[0].kind,
            DefErrorKind::ShadowsBuiltIn { .. }
        ));
        let dup = [def("x", Some("w"), "07:30"), def("y", Some("w"), "07:30")];
        assert!(matches!(
            check_definitions(&dup, &mut env()).unwrap_err()[0].kind,
            DefErrorKind::Duplicate { .. }
        ));
    }

    #[test]
    fn render_points_at_problem() {
        let defs = [def("sleep.bedtime", None, "wake_at + first_commitment")];
        let mut env = env();
        env.define("wake_at", Symbol::Value(Type::Time));
        let errs = check_definitions(&defs, &mut env).unwrap_err();
        assert_eq!(
            errs[0].render(),
            "sleep.bedtime: cannot compute Time + Time (adding two times is meaningless)\n  \
            wake_at + first_commitment\n  \
            ^^^^^^^^^^^^^^^^^^^^^^^^^^"
        );
        let defs = [def("x", None, "prep.avg")];
        let r = check_definitions(&defs, &mut self::env()).unwrap_err()[0].render();
        let caret_line = r.lines().last().unwrap();
        assert_eq!(caret_line.find('^'), Some(2 + "prep.".len()));
    }
    
    #[test]
    fn edit_distance_basics() {
        assert_eq!(edit_distance("", ""), 0);
        assert_eq!(edit_distance("abc", "abc"), 0);
        assert_eq!(edit_distance("comute", "commute"), 1);
        assert_eq!(edit_distance("kitten", "sitting"), 3);
    }

    #[test]
    fn real_config_type_checks() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("data/life.yaml");
        let life = Life::load(&path).unwrap().life;
        let out = check_life(&life).unwrap_or_else(|errs| {
            panic!("{}", errs.iter().map(DefError::render).collect::<Vec<_>>().join("\n"))
        });
        assert!(out.iter().all(|c| c.ty == Type::Time));
    }
}

