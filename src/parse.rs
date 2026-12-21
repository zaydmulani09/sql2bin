#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    Ident(String),
    QIdent(String),
    Str(String),
    Num(String),
    Sym(&'static str),
    End,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TypeName {
    Int,
    Double,
    Dec(u8, u8),
    Varchar,
    Date,
    Bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    Col(Option<String>, String),
    Num(String),
    Str(String),
    Date(String),
    Interval(i64, String),
    Bool(bool),
    Bin(String, Box<Expr>, Box<Expr>),
    Neg(Box<Expr>),
    Not(Box<Expr>),
    Func(String, Vec<Expr>, bool, bool),
    Case(Option<Box<Expr>>, Vec<(Expr, Expr)>, Option<Box<Expr>>),
    Cast(Box<Expr>, TypeName),
    Like(Box<Expr>, Box<Expr>, bool),
    InList(Box<Expr>, Vec<Expr>, bool),
    Between(Box<Expr>, Box<Expr>, Box<Expr>, bool),
    Star,
}

#[derive(Clone, Debug)]
pub struct TableRef {
    pub source: String,
    pub kind: String,
    pub alias: String,
}

#[derive(Clone, Debug)]
pub struct Query {
    pub distinct: bool,
    pub items: Vec<(Expr, Option<String>)>,
    pub from: Vec<TableRef>,
    pub conds: Vec<Expr>,
    pub group_by: Vec<Expr>,
    pub having: Option<Expr>,
    pub order_by: Vec<(Expr, bool)>,
    pub limit: Option<u64>,
    pub offset: u64,
}

pub fn lex(src: &str) -> Result<Vec<Tok>, String> {
    let c: Vec<char> = src.chars().collect();
    let mut i = 0;
    let mut out = Vec::new();
    let syms: [&'static str; 22] = [
        "<>", "!=", "<=", ">=", "||", "//", "::", "(", ")", ",", ".", "*", "+", "-", "/", "%", "=", "<", ">", ";", "[", "]",
    ];
    while i < c.len() {
        let ch = c[i];
        if ch.is_whitespace() {
            i += 1;
            continue;
        }
        if ch == '-' && i + 1 < c.len() && c[i + 1] == '-' {
            while i < c.len() && c[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if ch.is_ascii_alphabetic() || ch == '_' {
            let s = i;
            while i < c.len() && (c[i].is_ascii_alphanumeric() || c[i] == '_') {
                i += 1;
            }
            out.push(Tok::Ident(c[s..i].iter().collect::<String>()));
            continue;
        }
        if ch.is_ascii_digit() || (ch == '.' && i + 1 < c.len() && c[i + 1].is_ascii_digit()) {
            let s = i;
            while i < c.len() && c[i].is_ascii_digit() {
                i += 1;
            }
            if i < c.len() && c[i] == '.' {
                i += 1;
                while i < c.len() && c[i].is_ascii_digit() {
                    i += 1;
                }
            }
            if i < c.len() && (c[i] == 'e' || c[i] == 'E') {
                let save = i;
                i += 1;
                if i < c.len() && (c[i] == '+' || c[i] == '-') {
                    i += 1;
                }
                if i < c.len() && c[i].is_ascii_digit() {
                    while i < c.len() && c[i].is_ascii_digit() {
                        i += 1;
                    }
                } else {
                    i = save;
                }
            }
            out.push(Tok::Num(c[s..i].iter().collect()));
            continue;
        }
        if ch == '\'' || ch == '"' {
            let q = ch;
            i += 1;
            let mut s = String::new();
            loop {
                if i >= c.len() {
                    return Err("unterminated quoted literal".into());
                }
                if c[i] == q {
                    if i + 1 < c.len() && c[i + 1] == q {
                        s.push(q);
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                s.push(c[i]);
                i += 1;
            }
            out.push(if q == '\'' { Tok::Str(s) } else { Tok::QIdent(s) });
            continue;
        }
        let mut found = false;
        for s in syms.iter() {
            let n = s.chars().count();
            if i + n <= c.len() && c[i..i + n].iter().collect::<String>() == *s {
                out.push(Tok::Sym(s));
                i += n;
                found = true;
                break;
            }
        }
        if !found {
            return Err(format!("unexpected character '{}'", ch));
        }
    }
    out.push(Tok::End);
    Ok(out)
}

const RESERVED: &[&str] = &[
    "select", "from", "where", "group", "by", "having", "order", "limit", "offset", "and", "or", "not", "as", "on", "join", "inner",
    "left", "right", "full", "outer", "cross", "case", "when", "then", "else", "end", "asc", "desc", "in", "like", "between", "is",
    "null", "union", "distinct", "ilike",
];

pub struct Parser {
    t: Vec<Tok>,
    i: usize,
}

impl Parser {
    pub fn new(src: &str) -> Result<Parser, String> {
        Ok(Parser { t: lex(src)?, i: 0 })
    }

    fn peek(&self) -> &Tok {
        &self.t[self.i]
    }

    fn peek_at(&self, k: usize) -> &Tok {
        &self.t[(self.i + k).min(self.t.len() - 1)]
    }

    fn next(&mut self) -> Tok {
        let t = self.t[self.i].clone();
        if self.i < self.t.len() - 1 {
            self.i += 1;
        }
        t
    }

    fn is_kw(&self, k: &str) -> bool {
        matches!(self.peek(), Tok::Ident(s) if s.eq_ignore_ascii_case(k))
    }

    fn is_kw_at(&self, off: usize, k: &str) -> bool {
        matches!(self.peek_at(off), Tok::Ident(s) if s.eq_ignore_ascii_case(k))
    }

    fn eat_kw(&mut self, k: &str) -> bool {
        if self.is_kw(k) {
            self.next();
            true
        } else {
            false
        }
    }

    fn expect_kw(&mut self, k: &str) -> Result<(), String> {
        if self.eat_kw(k) {
            Ok(())
        } else {
            Err(format!("expected {} near {}", k.to_uppercase(), self.near()))
        }
    }

    fn is_sym(&self, s: &str) -> bool {
        matches!(self.peek(), Tok::Sym(x) if *x == s)
    }

    fn eat_sym(&mut self, s: &str) -> bool {
        if self.is_sym(s) {
            self.next();
            true
        } else {
            false
        }
    }

    fn expect_sym(&mut self, s: &str) -> Result<(), String> {
        if self.eat_sym(s) {
            Ok(())
        } else {
            Err(format!("expected '{}' near {}", s, self.near()))
        }
    }

    fn near(&self) -> String {
        match self.peek() {
            Tok::Ident(s) => format!("'{}'", s),
            Tok::QIdent(s) => format!("\"{}\"", s),
            Tok::Str(s) => format!("'{}'", s),
            Tok::Num(s) => s.clone(),
            Tok::Sym(s) => format!("'{}'", s),
            Tok::End => "end of query".into(),
        }
    }

    fn ident(&mut self) -> Result<String, String> {
        match self.next() {
            Tok::Ident(s) => Ok(s),
            Tok::QIdent(s) => Ok(s),
            _ => {
                self.i -= 1;
                Err(format!("expected identifier near {}", self.near()))
            }
        }
    }

    pub fn query(&mut self) -> Result<Query, String> {
        self.expect_kw("select")?;
        let distinct = self.eat_kw("distinct");
        let mut items = Vec::new();
        loop {
            if self.eat_sym("*") {
                items.push((Expr::Star, None));
            } else {
                let e = self.expr()?;
                let alias = if self.eat_kw("as") {
                    Some(self.ident()?)
                } else {
                    match self.peek().clone() {
                        Tok::Ident(s) if !RESERVED.contains(&s.to_lowercase().as_str()) => {
                            self.next();
                            Some(s)
                        }
                        Tok::QIdent(s) => {
                            self.next();
                            Some(s)
                        }
                        _ => None,
                    }
                };
                items.push((e, alias));
            }
            if !self.eat_sym(",") {
                break;
            }
        }
        self.expect_kw("from")?;
        let mut from = Vec::new();
        let mut conds = Vec::new();
        from.push(self.table_ref()?);
        loop {
            if self.eat_sym(",") {
                from.push(self.table_ref()?);
                continue;
            }
            if self.is_kw("join") || (self.is_kw("inner") && self.is_kw_at(1, "join")) {
                if self.eat_kw("inner") {}
                self.expect_kw("join")?;
                from.push(self.table_ref()?);
                self.expect_kw("on")?;
                let e = self.expr()?;
                split_and(e, &mut conds);
                continue;
            }
            if self.is_kw("left") || self.is_kw("right") || self.is_kw("full") || self.is_kw("cross") {
                return Err("only inner joins are supported".into());
            }
            break;
        }
        if self.eat_kw("where") {
            let e = self.expr()?;
            split_and(e, &mut conds);
        }
        let mut group_by = Vec::new();
        if self.eat_kw("group") {
            self.expect_kw("by")?;
            loop {
                group_by.push(self.expr()?);
                if !self.eat_sym(",") {
                    break;
                }
            }
        }
        let having = if self.eat_kw("having") { Some(self.expr()?) } else { None };
        let mut order_by = Vec::new();
        if self.eat_kw("order") {
            self.expect_kw("by")?;
            loop {
                let e = self.expr()?;
                let desc = if self.eat_kw("desc") {
                    true
                } else {
                    self.eat_kw("asc");
                    false
                };
                if self.eat_kw("nulls") {
                    if !self.eat_kw("first") {
                        self.expect_kw("last")?;
                    }
                }
                order_by.push((e, desc));
                if !self.eat_sym(",") {
                    break;
                }
            }
        }
        let mut limit = None;
        let mut offset = 0;
        loop {
            if self.eat_kw("limit") {
                match self.next() {
                    Tok::Num(n) => limit = Some(n.parse::<u64>().map_err(|_| "bad LIMIT".to_string())?),
                    _ => return Err("expected number after LIMIT".into()),
                }
            } else if self.eat_kw("offset") {
                match self.next() {
                    Tok::Num(n) => offset = n.parse::<u64>().map_err(|_| "bad OFFSET".to_string())?,
                    _ => return Err("expected number after OFFSET".into()),
                }
            } else {
                break;
            }
        }
        self.eat_sym(";");
        if *self.peek() != Tok::End {
            return Err(format!("unexpected {} after end of query", self.near()));
        }
        Ok(Query { distinct, items, from, conds, group_by, having, order_by, limit, offset })
    }

    fn table_ref(&mut self) -> Result<TableRef, String> {
        let (source, kind, default_alias) = match self.next() {
            Tok::Str(s) => {
                let a = stem(&s);
                (s, String::new(), a)
            }
            Tok::Ident(f) if (f.to_lowercase() == "read_csv" || f.to_lowercase() == "read_csv_auto" || f.to_lowercase() == "read_parquet") && self.is_sym("(") => {
                let f = f.to_lowercase();
                self.expect_sym("(")?;
                let p = match self.next() {
                    Tok::Str(s) => s,
                    _ => return Err(format!("{} expects a file path string", f)),
                };
                while self.eat_sym(",") {
                    self.expr()?;
                }
                self.expect_sym(")")?;
                let a = stem(&p);
                (p, if f == "read_parquet" { "parquet".to_string() } else { "csv".to_string() }, a)
            }
            Tok::Ident(s) | Tok::QIdent(s) => (s.clone(), "name".to_string(), s),
            Tok::Sym("(") => return Err("subqueries are not supported".into()),
            _ => {
                self.i -= 1;
                return Err(format!("expected a table near {}", self.near()));
            }
        };
        let alias = if self.eat_kw("as") {
            self.ident()?
        } else {
            match self.peek().clone() {
                Tok::Ident(s) if !RESERVED.contains(&s.to_lowercase().as_str()) && !s.eq_ignore_ascii_case("nulls") => {
                    self.next();
                    s
                }
                Tok::QIdent(s) => {
                    self.next();
                    s
                }
                _ => default_alias,
            }
        };
        Ok(TableRef { source, kind, alias: alias.to_lowercase() })
    }

    pub fn expr(&mut self) -> Result<Expr, String> {
        self.or_expr()
    }

    fn or_expr(&mut self) -> Result<Expr, String> {
        let mut l = self.and_expr()?;
        while self.eat_kw("or") {
            let r = self.and_expr()?;
            l = Expr::Bin("or".into(), Box::new(l), Box::new(r));
        }
        Ok(l)
    }

    fn and_expr(&mut self) -> Result<Expr, String> {
        let mut l = self.not_expr()?;
        while self.eat_kw("and") {
            let r = self.not_expr()?;
            l = Expr::Bin("and".into(), Box::new(l), Box::new(r));
        }
        Ok(l)
    }

    fn not_expr(&mut self) -> Result<Expr, String> {
        if self.eat_kw("not") {
            let e = self.not_expr()?;
            return Ok(Expr::Not(Box::new(e)));
        }
        self.cmp_expr()
    }

    fn cmp_expr(&mut self) -> Result<Expr, String> {
        let l = self.concat_expr()?;
        for op in ["=", "<>", "!=", "<=", ">=", "<", ">"] {
            if self.eat_sym(op) {
                let r = self.concat_expr()?;
                let op = if op == "!=" { "<>" } else { op };
                return Ok(Expr::Bin(op.into(), Box::new(l), Box::new(r)));
            }
        }
        let neg = if self.is_kw("not") && (self.is_kw_at(1, "like") || self.is_kw_at(1, "in") || self.is_kw_at(1, "between")) {
            self.next();
            true
        } else {
            false
        };
        if self.eat_kw("like") {
            let r = self.concat_expr()?;
            return Ok(Expr::Like(Box::new(l), Box::new(r), neg));
        }
        if self.eat_kw("in") {
            self.expect_sym("(")?;
            if self.is_kw("select") {
                return Err("subqueries are not supported".into());
            }
            let mut v = Vec::new();
            loop {
                v.push(self.expr()?);
                if !self.eat_sym(",") {
                    break;
                }
            }
            self.expect_sym(")")?;
            return Ok(Expr::InList(Box::new(l), v, neg));
        }
        if self.eat_kw("between") {
            let lo = self.concat_expr()?;
            self.expect_kw("and")?;
            let hi = self.concat_expr()?;
            return Ok(Expr::Between(Box::new(l), Box::new(lo), Box::new(hi), neg));
        }
        if neg {
            return Err("expected LIKE, IN or BETWEEN after NOT".into());
        }
        if self.is_kw("is") {
            return Err("IS [NOT] NULL is not supported (NULL values are not supported)".into());
        }
        if self.is_kw("ilike") {
            return Err("ILIKE is not supported".into());
        }
        Ok(l)
    }

    fn concat_expr(&mut self) -> Result<Expr, String> {
        let mut l = self.add_expr()?;
        while self.eat_sym("||") {
            let r = self.add_expr()?;
            l = Expr::Bin("||".into(), Box::new(l), Box::new(r));
        }
        Ok(l)
    }

    fn add_expr(&mut self) -> Result<Expr, String> {
        let mut l = self.mul_expr()?;
        loop {
            let op = if self.eat_sym("+") {
                "+"
            } else if self.eat_sym("-") {
                "-"
            } else {
                break;
            };
            let r = self.mul_expr()?;
            l = Expr::Bin(op.into(), Box::new(l), Box::new(r));
        }
        Ok(l)
    }

    fn mul_expr(&mut self) -> Result<Expr, String> {
        let mut l = self.unary()?;
        loop {
            let op = if self.eat_sym("*") {
                "*"
            } else if self.eat_sym("//") {
                "//"
            } else if self.eat_sym("/") {
                "/"
            } else if self.eat_sym("%") {
                "%"
            } else {
                break;
            };
            let r = self.unary()?;
            l = Expr::Bin(op.into(), Box::new(l), Box::new(r));
        }
        Ok(l)
    }

    fn unary(&mut self) -> Result<Expr, String> {
        if self.eat_sym("-") {
            let e = self.unary()?;
            return Ok(match e {
                Expr::Num(n) if !n.starts_with('-') => Expr::Num(format!("-{}", n)),
                e => Expr::Neg(Box::new(e)),
            });
        }
        if self.eat_sym("+") {
            return self.unary();
        }
        let mut e = self.primary()?;
        while self.eat_sym("::") {
            let t = self.type_name()?;
            e = Expr::Cast(Box::new(e), t);
        }
        Ok(e)
    }

    fn type_name(&mut self) -> Result<TypeName, String> {
        let n = self.ident()?.to_lowercase();
        let t = match n.as_str() {
            "integer" | "int" | "bigint" | "smallint" | "tinyint" | "int4" | "int8" | "hugeint" | "long" => TypeName::Int,
            "double" | "float" | "real" | "float8" | "float4" => {
                if self.is_kw("precision") {
                    self.next();
                }
                TypeName::Double
            }
            "decimal" | "numeric" => {
                let (mut p, mut s) = (18u8, 3u8);
                if self.eat_sym("(") {
                    p = self.small_num()?;
                    s = 0;
                    if self.eat_sym(",") {
                        s = self.small_num()?;
                    }
                    self.expect_sym(")")?;
                }
                if p == 0 || p > 38 || s > p {
                    return Err("invalid DECIMAL width/scale".into());
                }
                TypeName::Dec(p, s)
            }
            "varchar" | "text" | "string" | "char" | "bpchar" => {
                if self.eat_sym("(") {
                    self.small_num()?;
                    self.expect_sym(")")?;
                }
                TypeName::Varchar
            }
            "date" => TypeName::Date,
            "boolean" | "bool" => TypeName::Bool,
            _ => return Err(format!("unsupported type {}", n)),
        };
        Ok(t)
    }

    fn small_num(&mut self) -> Result<u8, String> {
        match self.next() {
            Tok::Num(n) => n.parse::<u8>().map_err(|_| "bad number".to_string()),
            _ => Err("expected a number".into()),
        }
    }

    fn primary(&mut self) -> Result<Expr, String> {
        let t = self.next();
        match t {
            Tok::Num(n) => Ok(Expr::Num(n)),
            Tok::Str(s) => Ok(Expr::Str(s)),
            Tok::Sym("(") => {
                if self.is_kw("select") {
                    return Err("subqueries are not supported".into());
                }
                let e = self.expr()?;
                self.expect_sym(")")?;
                Ok(e)
            }
            Tok::QIdent(s) => self.column_rest(s),
            Tok::Ident(orig) => {
                let s = orig.to_lowercase();
                match s.as_str() {
                    "true" => return Ok(Expr::Bool(true)),
                    "false" => return Ok(Expr::Bool(false)),
                    "null" => return Err("NULL is not supported".into()),
                    "date" => {
                        if let Tok::Str(v) = self.peek().clone() {
                            self.next();
                            return Ok(Expr::Date(v));
                        }
                    }
                    "interval" => return self.interval(),
                    "case" => return self.case_expr(),
                    "cast" if self.is_sym("(") => {
                        self.expect_sym("(")?;
                        let e = self.expr()?;
                        self.expect_kw("as")?;
                        let t = self.type_name()?;
                        self.expect_sym(")")?;
                        return Ok(Expr::Cast(Box::new(e), t));
                    }
                    "extract" if self.is_sym("(") => {
                        self.expect_sym("(")?;
                        let f = self.ident()?.to_lowercase();
                        self.expect_kw("from")?;
                        let e = self.expr()?;
                        self.expect_sym(")")?;
                        return Ok(Expr::Func(f, vec![e], false, false));
                    }
                    _ => {}
                }
                if self.is_sym("(") {
                    self.next();
                    if self.eat_sym("*") {
                        self.expect_sym(")")?;
                        return Ok(Expr::Func(s, vec![], false, true));
                    }
                    let distinct = self.eat_kw("distinct");
                    let mut args = Vec::new();
                    if !self.is_sym(")") {
                        loop {
                            args.push(self.expr()?);
                            if !self.eat_sym(",") {
                                break;
                            }
                        }
                    }
                    self.expect_sym(")")?;
                    if self.is_kw("over") {
                        return Err("window functions are not supported".into());
                    }
                    return Ok(Expr::Func(s, args, distinct, false));
                }
                if RESERVED.contains(&s.as_str()) {
                    self.i -= 1;
                    return Err(format!("unexpected {}", self.near()));
                }
                self.column_rest(orig)
            }
            _ => {
                self.i -= 1;
                Err(format!("unexpected {}", self.near()))
            }
        }
    }

    fn column_rest(&mut self, first: String) -> Result<Expr, String> {
        if self.eat_sym(".") {
            if self.eat_sym("*") {
                return Err("table.* is not supported".into());
            }
            let c = self.ident()?;
            return Ok(Expr::Col(Some(first.to_lowercase()), c));
        }
        Ok(Expr::Col(None, first))
    }

    fn interval(&mut self) -> Result<Expr, String> {
        let n: i64 = match self.next() {
            Tok::Str(s) => {
                let parts: Vec<&str> = s.split_whitespace().collect();
                if parts.len() == 2 {
                    let v = parts[0].parse::<i64>().map_err(|_| "bad interval".to_string())?;
                    return Ok(Expr::Interval(v, unit_name(parts[1])?));
                }
                s.trim().parse::<i64>().map_err(|_| "bad interval".to_string())?
            }
            Tok::Num(s) => s.parse::<i64>().map_err(|_| "bad interval".to_string())?,
            _ => return Err("bad interval literal".into()),
        };
        let u = self.ident()?;
        Ok(Expr::Interval(n, unit_name(&u)?))
    }

    fn case_expr(&mut self) -> Result<Expr, String> {
        let operand = if self.is_kw("when") { None } else { Some(Box::new(self.expr()?)) };
        let mut whens = Vec::new();
        while self.eat_kw("when") {
            let c = self.expr()?;
            self.expect_kw("then")?;
            let v = self.expr()?;
            whens.push((c, v));
        }
        if whens.is_empty() {
            return Err("CASE needs at least one WHEN".into());
        }
        let els = if self.eat_kw("else") { Some(Box::new(self.expr()?)) } else { None };
        self.expect_kw("end")?;
        Ok(Expr::Case(operand, whens, els))
    }
}

fn unit_name(u: &str) -> Result<String, String> {
    let u = u.to_lowercase();
    let r = match u.trim_end_matches('s') {
        "day" => "day",
        "month" => "month",
        "year" => "year",
        "week" => "week",
        _ => return Err(format!("unsupported interval unit {}", u)),
    };
    Ok(r.to_string())
}

fn stem(path: &str) -> String {
    let base = path.rsplit('/').next().unwrap_or(path);
    let base = base.split('.').next().unwrap_or(base);
    let s: String = base.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' }).collect();
    if s.is_empty() {
        "t".into()
    } else {
        s
    }
}

pub fn split_and(e: Expr, out: &mut Vec<Expr>) {
    match e {
        Expr::Bin(op, l, r) if op == "and" => {
            split_and(*l, out);
            split_and(*r, out);
        }
        e => out.push(e),
    }
}

pub fn parse_query(src: &str) -> Result<Query, String> {
    let mut p = Parser::new(src)?;
    p.query()
}
