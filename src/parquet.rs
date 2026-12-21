use crate::schema::{Column, Table, Ty};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

#[derive(Clone, Debug, Default)]
pub struct PqCol {
    pub phys: i32,
    pub type_len: i32,
    pub maxdef: i32,
    pub kind: i32,
}

pub struct Tc<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Tc<'a> {
    fn byte(&mut self) -> Result<u8, String> {
        if self.i >= self.b.len() {
            return Err("truncated parquet metadata".into());
        }
        let v = self.b[self.i];
        self.i += 1;
        Ok(v)
    }

    fn varint(&mut self) -> Result<u64, String> {
        let mut r = 0u64;
        let mut sh = 0;
        loop {
            let b = self.byte()?;
            r |= ((b & 0x7f) as u64) << sh;
            if b & 0x80 == 0 {
                return Ok(r);
            }
            sh += 7;
            if sh > 63 {
                return Err("bad varint in parquet metadata".into());
            }
        }
    }

    fn zz(&mut self) -> Result<i64, String> {
        let v = self.varint()?;
        Ok(((v >> 1) as i64) ^ -((v & 1) as i64))
    }

    fn bin(&mut self) -> Result<&'a [u8], String> {
        let n = self.varint()? as usize;
        if self.i + n > self.b.len() {
            return Err("truncated parquet metadata".into());
        }
        let r = &self.b[self.i..self.i + n];
        self.i += n;
        Ok(r)
    }

    fn field(&mut self, last: &mut i16) -> Result<Option<(i16, u8)>, String> {
        let h = self.byte()?;
        if h == 0 {
            return Ok(None);
        }
        let t = h & 0x0f;
        let d = (h >> 4) as i16;
        let id = if d == 0 { self.zz()? as i16 } else { *last + d };
        *last = id;
        Ok(Some((id, t)))
    }

    fn list_head(&mut self) -> Result<(usize, u8), String> {
        let h = self.byte()?;
        let mut n = (h >> 4) as usize;
        if n == 15 {
            n = self.varint()? as usize;
        }
        Ok((n, h & 0x0f))
    }

    fn skip(&mut self, t: u8) -> Result<(), String> {
        match t {
            1 | 2 => {}
            3 => {
                self.byte()?;
            }
            4 | 5 | 6 => {
                self.varint()?;
            }
            7 => {
                self.i += 8;
            }
            8 => {
                self.bin()?;
            }
            9 | 10 => {
                let (n, et) = self.list_head()?;
                for _ in 0..n {
                    if et == 1 || et == 2 {
                        self.byte()?;
                    } else {
                        self.skip(et)?;
                    }
                }
            }
            11 => {
                let n = self.varint()? as usize;
                if n > 0 {
                    let kv = self.byte()?;
                    for _ in 0..n {
                        self.skip(kv >> 4)?;
                        self.skip(kv & 0x0f)?;
                    }
                }
            }
            12 => {
                let mut last = 0;
                while let Some((_, ft)) = self.field(&mut last)? {
                    self.skip(ft)?;
                }
            }
            _ => return Err(format!("bad thrift type {} in parquet metadata", t)),
        }
        Ok(())
    }
}

#[derive(Default, Debug)]
struct SchemaEl {
    phys: i32,
    type_len: i32,
    rep: i32,
    name: String,
    children: i32,
    conv: i32,
    scale: i32,
    precision: i32,
    logical: i32,
    lscale: i32,
    lprec: i32,
    ts: bool,
}

fn schema_el(c: &mut Tc) -> Result<SchemaEl, String> {
    let mut e = SchemaEl { phys: -1, conv: -1, logical: -1, ..Default::default() };
    let mut last = 0;
    while let Some((id, t)) = c.field(&mut last)? {
        match (id, t) {
            (1, 5) => e.phys = c.zz()? as i32,
            (2, 5) => e.type_len = c.zz()? as i32,
            (3, 5) => e.rep = c.zz()? as i32,
            (4, 8) => e.name = String::from_utf8_lossy(c.bin()?).into_owned(),
            (5, 5) => e.children = c.zz()? as i32,
            (6, 5) => e.conv = c.zz()? as i32,
            (7, 5) => e.scale = c.zz()? as i32,
            (8, 5) => e.precision = c.zz()? as i32,
            (10, 12) => {
                let mut l2 = 0;
                while let Some((lid, lt)) = c.field(&mut l2)? {
                    if lid == 5 && lt == 12 {
                        e.logical = 5;
                        let mut l3 = 0;
                        while let Some((did, dt)) = c.field(&mut l3)? {
                            match (did, dt) {
                                (1, 5) => e.lscale = c.zz()? as i32,
                                (2, 5) => e.lprec = c.zz()? as i32,
                                _ => c.skip(dt)?,
                            }
                        }
                    } else {
                        if lid == 8 || lid == 7 {
                            e.ts = true;
                        }
                        e.logical = lid as i32;
                        c.skip(lt)?;
                    }
                }
            }
            _ => c.skip(t)?,
        }
    }
    Ok(e)
}

pub fn read_meta(path: &str) -> Result<(Vec<u8>, u64), String> {
    let mut f = File::open(path).map_err(|e| format!("cannot open {}: {}", path, e))?;
    let size = f.metadata().map_err(|e| e.to_string())?.len();
    if size < 12 {
        return Err(format!("{} is not a parquet file", path));
    }
    let mut tail = [0u8; 8];
    f.seek(SeekFrom::Start(size - 8)).map_err(|e| e.to_string())?;
    f.read_exact(&mut tail).map_err(|e| e.to_string())?;
    if &tail[4..] != b"PAR1" {
        return Err(format!("{} is not a parquet file", path));
    }
    let n = u32::from_le_bytes([tail[0], tail[1], tail[2], tail[3]]) as u64;
    if n + 8 > size {
        return Err(format!("{}: bad parquet footer", path));
    }
    let mut m = vec![0u8; n as usize];
    f.seek(SeekFrom::Start(size - 8 - n)).map_err(|e| e.to_string())?;
    f.read_exact(&mut m).map_err(|e| e.to_string())?;
    Ok((m, size))
}

pub fn codecs_used(meta: &[u8]) -> Result<Vec<i32>, String> {
    let mut c = Tc { b: meta, i: 0 };
    let mut out = Vec::new();
    let mut last = 0;
    while let Some((id, t)) = c.field(&mut last)? {
        if id == 4 && t == 9 {
            let (n, _) = c.list_head()?;
            for _ in 0..n {
                let mut l1 = 0;
                while let Some((rid, rt)) = c.field(&mut l1)? {
                    if rid == 1 && rt == 9 {
                        let (nc, _) = c.list_head()?;
                        for _ in 0..nc {
                            let mut l2 = 0;
                            while let Some((cid, ct)) = c.field(&mut l2)? {
                                if cid == 3 && ct == 12 {
                                    let mut l3 = 0;
                                    while let Some((mid, mt)) = c.field(&mut l3)? {
                                        if mid == 4 && mt == 5 {
                                            let v = c.zz()? as i32;
                                            if !out.contains(&v) {
                                                out.push(v);
                                            }
                                        } else {
                                            c.skip(mt)?;
                                        }
                                    }
                                } else {
                                    c.skip(ct)?;
                                }
                            }
                        }
                    } else {
                        c.skip(rt)?;
                    }
                }
            }
        } else {
            c.skip(t)?;
        }
    }
    Ok(out)
}

pub fn sniff_parquet(path: &str, alias: &str, overrides: &[(String, Ty)]) -> Result<Table, String> {
    let (meta, size) = read_meta(path)?;
    let mut c = Tc { b: &meta, i: 0 };
    let mut els = Vec::new();
    let mut last = 0;
    while let Some((id, t)) = c.field(&mut last)? {
        if id == 2 && t == 9 {
            let (n, _) = c.list_head()?;
            for _ in 0..n {
                els.push(schema_el(&mut c)?);
            }
        } else {
            c.skip(t)?;
        }
    }
    if els.is_empty() {
        return Err(format!("{}: parquet file has no schema", path));
    }
    if els[0].children as usize != els.len() - 1 || els[1..].iter().any(|e| e.children > 0 || e.rep == 2) {
        return Err(format!("{}: nested parquet schemas are not supported", path));
    }
    let mut cols = Vec::new();
    let mut pcs = Vec::new();
    for e in &els[1..] {
        let (scale, prec) = if e.logical == 5 { (e.lscale, e.lprec) } else { (e.scale, e.precision) };
        let is_dec = e.logical == 5 || e.conv == 5;
        let is_date = e.logical == 6 || e.conv == 6;
        let (ty, kind, ok) = match e.phys {
            0 => (Ty::Bool, 6, true),
            1 if is_dec => (Ty::Dec(prec.max(1) as u8, scale as u8), 0, prec <= 18),
            1 if is_date => (Ty::Date, 2, true),
            1 => (Ty::Int, 0, !e.ts && e.conv != 7 && e.conv != 8),
            2 if is_dec => (Ty::Dec(prec.max(1) as u8, scale as u8), 1, prec <= 18),
            2 => (Ty::Int, 1, !e.ts && e.conv != 9 && e.conv != 10),
            4 => (Ty::Dbl, 4, true),
            5 => (Ty::Dbl, 3, true),
            6 => (Ty::Str, 5, true),
            7 if is_dec && e.type_len <= 8 => (Ty::Dec(prec.max(1) as u8, scale as u8), 7, prec <= 18),
            7 => (Ty::Str, 8, true),
            _ => (Ty::Str, -1, false),
        };
        let mut ty = ty;
        if let Some((_, t)) = overrides.iter().find(|(n, _)| n.eq_ignore_ascii_case(&e.name)) {
            if *t != ty {
                return Err(format!("--schema cannot change the type of parquet column {}", e.name));
            }
            ty = *t;
        }
        cols.push(Column { name: e.name.clone(), ty, ok });
        pcs.push(PqCol { phys: e.phys, type_len: e.type_len, maxdef: if e.rep == 1 { 1 } else { 0 }, kind });
    }
    let codecs = codecs_used(&meta)?;
    for cd in &codecs {
        if ![0, 1, 2, 6].contains(cd) {
            return Err(format!("{}: parquet compression codec {} is not supported (use snappy, zstd, gzip or none)", path, cd));
        }
    }
    let header_line = cols.iter().zip(pcs.iter()).map(|(c, p)| format!("{}:{}", c.name, p.phys)).collect::<Vec<_>>().join(",");
    Ok(Table { path: path.to_string(), alias: alias.to_string(), delim: b',', header: false, header_line, cols, size, multiline: false, parquet: true, pq: pcs, codecs })
}
