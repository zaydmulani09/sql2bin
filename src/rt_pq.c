#if PQ_ZSTD
#include <zstd.h>
#endif
#if PQ_ZLIB
#include <zlib.h>
#endif

typedef struct { const uint8_t *p, *e; } tc_t;

static uint8_t tc_byte(tc_t *c) { if (c->p >= c->e) die("corrupt parquet metadata"); return *c->p++; }
static uint64_t tc_varint(tc_t *c) {
    uint64_t r = 0;
    for (int sh = 0; sh < 64; sh += 7) {
        uint8_t b = tc_byte(c);
        r |= (uint64_t)(b & 0x7f) << sh;
        if (!(b & 0x80)) return r;
    }
    die("corrupt parquet varint");
    return 0;
}
static int64_t tc_zz(tc_t *c) { uint64_t v = tc_varint(c); return (int64_t)(v >> 1) ^ -(int64_t)(v & 1); }
static void tc_bin(tc_t *c, const uint8_t **p, size_t *n) {
    *n = (size_t)tc_varint(c);
    if ((size_t)(c->e - c->p) < *n) die("corrupt parquet metadata");
    *p = c->p;
    c->p += *n;
}
static int tc_field(tc_t *c, int *last, int *type) {
    uint8_t h = tc_byte(c);
    if (!h) return 0;
    *type = h & 15;
    int d = h >> 4;
    *last = d ? *last + d : (int)tc_zz(c);
    return 1;
}
static void tc_list(tc_t *c, size_t *n, int *et) {
    uint8_t h = tc_byte(c);
    *n = h >> 4;
    if (*n == 15) *n = (size_t)tc_varint(c);
    *et = h & 15;
}
static void tc_skip(tc_t *c, int t) {
    size_t n;
    int et, last = 0, ft;
    const uint8_t *bp;
    switch (t) {
    case 1: case 2: break;
    case 3: tc_byte(c); break;
    case 4: case 5: case 6: tc_varint(c); break;
    case 7: if (c->e - c->p < 8) die("corrupt parquet metadata"); c->p += 8; break;
    case 8: tc_bin(c, &bp, &n); break;
    case 9: case 10:
        tc_list(c, &n, &et);
        for (size_t i = 0; i < n; i++) { if (et == 1 || et == 2) tc_byte(c); else tc_skip(c, et); }
        break;
    case 11:
        n = (size_t)tc_varint(c);
        if (n) { uint8_t kv = tc_byte(c); for (size_t i = 0; i < n; i++) { tc_skip(c, kv >> 4); tc_skip(c, kv & 15); } }
        break;
    case 12:
        while (tc_field(c, &last, &ft)) tc_skip(c, ft);
        break;
    default: die("corrupt parquet metadata (type %d)", t);
    }
}

typedef struct { int64_t data_off, dict_off, size, nvals; int codec, phys; } pq_cc_t;
typedef struct { file_t f; int ncols, nrg; int64_t *rows; pq_cc_t *cc; } pq_t;
typedef struct { int col, kind, maxdef, tlen; } pq_col_t;

static void pq_colmeta(tc_t *c, pq_cc_t *o) {
    int last = 0, t;
    while (tc_field(c, &last, &t)) {
        if (last == 1 && t == 5) o->phys = (int)tc_zz(c);
        else if (last == 4 && t == 5) o->codec = (int)tc_zz(c);
        else if (last == 5 && t == 6) o->nvals = tc_zz(c);
        else if (last == 7 && t == 6) o->size = tc_zz(c);
        else if (last == 9 && t == 6) o->data_off = tc_zz(c);
        else if (last == 11 && t == 6) o->dict_off = tc_zz(c);
        else tc_skip(c, t);
    }
}

static void pq_open(pq_t *q) {
    const char *sig = q->f.hdr;
    q->f.hdr = NULL;
    q->f.header = 0;
    file_open(&q->f);
    const uint8_t *b = (const uint8_t *)q->f.base;
    size_t sz = q->f.size;
    if (sz < 12 || memcmp(b + sz - 4, "PAR1", 4) != 0) die("%s is not a parquet file", q->f.path);
    uint32_t ml;
    memcpy(&ml, b + sz - 8, 4);
    if ((size_t)ml + 8 > sz) die("%s: bad parquet footer", q->f.path);
    tc_t c = {b + sz - 8 - ml, b + sz - 8};
    int last = 0, t;
    char *got = xmalloc(65536);
    size_t gl = 0;
    int nschema = 0;
    q->nrg = 0;
    while (tc_field(&c, &last, &t)) {
        if (last == 2 && t == 9) {
            size_t n;
            int et;
            tc_list(&c, &n, &et);
            for (size_t i = 0; i < n; i++) {
                int l2 = 0, t2, phys = -1;
                const uint8_t *np = NULL;
                size_t nn = 0;
                while (tc_field(&c, &l2, &t2)) {
                    if (l2 == 1 && t2 == 5) phys = (int)tc_zz(&c);
                    else if (l2 == 4 && t2 == 8) tc_bin(&c, &np, &nn);
                    else tc_skip(&c, t2);
                }
                if (i > 0) {
                    if (gl + nn + 16 > 65536) die("parquet schema too large");
                    if (i > 1) got[gl++] = ',';
                    memcpy(got + gl, np, nn);
                    gl += nn;
                    gl += (size_t)sprintf(got + gl, ":%d", phys);
                }
            }
            nschema = (int)n - 1;
        } else if (last == 4 && t == 9) {
            size_t n;
            int et;
            tc_list(&c, &n, &et);
            q->nrg = (int)n;
            q->ncols = nschema;
            q->rows = xcalloc(n, sizeof(int64_t));
            q->cc = xcalloc(n * (size_t)(nschema ? nschema : 1), sizeof(pq_cc_t));
            for (size_t g = 0; g < n; g++) {
                int l2 = 0, t2;
                while (tc_field(&c, &l2, &t2)) {
                    if (l2 == 1 && t2 == 9) {
                        size_t nc;
                        int et2;
                        tc_list(&c, &nc, &et2);
                        if ((int)nc != nschema) die("%s: unexpected column count in row group", q->f.path);
                        for (size_t k = 0; k < nc; k++) {
                            int l3 = 0, t3;
                            while (tc_field(&c, &l3, &t3)) {
                                if (l3 == 3 && t3 == 12) pq_colmeta(&c, &q->cc[g * nc + k]);
                                else if (l3 == 1 && t3 == 8) die("%s: parquet files with external column chunks are not supported", q->f.path);
                                else tc_skip(&c, t3);
                            }
                        }
                    } else if (l2 == 3 && t2 == 6) q->rows[g] = tc_zz(&c);
                    else tc_skip(&c, t2);
                }
            }
        } else tc_skip(&c, t);
    }
    got[gl] = 0;
    if (sig && strcmp(sig, got) != 0) die("schema of %s does not match the schema this binary was compiled for; recompile the query", q->f.path);
    free(got);
}

static void snappy_dec(const uint8_t *s, const uint8_t *se, uint8_t *d, size_t dn) {
    size_t o = 0;
    while (s < se) {
        uint8_t tag = *s++;
        size_t len, off;
        switch (tag & 3) {
        case 0:
            len = tag >> 2;
            if (len >= 60) {
                int nb = (int)len - 59;
                if (se - s < nb) die("corrupt snappy data");
                len = 0;
                for (int i = 0; i < nb; i++) len |= (size_t)s[i] << (8 * i);
                s += nb;
            }
            len++;
            if ((size_t)(se - s) < len || o + len > dn) die("corrupt snappy data");
            memcpy(d + o, s, len);
            s += len;
            o += len;
            continue;
        case 1:
            if (s >= se) die("corrupt snappy data");
            len = 4 + ((tag >> 2) & 7);
            off = ((size_t)(tag >> 5) << 8) | *s++;
            break;
        case 2:
            if (se - s < 2) die("corrupt snappy data");
            len = (size_t)(tag >> 2) + 1;
            off = (size_t)s[0] | ((size_t)s[1] << 8);
            s += 2;
            break;
        default:
            if (se - s < 4) die("corrupt snappy data");
            len = (size_t)(tag >> 2) + 1;
            off = (size_t)s[0] | ((size_t)s[1] << 8) | ((size_t)s[2] << 16) | ((size_t)s[3] << 24);
            s += 4;
            break;
        }
        if (off == 0 || off > o || o + len > dn) die("corrupt snappy data");
        uint8_t *src = d + o - off;
        if (off >= len) memcpy(d + o, src, len);
        else for (size_t i = 0; i < len; i++) d[o + i] = src[i];
        o += len;
    }
    if (o != dn) die("corrupt snappy data (length)");
}

static const uint8_t *pq_inflate(int codec, const uint8_t *src, size_t n, size_t un, void **owned) {
    *owned = NULL;
    if (codec == 0) return src;
    uint8_t *d = xmalloc(un + 8);
    *owned = d;
    if (codec == 1) {
        const uint8_t *s = src, *se = src + n;
        uint64_t ul = 0;
        for (int sh = 0;; sh += 7) {
            if (s >= se || sh > 63) die("corrupt snappy header");
            uint8_t b = *s++;
            ul |= (uint64_t)(b & 0x7f) << sh;
            if (!(b & 0x80)) break;
        }
        if (ul != un) die("snappy length mismatch");
        snappy_dec(s, se, d, un);
        return d;
    }
#if PQ_ZSTD
    if (codec == 6) {
        size_t r = ZSTD_decompress(d, un, src, n);
        if (ZSTD_isError(r) || r != un) die("zstd decompression failed");
        return d;
    }
#endif
#if PQ_ZLIB
    if (codec == 2) {
        z_stream zs;
        memset(&zs, 0, sizeof zs);
        if (inflateInit2(&zs, 15 + 32) != Z_OK) die("zlib init failed");
        zs.next_in = (Bytef *)src;
        zs.avail_in = (uInt)n;
        zs.next_out = d;
        zs.avail_out = (uInt)un;
        int r = inflate(&zs, Z_FINISH);
        inflateEnd(&zs);
        if (r != Z_STREAM_END || zs.total_out != un) die("gzip decompression failed");
        return d;
    }
#endif
    die("parquet compression codec %d is not available in this binary; recompile the query for this file", codec);
    return NULL;
}

static void rle_decode(const uint8_t *p, const uint8_t *e, int bw, uint32_t *out, size_t n) {
    size_t k = 0;
    int vb = (bw + 7) / 8;
    uint32_t mask = bw >= 32 ? 0xffffffffu : ((1u << bw) - 1);
    while (k < n) {
        uint64_t h = 0;
        for (int sh = 0;; sh += 7) {
            if (p >= e || sh > 63) die("corrupt parquet RLE data");
            uint8_t b = *p++;
            h |= (uint64_t)(b & 0x7f) << sh;
            if (!(b & 0x80)) break;
        }
        if (h & 1) {
            size_t groups = (size_t)(h >> 1), cnt = groups * 8, bytes = groups * (size_t)bw;
            if ((size_t)(e - p) < bytes) bytes = (size_t)(e - p);
            const uint8_t *q = p, *qe = p + bytes;
            uint64_t buf = 0;
            int nb = 0;
            for (size_t i = 0; i < cnt && k < n; i++) {
                while (nb < bw) { buf |= (uint64_t)(q < qe ? *q : 0) << nb; q++; nb += 8; }
                out[k++] = (uint32_t)(buf & mask);
                buf >>= bw;
                nb -= bw;
            }
            p += bytes;
        } else {
            size_t cnt = (size_t)(h >> 1);
            if (e - p < vb) die("corrupt parquet RLE data");
            uint32_t v = 0;
            for (int i = 0; i < vb; i++) v |= (uint32_t)p[i] << (8 * i);
            p += vb;
            for (size_t i = 0; i < cnt && k < n; i++) out[k++] = v;
        }
    }
}

static __thread uint32_t *tl_idx;
static __thread size_t tl_idxcap;

static uint32_t *idx_buf(size_t n) {
    if (n > tl_idxcap) { tl_idxcap = n * 2; tl_idx = xrealloc(tl_idx, tl_idxcap * sizeof(uint32_t)); }
    return tl_idx;
}

static void pq_check_defs(const uint8_t *p, const uint8_t *e, size_t n) {
    uint32_t *lv = idx_buf(n);
    rle_decode(p, e, 1, lv, n);
    for (size_t i = 0; i < n; i++) if (lv[i] != 1) die("NULL values are not supported (found one in a parquet column)");
}

static size_t pq_elsize(int kind) {
    switch (kind) {
    case 2: case 6: return 4;
    case 5: case 8: return sizeof(str_t);
    default: return 8;
    }
}

static void pq_plain(int kind, int tlen, const uint8_t *d, const uint8_t *de, size_t n, void *out) {
    size_t need = 0;
    switch (kind) {
    case 0: case 2: case 4: need = n * 4; break;
    case 1: case 3: need = n * 8; break;
    case 6: need = (n + 7) / 8; break;
    case 7: case 8: need = n * (size_t)tlen; break;
    }
    if ((size_t)(de - d) < need) die("corrupt parquet page (plain values)");
    switch (kind) {
    case 0: { int64_t *o = out; for (size_t i = 0; i < n; i++) { int32_t v; memcpy(&v, d + 4 * i, 4); o[i] = v; } break; }
    case 1: case 3: memcpy(out, d, n * 8); break;
    case 2: memcpy(out, d, n * 4); break;
    case 4: { double *o = out; for (size_t i = 0; i < n; i++) { float v; memcpy(&v, d + 4 * i, 4); o[i] = v; } break; }
    case 5: {
        str_t *o = out;
        for (size_t i = 0; i < n; i++) {
            if (de - d < 4) die("corrupt parquet page (strings)");
            uint32_t l;
            memcpy(&l, d, 4);
            d += 4;
            if ((size_t)(de - d) < l) die("corrupt parquet page (strings)");
            o[i].p = (const char *)d;
            o[i].n = l;
            d += l;
        }
        break;
    }
    case 6: { int *o = out; for (size_t i = 0; i < n; i++) o[i] = (d[i >> 3] >> (i & 7)) & 1; break; }
    case 7: {
        int64_t *o = out;
        for (size_t i = 0; i < n; i++) {
            const uint8_t *b = d + i * (size_t)tlen;
            int64_t v = (int8_t)b[0];
            for (int k = 1; k < tlen; k++) v = (int64_t)(((uint64_t)v << 8) | b[k]);
            o[i] = v;
        }
        break;
    }
    case 8: { str_t *o = out; for (size_t i = 0; i < n; i++) { o[i].p = (const char *)d + i * (size_t)tlen; o[i].n = tlen; } break; }
    }
}

typedef struct { void **v; size_t n, cap; } keep_t;
static void keep_add(keep_t *k, void *p) {
    if (!p) return;
    if (k->n == k->cap) { k->cap = k->cap * 2 + 16; k->v = xrealloc(k->v, k->cap * sizeof(void *)); }
    k->v[k->n++] = p;
}

static void pq_values(const pq_col_t *pc, int enc, const uint8_t *d, const uint8_t *de, size_t nv, char *out, const char *dict, size_t ndict) {
    size_t es = pq_elsize(pc->kind);
    if (enc == 0) { pq_plain(pc->kind, pc->tlen, d, de, nv, out); return; }
    if (enc == 2 || enc == 8) {
        if (!dict) die("parquet dictionary page missing");
        if (d >= de) die("corrupt parquet page (dictionary indices)");
        int bw = *d++;
        uint32_t *ix = idx_buf(nv);
        rle_decode(d, de, bw, ix, nv);
        if (es == 8) { int64_t *o = (int64_t *)out; const int64_t *dv = (const int64_t *)dict; for (size_t i = 0; i < nv; i++) { if (ix[i] >= ndict) die("bad parquet dictionary index"); o[i] = dv[ix[i]]; } }
        else if (es == 4) { int32_t *o = (int32_t *)out; const int32_t *dv = (const int32_t *)dict; for (size_t i = 0; i < nv; i++) { if (ix[i] >= ndict) die("bad parquet dictionary index"); o[i] = dv[ix[i]]; } }
        else { str_t *o = (str_t *)out; const str_t *dv = (const str_t *)dict; for (size_t i = 0; i < nv; i++) { if (ix[i] >= ndict) die("bad parquet dictionary index"); o[i] = dv[ix[i]]; } }
        return;
    }
    if (enc == 3 && pc->kind == 6) {
        if (de - d < 4) die("corrupt parquet page (boolean RLE)");
        uint32_t l;
        memcpy(&l, d, 4);
        d += 4;
        if ((size_t)(de - d) < l) die("corrupt parquet page (boolean RLE)");
        uint32_t *ix = idx_buf(nv);
        rle_decode(d, d + l, 1, ix, nv);
        int *o = (int *)out;
        for (size_t i = 0; i < nv; i++) o[i] = (int)ix[i];
        return;
    }
    die("parquet encoding %d is not supported", enc);
}

static void pq_read_chunk(const pq_t *q, int g, const pq_col_t *pc, char **outp, size_t *cap, size_t nrows, keep_t *keep) {
    const pq_cc_t *cc = &q->cc[(size_t)g * (size_t)q->ncols + (size_t)pc->col];
    int64_t start = (cc->dict_off > 0 && cc->dict_off < cc->data_off) ? cc->dict_off : cc->data_off;
    if (start < 4 || cc->size < 0 || (uint64_t)(start + cc->size) > q->f.size) die("corrupt parquet column chunk offsets");
    const uint8_t *p = (const uint8_t *)q->f.base + start, *end = p + cc->size;
    size_t es = pq_elsize(pc->kind);
    if (nrows > *cap) { *cap = nrows; *outp = xrealloc(*outp, nrows * es + 8); }
    char *out = *outp;
    char *dict = NULL;
    size_t ndict = 0, got = 0;
    while (got < (size_t)cc->nvals && p < end) {
        tc_t c = {p, end};
        int last = 0, t, ptype = -1, usize = 0, csize = 0, nv = 0, enc = 0, nnull = 0, dl = 0, rl = 0, comp = 1;
        while (tc_field(&c, &last, &t)) {
            if (last == 1 && t == 5) ptype = (int)tc_zz(&c);
            else if (last == 2 && t == 5) usize = (int)tc_zz(&c);
            else if (last == 3 && t == 5) csize = (int)tc_zz(&c);
            else if ((last == 5 || last == 7 || last == 8) && t == 12) {
                int l2 = 0, t2, hk = last;
                while (tc_field(&c, &l2, &t2)) {
                    if (l2 == 1 && t2 == 5) nv = (int)tc_zz(&c);
                    else if (l2 == 2 && t2 == 5 && hk != 8) enc = (int)tc_zz(&c);
                    else if (hk == 8 && l2 == 2 && t2 == 5) nnull = (int)tc_zz(&c);
                    else if (hk == 8 && l2 == 4 && t2 == 5) enc = (int)tc_zz(&c);
                    else if (hk == 8 && l2 == 5 && t2 == 5) dl = (int)tc_zz(&c);
                    else if (hk == 8 && l2 == 6 && t2 == 5) rl = (int)tc_zz(&c);
                    else if (hk == 8 && l2 == 7 && (t2 == 1 || t2 == 2)) comp = t2 == 1;
                    else tc_skip(&c, t2);
                }
            } else tc_skip(&c, t);
        }
        const uint8_t *body = c.p;
        if (csize < 0 || usize < 0 || end - body < csize) die("corrupt parquet page header");
        p = body + csize;
        void *own;
        if (ptype == 2) {
            const uint8_t *dd = pq_inflate(cc->codec, body, (size_t)csize, (size_t)usize, &own);
            keep_add(keep, own);
            dict = xmalloc((size_t)nv * es + 8);
            keep_add(keep, dict);
            ndict = (size_t)nv;
            pq_plain(pc->kind, pc->tlen, dd, dd + usize, ndict, dict);
        } else if (ptype == 0) {
            if (got + (size_t)nv > nrows) die("parquet page has more values than its row group");
            const uint8_t *dd = pq_inflate(cc->codec, body, (size_t)csize, (size_t)usize, &own);
            keep_add(keep, own);
            const uint8_t *de = dd + usize;
            if (pc->maxdef) {
                if (de - dd < 4) die("corrupt parquet page (levels)");
                uint32_t ll;
                memcpy(&ll, dd, 4);
                dd += 4;
                if ((size_t)(de - dd) < ll) die("corrupt parquet page (levels)");
                pq_check_defs(dd, dd + ll, (size_t)nv);
                dd += ll;
            }
            pq_values(pc, enc, dd, de, (size_t)nv, out + got * es, dict, ndict);
            got += (size_t)nv;
        } else if (ptype == 3) {
            if (got + (size_t)nv > nrows) die("parquet page has more values than its row group");
            if (nnull) die("NULL values are not supported (found one in a parquet column)");
            if (rl + dl > csize || rl + dl > usize) die("corrupt parquet v2 page");
            const uint8_t *vals = body + rl + dl;
            const uint8_t *dd = comp ? pq_inflate(cc->codec, vals, (size_t)(csize - rl - dl), (size_t)(usize - rl - dl), &own) : (own = NULL, vals);
            keep_add(keep, own);
            pq_values(pc, enc, dd, dd + (usize - rl - dl), (size_t)nv, out + got * es, dict, ndict);
            got += (size_t)nv;
        }
    }
    if (got != nrows) die("parquet column chunk has %zu values, expected %zu", got, nrows);
}

typedef void (*pq_scan_fn)(void *cx, void *const *cols, size_t n);
typedef struct { pq_t *q; const pq_col_t *pc; int npc; pq_scan_fn scan; char *cxs; size_t cxsz; size_t next; } pqjob_t;

static void pq_worker(void *jv, int tid) {
    pqjob_t *j = jv;
    void *cx = j->cxs + (size_t)tid * j->cxsz;
    char *bufs[64] = {0};
    size_t caps[64] = {0};
    keep_t keep = {0};
    for (;;) {
        size_t g = __atomic_fetch_add(&j->next, 1, __ATOMIC_RELAXED);
        if (g >= (size_t)j->q->nrg || g_stop) break;
        size_t n = (size_t)j->q->rows[g];
        if (!n) continue;
        for (int k = 0; k < j->npc; k++) pq_read_chunk(j->q, (int)g, &j->pc[k], &bufs[k], &caps[k], n, &keep);
        j->scan(cx, (void *const *)bufs, n);
        for (size_t i = 0; i < keep.n; i++) free(keep.v[i]);
        keep.n = 0;
    }
    for (int k = 0; k < j->npc; k++) free(bufs[k]);
    free(keep.v);
}

static void pq_scan(pq_t *q, const pq_col_t *pc, int npc, pq_scan_fn scan, void *cxs, size_t cxsz) {
    if (npc > 64) die("too many parquet columns in one query");
    pqjob_t j = {q, pc, npc, scan, cxs, cxsz, 0};
    run_threads(pq_worker, &j);
}
