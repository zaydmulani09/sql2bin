use crate::plan::{Agg, AggKind, Lv, OrdKey, Plan, TE};
use crate::schema::Ty;
use std::collections::BTreeSet;
use std::fmt::Write;

pub const RUNTIME: &str = include_str!("rt.c");
pub const RUNTIME_PQ: &str = include_str!("rt_pq.c");

const SCAN_TEMPLATE: &str = r#"
static @ATTR@ void scan_@N@_@V@(void *cxv, const file_t *f, size_t lo, size_t hi) {
    Ctx *cx = cxv;
    const char *base = f->base;
    const char *fs[@K@], *fe[@K@];
    static const signed char slot[@NS@] = {@SLOTS@};
    int col = 0;
    size_t fstart = lo, pos = lo;
    uint64_t inq = 0;
    char tail[64];
    while (pos < hi) {
        const char *p;
        size_t len = hi - pos;
        if (len >= 64) p = base + pos;
        else { memset(tail, ' ', 64); memcpy(tail, base + pos, len); p = tail; }
        uint64_t d, n, q;
        @MASK@(p, @DL@, &d, &n, &q);
        if (len < 64) { uint64_t m = (1ULL << len) - 1; d &= m; n &= m; q &= m; }
        if (q | inq) {
            uint64_t x = q;
            x ^= x << 1; x ^= x << 2; x ^= x << 4; x ^= x << 8; x ^= x << 16; x ^= x << 32;
            x ^= inq;
            inq = (uint64_t)((int64_t)x >> 63);
            d &= ~x;
            n &= ~x;
        }
        uint64_t s = col > @MAXC@ ? n : (d | n);
        while (s) {
            int b = __builtin_ctzll(s);
            size_t at = pos + (size_t)b;
            if ((n >> b) & 1) {
                int emit = 1;
                if (col <= @MAXC@) {
                    if (col < @MAXC@) {
                        if (col == 0 && at == fstart) emit = 0;
                        else die("a row of %s has fewer columns than expected", f->path);
                    } else if (col == 0 && at == fstart && @MAXC@ == 0 && @EMPTYSKIP@) emit = 0;
                    if (emit) {
                        int sl = slot[col];
                        if (sl >= 0) {
                            size_t e = at;
                            if (e > fstart && base[e - 1] == '\r') e--;
                            fs[sl] = base + fstart;
                            fe[sl] = base + e;
                        }
                    }
                }
                if (emit) @ROW@(cx, fs, fe);
                col = 0;
                fstart = at + 1;
                s = (d | n) & ~((2ULL << b) - 1);
            } else {
                if (col <= @MAXC@) {
                    int sl = slot[col];
                    if (sl >= 0) { fs[sl] = base + fstart; fe[sl] = base + at; }
                }
                col++;
                fstart = at + 1;
                s &= s - 1;
                if (col > @MAXC@) s &= n;
            }
        }
        pos += 64;
    }
    if (fstart < hi) {
        size_t at = hi;
        if (col < @MAXC@) die("a row of %s has fewer columns than expected", f->path);
        if (col <= @MAXC@) {
            int sl = slot[col];
            if (sl >= 0) {
                size_t e = at;
                if (e > fstart && base[e - 1] == '\r') e--;
                fs[sl] = base + fstart;
                fe[sl] = base + e;
            }
        }
        @ROW@(cx, fs, fe);
    }
}
"#;

pub struct Gen<'a> {
    p: &'a Plan,
    o: String,
    parse: Vec<Vec<usize>>,
    store: Vec<Vec<usize>>,
    level_of: Vec<Option<usize>>,
    nested: Vec<Option<usize>>,
    children: Vec<Vec<usize>>,
    build_order: Vec<usize>,
    tmp: std::cell::Cell<usize>,
    stage1_keys: Vec<TE>,
    has_distinct: bool,
    keep: bool,
}

pub fn cstr(s: &str) -> String {
    let mut r = String::from("\"");
    for b in s.bytes() {
        match b {
            b'"' => r.push_str("\\\""),
            b'\\' => r.push_str("\\\\"),
            b'\n' => r.push_str("\\n"),
            b'\r' => r.push_str("\\r"),
            b'\t' => r.push_str("\\t"),
            32..=126 => {
                if b == b'?' {
                    r.push_str("\\?");
                } else {
                    r.push(b as char);
                }
            }
            _ => {
                let _ = write!(r, "\\{:03o}", b);
            }
        }
    }
    r.push('"');
    r
}

fn i128_lit(v: i128) -> String {
    if v >= i64::MIN as i128 + 1 && v <= i64::MAX as i128 {
        format!("((i128)INT64_C({}))", v)
    } else {
        let u = v as u128;
        format!("((i128)(((unsigned __int128)UINT64_C({}) << 64) | (unsigned __int128)UINT64_C({})))", (u >> 64) as u64, u as u64)
    }
}

fn i64_lit(v: i128) -> String {
    if v == i64::MIN as i128 {
        "INT64_MIN".into()
    } else {
        format!("INT64_C({})", v)
    }
}

fn dbl_lit(v: f64) -> String {
    if v.is_nan() {
        "NAN".into()
    } else if v.is_infinite() {
        if v > 0.0 {
            "INFINITY".into()
        } else {
            "(-INFINITY)".into()
        }
    } else {
        format!("{:e}", v)
    }
}

fn pow_lit(t: Ty, k: u8) -> String {
    let v = 10i128.pow(k as u32);
    if t.cty() == "i128" {
        i128_lit(v)
    } else {
        i64_lit(v)
    }
}

pub fn hash_c(t: Ty, x: &str) -> String {
    match t {
        Ty::Str => format!("hstr({})", x),
        Ty::Dbl => format!("hdbl({})", x),
        Ty::Huge => format!("hi128({})", x),
        Ty::Dec(p, _) if p > 18 => format!("hi128({})", x),
        Ty::Date | Ty::Ts => format!("h64((uint64_t)(int64_t)({}))", x),
        _ => format!("h64((uint64_t)({}))", x),
    }
}

pub fn eq_c(t: Ty, a: &str, b: &str) -> String {
    if t == Ty::Str {
        format!("str_eq({}, {})", a, b)
    } else {
        format!("({} == {})", a, b)
    }
}

fn cmp_c(t: Ty, a: &str, b: &str) -> String {
    if t == Ty::Str {
        format!("str_cmp({}, {})", a, b)
    } else {
        format!("(({} > {}) - ({} < {}))", a, b, a, b)
    }
}

fn lt_c(t: Ty, a: &str, b: &str) -> String {
    if t == Ty::Str {
        format!("(str_cmp({}, {}) < 0)", a, b)
    } else {
        format!("({} < {})", a, b)
    }
}

fn out_c(t: Ty, x: &str) -> String {
    match t {
        Ty::Int | Ty::Huge => format!("out_int({})", x),
        Ty::Dec(_, s) => format!("out_dec({}, {})", x, s),
        Ty::Dbl => format!("out_dbl({})", x),
        Ty::Date => format!("out_date({})", x),
        Ty::Ts => format!("out_ts({})", x),
        Ty::Str => format!("out_str({})", x),
        Ty::Bool => format!("out_bool({})", x),
    }
}

fn parse_c(t: Ty, k: usize, name: &str) -> String {
    let n = cstr(name);
    match t {
        Ty::Int | Ty::Huge => format!("p_int(fs[{k}], fe[{k}], {n})"),
        Ty::Dec(p, s) => format!("p_dec(fs[{k}], fe[{k}], {s}, {p}, {n})"),
        Ty::Dbl => format!("p_dbl(fs[{k}], fe[{k}], {n})"),
        Ty::Date | Ty::Ts => format!("p_date(fs[{k}], fe[{k}], {n})"),
        Ty::Str => format!("p_str(fs[{k}], fe[{k}])"),
        Ty::Bool => format!("p_bool(fs[{k}], fe[{k}], {n})"),
    }
}

fn agg_state_ty(a: &Agg) -> &'static str {
    match a.kind {
        AggKind::CountStar | AggKind::Count | AggKind::CountDistinct => "int64_t",
        AggKind::Sum | AggKind::Avg => {
            if a.arg.as_ref().unwrap().ty() == Ty::Dbl {
                "double"
            } else {
                "i128"
            }
        }
        AggKind::Min | AggKind::Max => a.arg.as_ref().unwrap().ty().cty(),
    }
}

fn cols_of(e: &TE, t: usize, out: &mut BTreeSet<usize>) {
    e.walk(&mut |x| {
        if let TE::Col(tt, c, _) = x {
            if *tt == t {
                out.insert(*c);
            }
        }
    });
}

impl<'a> Gen<'a> {
    pub fn new(p: &'a Plan) -> Gen<'a> {
        let n = p.tables.len();
        let mut level_of = vec![None; n];
        for (i, l) in p.levels.iter().enumerate() {
            level_of[l.table] = Some(i);
        }
        let mut post: Vec<&TE> = Vec::new();
        for l in &p.levels {
            post.extend(l.probe_keys.iter());
            post.extend(l.resid.iter());
        }
        let mut finals: Vec<TE> = Vec::new();
        if p.is_agg {
            finals.extend(p.keys.iter().cloned());
            for a in &p.aggs {
                if let Some(x) = &a.arg {
                    finals.push(x.clone());
                }
            }
        } else {
            for (_, o) in &p.outputs {
                finals.push(o.clone());
            }
            for (k, _) in &p.order {
                if let OrdKey::Expr(e) = k {
                    finals.push(e.clone());
                }
            }
        }
        post.extend(finals.iter());
        let mut parse = vec![Vec::new(); n];
        let mut store = vec![Vec::new(); n];
        for t in 0..n {
            let mut st = BTreeSet::new();
            for e in &post {
                cols_of(e, t, &mut st);
            }
            let mut ps = st.clone();
            for e in &p.filters[t] {
                cols_of(e, t, &mut ps);
            }
            if let Some(li) = level_of[t] {
                for e in &p.levels[li].build_keys {
                    cols_of(e, t, &mut ps);
                }
            }
            parse[t] = ps.into_iter().collect();
            store[t] = st.into_iter().collect();
        }
        let has_distinct = p.distinct_arg.is_some();
        let mut stage1_keys = p.keys.clone();
        if let Some(d) = &p.distinct_arg {
            stage1_keys.push(d.clone());
        }
        let keep = p.tables.iter().any(|t| t.parquet);
        let nl = p.levels.len();
        let mut nested = vec![None; nl];
        let mut children = vec![Vec::new(); nl];
        for (li, l) in p.levels.iter().enumerate() {
            let mut refs = BTreeSet::new();
            for e in &l.probe_keys {
                for t in e.tables() {
                    refs.insert(t);
                }
            }
            if refs.len() == 1 {
                let pt = *refs.iter().next().unwrap();
                if pt != p.probe {
                    if let Some(pl) = level_of[pt] {
                        if pl < li {
                            nested[li] = Some(pl);
                            children[pl].push(li);
                        }
                    }
                }
            }
        }
        fn post_order(li: usize, ch: &Vec<Vec<usize>>, out: &mut Vec<usize>) {
            for &c in &ch[li] {
                post_order(c, ch, out);
            }
            out.push(li);
        }
        let mut build_order = Vec::new();
        for li in 0..nl {
            if nested[li].is_none() {
                post_order(li, &children, &mut build_order);
            }
        }
        Gen { p, o: String::new(), parse, store, level_of, nested, children, build_order, tmp: std::cell::Cell::new(0), stage1_keys, has_distinct, keep }
    }

    fn fresh(&self) -> usize {
        let v = self.tmp.get();
        self.tmp.set(v + 1);
        v
    }

    fn line(&mut self, s: &str) {
        self.o.push_str(s);
        self.o.push('\n');
    }

    pub fn ce(&self, e: &TE, col: &dyn Fn(usize, usize) -> String, g: &str) -> String {
        let r = |x: &TE| self.ce(x, col, g);
        match e {
            TE::Col(t, c, _) => col(*t, *c),
            TE::Lit(lv, t) => match (lv, t) {
                (Lv::I(v), Ty::Int) => i64_lit(*v),
                (Lv::I(v), Ty::Huge) => i128_lit(*v),
                (Lv::I(v), Ty::Dec(p, _)) => {
                    if *p > 18 {
                        i128_lit(*v)
                    } else {
                        i64_lit(*v)
                    }
                }
                (Lv::I(v), Ty::Bool) => format!("{}", (*v != 0) as i32),
                (Lv::I(v), _) => i64_lit(*v),
                (Lv::D(v), _) => dbl_lit(*v),
                (Lv::S(s), _) => format!("((str_t){{{}, {}}})", cstr(s), s.len()),
                (Lv::Date(z), _) => format!("((int32_t){})", z),
                (Lv::B(b), _) => format!("{}", *b as i32),
            },
            TE::Arith(op, a, b, t) => {
                let (x, y) = (r(a), r(b));
                match (t, op.as_str()) {
                    (Ty::Int, "//") => format!("i_div({}, {})", x, y),
                    (Ty::Int, "%") => format!("i_mod({}, {})", x, y),
                    (Ty::Huge, "//") => format!("h_div({}, {})", x, y),
                    (Ty::Huge, "%") => format!("h_mod({}, {})", x, y),
                    (Ty::Dbl, "%") => format!("fmod({}, {})", x, y),
                    (Ty::Dec(p, _), "*") if *p <= 18 => format!("ck_mul({}, {})", x, y),
                    (Ty::Dec(..), "*") => format!("(({}){} * ({}){})", t.cty(), x, t.cty(), y),
                    (Ty::Dec(p, _), "+") if *p <= 18 => format!("ck_add({}, {})", x, y),
                    (Ty::Dec(p, _), "-") if *p <= 18 => format!("ck_sub({}, {})", x, y),
                    (Ty::Int, "*") => format!("ck_mul({}, {})", x, y),
                    (Ty::Int, "+") => format!("ck_add({}, {})", x, y),
                    (Ty::Int, "-") => format!("ck_sub({}, {})", x, y),
                    _ => format!("({} {} {})", x, op, y),
                }
            }
            TE::Cmp(op, a, b) => {
                let t = a.ty();
                let (x, y) = (r(a), r(b));
                if t == Ty::Str {
                    match op.as_str() {
                        "=" => format!("str_eq({}, {})", x, y),
                        "<>" => format!("(!str_eq({}, {}))", x, y),
                        o => format!("(str_cmp({}, {}) {} 0)", x, y, o),
                    }
                } else {
                    let o = match op.as_str() {
                        "=" => "==",
                        "<>" => "!=",
                        o => o,
                    };
                    format!("({} {} {})", x, o, y)
                }
            }
            TE::And(v) => {
                if v.is_empty() {
                    "1".into()
                } else {
                    format!("({})", v.iter().map(|x| r(x)).collect::<Vec<_>>().join(" && "))
                }
            }
            TE::Or(v) => format!("({})", v.iter().map(|x| r(x)).collect::<Vec<_>>().join(" || ")),
            TE::Not(a) => format!("(!{})", r(a)),
            TE::Neg(a, _) => format!("(-{})", r(a)),
            TE::Cast(a, to) => self.cast_c(&r(a), a.ty(), *to),
            TE::Case(w, els, _) => {
                let mut s = String::new();
                for (c, v) in w {
                    let _ = write!(s, "({} ? {} : ", r(c), r(v));
                }
                s.push_str(&r(els));
                for _ in w {
                    s.push(')');
                }
                s
            }
            TE::Like(a, pat, neg) => {
                let x = r(a);
                let c = like_c(&x, pat);
                if *neg {
                    format!("(!{})", c)
                } else {
                    c
                }
            }
            TE::In(a, list, neg) => {
                let t = a.ty();
                let v = format!("_in{}", self.fresh());
                let parts: Vec<String> = list.iter().map(|x| eq_c(t, &v, &r(x))).collect();
                let s = format!("({{ {} {} = {}; ({}); }})", t.cty(), v, r(a), parts.join(" || "));
                if *neg {
                    format!("(!{})", s)
                } else {
                    s
                }
            }
            TE::Call(name, args, t) => {
                let a: Vec<String> = args.iter().map(|x| r(x)).collect();
                let (base, arg) = match name.split_once(':') {
                    Some((b, k)) => (b, k.parse::<u8>().unwrap_or(0)),
                    None => (name.as_str(), 0),
                };
                match base {
                    "abs" => {
                        if *t == Ty::Dbl {
                            format!("fabs({})", a[0])
                        } else {
                            let v = format!("_ab{}", self.fresh());
                            format!("({{ {} {} = {}; {} < 0 ? -{} : {}; }})", t.cty(), v, a[0], v, v, v)
                        }
                    }
                    "round_dbl" => format!("round_dbl({}, {})", a[0], a[1]),
                    "dec_round" => format!("(({})dec_down({}, {}))", t.cty(), a[0], arg),
                    "dec_floor" => format!("(({})dec_floor({}, {}))", t.cty(), a[0], arg),
                    "dec_ceil" => format!("(({})dec_ceil({}, {}))", t.cty(), a[0], arg),
                    "floor" => format!("floor({})", a[0]),
                    "ceil" => format!("ceil({})", a[0]),
                    "length" => format!("str_len({})", a[0]),
                    "upper" => format!("str_case({}, 1)", a[0]),
                    "lower" => format!("str_case({}, 0)", a[0]),
                    "substring" => format!("str_substr({}, {}, {})", a[0], a[1], a[2]),
                    "concat" => format!("str_concat({}, {})", a[0], a[1]),
                    "d_year" => format!("d_year({})", a[0]),
                    "d_month" => format!("d_month({})", a[0]),
                    "d_day" => format!("d_day({})", a[0]),
                    "d_quarter" => format!("((d_month({}) - 1) / 3 + 1)", a[0]),
                    "d_add_days" => format!("((int32_t)({} + {}))", a[0], a[1]),
                    "d_add_months" => format!("d_add_months({}, {})", a[0], a[1]),
                    "ts_date" => a[0].clone(),
                    "d_sub" => format!("((int64_t){} - (int64_t){})", a[0], a[1]),
                    "greatest" | "least" => {
                        let mut acc = a[0].clone();
                        for x in &a[1..] {
                            let i = self.fresh();
                            let less = lt_c(*t, &format!("_ga{}", i), &format!("_gb{}", i));
                            let pick = if base == "greatest" { format!("{} ? _gb{} : _ga{}", less, i, i) } else { format!("{} ? _ga{} : _gb{}", less, i, i) };
                            acc = format!("({{ {} _ga{} = {}; {} _gb{} = {}; {}; }})", t.cty(), i, acc, t.cty(), i, x, pick);
                        }
                        acc
                    }
                    _ => panic!("unknown call {}", name),
                }
            }
            TE::Key(i, _) => format!("{}->k{}", g, i),
            TE::AggRef(j, _) => self.agg_value(*j, g),
        }
    }

    fn agg_value(&self, j: usize, g: &str) -> String {
        let a = &self.p.aggs[j];
        match a.kind {
            AggKind::Avg => {
                let at = a.arg.as_ref().unwrap().ty();
                if at == Ty::Dbl {
                    format!("({}->a{} / (double){}->c{})", g, j, g, j)
                } else {
                    let grouped = !self.p.keys.is_empty();
                    let has_sum = self.p.aggs.iter().any(|b| (b.kind == AggKind::Sum || b.kind == AggKind::Count) && b.arg.as_ref().map(|x| x.sig()) == a.arg.as_ref().map(|x| x.sig()));
                    let f = match at {
                        Ty::Dec(..) if has_sum => "avg_dd",
                        Ty::Dec(..) => "avg_ld",
                        _ if grouped && !has_sum => "avg_ld",
                        _ => "avg_dd",
                    };
                    format!("{}({}->a{}, {}->c{}, {})", f, g, j, g, j, at.scale())
                }
            }
            _ => format!("{}->a{}", g, j),
        }
    }

    fn cast_c(&self, x: &str, from: Ty, to: Ty) -> String {
        let ct = to.cty();
        match (from, to) {
            (a, b) if a == b => x.to_string(),
            (Ty::Int | Ty::Huge | Ty::Bool, Ty::Dec(_, s)) => format!("(({}){} * {})", ct, x, pow_lit(to, s)),
            (Ty::Int | Ty::Huge | Ty::Bool, Ty::Dbl) => format!("((double){})", x),
            (Ty::Int | Ty::Bool, Ty::Huge) | (Ty::Huge | Ty::Bool, Ty::Int) => format!("(({}){})", ct, x),
            (Ty::Dec(_, s1), Ty::Dec(_, s2)) => {
                if s1 == s2 {
                    format!("(({}){})", ct, x)
                } else if s2 > s1 {
                    format!("(({}){} * {})", ct, x, pow_lit(to, s2 - s1))
                } else {
                    format!("(({})dec_down({}, {}))", ct, x, s1 - s2)
                }
            }
            (Ty::Dec(p, s), Ty::Dbl) => {
                if p <= 18 {
                    format!("((double){} / P10D[{}])", x, s)
                } else {
                    format!("dec_to_dbl({}, {})", x, s)
                }
            }
            (Ty::Dec(_, s), Ty::Int | Ty::Huge) => format!("(({})dec_down({}, {}))", ct, x, s),
            (Ty::Dbl, Ty::Int | Ty::Huge) => format!("(({})nearbyint({}))", ct, x),
            (Ty::Dbl, Ty::Dec(_, s)) => format!("(({})dbl_to_dec({}, {}))", ct, x, s),
            (Ty::Int | Ty::Huge, Ty::Bool) => format!("({} != 0)", x),
            (Ty::Int | Ty::Huge, Ty::Str) => format!("s_from_int({})", x),
            (Ty::Dec(_, s), Ty::Str) => format!("s_from_dec({}, {})", x, s),
            (Ty::Dbl, Ty::Str) => format!("s_from_dbl({})", x),
            (Ty::Date, Ty::Str) => format!("s_from_date({})", x),
            (Ty::Ts, Ty::Str) => format!("s_from_ts({})", x),
            (Ty::Date, Ty::Ts) | (Ty::Ts, Ty::Date) => x.to_string(),
            (Ty::Bool, Ty::Str) => format!("s_from_bool({})", x),
            (Ty::Str, t) => {
                let v = format!("_cs{}", self.fresh());
                let inner = match t {
                    Ty::Int | Ty::Huge => format!("p_int({v}.p, {v}.p + {v}.n, \"CAST\")"),
                    Ty::Dbl => format!("p_dbl({v}.p, {v}.p + {v}.n, \"CAST\")"),
                    Ty::Dec(p, s) => format!("p_dec({v}.p, {v}.p + {v}.n, {}, {}, \"CAST\")", s, p.min(18)),
                    Ty::Date | Ty::Ts => format!("p_date({v}.p, {v}.p + {v}.n, \"CAST\")"),
                    Ty::Bool => format!("p_bool({v}.p, {v}.p + {v}.n, \"CAST\")"),
                    Ty::Str => v.clone(),
                };
                format!("({{ str_t {} = {}; ({}){}; }})", v, x, ct, inner)
            }
            _ => format!("(({}){})", ct, x),
        }
    }

    pub fn generate(mut self, with_runtime: bool) -> String {
        let p = self.p;
        if with_runtime {
            if self.keep {
                let zstd = p.tables.iter().any(|t| t.codecs.contains(&6));
                let zlib = p.tables.iter().any(|t| t.codecs.contains(&2));
                let _ = writeln!(self.o, "#define PQ_ZSTD {}\n#define PQ_ZLIB {}", zstd as i32, zlib as i32);
            }
            self.o.push_str(RUNTIME);
            self.o.push('\n');
            if self.keep {
                self.o.push_str(RUNTIME_PQ);
                self.o.push('\n');
            }
        }
        for (i, t) in p.tables.iter().enumerate() {
            if t.parquet {
                let l = format!("static pq_t PQ{} = {{{{{}, {}, 0, 0, NULL, 0, 0}}, 0, 0, NULL, NULL}};", i, cstr(&t.path), cstr(&t.header_line));
                self.line(&l);
                continue;
            }
            let hdr = if t.header { cstr(&t.header_line) } else { "NULL".into() };
            let l = format!("static file_t F{} = {{{}, {}, {}, {}, NULL, 0, 0}};", i, cstr(&t.path), hdr, t.delim as i32, t.header as i32);
            self.line(&l);
        }
        if self.keep {
            self.line("static inline str_t str_keep(str_t s) { char *p = arena_alloc((size_t)s.n + 1); memcpy(p, s.p, (size_t)s.n); return (str_t){p, s.n}; }");
        }
        self.line("");
        for (li, l) in p.levels.iter().enumerate() {
            let t = l.table;
            let mut s = format!("typedef struct {{\n    uint64_t h;\n");
            for (k, e) in l.build_keys.iter().enumerate() {
                let _ = writeln!(s, "    {} k{};", e.ty().cty(), k);
            }
            for &c in &self.store[t] {
                let _ = writeln!(s, "    {} c{};", p.tables[t].cols[c].ty.cty(), c);
            }
            for &c in &self.children[li] {
                let _ = writeln!(s, "    uint32_t r{};", c);
            }
            let _ = write!(s, "}} B{};\ntypedef struct {{ B{} *rows; uint32_t *heads, *next; size_t n, mask; }} J{}_t;\nstatic J{}_t J{};\n", li, li, li, li, li);
            self.o.push_str(&s);
        }
        if p.is_agg {
            self.gen_entry_struct("G", &self.stage1_keys.clone(), true);
            if self.has_distinct {
                self.gen_entry_struct("G2", &p.keys.clone(), false);
            }
        } else {
            let mut s = String::from("typedef struct {\n");
            for (i, (_, o)) in p.outputs.iter().enumerate() {
                let _ = writeln!(s, "    {} o{};", o.ty().cty(), i);
            }
            for (k, (o, _)) in p.order.iter().enumerate() {
                if let OrdKey::Expr(e) = o {
                    let _ = writeln!(s, "    {} s{};", e.ty().cty(), k);
                }
            }
            if p.outputs.is_empty() {
                s.push_str("    int dummy;\n");
            }
            s.push_str("} R;\n");
            self.o.push_str(&s);
        }
        if p.is_agg {
            if !self.stage1_keys.is_empty() {
                self.line("typedef struct { G *e; size_t n, cap; uint32_t *idx; size_t mask; size_t lim; int spilled; G *pb[64]; size_t pn[64], pc[64]; } HT;");
            }
            if self.has_distinct && !p.keys.is_empty() {
                self.line("typedef struct { G2 *e; size_t n, cap; uint32_t *idx; size_t mask; } HT2;");
            }
        }
        let mut s = String::from("typedef struct {\n");
        for (li, _) in p.levels.iter().enumerate() {
            let _ = writeln!(s, "    B{} *bv{};\n    size_t bn{}, bc{};", li, li, li, li);
        }
        if p.is_agg {
            if self.stage1_keys.is_empty() {
                s.push_str("    G gl;\n    int64_t gn;\n");
            } else {
                s.push_str("    HT ht;\n");
            }
        } else {
            s.push_str("    R *rv;\n    size_t rn, rc;\n");
        }
        s.push_str("    char pad[64];\n} Ctx;\n");
        self.o.push_str(&s);
        if p.is_agg {
            self.gen_ht("G", "HT", "ht", &self.stage1_keys.clone());
            self.gen_merge("G", true);
            if self.has_distinct {
                self.gen_ht("G2", "HT2", "ht2", &p.keys.clone());
                self.gen_merge("G2", false);
            }
        } else {
            self.gen_proj_helpers();
        }
        for li in self.build_order.clone() {
            let t = p.levels[li].table;
            self.gen_build_row(li, t);
            self.gen_scanner(t);
            self.gen_build_index(li);
        }
        self.gen_probe_row();
        self.gen_scanner(p.probe);
        if p.is_agg {
            self.gen_agg_finish();
        } else {
            self.gen_proj_finish();
        }
        self.gen_main();
        self.o
    }

    fn gen_entry_struct(&mut self, name: &str, keys: &[TE], stage1: bool) {
        let mut s = String::from("typedef struct {\n    uint64_t h;\n");
        for (i, k) in keys.iter().enumerate() {
            let _ = writeln!(s, "    {} k{};", k.ty().cty(), i);
        }
        for (j, a) in self.p.aggs.iter().enumerate() {
            if stage1 && a.kind == AggKind::CountDistinct {
                continue;
            }
            let _ = writeln!(s, "    {} a{};", agg_state_ty(a), j);
            if a.kind == AggKind::Avg {
                let _ = writeln!(s, "    int64_t c{};", j);
            }
        }
        let _ = writeln!(s, "}} {};", name);
        self.o.push_str(&s);
    }

    fn key_hash(&self, keys: &[(Ty, String)]) -> String {
        if keys.is_empty() {
            return "0".into();
        }
        let mut h = hash_c(keys[0].0, &keys[0].1);
        for (t, x) in &keys[1..] {
            h = format!("hcomb({}, {})", h, hash_c(*t, x));
        }
        h
    }

    fn gen_ht(&mut self, g: &str, ht: &str, pre: &str, keys: &[TE]) {
        if keys.is_empty() {
            return;
        }
        let params: Vec<String> = keys.iter().enumerate().map(|(i, k)| format!("{} k{}", k.ty().cty(), i)).collect();
        let eqs: Vec<String> = keys.iter().enumerate().map(|(i, k)| eq_c(k.ty(), &format!("e->k{}", i), &format!("k{}", i))).collect();
        let eqs2: Vec<String> = keys.iter().enumerate().map(|(i, k)| eq_c(k.ty(), &format!("e->k{}", i), &format!("s->k{}", i))).collect();
        let sets: Vec<String> = keys.iter().enumerate().map(|(i, k)| format!("e->k{} = {};", i, self.keep_c(k.ty(), &format!("k{}", i)))).collect();
        let code = format!(
            r#"static void {pre}_init({ht} *t, size_t cap) {{
    size_t sz = 16;
    while (sz < cap * 2) sz <<= 1;
    t->mask = sz - 1;
    t->idx = xcalloc(sz, sizeof(uint32_t));
    t->cap = cap < 16 ? 16 : cap;
    t->e = xmalloc(t->cap * sizeof({g}));
    t->n = 0;
}}
static void {pre}_grow({ht} *t) {{
    size_t nm = (t->mask + 1) * 2 - 1;
    uint32_t *ni = xcalloc(nm + 1, sizeof(uint32_t));
    for (size_t i = 0; i < t->n; i++) {{
        size_t j = t->e[i].h & nm;
        while (ni[j]) j = (j + 1) & nm;
        ni[j] = (uint32_t)(i + 1);
    }}
    free(t->idx);
    t->idx = ni;
    t->mask = nm;
}}
static inline size_t {pre}_slot({ht} *t, uint64_t h) {{
    if ((t->n + 1) * 2 > t->mask + 1) {pre}_grow(t);
    size_t i = h & t->mask;
    while (t->idx[i]) i = (i + 1) & t->mask;
    if (t->n == t->cap) {{ t->cap *= 2; t->e = xrealloc(t->e, t->cap * sizeof({g})); }}
    t->idx[i] = (uint32_t)(t->n + 1);
    return t->n++;
}}
{spill}static inline __attribute__((always_inline)) {g} *{pre}_get({ht} *t, uint64_t h, {params}, int *isnew) {{
    {spillcheck}size_t i = h & t->mask;
    for (;;) {{
        uint32_t x = t->idx[i];
        if (!x) break;
        {g} *e = &t->e[x - 1];
        if (e->h == h && {eqs}) {{ *isnew = 0; return e; }}
        i = (i + 1) & t->mask;
    }}
    size_t si = {pre}_slot(t, h);
    {g} *e = &t->e[si];
    memset(e, 0, sizeof *e);
    e->h = h;
    {sets}
    *isnew = 1;
    return e;
}}
static {g} *{pre}_find({ht} *t, const {g} *s, int *isnew) {{
    size_t i = s->h & t->mask;
    for (;;) {{
        uint32_t x = t->idx[i];
        if (!x) break;
        {g} *e = &t->e[x - 1];
        if (e->h == s->h && {eqs2}) {{ *isnew = 0; return e; }}
        i = (i + 1) & t->mask;
    }}
    size_t si = {pre}_slot(t, s->h);
    {g} *e = &t->e[si];
    *isnew = 1;
    return e;
}}
"#,
            g = g,
            ht = ht,
            pre = pre,
            params = params.join(", "),
            eqs = eqs.join(" && "),
            eqs2 = eqs2.join(" && "),
            sets = sets.join(" "),
            spill = if g == "G" {
                format!("static __attribute__((noinline)) void {pre}_spill({ht} *t) {{\n    for (size_t i = 0; i < t->n; i++) {{\n        int q = (int)(t->e[i].h >> 58);\n        if (t->pn[q] == t->pc[q]) {{ t->pc[q] = t->pc[q] ? t->pc[q] * 2 : 1024; t->pb[q] = xrealloc(t->pb[q], t->pc[q] * sizeof({g})); }}\n        t->pb[q][t->pn[q]++] = t->e[i];\n    }}\n    memset(t->idx, 0, (t->mask + 1) * sizeof(uint32_t));\n    t->n = 0;\n    t->spilled = 1;\n}}\n", pre = pre, ht = ht, g = g)
            } else {
                String::new()
            },
            spillcheck = if g == "G" { format!("if (__builtin_expect(t->lim && t->n >= t->lim, 0)) {}_spill(t);\n    ", pre) } else { String::new() },
        );
        self.o.push_str(&code);
    }

    fn gen_merge(&mut self, g: &str, stage1: bool) {
        let mut s = format!("static inline void {}_merge({} *d, const {} *s) {{\n", g.to_lowercase(), g, g);
        for (j, a) in self.p.aggs.iter().enumerate() {
            if stage1 && a.kind == AggKind::CountDistinct {
                continue;
            }
            match a.kind {
                AggKind::CountStar | AggKind::Count | AggKind::CountDistinct | AggKind::Sum => {
                    let _ = writeln!(s, "    d->a{j} += s->a{j};");
                }
                AggKind::Avg => {
                    let _ = writeln!(s, "    d->a{j} += s->a{j};\n    d->c{j} += s->c{j};");
                }
                AggKind::Min | AggKind::Max => {
                    let t = a.arg.as_ref().unwrap().ty();
                    let c = if a.kind == AggKind::Min { lt_c(t, &format!("s->a{}", j), &format!("d->a{}", j)) } else { lt_c(t, &format!("d->a{}", j), &format!("s->a{}", j)) };
                    let _ = writeln!(s, "    if ({}) d->a{j} = s->a{j};", c);
                }
            }
        }
        s.push_str("}\n");
        self.o.push_str(&s);
    }

    fn gen_proj_helpers(&mut self) {
        let p = self.p;
        let mut s = String::from("static int r_cmp(const R *a, const R *b) {\n    int c;\n");
        for (k, (o, desc)) in p.order.iter().enumerate() {
            let (t, fa, fb) = match o {
                OrdKey::Out(i) => (p.outputs[*i].1.ty(), format!("a->o{}", i), format!("b->o{}", i)),
                OrdKey::Expr(e) => (e.ty(), format!("a->s{}", k), format!("b->s{}", k)),
            };
            let c = cmp_c(t, &fa, &fb);
            let _ = writeln!(s, "    c = {};\n    if (c) return {}c;", c, if *desc { "-" } else { "" });
        }
        s.push_str("    return 0;\n}\nstatic int r_qcmp(const void *a, const void *b) { return r_cmp(a, b); }\n");
        s.push_str(
            r#"static inline void r_push(Ctx *cx, const R *r) {
    if (cx->rn == cx->rc) { cx->rc = cx->rc ? cx->rc * 2 : 1024; cx->rv = xrealloc(cx->rv, cx->rc * sizeof(R)); }
    cx->rv[cx->rn++] = *r;
}
static void r_sift_down(R *h, size_t n, size_t i) {
    for (;;) {
        size_t l = 2 * i + 1, r = l + 1, m = i;
        if (l < n && r_cmp(&h[l], &h[m]) > 0) m = l;
        if (r < n && r_cmp(&h[r], &h[m]) > 0) m = r;
        if (m == i) return;
        R t = h[i]; h[i] = h[m]; h[m] = t;
        i = m;
    }
}
static inline void r_heap(Ctx *cx, const R *r, size_t k) {
    if (cx->rn < k) {
        r_push(cx, r);
        size_t i = cx->rn - 1;
        while (i > 0) {
            size_t pa = (i - 1) / 2;
            if (r_cmp(&cx->rv[i], &cx->rv[pa]) <= 0) break;
            R t = cx->rv[i]; cx->rv[i] = cx->rv[pa]; cx->rv[pa] = t;
            i = pa;
        }
    } else if (r_cmp(r, &cx->rv[0]) < 0) {
        cx->rv[0] = *r;
        r_sift_down(cx->rv, cx->rn, 0);
    }
}
"#,
        );
        self.o.push_str(&s);
    }

    fn emit_parse(&self, t: usize, c: usize, ind: &str, out: &mut String) {
        let slot = self.parse[t].iter().position(|&x| x == c).unwrap();
        let col = &self.p.tables[t].cols[c];
        if self.p.tables[t].parquet {
            let _ = writeln!(out, "{}const {} v{} = ((const {} *)cols[{}])[i];", ind, col.ty.cty(), c, col.ty.cty(), slot);
            return;
        }
        let _ = writeln!(out, "{}const {} v{} = {};", ind, col.ty.cty(), c, parse_c(col.ty, slot, &col.name));
    }

    fn ensure_parsed(&self, t: usize, e: &TE, parsed: &mut BTreeSet<usize>, ind: &str, out: &mut String) {
        let mut need = BTreeSet::new();
        cols_of(e, t, &mut need);
        for c in need {
            if parsed.insert(c) {
                self.emit_parse(t, c, ind, out);
            }
        }
    }

    fn row_params(&self, t: usize) -> &'static str {
        if self.p.tables[t].parquet {
            "Ctx *cx, void *const *cols, size_t i"
        } else {
            "Ctx *cx, const char **fs, const char **fe"
        }
    }

    fn keep_c(&self, t: Ty, x: &str) -> String {
        if self.keep && t == Ty::Str {
            format!("str_keep({})", x)
        } else {
            x.to_string()
        }
    }

    fn gen_build_row(&mut self, li: usize, t: usize) {
        let p = self.p;
        let mut s = format!("static inline __attribute__((always_inline)) void row_{}({}) {{\n", t, self.row_params(t));
        let mut parsed = BTreeSet::new();
        let colf = |_t: usize, c: usize| format!("v{}", c);
        for f in &p.filters[t] {
            let mut need = BTreeSet::new();
            cols_of(f, t, &mut need);
            for c in need {
                if parsed.insert(c) {
                    self.emit_parse(t, c, "    ", &mut s);
                }
            }
            let _ = writeln!(s, "    if (!{}) return;", self.ce(f, &colf, "g"));
        }
        for &c in &self.parse[t] {
            if parsed.insert(c) {
                self.emit_parse(t, c, "    ", &mut s);
            }
        }
        let _ = writeln!(s, "    B{} bb;", li);
        for &c in &self.store[t] {
            let _ = writeln!(s, "    bb.c{} = {};", c, self.keep_c(p.tables[t].cols[c].ty, &format!("v{}", c)));
        }
        let mut hk = Vec::new();
        for (k, e) in p.levels[li].build_keys.iter().enumerate() {
            let _ = writeln!(s, "    bb.k{} = {};", k, self.keep_c(e.ty(), &self.ce(e, &colf, "g")));
            hk.push((e.ty(), format!("bb.k{}", k)));
        }
        let _ = writeln!(s, "    bb.h = {};", self.key_hash(&hk));
        let level_of = self.level_of.clone();
        let pcolf = move |tt: usize, c: usize| -> String {
            if tt == t {
                format!("v{}", c)
            } else {
                format!("b{}->c{}", level_of[tt].unwrap(), c)
            }
        };
        let mut ind = String::from("    ");
        for &ch in &self.children[li] {
            let cl = &p.levels[ch];
            let mut ck = Vec::new();
            for (k, e) in cl.probe_keys.iter().enumerate() {
                let _ = writeln!(s, "{}const {} pn{}_{} = {};", ind, e.ty().cty(), ch, k, self.ce(e, &pcolf, "g"));
                ck.push((e.ty(), format!("pn{}_{}", ch, k)));
            }
            let _ = writeln!(s, "{}const uint64_t hn{} = {};", ind, ch, self.key_hash(&ck));
            let _ = writeln!(s, "{}for (uint32_t j{c} = J{c}.heads[hn{c} & J{c}.mask]; j{c}; j{c} = J{c}.next[j{c} - 1]) {{", ind, c = ch);
            ind.push_str("    ");
            let eqs: Vec<String> = ck.iter().enumerate().map(|(k, (ty, x))| eq_c(*ty, &format!("b{}->k{}", ch, k), x)).collect();
            let _ = writeln!(s, "{}const B{c} *b{c} = &J{c}.rows[j{c} - 1];", ind, c = ch);
            let _ = writeln!(s, "{}if (b{c}->h != hn{c} || !({})) continue;", ind, eqs.join(" && "), c = ch);
            for r in &cl.resid {
                if r.tables().iter().all(|&x| x == t || x == cl.table) {
                    let _ = writeln!(s, "{}if (!{}) continue;", ind, self.ce(r, &pcolf, "g"));
                }
            }
            let _ = writeln!(s, "{}bb.r{c} = j{c} - 1;", ind, c = ch);
        }
        let _ = writeln!(
            s,
            "{ind}if (cx->bn{li} == cx->bc{li}) {{ cx->bc{li} = cx->bc{li} ? cx->bc{li} * 2 : 1024; cx->bv{li} = xrealloc(cx->bv{li}, cx->bc{li} * sizeof(B{li})); }}\n{ind}cx->bv{li}[cx->bn{li}++] = bb;",
            li = li,
            ind = ind
        );
        while ind.len() > 4 {
            ind.truncate(ind.len() - 4);
            let _ = writeln!(s, "{}}}", ind);
        }
        s.push_str("}\n");
        self.o.push_str(&s);
    }

    fn gen_build_index(&mut self, li: usize) {
        let code = format!(
            r#"static void bidx_{li}_task(void *v, int tid) {{
    (void)v;
    size_t n = J{li}.n, lo = n * (size_t)tid / (size_t)g_nthreads, hi = n * (size_t)(tid + 1) / (size_t)g_nthreads;
    for (size_t j = lo; j < hi; j++) {{
        uint32_t old = __atomic_exchange_n(&J{li}.heads[J{li}.rows[j].h & J{li}.mask], (uint32_t)(j + 1), __ATOMIC_RELAXED);
        J{li}.next[j] = old;
    }}
}}
static void build_index_{li}(Ctx *cxs) {{
    size_t n = 0;
    for (int t = 0; t < g_nthreads; t++) n += cxs[t].bn{li};
    if (n >= 0xffffffffu) die("build side too large");
    J{li}.rows = xmalloc(n * sizeof(B{li}) + 1);
    size_t o = 0;
    for (int t = 0; t < g_nthreads; t++) {{
        if (cxs[t].bn{li}) memcpy(J{li}.rows + o, cxs[t].bv{li}, cxs[t].bn{li} * sizeof(B{li}));
        o += cxs[t].bn{li};
        free(cxs[t].bv{li});
        cxs[t].bv{li} = NULL;
    }}
    J{li}.n = n;
    size_t sz = 16;
    while (sz < n * 2) sz <<= 1;
    J{li}.mask = sz - 1;
    J{li}.heads = xcalloc(sz, sizeof(uint32_t));
    J{li}.next = xmalloc(n * sizeof(uint32_t) + 4);
    run_threads(bidx_{li}_task, NULL);
}}
"#,
            li = li
        );
        self.o.push_str(&code);
    }

    fn gen_scanner(&mut self, t: usize) {
        let tab = &self.p.tables[t];
        if tab.parquet {
            let ent: Vec<String> = self.parse[t].iter().map(|&c| {
                let pc = &tab.pq[c];
                format!("{{{}, {}, {}, {}}}", c, pc.kind, pc.maxdef, pc.type_len)
            }).collect();
            let _ = write!(
                self.o,
                "static const pq_col_t PQC{t}[] = {{{}}};\nstatic void scan_{t}(void *cxv, void *const *cols, size_t n) {{\n    Ctx *cx = cxv;\n    for (size_t i = 0; i < n; i++) row_{t}(cx, cols, i);\n}}\n",
                if ent.is_empty() { "{0, 0, 0, 0}".to_string() } else { ent.join(", ") },
                t = t
            );
            return;
        }
        let ncols = tab.cols.len();
        let parse = &self.parse[t];
        let maxc = parse.iter().copied().max().unwrap_or(0);
        let mut slots = vec![-1i32; maxc + 1];
        for (k, &c) in parse.iter().enumerate() {
            slots[c] = k as i32;
        }
        let slot_s: Vec<String> = slots.iter().map(|x| x.to_string()).collect();
        let k = parse.len().max(1);
        let empty_skip = if ncols == 1 { "1" } else { "0" };
        let variants: Vec<(&str, &str, &str, &str)> = vec![
            ("avx2", "mask_avx2", "__attribute__((target(\"avx2,bmi,bmi2\")))", "row_@N@"),
            ("sse2", "mask_sse2", "", "rowc_@N@"),
            ("swar", "mask_swar", "", "rowc_@N@"),
        ];
        let mut s = format!("static __attribute__((noinline)) void rowc_{t}(Ctx *cx, const char **fs, const char **fe) {{ row_{t}(cx, fs, fe); }}\n", t = t);
        for (v, mask, attr, row) in variants {
            let body = SCAN_TEMPLATE
                .replace("@ATTR@", attr)
                .replace("@V@", v)
                .replace("@MASK@", mask)
                .replace("@ROW@", row)
                .replace("@N@", &t.to_string())
                .replace("@K@", &k.to_string())
                .replace("@NS@", &(maxc + 1).to_string())
                .replace("@SLOTS@", &slot_s.join(", "))
                .replace("@MAXC@", &maxc.to_string())
                .replace("@EMPTYSKIP@", empty_skip)
                .replace("@DL@", &(tab.delim as i32).to_string());
            if v != "swar" {
                s.push_str("#if HAVE_X86\n");
                s.push_str(&body);
                s.push_str("#endif\n");
            } else {
                s.push_str(&body);
            }
        }
        let _ = write!(
            s,
            "static void scan_{t}(void *cx, const file_t *f, size_t lo, size_t hi) {{\n#if HAVE_X86\n    if (g_simd == 2) {{ scan_{t}_avx2(cx, f, lo, hi); return; }}\n    if (g_simd == 1) {{ scan_{t}_sse2(cx, f, lo, hi); return; }}\n#endif\n    scan_{t}_swar(cx, f, lo, hi);\n}}\n",
            t = t
        );
        self.o.push_str(&s);
    }

    fn gen_probe_row(&mut self) {
        let p = self.p;
        let pt = p.probe;
        let mut s = format!("static inline __attribute__((always_inline)) void row_{}({}) {{\n", pt, self.row_params(pt));
        let level_of = self.level_of.clone();
        let colf = move |t: usize, c: usize| -> String {
            if t == pt {
                format!("v{}", c)
            } else {
                format!("b{}->c{}", level_of[t].unwrap(), c)
            }
        };
        let mut parsed = BTreeSet::new();
        for f in &p.filters[pt] {
            let mut need = BTreeSet::new();
            cols_of(f, pt, &mut need);
            for c in need {
                if parsed.insert(c) {
                    self.emit_parse(pt, c, "    ", &mut s);
                }
            }
            let _ = writeln!(s, "    if (!{}) return;", self.ce(f, &colf, "g"));
        }
        let mut ind = String::from("    ");
        for (li, l) in p.levels.iter().enumerate() {
            if let Some(pl) = self.nested[li] {
                let _ = writeln!(s, "{}const B{li} *b{li} = &J{li}.rows[b{pl}->r{li}];", ind, li = li, pl = pl);
                let ptab = p.levels[pl].table;
                for r in &l.resid {
                    if !r.tables().iter().all(|&x| x == ptab || x == l.table) {
                        self.ensure_parsed(pt, r, &mut parsed, &ind, &mut s);
                        let _ = writeln!(s, "{}if (!{}) continue;", ind, self.ce(r, &colf, "g"));
                    }
                }
                continue;
            }
            let mut hk = Vec::new();
            for e in &l.probe_keys {
                self.ensure_parsed(pt, e, &mut parsed, &ind, &mut s);
            }
            for (k, e) in l.probe_keys.iter().enumerate() {
                let _ = writeln!(s, "{}const {} pk{}_{} = {};", ind, e.ty().cty(), li, k, self.ce(e, &colf, "g"));
                hk.push((e.ty(), format!("pk{}_{}", li, k)));
            }
            let _ = writeln!(s, "{}const uint64_t h{} = {};", ind, li, self.key_hash(&hk));
            let _ = writeln!(s, "{}for (uint32_t j{li} = J{li}.heads[h{li} & J{li}.mask]; j{li}; j{li} = J{li}.next[j{li} - 1]) {{", ind, li = li);
            ind.push_str("    ");
            let eqs: Vec<String> = hk.iter().enumerate().map(|(k, (t, x))| eq_c(*t, &format!("b{}->k{}", li, k), x)).collect();
            let _ = writeln!(s, "{}const B{li} *b{li} = &J{li}.rows[j{li} - 1];", ind, li = li);
            let _ = writeln!(s, "{}if (b{li}->h != h{li} || !({})) continue;", ind, eqs.join(" && "), li = li);
            for r in &l.resid {
                self.ensure_parsed(pt, r, &mut parsed, &ind, &mut s);
                let _ = writeln!(s, "{}if (!{}) continue;", ind, self.ce(r, &colf, "g"));
            }
        }
        let mut finals: Vec<TE> = Vec::new();
        if p.is_agg {
            finals.extend(self.stage1_keys.iter().cloned());
            finals.extend(p.aggs.iter().filter_map(|a| a.arg.clone()));
        } else {
            finals.extend(p.outputs.iter().map(|(_, o)| o.clone()));
            finals.extend(p.order.iter().filter_map(|(o, _)| if let OrdKey::Expr(e) = o { Some(e.clone()) } else { None }));
        }
        for e in &finals {
            self.ensure_parsed(pt, e, &mut parsed, &ind, &mut s);
        }
        if p.is_agg {
            let keys = self.stage1_keys.clone();
            let mut hk = Vec::new();
            for (i, k) in keys.iter().enumerate() {
                let _ = writeln!(s, "{}const {} k{} = {};", ind, k.ty().cty(), i, self.ce(k, &colf, "g"));
                hk.push((k.ty(), format!("k{}", i)));
            }
            if keys.is_empty() {
                let _ = writeln!(s, "{}G *g = &cx->gl;\n{}int isnew = cx->gn++ == 0;", ind, ind);
            } else {
                let args: Vec<String> = (0..keys.len()).map(|i| format!("k{}", i)).collect();
                let _ = writeln!(s, "{}int isnew;\n{}G *g = ht_get(&cx->ht, {}, {}, &isnew);", ind, ind, self.key_hash(&hk), args.join(", "));
            }
            let _ = writeln!(s, "{}(void)isnew;", ind);
            for (j, a) in p.aggs.iter().enumerate() {
                let arg = a.arg.as_ref().map(|x| self.ce(x, &colf, "g"));
                match a.kind {
                    AggKind::CountStar | AggKind::Count => {
                        let _ = writeln!(s, "{}g->a{}++;", ind, j);
                    }
                    AggKind::CountDistinct => {}
                    AggKind::Sum => {
                        let _ = writeln!(s, "{}g->a{} += ({}){};", ind, j, agg_state_ty(a), arg.unwrap());
                    }
                    AggKind::Avg => {
                        let _ = writeln!(s, "{}g->a{} += ({}){};\n{}g->c{}++;", ind, j, agg_state_ty(a), arg.unwrap(), ind, j);
                    }
                    AggKind::Min | AggKind::Max => {
                        let t = a.arg.as_ref().unwrap().ty();
                        let c = if a.kind == AggKind::Min { lt_c(t, "_x", &format!("g->a{}", j)) } else { lt_c(t, &format!("g->a{}", j), "_x") };
                        let _ = writeln!(s, "{}{{ const {} _x = {}; if (isnew || {}) g->a{} = {}; }}", ind, t.cty(), arg.unwrap(), c, j, self.keep_c(t, "_x"));
                    }
                }
            }
        } else {
            let _ = writeln!(s, "{}R r;", ind);
            for (i, (_, o)) in p.outputs.iter().enumerate() {
                let _ = writeln!(s, "{}r.o{} = {};", ind, i, self.keep_c(o.ty(), &self.ce(o, &colf, "g")));
            }
            for (k, (o, _)) in p.order.iter().enumerate() {
                if let OrdKey::Expr(e) = o {
                    let _ = writeln!(s, "{}r.s{} = {};", ind, k, self.keep_c(e.ty(), &self.ce(e, &colf, "g")));
                }
            }
            if p.outputs.is_empty() {
                let _ = writeln!(s, "{}r.dummy = 0;", ind);
            }
            match (p.limit, p.order.is_empty()) {
                (Some(l), false) => {
                    let _ = writeln!(s, "{}r_heap(cx, &r, {});", ind, l + p.offset);
                }
                (Some(l), true) => {
                    let _ = writeln!(s, "{}if (g_stop) return;\n{}r_push(cx, &r);\n{}if (__atomic_add_fetch(&g_emitted, 1, __ATOMIC_RELAXED) >= {}) g_stop = 1;", ind, ind, ind, l + p.offset);
                }
                _ => {
                    let _ = writeln!(s, "{}r_push(cx, &r);", ind);
                }
            }
        }
        while ind.len() > 4 {
            ind.truncate(ind.len() - 4);
            let _ = writeln!(s, "{}}}", ind);
        }
        s.push_str("}\n");
        self.o.push_str(&s);
    }

    fn out_header(&mut self) {
        let p = self.p;
        let names: Vec<String> = p.outputs.iter().map(|(n, _)| cstr(n)).collect();
        let types: Vec<String> = p.outputs.iter().map(|(_, e)| cstr(&e.ty().box_name())).collect();
        let right: Vec<String> = p.outputs.iter().map(|(_, e)| (e.ty().is_num() as i32).to_string()).collect();
        let n = p.outputs.len();
        let _ = writeln!(
            self.o,
            "static const char *out_names[] = {{{}}};\nstatic const char *out_types[] = {{{}}};\nstatic const int out_right[] = {{{}}};\n#define NOUT {}",
            if n == 0 { "\"\"".to_string() } else { names.join(", ") },
            if n == 0 { "\"\"".to_string() } else { types.join(", ") },
            if n == 0 { "0".to_string() } else { right.join(", ") },
            n
        );
    }

    fn gen_agg_finish(&mut self) {
        let p = self.p;
        self.out_header();
        let fg = if self.has_distinct { "G2" } else { "G" };
        let mut s = String::new();
        if !self.stage1_keys.is_empty() {
            s.push_str(
                r#"#define NPART 64
static struct { Ctx *cxs; HT parts[NPART]; size_t next; } mj;
static void mj_flush(void *v, int tid) {
    (void)v;
    HT *t = &mj.cxs[tid].ht;
    if (t->n) ht_spill(t);
}
static void mj_merge(void *v, int tid) {
    (void)v;
    (void)tid;
    for (;;) {
        size_t q = __atomic_fetch_add(&mj.next, 1, __ATOMIC_RELAXED);
        if (q >= NPART) break;
        size_t tot = 0;
        for (int t = 0; t < g_nthreads; t++) tot += mj.cxs[t].ht.pn[q];
        HT *d = &mj.parts[q];
        ht_init(d, tot);
        for (int t = 0; t < g_nthreads; t++) {
            const G *src = mj.cxs[t].ht.pb[q];
            size_t c = mj.cxs[t].ht.pn[q];
            for (size_t i = 0; i < c; i++) {
                const G *e = &src[i];
                int isnew;
                G *x = ht_find(d, e, &isnew);
                if (isnew) *x = *e;
                else g_merge(x, e);
            }
            free(mj.cxs[t].ht.pb[q]);
        }
    }
}
static G **merge_groups(Ctx *cxs, size_t *nout) {
    size_t tot = 0, np = NPART;
    int spilled = 0;
    for (int t = 0; t < g_nthreads; t++) { tot += cxs[t].ht.n; spilled |= cxs[t].ht.spilled; }
    mj.cxs = cxs;
    mj.next = 0;
    if (!spilled && (tot <= 50000 || g_nthreads == 1)) {
        np = 1;
        HT *d = &mj.parts[0];
        ht_init(d, tot);
        for (int t = 0; t < g_nthreads; t++)
            for (size_t i = 0; i < cxs[t].ht.n; i++) {
                const G *e = &cxs[t].ht.e[i];
                int isnew;
                G *x = ht_find(d, e, &isnew);
                if (isnew) *x = *e;
                else g_merge(x, e);
            }
    } else {
        run_threads(mj_flush, NULL);
        run_threads(mj_merge, NULL);
    }
    size_t n = 0;
    for (size_t q = 0; q < np; q++) n += mj.parts[q].n;
    G **rows = xmalloc(n * sizeof(G *) + 8);
    size_t k = 0;
    for (size_t q = 0; q < np; q++)
        for (size_t i = 0; i < mj.parts[q].n; i++) rows[k++] = &mj.parts[q].e[i];
    *nout = n;
    return rows;
}
"#,
            );
        }
        let mut cmp = format!("static __attribute__((cold)) int g_qcmp(const void *pa, const void *pb) {{\n    const {fg} *a = *(const {fg} *const *)pa, *b = *(const {fg} *const *)pb;\n    int c;\n", fg = fg);
        let nocol = |_t: usize, _c: usize| -> String { "0".into() };
        for (o, desc) in &p.order {
            let e = match o {
                OrdKey::Out(i) => p.outputs[*i].1.clone(),
                OrdKey::Expr(e) => e.clone(),
            };
            let x = self.ce(&e, &nocol, "a");
            let y = self.ce(&e, &nocol, "b");
            let _ = writeln!(cmp, "    {{ const {ct} x = {x}; const {ct} y = {y}; c = {c}; if (c) return {neg}c; }}", ct = e.ty().cty(), x = x, y = y, c = cmp_c(e.ty(), "x", "y"), neg = if *desc { "-" } else { "" });
        }
        cmp.push_str("    return 0;\n}\n");
        s.push_str(&cmp);
        let _ = writeln!(s, "static __attribute__((cold)) void print_row(const {} *g, int isnull) {{\n    (void)isnull;", fg);
        for (i, (_, e)) in p.outputs.iter().enumerate() {
            let v = self.ce(e, &nocol, "g");
            let _ = writeln!(s, "    out_sep({});", i);
            if e.has_nullable_agg(&p.aggs) {
                let _ = writeln!(s, "    if (!isnull) {};", out_c(e.ty(), &v));
            } else {
                let _ = writeln!(s, "    {};", out_c(e.ty(), &v));
            }
        }
        s.push_str("    out_eol();\n}\n");
        s.push_str("static __attribute__((cold)) void finish(Ctx *cxs) {\n");
        let lim = match p.limit {
            Some(l) => format!("{}", l),
            None => "(size_t)-1".into(),
        };
        if self.stage1_keys.is_empty() {
            s.push_str("    G gl;\n    int64_t gn = 0;\n    memset(&gl, 0, sizeof gl);\n    for (int t = 0; t < g_nthreads; t++) {\n        if (!cxs[t].gn) continue;\n        if (!gn) gl = cxs[t].gl; else g_merge(&gl, &cxs[t].gl);\n        gn += cxs[t].gn;\n    }\n    phase(\"merge\");\n");
            s.push_str("    const G *g = &gl;\n    int isnull = gn == 0;\n");
            s.push_str("    out_begin(NOUT, out_names, out_types, out_right);\n");
            let mut cond = String::from("1");
            if let Some(h) = &p.having {
                let hv = self.ce(h, &nocol, "g");
                cond = if h.has_nullable_agg(&p.aggs) { format!("(!isnull && {})", hv) } else { hv };
            }
            let _ = writeln!(s, "    if ({} && {} == 0) print_row(g, isnull);", cond, p.offset);
            s.push_str("    out_end();\n}\n");
        } else {
            s.push_str("    size_t n1;\n    G **r1 = merge_groups(cxs, &n1);\n    phase(\"merge\");\n");
            if self.has_distinct {
                let nk = p.keys.len();
                if nk == 0 {
                    s.push_str("    static G2 gl2;\n    memset(&gl2, 0, sizeof gl2);\n    for (size_t i = 0; i < n1; i++) {\n        const G *e = r1[i];\n        G2 *g = &gl2;\n        int isnew = i == 0;\n");
                } else {
                    let mut hk = Vec::new();
                    for (i, k) in p.keys.iter().enumerate() {
                        hk.push((k.ty(), format!("e->k{}", i)));
                    }
                    let args: Vec<String> = (0..nk).map(|i| format!("e->k{}", i)).collect();
                    let _ = write!(s, "    HT2 t2;\n    ht2_init(&t2, 1024);\n    for (size_t i = 0; i < n1; i++) {{\n        const G *e = r1[i];\n        int isnew;\n        G2 *g = ht2_get(&t2, {}, {}, &isnew);\n", self.key_hash(&hk), args.join(", "));
                }
                for (j, a) in p.aggs.iter().enumerate() {
                    match a.kind {
                        AggKind::CountDistinct => {
                            let _ = writeln!(s, "        g->a{}++;", j);
                        }
                        AggKind::CountStar | AggKind::Count | AggKind::Sum => {
                            let _ = writeln!(s, "        g->a{j} += e->a{j};");
                        }
                        AggKind::Avg => {
                            let _ = writeln!(s, "        g->a{j} += e->a{j};\n        g->c{j} += e->c{j};");
                        }
                        AggKind::Min | AggKind::Max => {
                            let t = a.arg.as_ref().unwrap().ty();
                            let c = if a.kind == AggKind::Min { lt_c(t, &format!("e->a{}", j), &format!("g->a{}", j)) } else { lt_c(t, &format!("g->a{}", j), &format!("e->a{}", j)) };
                            let _ = writeln!(s, "        if (isnew || {}) g->a{j} = e->a{j};", c);
                        }
                    }
                }
                s.push_str("    }\n");
                if nk == 0 {
                    s.push_str("    const G2 *g = &gl2;\n    int isnull = n1 == 0;\n    out_begin(NOUT, out_names, out_types, out_right);\n");
                    let mut cond = String::from("1");
                    if let Some(h) = &p.having {
                        let hv = self.ce(h, &nocol, "g");
                        cond = if h.has_nullable_agg(&p.aggs) { format!("(!isnull && {})", hv) } else { hv };
                    }
                    let _ = writeln!(s, "    if ({} && {} == 0) print_row(g, isnull);\n    out_end();\n}}", cond, p.offset);
                    self.o.push_str(&s);
                    return;
                }
                s.push_str("    size_t n = t2.n;\n    G2 **rows = xmalloc(n * sizeof(G2 *) + 8);\n    for (size_t i = 0; i < n; i++) rows[i] = &t2.e[i];\n");
            } else {
                s.push_str("    size_t n = n1;\n    G **rows = r1;\n");
            }
            if let Some(h) = &p.having {
                let hv = self.ce(h, &nocol, "g");
                let _ = writeln!(s, "    size_t m = 0;\n    for (size_t i = 0; i < n; i++) {{ const {} *g = rows[i]; if ({}) rows[m++] = rows[i]; }}\n    n = m;", fg, hv);
            }
            if !p.order.is_empty() {
                let _ = writeln!(s, "    qsort(rows, n, sizeof(rows[0]), g_qcmp);\n    phase(\"sort\");");
            }
            let _ = writeln!(
                s,
                "    out_begin(NOUT, out_names, out_types, out_right);\n    size_t lim = {};\n    for (size_t i = {}, k = 0; i < n && k < lim; i++, k++) print_row(rows[i], 0);\n    out_end();\n}}",
                lim, p.offset
            );
        }
        self.o.push_str(&s);
    }

    fn gen_proj_finish(&mut self) {
        let p = self.p;
        self.out_header();
        let mut s = String::from("static __attribute__((cold)) void finish(Ctx *cxs) {\n    size_t n = 0;\n    for (int t = 0; t < g_nthreads; t++) n += cxs[t].rn;\n    R *rows = xmalloc(n * sizeof(R) + 8);\n    size_t k = 0;\n    for (int t = 0; t < g_nthreads; t++) { if (cxs[t].rn) memcpy(rows + k, cxs[t].rv, cxs[t].rn * sizeof(R)); k += cxs[t].rn; }\n    phase(\"merge\");\n");
        if !p.order.is_empty() {
            s.push_str("    qsort(rows, n, sizeof(R), r_qcmp);\n    phase(\"sort\");\n");
        }
        let lim = match p.limit {
            Some(l) => format!("{}", l),
            None => "(size_t)-1".into(),
        };
        let _ = writeln!(s, "    out_begin(NOUT, out_names, out_types, out_right);\n    size_t lim = {};\n    for (size_t i = {}, c = 0; i < n && c < lim; i++, c++) {{\n        const R *r = &rows[i];\n        (void)r;", lim, p.offset);
        for (i, (_, e)) in p.outputs.iter().enumerate() {
            let _ = writeln!(s, "        out_sep({});\n        {};", i, out_c(e.ty(), &format!("r->o{}", i)));
        }
        s.push_str("        out_eol();\n    }\n    out_end();\n}\n");
        self.o.push_str(&s);
    }

    fn scan_call(&self, t: usize) -> String {
        let tab = &self.p.tables[t];
        if tab.parquet {
            format!("pq_scan(&PQ{t}, PQC{t}, {}, scan_{t}, cxs, sizeof(Ctx));", self.parse[t].len(), t = t)
        } else {
            format!("scan_file(&F{t}, scan_{t}, cxs, sizeof(Ctx), {});", tab.multiline as i32, t = t)
        }
    }

    fn gen_main(&mut self) {
        let p = self.p;
        let n = p.tables.len();
        let files: Vec<String> = (0..n).map(|i| if p.tables[i].parquet { format!("&PQ{}.f", i) } else { format!("&F{}", i) }).collect();
        let mut s = format!("int main(int argc, char **argv) {{\n    file_t *files[] = {{{}}};\n    rt_init(argc, argv, files, {});\n", files.join(", "), n);
        for i in 0..n {
            if p.tables[i].parquet {
                let _ = writeln!(s, "    pq_open(&PQ{});", i);
            } else {
                let _ = writeln!(s, "    file_open(&F{});", i);
            }
        }
        s.push_str("    Ctx *cxs = xcalloc((size_t)g_nthreads, sizeof(Ctx));\n");
        if p.is_agg && !self.stage1_keys.is_empty() {
            s.push_str("    size_t lim = ((size_t)8 << 20) / sizeof(G);\n    if (lim < 16384) lim = 16384;\n    if (lim > 262144) lim = 262144;\n    if (getenv(\"SQL2BIN_HTLIM\")) lim = (size_t)atol(getenv(\"SQL2BIN_HTLIM\"));\n    for (int t = 0; t < g_nthreads; t++) { ht_init(&cxs[t].ht, lim); cxs[t].ht.lim = lim; }\n");
        }
        s.push_str("    phase(\"open\");\n");
        for &li in &self.build_order {
            let l = &p.levels[li];
            let _ = writeln!(s, "    {}\n    build_index_{li}(cxs);\n    phase(\"build {name}\");", self.scan_call(l.table), li = li, name = p.tables[l.table].alias);
        }
        let _ = writeln!(s, "    {}\n    phase(\"scan {name}\");", self.scan_call(p.probe), name = p.tables[p.probe].alias);
        s.push_str("    finish(cxs);\n    phase(\"done\");\n    return 0;\n}\n");
        self.o.push_str(&s);
    }
}

fn like_c(x: &str, pat: &str) -> String {
    let has_us = pat.contains('_');
    let inner = pat.trim_matches('%');
    let lead = pat.starts_with('%');
    let trail = pat.ends_with('%');
    let lit = |s: &str| format!("{}, {}", cstr(s), s.len());
    if !has_us && !inner.contains('%') {
        if pat.chars().all(|c| c == '%') && !pat.is_empty() {
            return "1".into();
        }
        return match (lead, trail) {
            (false, false) => format!("str_eq({}, ((str_t){{{}}}))", x, lit(pat)),
            (false, true) => format!("str_prefix({}, {})", x, lit(inner)),
            (true, false) => format!("str_suffix({}, {})", x, lit(inner)),
            (true, true) => format!("str_contains({}, {})", x, lit(inner)),
        };
    }
    if !has_us {
        let segs: Vec<&str> = pat.split('%').collect();
        let mut c = format!("({{ str_t _l = {}; const char *_p = _l.p, *_e = _l.p + _l.n; int _ok = 1;", x);
        let last = segs.len() - 1;
        for (i, sg) in segs.iter().enumerate() {
            if sg.is_empty() {
                continue;
            }
            let n = sg.len();
            let lit = cstr(sg);
            if i == 0 {
                let _ = write!(c, " if (_ok && _e - _p >= {n} && memcmp(_p, {lit}, {n}) == 0) _p += {n}; else _ok = 0;");
            } else if i == last {
                let _ = write!(c, " if (!(_ok && _e - _p >= {n} && memcmp(_e - {n}, {lit}, {n}) == 0)) _ok = 0;");
            } else {
                let _ = write!(c, " if (_ok) {{ const char *_f = memmem(_p, (size_t)(_e - _p), {lit}, {n}); if (_f) _p = _f + {n}; else _ok = 0; }}");
            }
        }
        c.push_str(" _ok; })");
        return c;
    }
    format!("like_match({}, {})", x, lit(pat))
}
