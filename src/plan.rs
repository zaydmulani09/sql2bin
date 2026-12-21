use crate::parse::{Expr, Query, TypeName};
use crate::schema::{add_months, parse_date, Table, Ty};

#[derive(Clone, Debug, PartialEq)]
pub enum Lv {
    I(i128),
    D(f64),
    S(String),
    Date(i32),
    B(bool),
}

#[derive(Clone, Debug, PartialEq)]
pub enum AggKind {
    CountStar,
    Count,
    Sum,
    Avg,
    Min,
    Max,
    CountDistinct,
}

#[derive(Clone, Debug)]
pub struct Agg {
    pub kind: AggKind,
    pub arg: Option<TE>,
    pub key: String,
}

#[derive(Clone, Debug)]
pub enum TE {
    Col(usize, usize, Ty),
    Lit(Lv, Ty),
    Arith(String, Box<TE>, Box<TE>, Ty),
    Cmp(String, Box<TE>, Box<TE>),
    And(Vec<TE>),
    Or(Vec<TE>),
    Not(Box<TE>),
    Neg(Box<TE>, Ty),
    Cast(Box<TE>, Ty),
    Case(Vec<(TE, TE)>, Box<TE>, Ty),
    Like(Box<TE>, String, bool),
    In(Box<TE>, Vec<TE>, bool),
    Call(String, Vec<TE>, Ty),
    Key(usize, Ty),
    AggRef(usize, Ty),
}

impl TE {
    pub fn ty(&self) -> Ty {
        match self {
            TE::Col(_, _, t) | TE::Lit(_, t) | TE::Arith(_, _, _, t) | TE::Neg(_, t) | TE::Cast(_, t) | TE::Case(_, _, t) | TE::Call(_, _, t) | TE::Key(_, t) | TE::AggRef(_, t) => *t,
            _ => Ty::Bool,
        }
    }

    pub fn sig(&self) -> String {
        format!("{:?}", self)
    }

    pub fn walk(&self, f: &mut dyn FnMut(&TE)) {
        f(self);
        match self {
            TE::Arith(_, a, b, _) | TE::Cmp(_, a, b) => {
                a.walk(f);
                b.walk(f);
            }
            TE::And(v) | TE::Or(v) | TE::Call(_, v, _) => v.iter().for_each(|x| x.walk(f)),
            TE::Not(a) | TE::Neg(a, _) | TE::Cast(a, _) | TE::Like(a, _, _) => a.walk(f),
            TE::Case(w, e, _) => {
                for (c, v) in w {
                    c.walk(f);
                    v.walk(f);
                }
                e.walk(f);
            }
            TE::In(a, v, _) => {
                a.walk(f);
                v.iter().for_each(|x| x.walk(f));
            }
            _ => {}
        }
    }

    pub fn tables(&self) -> Vec<usize> {
        let mut v = Vec::new();
        self.walk(&mut |e| {
            if let TE::Col(t, _, _) = e {
                if !v.contains(t) {
                    v.push(*t);
                }
            }
        });
        v.sort();
        v
    }

    pub fn has_nullable_agg(&self, aggs: &[Agg]) -> bool {
        let mut r = false;
        self.walk(&mut |e| {
            if let TE::AggRef(i, _) = e {
                if !matches!(aggs[*i].kind, AggKind::CountStar | AggKind::Count | AggKind::CountDistinct) {
                    r = true;
                }
            }
        });
        r
    }
}

#[derive(Clone, Debug)]
pub enum OrdKey {
    Out(usize),
    Expr(TE),
}

#[derive(Clone, Debug)]
pub struct Level {
    pub table: usize,
    pub build_keys: Vec<TE>,
    pub probe_keys: Vec<TE>,
    pub resid: Vec<TE>,
}

#[derive(Clone, Debug)]
pub struct Plan {
    pub tables: Vec<Table>,
    pub probe: usize,
    pub filters: Vec<Vec<TE>>,
    pub levels: Vec<Level>,
    pub is_agg: bool,
    pub keys: Vec<TE>,
    pub aggs: Vec<Agg>,
    pub having: Option<TE>,
    pub distinct_arg: Option<TE>,
    pub outputs: Vec<(String, TE)>,
    pub order: Vec<(OrdKey, bool)>,
    pub limit: Option<u64>,
    pub offset: u64,
}

const P10F: [f64; 23] = [
    1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15, 1e16, 1e17, 1e18, 1e19, 1e20, 1e21, 1e22,
];

fn p10(k: u8) -> i128 {
    10i128.pow(k as u32)
}

fn int_digits(t: Ty, e: &TE) -> u8 {
    if let TE::Lit(Lv::I(v), _) = e {
        if matches!(t, Ty::Int | Ty::Huge) {
            return v.unsigned_abs().to_string().len() as u8;
        }
    }
    match t {
        Ty::Int => 19,
        Ty::Huge => 38,
        Ty::Dec(p, s) => p - s,
        _ => 0,
    }
}

fn is_agg_name(n: &str) -> bool {
    matches!(n, "count" | "sum" | "avg" | "min" | "max" | "mean")
}

pub fn contains_agg(e: &Expr) -> bool {
    match e {
        Expr::Func(n, a, _, star) => is_agg_name(n) && (*star || !a.is_empty()) || a.iter().any(contains_agg),
        Expr::Bin(_, a, b) => contains_agg(a) || contains_agg(b),
        Expr::Neg(a) | Expr::Not(a) | Expr::Cast(a, _) => contains_agg(a),
        Expr::Like(a, b, _) => contains_agg(a) || contains_agg(b),
        Expr::InList(a, v, _) => contains_agg(a) || v.iter().any(contains_agg),
        Expr::Between(a, b, c, _) => contains_agg(a) || contains_agg(b) || contains_agg(c),
        Expr::Case(o, w, e) => {
            o.as_ref().map(|x| contains_agg(x)).unwrap_or(false)
                || w.iter().any(|(c, v)| contains_agg(c) || contains_agg(v))
                || e.as_ref().map(|x| contains_agg(x)).unwrap_or(false)
        }
        _ => false,
    }
}

pub fn lit_cast(lv: &Lv, from: Ty, to: Ty) -> Option<TE> {
    let r = match (lv, from, to) {
        (Lv::I(v), Ty::Int | Ty::Huge, Ty::Int) if *v >= i64::MIN as i128 && *v <= i64::MAX as i128 => Lv::I(*v),
        (Lv::I(v), Ty::Int | Ty::Huge, Ty::Huge) => Lv::I(*v),
        (Lv::I(v), Ty::Int | Ty::Huge, Ty::Dec(_, s)) => Lv::I(v.checked_mul(p10(s))?),
        (Lv::I(v), Ty::Int | Ty::Huge, Ty::Dbl) => Lv::D(*v as f64),
        (Lv::I(v), Ty::Dec(_, s1), Ty::Dec(_, s2)) => {
            if s2 >= s1 {
                Lv::I(v.checked_mul(p10(s2 - s1))?)
            } else {
                let p = p10(s1 - s2);
                let mut q = v / p;
                if (v % p).abs() * 2 >= p {
                    q += if *v < 0 { -1 } else { 1 };
                }
                Lv::I(q)
            }
        }
        (Lv::I(v), Ty::Dec(_, s), Ty::Dbl) => {
            if s as usize >= P10F.len() {
                return None;
            }
            Lv::D(*v as f64 / P10F[s as usize])
        }
        (Lv::S(s), Ty::Str, Ty::Date) => Lv::Date(parse_date(s.trim())?),
        (Lv::S(s), Ty::Str, Ty::Ts) => Lv::Date(parse_date(s.trim().trim_end_matches(" 00:00:00"))?),
        (Lv::Date(z), Ty::Date, Ty::Ts) => Lv::Date(*z),
        (Lv::S(s), Ty::Str, Ty::Int) => Lv::I(s.trim().parse::<i64>().ok()? as i128),
        (Lv::S(s), Ty::Str, Ty::Dbl) => Lv::D(s.trim().parse::<f64>().ok()?),
        (Lv::S(s), Ty::Str, Ty::Dec(_, sc)) => {
            let (lv, t) = num_lit(s.trim()).ok()?;
            if let TE::Lit(l, ft) = lit_cast(&lv, t, Ty::Dec(38, sc))? {
                let _ = ft;
                l
            } else {
                return None;
            }
        }
        (Lv::S(s), Ty::Str, Ty::Bool) => match s.trim().to_lowercase().as_str() {
            "true" => Lv::B(true),
            "false" => Lv::B(false),
            _ => return None,
        },
        _ => return None,
    };
    Some(TE::Lit(r, to))
}

pub fn num_lit(s: &str) -> Result<(Lv, Ty), String> {
    let neg = s.starts_with('-');
    let body = if neg { &s[1..] } else { s };
    if body.contains('e') || body.contains('E') {
        let v: f64 = s.parse().map_err(|_| format!("bad number {}", s))?;
        return Ok((Lv::D(v), Ty::Dbl));
    }
    if let Some(dot) = body.find('.') {
        let ip = &body[..dot];
        let fp = &body[dot + 1..];
        let digits = format!("{}{}", ip, fp);
        let scale = fp.len();
        let ipd = ip.trim_start_matches('0').len().max(1);
        let p = ipd + scale;
        if p > 38 || scale > 38 {
            let v: f64 = s.parse().map_err(|_| format!("bad number {}", s))?;
            return Ok((Lv::D(v), Ty::Dbl));
        }
        let mut v: i128 = if digits.is_empty() { 0 } else { digits.parse().map_err(|_| format!("bad number {}", s))? };
        if neg {
            v = -v;
        }
        return Ok((Lv::I(v), Ty::Dec(p as u8, scale as u8)));
    }
    match s.parse::<i128>() {
        Ok(v) if v >= i64::MIN as i128 && v <= i64::MAX as i128 => Ok((Lv::I(v), Ty::Int)),
        Ok(v) => Ok((Lv::I(v), Ty::Huge)),
        Err(_) => {
            let v: f64 = s.parse().map_err(|_| format!("bad number {}", s))?;
            Ok((Lv::D(v), Ty::Dbl))
        }
    }
}

pub fn cast(e: TE, to: Ty) -> Result<TE, String> {
    let from = e.ty();
    if from == to {
        return Ok(e);
    }
    if let TE::Lit(lv, t) = &e {
        if let Some(l) = lit_cast(lv, *t, to) {
            return Ok(l);
        }
    }
    let ok = match (from, to) {
        (a, b) if a.is_num() && b.is_num() => true,
        (_, Ty::Str) => true,
        (Ty::Str, _) => true,
        (Ty::Bool, Ty::Int) | (Ty::Int, Ty::Bool) => true,
        (Ty::Date, Ty::Ts) | (Ty::Ts, Ty::Date) => true,
        _ => false,
    };
    if !ok {
        return Err(format!("cannot cast {} to {}", from.name(), to.name()));
    }
    Ok(TE::Cast(Box::new(e), to))
}

fn is_str_lit(e: &TE) -> bool {
    matches!(e, TE::Lit(Lv::S(_), _))
}

pub fn unify(a: TE, b: TE) -> Result<(TE, TE), String> {
    let ta = a.ty();
    let tb = b.ty();
    if ta == tb {
        return Ok((a, b));
    }
    if is_str_lit(&a) && tb != Ty::Str {
        return Ok((cast(a, tb)?, b));
    }
    if is_str_lit(&b) && ta != Ty::Str {
        let bb = cast(b, ta)?;
        return Ok((a, bb));
    }
    let t = common(&a, &b)?;
    Ok((cast(a, t)?, cast(b, t)?))
}

fn common(a: &TE, b: &TE) -> Result<Ty, String> {
    let ta = a.ty();
    let tb = b.ty();
    if ta == tb {
        return Ok(ta);
    }
    if (ta == Ty::Date && tb == Ty::Ts) || (ta == Ty::Ts && tb == Ty::Date) {
        return Ok(Ty::Ts);
    }
    if ta.is_num() && tb.is_num() {
        if ta == Ty::Dbl || tb == Ty::Dbl {
            return Ok(Ty::Dbl);
        }
        if matches!(ta, Ty::Dec(..)) || matches!(tb, Ty::Dec(..)) {
            let s = ta.scale().max(tb.scale());
            let ip = int_digits(ta, a).max(int_digits(tb, b));
            let p = (ip as u32 + s as u32).min(38) as u8;
            return Ok(Ty::Dec(p.max(s), s));
        }
        return Ok(Ty::Huge);
    }
    Err(format!("type mismatch: {} vs {}", ta.name(), tb.name()))
}

pub struct Binder<'a> {
    pub tables: &'a [Table],
    pub post: bool,
    pub keys: Vec<TE>,
    pub aggs: Vec<Agg>,
}

impl<'a> Binder<'a> {
    pub fn new(tables: &'a [Table]) -> Binder<'a> {
        Binder { tables, post: false, keys: Vec::new(), aggs: Vec::new() }
    }

    fn row(&self) -> Binder<'a> {
        Binder { tables: self.tables, post: false, keys: Vec::new(), aggs: Vec::new() }
    }

    pub fn resolve(&self, t: &Option<String>, n: &str) -> Result<(usize, usize), String> {
        let mut found = None;
        for (ti, tab) in self.tables.iter().enumerate() {
            if let Some(a) = t {
                if !tab.alias.eq_ignore_ascii_case(a) {
                    continue;
                }
            }
            for (ci, c) in tab.cols.iter().enumerate() {
                if c.name.eq_ignore_ascii_case(n) {
                    if found.is_some() {
                        return Err(format!("column {} is ambiguous", n));
                    }
                    if !c.ok {
                        return Err(format!("column {} has a parquet type that is not supported", c.name));
                    }
                    found = Some((ti, ci));
                }
            }
        }
        match found {
            Some(x) => Ok(x),
            None => match t {
                Some(a) if !self.tables.iter().any(|x| x.alias.eq_ignore_ascii_case(a)) => Err(format!("unknown table {}", a)),
                Some(a) => Err(format!("column {}.{} not found", a, n)),
                None => Err(format!("column {} not found", n)),
            },
        }
    }

    pub fn bind(&mut self, e: &Expr) -> Result<TE, String> {
        if self.post && !matches!(e, Expr::Num(_) | Expr::Str(_) | Expr::Date(_) | Expr::Bool(_)) && !contains_agg(e) {
            let mut rb = self.row();
            if let Ok(te) = rb.bind(e) {
                let s = te.sig();
                for (i, k) in self.keys.iter().enumerate() {
                    if k.sig() == s {
                        return Ok(TE::Key(i, k.ty()));
                    }
                }
            }
        }
        match e {
            Expr::Col(t, n) => {
                let (ti, ci) = self.resolve(t, n)?;
                if self.post {
                    return Err(format!("column {} must appear in the GROUP BY clause or be used in an aggregate function", n));
                }
                Ok(TE::Col(ti, ci, self.tables[ti].cols[ci].ty))
            }
            Expr::Num(s) => {
                let (lv, t) = num_lit(s)?;
                Ok(TE::Lit(lv, t))
            }
            Expr::Str(s) => Ok(TE::Lit(Lv::S(s.clone()), Ty::Str)),
            Expr::Date(s) => match parse_date(s.trim()) {
                Some(z) => Ok(TE::Lit(Lv::Date(z), Ty::Date)),
                None => Err(format!("bad date literal '{}'", s)),
            },
            Expr::Bool(b) => Ok(TE::Lit(Lv::B(*b), Ty::Bool)),
            Expr::Interval(..) => Err("INTERVAL is only supported in date + / - interval".into()),
            Expr::Star => Err("* is only allowed in SELECT * and count(*)".into()),
            Expr::Not(a) => {
                let x = self.bind_bool(a)?;
                Ok(TE::Not(Box::new(x)))
            }
            Expr::Neg(a) => {
                let x = self.bind(a)?;
                let t = x.ty();
                if !t.is_num() {
                    return Err("unary minus needs a number".into());
                }
                if let TE::Lit(Lv::I(v), t) = &x {
                    return Ok(TE::Lit(Lv::I(-v), *t));
                }
                if let TE::Lit(Lv::D(v), t) = &x {
                    return Ok(TE::Lit(Lv::D(-v), *t));
                }
                Ok(TE::Neg(Box::new(x), t))
            }
            Expr::Bin(op, l, r) => self.bind_bin(op, l, r),
            Expr::Between(x, lo, hi, neg) => {
                let a = Expr::Bin(">=".into(), x.clone(), lo.clone());
                let b = Expr::Bin("<=".into(), x.clone(), hi.clone());
                let ta = self.bind(&a)?;
                let tb = self.bind(&b)?;
                let r = TE::And(vec![ta, tb]);
                Ok(if *neg { TE::Not(Box::new(r)) } else { r })
            }
            Expr::InList(x, list, neg) => {
                let xe = self.bind(x)?;
                let mut items = Vec::new();
                for it in list {
                    items.push(self.bind(it)?);
                }
                let mut t = xe.clone();
                for it in &items {
                    let (a, _) = unify(t.clone(), it.clone())?;
                    t = a;
                }
                let target = t.ty();
                let xe = cast(xe, target)?;
                let mut v = Vec::new();
                for it in items {
                    let (_, b) = unify(xe.clone(), it)?;
                    v.push(cast(b, target)?);
                }
                Ok(TE::In(Box::new(xe), v, *neg))
            }
            Expr::Like(x, p, neg) => {
                let xe = self.bind(x)?;
                if xe.ty() != Ty::Str {
                    return Err("LIKE needs a string".into());
                }
                match &**p {
                    Expr::Str(s) => {
                        if s.contains('\\') {
                            return Err("LIKE escapes are not supported".into());
                        }
                        Ok(TE::Like(Box::new(xe), s.clone(), *neg))
                    }
                    _ => Err("LIKE pattern must be a string literal".into()),
                }
            }
            Expr::Cast(x, t) => {
                let xe = self.bind(x)?;
                let to = match t {
                    TypeName::Int => Ty::Int,
                    TypeName::Double => Ty::Dbl,
                    TypeName::Dec(p, s) => Ty::Dec(*p, *s),
                    TypeName::Varchar => Ty::Str,
                    TypeName::Date => Ty::Date,
                    TypeName::Bool => Ty::Bool,
                };
                if to == Ty::Date && xe.ty() == Ty::Ts {
                    return Ok(TE::Call("ts_date".into(), vec![xe], Ty::Date));
                }
                if to == Ty::Date && xe.ty() != Ty::Str && xe.ty() != Ty::Date {
                    return Err(format!("cannot cast {} to DATE", xe.ty().name()));
                }
                cast(xe, to)
            }
            Expr::Case(op, whens, els) => {
                let mut conds = Vec::new();
                let mut vals = Vec::new();
                for (c, v) in whens {
                    let ce = match op {
                        Some(o) => self.bind(&Expr::Bin("=".into(), o.clone(), Box::new(c.clone())))?,
                        None => self.bind_bool(c)?,
                    };
                    conds.push(ce);
                    vals.push(self.bind(v)?);
                }
                let ee = match els {
                    Some(e) => self.bind(e)?,
                    None => return Err("CASE without ELSE is not supported (it can produce NULL)".into()),
                };
                let mut acc = ee.clone();
                for v in &vals {
                    acc = TE::Lit(Lv::I(0), common_case(&acc, v)?);
                }
                let t = case_type(&ee, &vals)?;
                let mut w = Vec::new();
                for (c, v) in conds.into_iter().zip(vals) {
                    w.push((c, cast(v, t)?));
                }
                let _ = acc;
                Ok(TE::Case(w, Box::new(cast(ee, t)?), t))
            }
            Expr::Func(name, args, distinct, star) => self.bind_func(name, args, *distinct, *star),
        }
    }

    pub fn bind_bool(&mut self, e: &Expr) -> Result<TE, String> {
        let x = self.bind(e)?;
        if x.ty() != Ty::Bool {
            return Err(format!("expected a boolean condition, got {}", x.ty().name()));
        }
        Ok(x)
    }

    fn bind_bin(&mut self, op: &str, l: &Expr, r: &Expr) -> Result<TE, String> {
        match op {
            "and" | "or" => {
                let a = self.bind_bool(l)?;
                let b = self.bind_bool(r)?;
                let mut v = Vec::new();
                for x in [a, b] {
                    match x {
                        TE::And(inner) if op == "and" => v.extend(inner),
                        TE::Or(inner) if op == "or" => v.extend(inner),
                        x => v.push(x),
                    }
                }
                Ok(if op == "and" { TE::And(v) } else { TE::Or(v) })
            }
            "=" | "<>" | "<" | "<=" | ">" | ">=" => {
                let a = self.bind(l)?;
                let b = self.bind(r)?;
                let (a, b) = unify(a, b)?;
                Ok(TE::Cmp(op.to_string(), Box::new(a), Box::new(b)))
            }
            "||" => {
                let a = self.bind(l)?;
                let b = self.bind(r)?;
                let a = cast(a, Ty::Str)?;
                let b = cast(b, Ty::Str)?;
                Ok(TE::Call("concat".into(), vec![a, b], Ty::Str))
            }
            _ => {
                if let Expr::Interval(n, u) = r {
                    let a = self.bind(l)?;
                    let a = if is_str_lit(&a) { cast(a, Ty::Date)? } else { a };
                    if a.ty() != Ty::Date && a.ty() != Ty::Ts {
                        return Err("INTERVAL arithmetic needs a DATE".into());
                    }
                    let k = if op == "-" {
                        -n
                    } else if op == "+" {
                        *n
                    } else {
                        return Err("only + and - work with INTERVAL".into());
                    };
                    return Ok(date_interval(a, k, u));
                }
                if let Expr::Interval(n, u) = l {
                    if op == "+" {
                        let b = self.bind(r)?;
                        if b.ty() == Ty::Date || b.ty() == Ty::Ts {
                            return Ok(date_interval(b, *n, u));
                        }
                    }
                    return Err("bad INTERVAL arithmetic".into());
                }
                let a = self.bind(l)?;
                let b = self.bind(r)?;
                arith(op, a, b)
            }
        }
    }

    fn bind_func(&mut self, name: &str, args: &[Expr], distinct: bool, star: bool) -> Result<TE, String> {
        if is_agg_name(name) {
            if !self.post {
                return Err(format!("aggregate {}() is not allowed here", name));
            }
            let mut rb = self.row();
            let (kind, arg) = if star {
                if name != "count" {
                    return Err(format!("{}(*) is not valid", name));
                }
                (AggKind::CountStar, None)
            } else {
                if args.len() != 1 {
                    return Err(format!("{}() takes one argument", name));
                }
                if contains_agg(&args[0]) {
                    return Err("nested aggregates are not supported".into());
                }
                let a = rb.bind(&args[0])?;
                let k = match (name, distinct) {
                    ("count", false) => AggKind::Count,
                    ("count", true) => AggKind::CountDistinct,
                    (_, true) => return Err(format!("{}(DISTINCT ...) is not supported", name)),
                    ("sum", _) => AggKind::Sum,
                    ("avg", _) | ("mean", _) => AggKind::Avg,
                    ("min", _) => AggKind::Min,
                    ("max", _) => AggKind::Max,
                    _ => unreachable!(),
                };
                (k, Some(a))
            };
            let at = arg.as_ref().map(|a| a.ty());
            let ty = match kind {
                AggKind::CountStar | AggKind::Count | AggKind::CountDistinct => Ty::Int,
                AggKind::Sum => match at.unwrap() {
                    Ty::Int | Ty::Huge => Ty::Huge,
                    Ty::Dec(_, s) => Ty::Dec(38, s),
                    Ty::Dbl => Ty::Dbl,
                    t => return Err(format!("sum() of {} is not supported", t.name())),
                },
                AggKind::Avg => match at.unwrap() {
                    Ty::Int | Ty::Huge | Ty::Dec(..) | Ty::Dbl => Ty::Dbl,
                    t => return Err(format!("avg() of {} is not supported", t.name())),
                },
                AggKind::Min | AggKind::Max => at.unwrap(),
            };
            let key = format!("{:?}{:?}", kind, arg);
            for (i, a) in self.aggs.iter().enumerate() {
                if a.key == key {
                    return Ok(TE::AggRef(i, ty));
                }
            }
            self.aggs.push(Agg { kind, arg, key });
            return Ok(TE::AggRef(self.aggs.len() - 1, ty));
        }
        if distinct || star {
            return Err(format!("{}() does not take DISTINCT or *", name));
        }
        let mut a = Vec::new();
        for x in args {
            a.push(self.bind(x)?);
        }
        let want = |n: usize| -> Result<(), String> {
            if a.len() != n {
                Err(format!("{}() takes {} argument(s)", name, n))
            } else {
                Ok(())
            }
        };
        match name {
            "year" | "month" | "day" | "quarter" | "dayofmonth" => {
                want(1)?;
                let d = date_arg(a.remove(0))?;
                Ok(date_part(name, d)?)
            }
            "date_part" | "datepart" => {
                want(2)?;
                let f = match &a[0] {
                    TE::Lit(Lv::S(s), _) => s.to_lowercase(),
                    _ => return Err("date_part needs a literal part name".into()),
                };
                let d = date_arg(a.remove(1))?;
                date_part(&f, d)
            }
            "abs" => {
                want(1)?;
                let t = a[0].ty();
                if !t.is_num() {
                    return Err("abs() needs a number".into());
                }
                Ok(TE::Call("abs".into(), a, t))
            }
            "round" => {
                if a.is_empty() || a.len() > 2 {
                    return Err("round() takes 1 or 2 arguments".into());
                }
                let n = if a.len() == 2 {
                    match &a[1] {
                        TE::Lit(Lv::I(v), Ty::Int) => *v as i64,
                        _ => return Err("round() precision must be an integer literal".into()),
                    }
                } else {
                    0
                };
                let x = a.remove(0);
                match x.ty() {
                    Ty::Dbl => Ok(TE::Call("round_dbl".into(), vec![x, TE::Lit(Lv::I(n as i128), Ty::Int)], Ty::Dbl)),
                    Ty::Dec(p, s) => {
                        if n < 0 {
                            return Err("round() of a decimal with negative precision is not supported".into());
                        }
                        if n as u8 >= s {
                            Ok(x)
                        } else {
                            Ok(TE::Call(format!("dec_round:{}", s - n as u8), vec![x], Ty::Dec(p, n as u8)))
                        }
                    }
                    Ty::Int | Ty::Huge => Ok(x),
                    _ => Err("round() needs a number".into()),
                }
            }
            "floor" | "ceil" | "ceiling" => {
                want(1)?;
                let x = a.remove(0);
                let f = if name == "floor" { "floor" } else { "ceil" };
                match x.ty() {
                    Ty::Dbl => Ok(TE::Call(f.into(), vec![x], Ty::Dbl)),
                    Ty::Dec(p, s) => Ok(TE::Call(format!("dec_{}:{}", f, s), vec![x], Ty::Dec(p, 0))),
                    Ty::Int | Ty::Huge => Ok(x),
                    _ => Err(format!("{}() needs a number", name)),
                }
            }
            "length" | "len" | "strlen" | "char_length" => {
                want(1)?;
                if a[0].ty() != Ty::Str {
                    return Err("length() needs a string".into());
                }
                Ok(TE::Call("length".into(), a, Ty::Int))
            }
            "upper" | "lower" | "ucase" | "lcase" => {
                want(1)?;
                if a[0].ty() != Ty::Str {
                    return Err(format!("{}() needs a string", name));
                }
                let f = if name == "upper" || name == "ucase" { "upper" } else { "lower" };
                Ok(TE::Call(f.into(), a, Ty::Str))
            }
            "substring" | "substr" => {
                if a.len() != 2 && a.len() != 3 {
                    return Err("substring() takes 2 or 3 arguments".into());
                }
                if a[0].ty() != Ty::Str {
                    return Err("substring() needs a string".into());
                }
                let mut v = vec![a[0].clone(), cast(a[1].clone(), Ty::Int)?];
                if a.len() == 3 {
                    v.push(cast(a[2].clone(), Ty::Int)?);
                } else {
                    v.push(TE::Lit(Lv::I(i64::MAX as i128 / 4), Ty::Int));
                }
                Ok(TE::Call("substring".into(), v, Ty::Str))
            }
            "concat" => {
                if a.is_empty() {
                    return Err("concat() needs arguments".into());
                }
                let mut it = a.into_iter();
                let mut acc = cast(it.next().unwrap(), Ty::Str)?;
                for x in it {
                    acc = TE::Call("concat".into(), vec![acc, cast(x, Ty::Str)?], Ty::Str);
                }
                Ok(acc)
            }
            "coalesce" | "ifnull" => {
                if a.is_empty() {
                    return Err("coalesce() needs arguments".into());
                }
                Ok(a.remove(0))
            }
            "greatest" | "least" => {
                if a.is_empty() {
                    return Err(format!("{}() needs arguments", name));
                }
                let mut t = a[0].clone();
                for x in &a[1..] {
                    t = TE::Lit(Lv::I(0), common_case(&t, x)?);
                }
                let ty = t.ty();
                let mut v = Vec::new();
                for x in a {
                    v.push(cast(x, ty)?);
                }
                Ok(TE::Call(name.to_string(), v, ty))
            }
            _ => Err(format!("unsupported function {}()", name)),
        }
    }
}

fn date_arg(e: TE) -> Result<TE, String> {
    let e = if is_str_lit(&e) { cast(e, Ty::Date)? } else { e };
    if e.ty() != Ty::Date && e.ty() != Ty::Ts {
        return Err("expected a DATE".into());
    }
    Ok(e)
}

fn date_part(f: &str, d: TE) -> Result<TE, String> {
    let n = match f {
        "year" | "years" | "y" => "d_year",
        "month" | "months" => "d_month",
        "day" | "days" | "dayofmonth" => "d_day",
        "quarter" => "d_quarter",
        _ => return Err(format!("unsupported date part {}", f)),
    };
    if let TE::Lit(Lv::Date(z), _) = d {
        let (y, m, dd) = crate::schema::civil_from_days(z);
        let v = match n {
            "d_year" => y as i128,
            "d_month" => m as i128,
            "d_day" => dd as i128,
            _ => ((m - 1) / 3 + 1) as i128,
        };
        return Ok(TE::Lit(Lv::I(v), Ty::Int));
    }
    Ok(TE::Call(n.into(), vec![d], Ty::Int))
}

fn date_interval(a: TE, k: i64, unit: &str) -> TE {
    let (days, months) = match unit {
        "day" => (k, 0),
        "week" => (k * 7, 0),
        "month" => (0, k),
        _ => (0, k * 12),
    };
    if let TE::Lit(Lv::Date(z), _) = a {
        let z = if months != 0 { add_months(z, months) } else { z + days as i32 };
        return TE::Lit(Lv::Date(z), Ty::Ts);
    }
    if months != 0 {
        TE::Call("d_add_months".into(), vec![a, TE::Lit(Lv::I(months as i128), Ty::Int)], Ty::Ts)
    } else {
        TE::Call("d_add_days".into(), vec![a, TE::Lit(Lv::I(days as i128), Ty::Int)], Ty::Ts)
    }
}

fn common_case(a: &TE, b: &TE) -> Result<Ty, String> {
    if a.ty() == b.ty() {
        return Ok(a.ty());
    }
    if is_str_lit(b) && a.ty() != Ty::Str {
        return Ok(a.ty());
    }
    if is_str_lit(a) && b.ty() != Ty::Str {
        return Ok(b.ty());
    }
    if a.ty().is_num() && b.ty().is_num() {
        let t = common(a, b)?;
        if t == Ty::Huge && a.ty() != Ty::Huge && b.ty() != Ty::Huge {
            return Ok(Ty::Int);
        }
        return Ok(t);
    }
    Err(format!("type mismatch: {} vs {}", a.ty().name(), b.ty().name()))
}

fn case_type(els: &TE, vals: &[TE]) -> Result<Ty, String> {
    let mut all: Vec<&TE> = vals.iter().collect();
    all.push(els);
    let mut t = all[0].clone();
    for x in &all[1..] {
        let nt = common_case(&t, x)?;
        let id = int_digits(t.ty(), &t).max(int_digits(x.ty(), x));
        t = match nt {
            Ty::Dec(_, s) => TE::Lit(Lv::I(0), Ty::Dec((id as u32 + s as u32).min(38) as u8, s)),
            other => TE::Lit(Lv::I(0), other),
        };
        if let TE::Lit(_, Ty::Dec(p, s)) = &t {
            if *p < *s {
                t = TE::Lit(Lv::I(0), Ty::Dec(*s, *s));
            }
        }
    }
    Ok(t.ty())
}

pub fn arith(op: &str, a: TE, b: TE) -> Result<TE, String> {
    let (a, b) = {
        let a = if is_str_lit(&a) && b.ty() == Ty::Date { cast(a, Ty::Date)? } else { a };
        let b = if is_str_lit(&b) && a.ty() == Ty::Date { cast(b, Ty::Date)? } else { b };
        (a, b)
    };
    let ta = a.ty();
    let tb = b.ty();
    if ta == Ty::Ts || tb == Ty::Ts {
        return Err("arithmetic on TIMESTAMP values is not supported".into());
    }
    if ta == Ty::Date || tb == Ty::Date {
        return match (op, ta, tb) {
            ("+", Ty::Date, Ty::Int) => Ok(TE::Call("d_add_days".into(), vec![a, b], Ty::Date)),
            ("+", Ty::Int, Ty::Date) => Ok(TE::Call("d_add_days".into(), vec![b, a], Ty::Date)),
            ("-", Ty::Date, Ty::Int) => Ok(TE::Call("d_add_days".into(), vec![a, TE::Neg(Box::new(b), Ty::Int)], Ty::Date)),
            ("-", Ty::Date, Ty::Date) => Ok(TE::Call("d_sub".into(), vec![a, b], Ty::Int)),
            _ => Err(format!("unsupported date arithmetic {} {} {}", ta.name(), op, tb.name())),
        };
    }
    if !ta.is_num() || !tb.is_num() {
        return Err(format!("operator {} needs numbers, got {} and {}", op, ta.name(), tb.name()));
    }
    if op == "/" {
        return Ok(TE::Arith("/".into(), Box::new(cast(a, Ty::Dbl)?), Box::new(cast(b, Ty::Dbl)?), Ty::Dbl));
    }
    if ta == Ty::Dbl || tb == Ty::Dbl {
        if op == "//" {
            return Err("// needs integers".into());
        }
        return Ok(TE::Arith(op.into(), Box::new(cast(a, Ty::Dbl)?), Box::new(cast(b, Ty::Dbl)?), Ty::Dbl));
    }
    if matches!(ta, Ty::Dec(..)) || matches!(tb, Ty::Dec(..)) {
        let da = as_dec(a)?;
        let db = as_dec(b)?;
        let (p1, s1) = dec_ps(da.ty());
        let (p2, s2) = dec_ps(db.ty());
        match op {
            "+" | "-" => {
                let ms = s1.max(s2) as u32;
                let mw = p1.max(p2) as u32;
                let mwos = (p1 - s1).max(p2 - s2) as u32;
                let mut req = (ms + mwos).max(mw) + 1;
                if req > 18 && mw <= 18 {
                    req = 18;
                }
                let p = req.min(38).max(ms) as u8;
                let t = Ty::Dec(p, ms as u8);
                return Ok(TE::Arith(op.into(), Box::new(cast(da, t)?), Box::new(cast(db, t)?), t));
            }
            "*" => {
                let rs = s1 as u32 + s2 as u32;
                if rs > 38 {
                    return Err("decimal scale overflow in multiplication".into());
                }
                let mw = p1.max(p2) as u32;
                let mut rw = p1 as u32 + p2 as u32;
                if rw > 18 && mw <= 18 && rs < 18 {
                    rw = 18;
                }
                let p = rw.min(38).max(rs) as u8;
                return Ok(TE::Arith("*".into(), Box::new(da), Box::new(db), Ty::Dec(p, rs as u8)));
            }
            _ => return Err(format!("operator {} is not supported for decimals", op)),
        }
    }
    let t = if ta == Ty::Huge || tb == Ty::Huge { Ty::Huge } else { Ty::Int };
    Ok(TE::Arith(op.into(), Box::new(cast(a, t)?), Box::new(cast(b, t)?), t))
}

fn dec_ps(t: Ty) -> (u8, u8) {
    match t {
        Ty::Dec(p, s) => (p, s),
        _ => (18, 0),
    }
}

fn as_dec(e: TE) -> Result<TE, String> {
    match e.ty() {
        Ty::Dec(..) => Ok(e),
        Ty::Int => {
            let small = matches!(&e, TE::Lit(Lv::I(v), _) if *v >= i32::MIN as i128 && *v <= i32::MAX as i128);
            cast(e, Ty::Dec(if small { 10 } else { 19 }, 0))
        }
        Ty::Huge => cast(e, Ty::Dec(38, 0)),
        t => Err(format!("cannot use {} as decimal", t.name())),
    }
}

pub fn expr_name(e: &Expr, tables: &[Table], b: &Binder) -> String {
    match e {
        Expr::Col(t, n) => match b.resolve(t, n) {
            Ok((ti, ci)) => tables[ti].cols[ci].name.clone(),
            Err(_) => n.clone(),
        },
        Expr::Num(s) => s.clone(),
        Expr::Str(s) => format!("'{}'", s),
        Expr::Date(s) => format!("'{}'::DATE", s),
        Expr::Bool(v) => v.to_string(),
        Expr::Interval(n, u) => format!("to_{}s({})", u, n),
        Expr::Star => "*".into(),
        Expr::Bin(op, l, r) => {
            let o = match op.as_str() {
                "and" => "AND",
                "or" => "OR",
                x => x,
            };
            format!("({} {} {})", expr_name(l, tables, b), o, expr_name(r, tables, b))
        }
        Expr::Neg(a) => format!("-({})", expr_name(a, tables, b)),
        Expr::Not(a) => format!("(NOT {})", expr_name(a, tables, b)),
        Expr::Func(n, a, d, star) => {
            if *star {
                return "count_star()".into();
            }
            let args: Vec<String> = a.iter().map(|x| expr_name(x, tables, b)).collect();
            format!("{}({}{})", n, if *d { "DISTINCT " } else { "" }, args.join(", "))
        }
        Expr::Cast(a, t) => {
            let tn = match t {
                TypeName::Int => "BIGINT".to_string(),
                TypeName::Double => "DOUBLE".to_string(),
                TypeName::Dec(p, s) => format!("DECIMAL({},{})", p, s),
                TypeName::Varchar => "VARCHAR".to_string(),
                TypeName::Date => "DATE".to_string(),
                TypeName::Bool => "BOOLEAN".to_string(),
            };
            format!("CAST({} AS {})", expr_name(a, tables, b), tn)
        }
        Expr::Like(a, p, n) => format!("({} {}~~ {})", expr_name(a, tables, b), if *n { "!" } else { "" }, expr_name(p, tables, b)),
        Expr::InList(a, v, n) => {
            let args: Vec<String> = v.iter().map(|x| expr_name(x, tables, b)).collect();
            format!("({} {}IN ({}))", expr_name(a, tables, b), if *n { "NOT " } else { "" }, args.join(", "))
        }
        Expr::Between(a, l, h, n) => format!(
            "({} {}BETWEEN {} AND {})",
            expr_name(a, tables, b),
            if *n { "NOT " } else { "" },
            expr_name(l, tables, b),
            expr_name(h, tables, b)
        ),
        Expr::Case(o, w, e) => {
            let mut s = String::from("CASE ");
            if let Some(o) = o {
                s.push_str(&expr_name(o, tables, b));
                s.push(' ');
            }
            for (c, v) in w {
                s.push_str(&format!(" WHEN {} THEN {}", expr_name(c, tables, b), expr_name(v, tables, b)));
            }
            if let Some(e) = e {
                s.push_str(&format!(" ELSE {}", expr_name(e, tables, b)));
            }
            s.push_str(" END");
            s
        }
    }
}

pub fn build_plan(q: &Query, tables: Vec<Table>) -> Result<Plan, String> {
    for i in 0..tables.len() {
        for j in 0..i {
            if tables[i].alias == tables[j].alias {
                return Err(format!("table alias {} is used twice; give each table its own alias", tables[i].alias));
            }
        }
    }
    let nb = Binder::new(&tables);
    let mut items: Vec<(Expr, String)> = Vec::new();
    for (e, alias) in &q.items {
        if *e == Expr::Star {
            for t in &tables {
                for c in &t.cols {
                    let ce = Expr::Col(Some(t.alias.clone()), c.name.clone());
                    items.push((ce, c.name.clone()));
                }
            }
        } else {
            let n = match alias {
                Some(a) => a.clone(),
                None => expr_name(e, &tables, &nb),
            };
            items.push((e.clone(), n));
        }
    }
    let mut rb = Binder::new(&tables);
    let mut conds = Vec::new();
    for c in &q.conds {
        if contains_agg(c) {
            return Err("aggregates are not allowed in WHERE".into());
        }
        let te = rb.bind_bool(c)?;
        let mut parts = Vec::new();
        match te {
            TE::And(v) => parts.extend(v),
            t => parts.push(t),
        }
        for t in parts {
            for x in factor_or(t) {
                match x {
                    TE::Lit(Lv::B(true), _) => {}
                    x => conds.push(x),
                }
            }
        }
    }
    let is_agg = q.distinct
        || !q.group_by.is_empty()
        || items.iter().any(|(e, _)| contains_agg(e))
        || q.having.is_some()
        || q.order_by.iter().any(|(e, _)| contains_agg(e));
    let resolve_alias = |e: &Expr| -> Result<Option<usize>, String> {
        match e {
            Expr::Num(n) if !n.contains('.') => {
                let k: usize = n.parse().map_err(|_| "bad position".to_string())?;
                if k == 0 || k > items.len() {
                    return Err(format!("position {} is out of range", k));
                }
                Ok(Some(k - 1))
            }
            Expr::Col(None, n) => {
                if rb.resolve(&None, n).is_ok() {
                    return Ok(None);
                }
                Ok(items.iter().position(|(_, a)| a.eq_ignore_ascii_case(n)))
            }
            _ => Ok(None),
        }
    };
    let mut keys = Vec::new();
    let mut aggs = Vec::new();
    let mut having = None;
    let mut outputs = Vec::new();
    let mut order = Vec::new();
    let mut distinct_arg = None;
    if is_agg {
        let mut kb = Binder::new(&tables);
        if q.distinct {
            if !q.group_by.is_empty() {
                return Err("SELECT DISTINCT with GROUP BY is not supported".into());
            }
            for (e, _) in &items {
                if contains_agg(e) {
                    return Err("SELECT DISTINCT with aggregates is not supported".into());
                }
                let k = kb.bind(e)?;
                if !keys.iter().any(|x: &TE| x.sig() == k.sig()) {
                    keys.push(k);
                }
            }
        }
        for g in &q.group_by {
            let e = match resolve_alias(g)? {
                Some(i) => items[i].0.clone(),
                None => g.clone(),
            };
            if contains_agg(&e) {
                return Err("aggregates are not allowed in GROUP BY".into());
            }
            let k = kb.bind(&e)?;
            if !keys.iter().any(|x: &TE| x.sig() == k.sig()) {
                keys.push(k);
            }
        }
        let mut pb = Binder { tables: &tables, post: true, keys: keys.clone(), aggs: Vec::new() };
        for (e, n) in &items {
            let te = pb.bind(e)?;
            outputs.push((n.clone(), te));
        }
        if let Some(h) = &q.having {
            having = Some(pb.bind_bool(h)?);
        }
        for (e, desc) in &q.order_by {
            match resolve_alias(e)? {
                Some(i) => order.push((OrdKey::Out(i), *desc)),
                None => {
                    let te = pb.bind(e)?;
                    order.push((OrdKey::Expr(te), *desc));
                }
            }
        }
        aggs = pb.aggs;
        for a in &aggs {
            if a.kind == AggKind::CountDistinct {
                let s = a.arg.as_ref().unwrap();
                match &distinct_arg {
                    None => distinct_arg = Some(s.clone()),
                    Some(d) => {
                        let d: &TE = d;
                        if d.sig() != s.sig() {
                            return Err("count(DISTINCT ...) over more than one different expression is not supported".into());
                        }
                    }
                }
            }
        }
    } else {
        let mut pb = Binder::new(&tables);
        for (e, n) in &items {
            outputs.push((n.clone(), pb.bind(e)?));
        }
        for (e, desc) in &q.order_by {
            match resolve_alias(e)? {
                Some(i) => order.push((OrdKey::Out(i), *desc)),
                None => order.push((OrdKey::Expr(pb.bind(e)?), *desc)),
            }
        }
    }
    let n = tables.len();
    let mut probe = 0;
    for i in 0..n {
        if tables[i].size > tables[probe].size {
            probe = i;
        }
    }
    let mut filters: Vec<Vec<TE>> = vec![Vec::new(); n];
    let mut joins: Vec<(usize, usize, TE, TE)> = Vec::new();
    let mut others: Vec<TE> = Vec::new();
    for c in conds {
        let ts = c.tables();
        if ts.len() <= 1 {
            let t = if ts.is_empty() { probe } else { ts[0] };
            filters[t].push(c);
            continue;
        }
        if let TE::Cmp(op, a, b) = &c {
            let ta = a.tables();
            let tb = b.tables();
            if op == "=" && ta.len() == 1 && tb.len() == 1 && ta[0] != tb[0] {
                joins.push((ta[0], tb[0], (**a).clone(), (**b).clone()));
                continue;
            }
        }
        others.push(c);
    }
    let mut bound = vec![probe];
    let mut levels: Vec<Level> = Vec::new();
    let mut used = vec![false; joins.len()];
    while bound.len() < n {
        let mut best: Option<usize> = None;
        for t in 0..n {
            if bound.contains(&t) {
                continue;
            }
            let connected = joins.iter().enumerate().any(|(i, j)| !used[i] && ((j.0 == t && bound.contains(&j.1)) || (j.1 == t && bound.contains(&j.0))));
            if !connected {
                continue;
            }
            best = match best {
                None => Some(t),
                Some(b) => {
                    let fb = !filters[b].is_empty();
                    let ft = !filters[t].is_empty();
                    if (ft && !fb) || (ft == fb && tables[t].size < tables[b].size) {
                        Some(t)
                    } else {
                        Some(b)
                    }
                }
            };
        }
        let t = match best {
            Some(t) => t,
            None => return Err("every table must be joined by an equality condition to the others (cross joins are not supported)".into()),
        };
        let mut bk = Vec::new();
        let mut pk = Vec::new();
        for (i, j) in joins.iter().enumerate() {
            if used[i] {
                continue;
            }
            let (b, p) = if j.0 == t && bound.contains(&j.1) {
                (j.2.clone(), j.3.clone())
            } else if j.1 == t && bound.contains(&j.0) {
                (j.3.clone(), j.2.clone())
            } else {
                continue;
            };
            used[i] = true;
            let (b, p) = unify(b, p)?;
            bk.push(b);
            pk.push(p);
        }
        bound.push(t);
        levels.push(Level { table: t, build_keys: bk, probe_keys: pk, resid: Vec::new() });
    }
    for (i, j) in joins.iter().enumerate() {
        if !used[i] {
            let (a, b) = unify(j.2.clone(), j.3.clone())?;
            others.push(TE::Cmp("=".into(), Box::new(a), Box::new(b)));
        }
    }
    for c in others {
        let ts = c.tables();
        let mut placed = false;
        for li in 0..levels.len() {
            let mut b = vec![probe];
            for l in &levels[..=li] {
                b.push(l.table);
            }
            if ts.iter().all(|t| b.contains(t)) {
                levels[li].resid.push(c.clone());
                placed = true;
                break;
            }
        }
        if !placed {
            return Err("internal: could not place a join condition".into());
        }
    }
    if let Some(l) = q.limit {
        if l == 0 {
            return Err("LIMIT 0 is not supported".into());
        }
    }
    Ok(Plan {
        tables,
        probe,
        filters,
        levels,
        is_agg,
        keys,
        aggs,
        having,
        distinct_arg,
        outputs,
        order,
        limit: q.limit,
        offset: q.offset,
    })
}

fn conjuncts(e: &TE) -> Vec<TE> {
    match e {
        TE::And(v) => v.clone(),
        x => vec![x.clone()],
    }
}

fn factor_or(e: TE) -> Vec<TE> {
    let branches = match &e {
        TE::Or(v) => v.clone(),
        _ => return vec![e],
    };
    let lists: Vec<Vec<TE>> = branches.iter().map(conjuncts).collect();
    let mut common: Vec<TE> = Vec::new();
    for c in &lists[0] {
        let sig = c.sig();
        if lists[1..].iter().all(|l| l.iter().any(|x| x.sig() == sig)) && !common.iter().any(|x| x.sig() == sig) {
            common.push(c.clone());
        }
    }
    if common.is_empty() {
        return vec![e];
    }
    let sigs: Vec<String> = common.iter().map(|c| c.sig()).collect();
    let mut rest = Vec::new();
    let mut always = false;
    for l in lists {
        let r: Vec<TE> = l.into_iter().filter(|x| !sigs.contains(&x.sig())).collect();
        if r.is_empty() {
            always = true;
        } else if r.len() == 1 {
            rest.push(r.into_iter().next().unwrap());
        } else {
            rest.push(TE::And(r));
        }
    }
    if !always {
        common.push(TE::Or(rest));
    }
    common
}
