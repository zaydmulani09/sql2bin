mod codegen;
mod parquet;
mod parse;
mod plan;
mod schema;

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::{exit, Command};
use std::time::Instant;

const USAGE: &str = "usage:
  sql2bin [options] \"<query>\" [-o FILE]   compile a query into a native executable
  sql2bin run [options] \"<query>\" [-- ARGS]  compile (cached) and run it once
  sql2bin schema [options] FILE             show the types sql2bin infers for a CSV file

options:
  -o FILE              output executable (default: q)
  --emit-c             print the generated C program instead of compiling it
  --schema SPEC        override column types, e.g. 'amount:decimal(12,2),id:bigint'
  --table NAME=PATH    map a bare table name in FROM to a file
  --header | --no-header
  --delim C            field delimiter (default: detected)
  --decimal-as-double  infer DOUBLE instead of DECIMAL for numbers with a fraction
  --cc PATH            C compiler (default: clang, then gcc)
  --portable           do not pass -march=native
  --keep-c FILE        also write the generated C source to FILE
  -v                   print timing of each compile step to stderr
";

struct Opts {
    query: Option<String>,
    out: String,
    emit_c: bool,
    sniff: schema::SniffOpts,
    tables: Vec<(String, String)>,
    cc: Option<String>,
    portable: bool,
    keep_c: Option<String>,
    verbose: bool,
    run_args: Vec<String>,
}

fn fail(msg: &str) -> ! {
    eprintln!("sql2bin: {}", msg);
    exit(1);
}

fn split_spec(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0;
    let mut cur = String::new();
    for c in s.chars() {
        match c {
            '(' => {
                depth += 1;
                cur.push(c);
            }
            ')' => {
                depth -= 1;
                cur.push(c);
            }
            ',' if depth == 0 => {
                out.push(cur.trim().to_string());
                cur.clear();
            }
            _ => cur.push(c),
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
    out
}

fn parse_opts(args: &[String]) -> Opts {
    let mut o = Opts {
        query: None,
        out: "q".into(),
        emit_c: false,
        sniff: schema::SniffOpts::default(),
        tables: Vec::new(),
        cc: None,
        portable: false,
        keep_c: None,
        verbose: false,
        run_args: Vec::new(),
    };
    let mut i = 0;
    let need = |i: usize| -> String {
        if i >= args.len() {
            fail(&format!("{} needs a value", args[i - 1]));
        }
        args[i].clone()
    };
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "-o" => {
                i += 1;
                o.out = need(i);
            }
            "--emit-c" => o.emit_c = true,
            "--schema" => {
                i += 1;
                for part in split_spec(&need(i)) {
                    let (n, t) = part.split_once(':').unwrap_or_else(|| fail(&format!("bad --schema entry {}", part)));
                    let ty = schema::parse_type(t).unwrap_or_else(|e| fail(&e));
                    if let schema::Ty::Dec(p, _) = ty {
                        if p > 18 {
                            fail("CSV decimal columns are limited to 18 digits");
                        }
                    }
                    let n = n.rsplit('.').next().unwrap().to_string();
                    o.sniff.overrides.push((n, ty));
                }
            }
            "--table" => {
                i += 1;
                let v = need(i);
                let (n, p) = v.split_once('=').unwrap_or_else(|| fail("--table needs NAME=PATH"));
                o.tables.push((n.to_lowercase(), p.to_string()));
            }
            "--header" => o.sniff.header = Some(true),
            "--no-header" => o.sniff.header = Some(false),
            "--delim" => {
                i += 1;
                let v = need(i);
                let d = match v.as_str() {
                    "\\t" | "tab" => b'\t',
                    s if s.len() == 1 => s.as_bytes()[0],
                    _ => fail("--delim needs one character"),
                };
                o.sniff.delim = Some(d);
            }
            "--decimal-as-double" => o.sniff.dec_as_double = true,
            "--cc" => {
                i += 1;
                o.cc = Some(need(i));
            }
            "--portable" => o.portable = true,
            "--keep-c" => {
                i += 1;
                o.keep_c = Some(need(i));
            }
            "-v" => o.verbose = true,
            "-h" | "--help" => {
                print!("{}", USAGE);
                exit(0);
            }
            "--" => {
                o.run_args = args[i + 1..].to_vec();
                break;
            }
            _ => {
                if a.starts_with('-') && a.len() > 1 && o.query.is_some() {
                    o.run_args.push(a.to_string());
                } else if a.starts_with("--") {
                    fail(&format!("unknown option {}", a));
                } else if o.query.is_none() {
                    o.query = Some(a.to_string());
                } else {
                    fail(&format!("unexpected argument {}", a));
                }
            }
        }
        i += 1;
    }
    o
}

fn resolve_tables(q: &parse::Query, o: &Opts) -> Result<Vec<schema::Table>, String> {
    let mut out = Vec::new();
    for t in &q.from {
        let path = if t.kind == "name" {
            if let Some((_, p)) = o.tables.iter().find(|(n, _)| n.eq_ignore_ascii_case(&t.source)) {
                p.clone()
            } else {
                let cands = [format!("{}.csv", t.source), format!("{}.parquet", t.source), t.source.clone()];
                match cands.iter().find(|c| Path::new(c).is_file()) {
                    Some(c) => c.clone(),
                    None => return Err(format!("table {} not found (no {}.csv here; use --table {}=PATH)", t.source, t.source, t.source)),
                }
            }
        } else {
            t.source.clone()
        };
        if t.kind == "parquet" || path.to_lowercase().ends_with(".parquet") {
            out.push(parquet::sniff_parquet(&path, &t.alias, &o.sniff.overrides)?);
        } else {
            out.push(schema::sniff(&path, &t.alias, &o.sniff)?);
        }
    }
    Ok(out)
}

fn find_cc(o: &Opts) -> String {
    if let Some(c) = &o.cc {
        return c.clone();
    }
    if let Ok(c) = std::env::var("CC") {
        if !c.is_empty() {
            return c;
        }
    }
    for c in ["clang", "gcc", "cc"] {
        if Command::new(c).arg("--version").output().map(|r| r.status.success()).unwrap_or(false) {
            return c.to_string();
        }
    }
    fail("no C compiler found (install clang or gcc, or pass --cc)");
}

fn compile_c(src: &str, out: &str, o: &Opts) -> Result<(), String> {
    let zstd = src.contains("#define PQ_ZSTD 1");
    let zlib = src.contains("#define PQ_ZLIB 1");
    let cc = find_cc(o);
    let dir = std::env::temp_dir().join(format!("sql2bin-{}-{}", std::process::id(), Instant::now().elapsed().as_nanos()));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let cfile = dir.join("q.c");
    std::fs::write(&cfile, src).map_err(|e| e.to_string())?;
    let mut cmd = Command::new(&cc);
    cmd.arg("-O3").arg("-std=gnu11").arg("-pthread").arg("-w");
    if !o.portable {
        cmd.arg("-march=native");
    }
    cmd.args(["-fno-asynchronous-unwind-tables", "-fno-stack-protector", "-ffunction-sections", "-fdata-sections", "-Wl,--gc-sections", "-s"]);
    cmd.arg("-o").arg(out).arg(&cfile);
    if zstd {
        cmd.arg("-lzstd");
    }
    if zlib {
        cmd.arg("-lz");
    }
    cmd.arg("-lm");
    let r = cmd.output().map_err(|e| format!("cannot run {}: {}", cc, e));
    let _ = std::fs::remove_dir_all(&dir);
    let r = r?;
    if !r.status.success() {
        return Err(format!("C compiler failed:\n{}", String::from_utf8_lossy(&r.stderr)));
    }
    Ok(())
}

fn generate(query: &str, o: &Opts, verbose: bool) -> Result<String, String> {
    let t0 = Instant::now();
    let q = parse::parse_query(query)?;
    let tables = resolve_tables(&q, o)?;
    let t1 = Instant::now();
    let p = plan::build_plan(&q, tables)?;
    let src = codegen::Gen::new(&p).generate(true);
    let t2 = Instant::now();
    if verbose {
        eprintln!("parse+sniff   {:8.3} ms", (t1 - t0).as_secs_f64() * 1e3);
        eprintln!("plan+codegen  {:8.3} ms", (t2 - t1).as_secs_f64() * 1e3);
    }
    Ok(src)
}

fn cmd_schema(args: &[String]) {
    let o = parse_opts(args);
    let path = o.query.clone().unwrap_or_else(|| fail("schema needs a file"));
    let t = if path.to_lowercase().ends_with(".parquet") {
        parquet::sniff_parquet(&path, "t", &o.sniff.overrides)
    } else {
        schema::sniff(&path, "t", &o.sniff)
    }
    .unwrap_or_else(|e| fail(&e));
    if t.parquet {
        println!("file: {}\nformat: parquet", t.path);
    } else {
        let d = if t.delim == b'\t' { "\\t".to_string() } else { (t.delim as char).to_string() };
        println!("file: {}\ndelimiter: '{}'\nheader: {}", t.path, d, t.header);
    }
    for c in &t.cols {
        println!("  {:<24} {}", c.name, c.ty.name());
    }
}

fn cache_dir() -> PathBuf {
    if let Ok(x) = std::env::var("XDG_CACHE_HOME") {
        if !x.is_empty() {
            return PathBuf::from(x).join("sql2bin");
        }
    }
    if let Ok(h) = std::env::var("HOME") {
        return PathBuf::from(h).join(".cache").join("sql2bin");
    }
    std::env::temp_dir().join("sql2bin-cache")
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        eprint!("{}", USAGE);
        exit(2);
    }
    if args[0] == "schema" {
        cmd_schema(&args[1..]);
        return;
    }
    let run = args[0] == "run";
    let o = parse_opts(if run { &args[1..] } else { &args[..] });
    let query = o.query.clone().unwrap_or_else(|| fail("no query given"));
    let src = generate(&query, &o, o.verbose).unwrap_or_else(|e| fail(&e));
    if let Some(k) = &o.keep_c {
        std::fs::write(k, &src).unwrap_or_else(|e| fail(&e.to_string()));
    }
    if o.emit_c {
        print!("{}", src);
        return;
    }
    if run {
        let mut h = DefaultHasher::new();
        src.hash(&mut h);
        o.portable.hash(&mut h);
        o.cc.hash(&mut h);
        let dir = cache_dir();
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| fail(&format!("cannot create {}: {}", dir.display(), e)));
        let bin = dir.join(format!("q-{:016x}", h.finish()));
        if !bin.exists() {
            let tmp = dir.join(format!("q-{:016x}.tmp{}", h.finish(), std::process::id()));
            let t = Instant::now();
            compile_c(&src, tmp.to_str().unwrap(), &o).unwrap_or_else(|e| fail(&e));
            std::fs::rename(&tmp, &bin).unwrap_or_else(|e| fail(&e.to_string()));
            if o.verbose {
                eprintln!("cc            {:8.3} ms", t.elapsed().as_secs_f64() * 1e3);
            }
        }
        let st = Command::new(&bin).args(&o.run_args).status().unwrap_or_else(|e| fail(&e.to_string()));
        exit(st.code().unwrap_or(1));
    }
    let t = Instant::now();
    compile_c(&src, &o.out, &o).unwrap_or_else(|e| fail(&e));
    if o.verbose {
        eprintln!("cc            {:8.3} ms", t.elapsed().as_secs_f64() * 1e3);
        if let Ok(m) = std::fs::metadata(&o.out) {
            eprintln!("binary        {} bytes", m.len());
        }
    }
}
