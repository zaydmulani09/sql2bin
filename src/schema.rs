use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Ty {
    Int,
    Huge,
    Dec(u8, u8),
    Dbl,
    Date,
    Ts,
    Str,
    Bool,
}

impl Ty {
    pub fn cty(&self) -> &'static str {
        match self {
            Ty::Int => "int64_t",
            Ty::Huge => "i128",
            Ty::Dec(p, _) => {
                if *p <= 18 {
                    "int64_t"
                } else {
                    "i128"
                }
            }
            Ty::Dbl => "double",
            Ty::Date | Ty::Ts => "int32_t",
            Ty::Str => "str_t",
            Ty::Bool => "int",
        }
    }

    pub fn name(&self) -> String {
        match self {
            Ty::Int => "BIGINT".into(),
            Ty::Huge => "HUGEINT".into(),
            Ty::Dec(p, s) => format!("DECIMAL({},{})", p, s),
            Ty::Dbl => "DOUBLE".into(),
            Ty::Date => "DATE".into(),
            Ty::Ts => "TIMESTAMP".into(),
            Ty::Str => "VARCHAR".into(),
            Ty::Bool => "BOOLEAN".into(),
        }
    }

    pub fn box_name(&self) -> String {
        match self {
            Ty::Int => "int64".into(),
            Ty::Huge => "int128".into(),
            Ty::Dec(p, s) => format!("decimal({},{})", p, s),
            Ty::Dbl => "double".into(),
            Ty::Date => "date".into(),
            Ty::Ts => "timestamp".into(),
            Ty::Str => "varchar".into(),
            Ty::Bool => "boolean".into(),
        }
    }

    pub fn is_num(&self) -> bool {
        matches!(self, Ty::Int | Ty::Huge | Ty::Dec(..) | Ty::Dbl)
    }

    pub fn scale(&self) -> u8 {
        match self {
            Ty::Dec(_, s) => *s,
            _ => 0,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Column {
    pub name: String,
    pub ty: Ty,
    pub ok: bool,
}

#[derive(Clone, Debug)]
pub struct Table {
    pub path: String,
    pub alias: String,
    pub delim: u8,
    pub header: bool,
    pub header_line: String,
    pub cols: Vec<Column>,
    pub size: u64,
    pub multiline: bool,
    pub parquet: bool,
    pub pq: Vec<crate::parquet::PqCol>,
    pub codecs: Vec<i32>,
}

#[derive(Clone, Debug, Default)]
pub struct SniffOpts {
    pub header: Option<bool>,
    pub delim: Option<u8>,
    pub dec_as_double: bool,
    pub overrides: Vec<(String, Ty)>,
}

fn read_sample(path: &str, size: u64) -> Result<(Vec<u8>, Vec<Vec<u8>>), String> {
    let mut f = File::open(path).map_err(|e| format!("cannot open {}: {}", path, e))?;
    let head_len = size.min(4 << 20) as usize;
    let mut head = vec![0u8; head_len];
    f.read_exact(&mut head).map_err(|e| format!("cannot read {}: {}", path, e))?;
    let mut windows = Vec::new();
    if size > (8 << 20) {
        for k in 1..=8u64 {
            let off = size * k / 9;
            let len = (256u64 << 10).min(size - off) as usize;
            let mut w = vec![0u8; len];
            f.seek(SeekFrom::Start(off)).map_err(|e| e.to_string())?;
            f.read_exact(&mut w).map_err(|e| e.to_string())?;
            if let Some(p) = w.iter().position(|&c| c == b'\n') {
                w.drain(..=p);
            }
            if let Some(p) = w.iter().rposition(|&c| c == b'\n') {
                w.truncate(p + 1);
            } else {
                w.clear();
            }
            windows.push(w);
        }
    }
    if (head_len as u64) < size {
        if let Some(p) = head.iter().rposition(|&c| c == b'\n') {
            head.truncate(p + 1);
        }
    }
    Ok((head, windows))
}

pub fn split_lines(buf: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut s = 0;
    let mut inq = false;
    for (i, &c) in buf.iter().enumerate() {
        if c == b'"' {
            inq = !inq;
        } else if c == b'\n' && !inq {
            let mut e = i;
            if e > s && buf[e - 1] == b'\r' {
                e -= 1;
            }
            out.push(&buf[s..e]);
            s = i + 1;
        }
    }
    if s < buf.len() {
        let mut e = buf.len();
        if e > s && buf[e - 1] == b'\r' {
            e -= 1;
        }
        out.push(&buf[s..e]);
    }
    out
}

pub fn split_fields(line: &[u8], d: u8) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = Vec::new();
    let mut inq = false;
    let mut i = 0;
    let mut quoted = false;
    while i < line.len() {
        let c = line[i];
        if inq {
            if c == b'"' {
                if i + 1 < line.len() && line[i + 1] == b'"' {
                    cur.push(b'"');
                    i += 1;
                } else {
                    inq = false;
                }
            } else {
                cur.push(c);
            }
        } else if c == b'"' && cur.is_empty() && !quoted {
            inq = true;
            quoted = true;
        } else if c == d {
            out.push(String::from_utf8_lossy(&cur).into_owned());
            cur.clear();
            quoted = false;
        } else {
            cur.push(c);
        }
        i += 1;
    }
    out.push(String::from_utf8_lossy(&cur).into_owned());
    out
}

fn is_int(s: &str) -> bool {
    let b = s.as_bytes();
    let d = if !b.is_empty() && (b[0] == b'-' || b[0] == b'+') { &b[1..] } else { b };
    !d.is_empty() && d.len() <= 18 && d.iter().all(|c| c.is_ascii_digit())
}

fn dec_shape(s: &str) -> Option<(usize, usize)> {
    let b = s.as_bytes();
    let d = if !b.is_empty() && (b[0] == b'-' || b[0] == b'+') { &b[1..] } else { b };
    let dot = d.iter().position(|&c| c == b'.');
    let (ip, fp) = match dot {
        Some(p) => (&d[..p], &d[p + 1..]),
        None => (d, &d[0..0]),
    };
    if ip.is_empty() && fp.is_empty() {
        return None;
    }
    if !ip.iter().all(|c| c.is_ascii_digit()) || !fp.iter().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let sig = ip.iter().skip_while(|&&c| c == b'0').count();
    let fl = fp.len() - fp.iter().rev().take_while(|&&c| c == b'0').count();
    Some((sig, fl))
}

pub fn parse_date(s: &str) -> Option<i32> {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let y: i32 = s[0..4].parse().ok()?;
    let m: u32 = s[5..7].parse().ok()?;
    let d: u32 = s[8..10].parse().ok()?;
    if !(1..=12).contains(&m) || d < 1 || d > month_days(y, m) {
        return None;
    }
    Some(days_from_civil(y, m, d))
}

pub fn month_days(y: i32, m: u32) -> u32 {
    let md = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    if m == 2 && ((y % 4 == 0 && y % 100 != 0) || y % 400 == 0) {
        29
    } else {
        md[(m - 1) as usize]
    }
}

pub fn days_from_civil(y: i32, m: u32, d: u32) -> i32 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u32;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe as i32 - 719468
}

pub fn civil_from_days(z: i32) -> (i32, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u32;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i32 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

pub fn add_months(z: i32, k: i64) -> i32 {
    let (y, m, d) = civil_from_days(z);
    let t = y as i64 * 12 + (m as i64 - 1) + k;
    let ny = t.div_euclid(12) as i32;
    let nm = (t.rem_euclid(12) + 1) as u32;
    let md = month_days(ny, nm);
    days_from_civil(ny, nm, d.min(md))
}

fn is_dbl(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() {
        return false;
    }
    let low = t.to_ascii_lowercase();
    if low == "inf" || low == "-inf" || low == "nan" || low == "infinity" || low == "-infinity" {
        return true;
    }
    t.parse::<f64>().is_ok() && t.bytes().any(|c| c.is_ascii_digit())
}

#[derive(Clone, Copy)]
struct ColStat {
    int: bool,
    dec: bool,
    date: bool,
    dbl: bool,
    bool_: bool,
    maxint: usize,
    maxfrac: usize,
    seen: usize,
}

fn infer(values: &[&String], dec_as_double: bool) -> Ty {
    let mut st = ColStat { int: true, dec: true, date: true, dbl: true, bool_: true, maxint: 0, maxfrac: 0, seen: 0 };
    for v in values {
        if v.is_empty() {
            continue;
        }
        st.seen += 1;
        if st.int && !is_int(v) {
            st.int = false;
        }
        if st.dec {
            match dec_shape(v) {
                Some((a, b)) => {
                    st.maxint = st.maxint.max(a);
                    st.maxfrac = st.maxfrac.max(b);
                }
                None => st.dec = false,
            }
        }
        if st.date && parse_date(v).is_none() {
            st.date = false;
        }
        if st.dbl && !is_dbl(v) {
            st.dbl = false;
        }
        if st.bool_ {
            let l = v.to_ascii_lowercase();
            if l != "true" && l != "false" {
                st.bool_ = false;
            }
        }
    }
    if st.seen == 0 {
        return Ty::Str;
    }
    if st.bool_ {
        return Ty::Bool;
    }
    if st.int {
        return Ty::Int;
    }
    if st.dec && !dec_as_double {
        let s = st.maxfrac.max(1);
        let ip = st.maxint + 3;
        if ip + s <= 18 && s <= 9 {
            return Ty::Dec((ip + s) as u8, s as u8);
        }
    }
    if st.dbl {
        return Ty::Dbl;
    }
    if st.date {
        return Ty::Date;
    }
    Ty::Str
}

pub fn sniff(path: &str, alias: &str, opts: &SniffOpts) -> Result<Table, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("cannot open {}: {}", path, e))?;
    let size = meta.len();
    if size == 0 {
        return Err(format!("{} is empty", path));
    }
    let (head, windows) = read_sample(path, size)?;
    let lines = split_lines(&head);
    if lines.is_empty() {
        return Err(format!("{} has no lines", path));
    }
    let delim = match opts.delim {
        Some(d) => d,
        None => {
            let mut best = b',';
            let mut bestn = 0usize;
            for &d in &[b',', b'|', b';', b'\t'] {
                let n0 = split_fields(lines[0], d).len();
                if n0 < 2 {
                    continue;
                }
                let consistent = lines.iter().take(50).filter(|l| !l.is_empty()).all(|l| split_fields(l, d).len() == n0);
                if consistent && n0 > bestn {
                    best = d;
                    bestn = n0;
                }
            }
            best
        }
    };
    let first = split_fields(lines[0], delim);
    let ncol = first.len();
    let mut rows: Vec<Vec<String>> = Vec::new();
    for l in lines.iter().skip(1).take(200000) {
        if l.is_empty() {
            continue;
        }
        let f = split_fields(l, delim);
        if f.len() == ncol {
            rows.push(f);
        }
    }
    for w in &windows {
        for l in split_lines(w).iter().take(2000) {
            if l.is_empty() {
                continue;
            }
            let f = split_fields(l, delim);
            if f.len() == ncol {
                rows.push(f);
            }
        }
    }
    let mut types = Vec::new();
    for c in 0..ncol {
        let vals: Vec<&String> = rows.iter().map(|r| &r[c]).collect();
        types.push(infer(&vals, opts.dec_as_double));
    }
    let header = match opts.header {
        Some(h) => h,
        None => {
            if rows.is_empty() {
                true
            } else {
                let mut h = types.iter().all(|t| *t == Ty::Str);
                for c in 0..ncol {
                    let v = vec![&first[c]];
                    let t1 = infer(&v, opts.dec_as_double);
                    if types[c] != Ty::Str && !compatible(t1, types[c]) {
                        h = true;
                    }
                }
                h
            }
        }
    };
    if !header {
        rows.insert(0, first.clone());
        types.clear();
        for c in 0..ncol {
            let vals: Vec<&String> = rows.iter().map(|r| &r[c]).collect();
            types.push(infer(&vals, opts.dec_as_double));
        }
    }
    let mut cols = Vec::new();
    for c in 0..ncol {
        let name = if header {
            let n = first[c].trim().to_string();
            if n.is_empty() {
                format!("column{}", c)
            } else {
                n
            }
        } else {
            format!("column{}", c)
        };
        cols.push(Column { name, ty: types[c], ok: true });
    }
    for (n, t) in &opts.overrides {
        for c in cols.iter_mut() {
            if c.name.eq_ignore_ascii_case(n) {
                c.ty = *t;
            }
        }
    }
    let header_line = if header { String::from_utf8_lossy(lines[0]).into_owned() } else { String::new() };
    let multiline = has_quoted_newline(&head);
    Ok(Table { path: path.to_string(), alias: alias.to_string(), delim, header, header_line, cols, size, multiline, parquet: false, pq: Vec::new(), codecs: Vec::new() })
}

fn compatible(v: Ty, col: Ty) -> bool {
    match col {
        Ty::Int => v == Ty::Int,
        Ty::Dec(..) => matches!(v, Ty::Int | Ty::Dec(..)),
        Ty::Dbl => matches!(v, Ty::Int | Ty::Dec(..) | Ty::Dbl),
        Ty::Date => v == Ty::Date,
        Ty::Bool => v == Ty::Bool,
        _ => true,
    }
}

pub fn parse_type(s: &str) -> Result<Ty, String> {
    let l = s.trim().to_lowercase();
    if let Some(r) = l.strip_prefix("decimal(").or_else(|| l.strip_prefix("numeric(")) {
        let r = r.trim_end_matches(')');
        let parts: Vec<&str> = r.split(|c| c == ',' || c == ';' || c == '.').collect();
        if parts.len() == 2 {
            let p: u8 = parts[0].trim().parse().map_err(|_| format!("bad type {}", s))?;
            let sc: u8 = parts[1].trim().parse().map_err(|_| format!("bad type {}", s))?;
            if p == 0 || p > 38 || sc > p {
                return Err(format!("bad type {}", s));
            }
            return Ok(Ty::Dec(p, sc));
        }
        return Err(format!("bad type {}", s));
    }
    Ok(match l.as_str() {
        "int" | "integer" | "bigint" => Ty::Int,
        "double" | "float" => Ty::Dbl,
        "date" => Ty::Date,
        "varchar" | "text" | "string" => Ty::Str,
        "bool" | "boolean" => Ty::Bool,
        _ => return Err(format!("unknown type {}", s)),
    })
}

fn has_quoted_newline(buf: &[u8]) -> bool {
    let mut inq = false;
    for &c in buf {
        if c == b'"' {
            inq = !inq;
        } else if inq && (c == b'\n' || c == b'\r') {
            return true;
        }
    }
    false
}
