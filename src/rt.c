#define _GNU_SOURCE
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>
#include <stdarg.h>
#include <math.h>
#include <pthread.h>
#include <fcntl.h>
#include <unistd.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <time.h>
#if defined(__x86_64__) && !defined(SQL2BIN_SWAR)
#include <immintrin.h>
#include <cpuid.h>
#define HAVE_X86 1
#else
#define HAVE_X86 0
#endif

typedef __int128 i128;
typedef struct { const char *p; int64_t n; } str_t;

static int g_nthreads = 1;
static int g_format = 0;
static int g_timing = 0;
static int g_simd = 0;
static double g_t0;
static volatile int g_stop;
static size_t g_emitted;

static double now_sec(void) { struct timespec ts; clock_gettime(CLOCK_MONOTONIC, &ts); return ts.tv_sec + ts.tv_nsec * 1e-9; }

static __attribute__((cold)) void die(const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    fflush(stdout);
    fputs("error: ", stderr);
    vfprintf(stderr, fmt, ap);
    fputc('\n', stderr);
    va_end(ap);
    exit(1);
}

static __attribute__((cold)) void phase(const char *name) {
    if (g_timing) fprintf(stderr, "%-12s %8.3f ms\n", name, (now_sec() - g_t0) * 1000.0);
}

static void *xmalloc(size_t n) { void *p = malloc(n ? n : 1); if (!p) die("out of memory"); return p; }
static void *xcalloc(size_t n, size_t m) { void *p = calloc(n ? n : 1, m ? m : 1); if (!p) die("out of memory"); return p; }
static void *xrealloc(void *p, size_t n) { p = realloc(p, n ? n : 1); if (!p) die("out of memory"); return p; }

typedef struct { char *p; size_t left; } arena_t;
static __thread arena_t tl_arena;
static char *arena_alloc(size_t n) {
    if (n > tl_arena.left) {
        size_t sz = n > (1u << 20) ? n : (1u << 20);
        tl_arena.p = xmalloc(sz);
        tl_arena.left = sz;
    }
    char *r = tl_arena.p;
    tl_arena.p += n;
    tl_arena.left -= n;
    return r;
}

typedef struct {
    const char *path;
    const char *hdr;
    char delim;
    int header;
    const char *base;
    size_t size;
    size_t start;
} file_t;

static __attribute__((cold)) void file_open(file_t *f) {
    int fd = open(f->path, O_RDONLY);
    if (fd < 0) die("cannot open %s", f->path);
    struct stat st;
    if (fstat(fd, &st) != 0) die("cannot stat %s", f->path);
    f->size = (size_t)st.st_size;
    if (f->size == 0) {
        f->base = "";
    } else {
        void *m = mmap(NULL, f->size, PROT_READ, MAP_PRIVATE, fd, 0);
        if (m == MAP_FAILED) die("cannot mmap %s", f->path);
        madvise(m, f->size, MADV_SEQUENTIAL);
        f->base = m;
    }
    close(fd);
    f->start = 0;
    if (f->header) {
        const char *nl = memchr(f->base, '\n', f->size);
        size_t end = nl ? (size_t)(nl - f->base) : f->size;
        f->start = nl ? end + 1 : f->size;
        size_t hl = end;
        if (hl > 0 && f->base[hl - 1] == '\r') hl--;
        if (f->hdr && (strlen(f->hdr) != hl || memcmp(f->hdr, f->base, hl) != 0))
            die("header of %s does not match the header this binary was compiled for; recompile the query", f->path);
    }
}

static size_t line_after(const file_t *f, size_t pos) {
    if (pos <= f->start) return f->start;
    if (pos >= f->size) return f->size;
    const char *nl = memchr(f->base + pos - 1, '\n', f->size - pos + 1);
    return nl ? (size_t)(nl - f->base) + 1 : f->size;
}

#ifndef MADV_POPULATE_READ
#define MADV_POPULATE_READ 22
#endif

static void populate(const file_t *f, size_t lo, size_t hi) {
    uintptr_t a = (uintptr_t)(f->base + lo) & ~(uintptr_t)4095;
    uintptr_t b = (uintptr_t)(f->base + hi);
    if (b > a) madvise((void *)a, b - a, MADV_POPULATE_READ);
}

typedef void (*task_fn)(void *ctx, int tid);
typedef struct { task_fn fn; void *ctx; int tid; } targ_t;
static void *thread_main(void *a) { targ_t *t = a; t->fn(t->ctx, t->tid); return NULL; }

static void run_threads(task_fn fn, void *ctx) {
    int n = g_nthreads;
    pthread_t th[256];
    targ_t args[256];
    for (int i = 1; i < n; i++) {
        args[i].fn = fn; args[i].ctx = ctx; args[i].tid = i;
        if (pthread_create(&th[i], NULL, thread_main, &args[i]) != 0) die("cannot create thread");
    }
    fn(ctx, 0);
    for (int i = 1; i < n; i++) pthread_join(th[i], NULL);
}

#define CHUNK_SZ ((size_t)4 << 20)
typedef void (*scan_fn)(void *cx, const file_t *f, size_t lo, size_t hi);
typedef struct { file_t *f; size_t nch; size_t next; size_t chunk; scan_fn scan; char *cxs; size_t cxsz; } job_t;

static void job_worker(void *jv, int tid) {
    job_t *j = jv;
    void *cx = j->cxs + (size_t)tid * j->cxsz;
    const file_t *f = j->f;
    for (;;) {
        size_t k = __atomic_fetch_add(&j->next, 1, __ATOMIC_RELAXED);
        if (k >= j->nch || g_stop) break;
        size_t lo = f->start + k * j->chunk, hi = lo + j->chunk;
        if (hi > f->size) hi = f->size;
        lo = line_after(f, lo);
        hi = line_after(f, hi);
        if (lo < hi) {
            populate(f, lo, hi);
            j->scan(cx, f, lo, hi);
        }
    }
}

static void scan_file(file_t *f, scan_fn scan, void *cxs, size_t cxsz, int single) {
    job_t j;
    j.f = f;
    j.chunk = single ? (f->size - f->start + 1) : CHUNK_SZ;
    j.nch = f->size > f->start ? (f->size - f->start + j.chunk - 1) / j.chunk : 0;
    j.next = 0;
    j.scan = scan;
    j.cxs = cxs;
    j.cxsz = cxsz;
    run_threads(job_worker, &j);
}

#if HAVE_X86
__attribute__((target("avx2"), always_inline)) static inline void mask_avx2(const char *p, char dl, uint64_t *d, uint64_t *n, uint64_t *q) {
    __m256i a = _mm256_loadu_si256((const __m256i *)p);
    __m256i b = _mm256_loadu_si256((const __m256i *)(p + 32));
    __m256i vd = _mm256_set1_epi8(dl), vn = _mm256_set1_epi8('\n'), vq = _mm256_set1_epi8('"');
    *d = (uint64_t)(uint32_t)_mm256_movemask_epi8(_mm256_cmpeq_epi8(a, vd)) | ((uint64_t)(uint32_t)_mm256_movemask_epi8(_mm256_cmpeq_epi8(b, vd)) << 32);
    *n = (uint64_t)(uint32_t)_mm256_movemask_epi8(_mm256_cmpeq_epi8(a, vn)) | ((uint64_t)(uint32_t)_mm256_movemask_epi8(_mm256_cmpeq_epi8(b, vn)) << 32);
    *q = (uint64_t)(uint32_t)_mm256_movemask_epi8(_mm256_cmpeq_epi8(a, vq)) | ((uint64_t)(uint32_t)_mm256_movemask_epi8(_mm256_cmpeq_epi8(b, vq)) << 32);
}

__attribute__((always_inline)) static inline uint64_t m16(__m128i x, __m128i c, int sh) {
    return (uint64_t)(uint32_t)_mm_movemask_epi8(_mm_cmpeq_epi8(x, c)) << sh;
}

__attribute__((always_inline)) static inline void mask_sse2(const char *p, char dl, uint64_t *d, uint64_t *n, uint64_t *q) {
    __m128i a = _mm_loadu_si128((const __m128i *)p);
    __m128i b = _mm_loadu_si128((const __m128i *)(p + 16));
    __m128i c = _mm_loadu_si128((const __m128i *)(p + 32));
    __m128i e = _mm_loadu_si128((const __m128i *)(p + 48));
    __m128i vd = _mm_set1_epi8(dl), vn = _mm_set1_epi8('\n'), vq = _mm_set1_epi8('"');
    *d = m16(a, vd, 0) | m16(b, vd, 16) | m16(c, vd, 32) | m16(e, vd, 48);
    *n = m16(a, vn, 0) | m16(b, vn, 16) | m16(c, vn, 32) | m16(e, vn, 48);
    *q = m16(a, vq, 0) | m16(b, vq, 16) | m16(c, vq, 32) | m16(e, vq, 48);
}
#endif

__attribute__((always_inline)) static inline uint64_t swar8(uint64_t w, uint64_t c) {
    uint64_t t = w ^ c;
    uint64_t m = ~(((t & 0x7f7f7f7f7f7f7f7fULL) + 0x7f7f7f7f7f7f7f7fULL) | t | 0x7f7f7f7f7f7f7f7fULL);
    return ((m >> 7) * 0x0102040810204080ULL) >> 56;
}

__attribute__((always_inline)) static inline void mask_swar(const char *p, char dl, uint64_t *d, uint64_t *n, uint64_t *q) {
    uint64_t cd = 0x0101010101010101ULL * (unsigned char)dl, cn = 0x0101010101010101ULL * '\n', cq = 0x0101010101010101ULL * '"';
    uint64_t rd = 0, rn = 0, rq = 0;
    for (int i = 0; i < 8; i++) {
        uint64_t w;
        memcpy(&w, p + i * 8, 8);
        rd |= swar8(w, cd) << (i * 8);
        rn |= swar8(w, cn) << (i * 8);
        rq |= swar8(w, cq) << (i * 8);
    }
    *d = rd; *n = rn; *q = rq;
}

static __attribute__((cold)) void bad_value(const char *what, const char *col, const char *s, const char *e) {
    int len = (int)(e - s);
    if (len == 0) die("empty value in column %s (NULL values are not supported)", col);
    die("cannot parse %s value '%.*s' in column %s", what, len > 60 ? 60 : len, s, col);
}

__attribute__((always_inline)) static inline void unquote(const char **s, const char **e) {
    if (*s < *e && **s == '"') {
        (*s)++;
        if (*e > *s && (*e)[-1] == '"') (*e)--;
    }
}

static inline int64_t p_int(const char *s, const char *e, const char *col) {
    unquote(&s, &e);
    const char *o = s;
    int neg = 0;
    if (s < e && (*s == '-' || *s == '+')) { neg = *s == '-'; s++; }
    if (s == e || e - s > 18) {
        if (e - s == 19 || e - s == 20) {
            char buf[32]; memcpy(buf, o, (size_t)(e - o)); buf[e - o] = 0;
            char *end; long long v = strtoll(buf, &end, 10);
            if (*end == 0) return v;
        }
        bad_value("integer", col, o, e);
    }
    uint64_t v = 0;
    while (s < e) {
        unsigned c = (unsigned)(unsigned char)*s - '0';
        if (c > 9) bad_value("integer", col, o, e);
        v = v * 10 + c;
        s++;
    }
    return neg ? -(int64_t)v : (int64_t)v;
}

static inline int64_t p_dec(const char *s, const char *e, int scale, int maxdig, const char *col) {
    unquote(&s, &e);
    const char *o = s;
    int neg = 0;
    if (s < e && (*s == '-' || *s == '+')) { neg = *s == '-'; s++; }
    if (s == e) bad_value("decimal", col, o, e);
    uint64_t v = 0;
    int nd = 0, any = 0;
    while (s < e && (unsigned)(unsigned char)*s - '0' <= 9) { v = v * 10 + (unsigned)(*s - '0'); if (v) nd++; any = 1; s++; }
    int fd = 0;
    if (s < e && *s == '.') {
        s++;
        while (s < e && (unsigned)(unsigned char)*s - '0' <= 9) {
            if (fd < scale) { v = v * 10 + (unsigned)(*s - '0'); fd++; if (v) nd++; }
            else if (*s != '0') die("value '%.*s' in column %s has more decimal places than the inferred scale %d; pass --schema to widen it", (int)(e - o), o, col, scale);
            any = 1;
            s++;
        }
    }
    if (s != e || !any) bad_value("decimal", col, o, e);
    while (fd < scale) { v *= 10; fd++; if (v) nd++; }
    if (nd > maxdig) die("value '%.*s' in column %s is too large for the inferred decimal type; pass --schema to widen it", (int)(e - o), o, col);
    return neg ? -(int64_t)v : (int64_t)v;
}

static const double P10D[23] = {1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15, 1e16, 1e17, 1e18, 1e19, 1e20, 1e21, 1e22};

static __attribute__((cold)) double p_dbl_slow(const char *s, const char *e, const char *col) {
    char buf[128];
    size_t n = (size_t)(e - s);
    if (n == 0 || n >= sizeof buf) bad_value("double", col, s, e);
    memcpy(buf, s, n);
    buf[n] = 0;
    char *end;
    double v = strtod(buf, &end);
    if (*end != 0) bad_value("double", col, s, e);
    return v;
}

static inline double p_dbl(const char *s, const char *e, const char *col) {
    unquote(&s, &e);
    const char *o = s;
    int neg = 0;
    if (s < e && (*s == '-' || *s == '+')) { neg = *s == '-'; s++; }
    uint64_t m = 0;
    int nd = 0, ex = 0, any = 0;
    while (s < e && (unsigned)(unsigned char)*s - '0' <= 9) {
        if (m || *s != '0') nd++;
        if (nd <= 18) m = m * 10 + (unsigned)(*s - '0'); else ex++;
        any = 1;
        s++;
    }
    if (s < e && *s == '.') {
        s++;
        while (s < e && (unsigned)(unsigned char)*s - '0' <= 9) {
            if (m || *s != '0') nd++;
            if (nd <= 18) { m = m * 10 + (unsigned)(*s - '0'); ex--; }
            any = 1;
            s++;
        }
    }
    if (!any) return p_dbl_slow(o, e, col);
    if (s < e && (*s == 'e' || *s == 'E')) {
        s++;
        int en = 0, ev = 0, ed = 0;
        if (s < e && (*s == '-' || *s == '+')) { en = *s == '-'; s++; }
        while (s < e && (unsigned)(unsigned char)*s - '0' <= 9 && ed < 6) { ev = ev * 10 + (*s - '0'); s++; ed++; }
        if (!ed) return p_dbl_slow(o, e, col);
        ex += en ? -ev : ev;
    }
    if (s != e || nd > 15 || ex < -22 || ex > 22) return p_dbl_slow(o, e, col);
    double v = (double)m;
    v = ex < 0 ? v / P10D[-ex] : v * P10D[ex];
    return neg ? -v : v;
}

static inline int32_t days_from_civil(int y, unsigned m, unsigned d) {
    y -= m <= 2;
    int era = (y >= 0 ? y : y - 399) / 400;
    unsigned yoe = (unsigned)(y - era * 400);
    unsigned doy = (153 * (m > 2 ? m - 3 : m + 9) + 2) / 5 + d - 1;
    unsigned doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    return era * 146097 + (int)doe - 719468;
}

static inline void civil_from_days(int32_t z0, int *y, int *m, int *d) {
    int z = z0 + 719468;
    int era = (z >= 0 ? z : z - 146096) / 146097;
    unsigned doe = (unsigned)(z - era * 146097);
    unsigned yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    int yy = (int)yoe + era * 400;
    unsigned doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    unsigned mp = (5 * doy + 2) / 153;
    *d = (int)(doy - (153 * mp + 2) / 5 + 1);
    *m = (int)(mp < 10 ? mp + 3 : mp - 9);
    *y = yy + (*m <= 2);
}

static inline int64_t d_year(int32_t z) { int y, m, d; civil_from_days(z, &y, &m, &d); return y; }
static inline int64_t d_month(int32_t z) { int y, m, d; civil_from_days(z, &y, &m, &d); return m; }
static inline int64_t d_day(int32_t z) { int y, m, d; civil_from_days(z, &y, &m, &d); return d; }

static int month_days(int y, int m) {
    static const int md[12] = {31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31};
    if (m == 2 && ((y % 4 == 0 && y % 100 != 0) || y % 400 == 0)) return 29;
    return md[m - 1];
}

static inline int32_t d_add_months(int32_t z, int64_t k) {
    int y, m, d;
    civil_from_days(z, &y, &m, &d);
    int64_t t = (int64_t)y * 12 + (m - 1) + k;
    int ny = (int)(t >= 0 ? t / 12 : (t - 11) / 12);
    int nm = (int)(t - (int64_t)ny * 12) + 1;
    int md = month_days(ny, nm);
    if (d > md) d = md;
    return days_from_civil(ny, (unsigned)nm, (unsigned)d);
}

static inline int32_t p_date(const char *s, const char *e, const char *col) {
    unquote(&s, &e);
    if (e - s == 10 && s[4] == '-' && s[7] == '-') {
        unsigned y0 = (unsigned)(s[0] - '0'), y1 = (unsigned)(s[1] - '0'), y2 = (unsigned)(s[2] - '0'), y3 = (unsigned)(s[3] - '0');
        unsigned m0 = (unsigned)(s[5] - '0'), m1 = (unsigned)(s[6] - '0'), d0 = (unsigned)(s[8] - '0'), d1 = (unsigned)(s[9] - '0');
        if (y0 <= 9 && y1 <= 9 && y2 <= 9 && y3 <= 9 && m0 <= 9 && m1 <= 9 && d0 <= 9 && d1 <= 9) {
            int y = (int)(y0 * 1000 + y1 * 100 + y2 * 10 + y3);
            int m = (int)(m0 * 10 + m1), d = (int)(d0 * 10 + d1);
            if (m >= 1 && m <= 12 && d >= 1 && d <= month_days(y, m)) return days_from_civil(y, (unsigned)m, (unsigned)d);
        }
    }
    bad_value("date", col, s, e);
    return 0;
}

static inline str_t p_str(const char *s, const char *e) {
    if (s < e && *s == '"') {
        s++;
        if (e > s && e[-1] == '"') e--;
        if (memchr(s, '"', (size_t)(e - s))) {
            char *b = arena_alloc((size_t)(e - s));
            int64_t n = 0;
            for (const char *p = s; p < e; p++) {
                b[n++] = *p;
                if (*p == '"' && p + 1 < e && p[1] == '"') p++;
            }
            return (str_t){b, n};
        }
    }
    str_t r = {s, e - s};
    return r;
}

static inline uint64_t h64(uint64_t x) {
    x ^= x >> 32;
    x *= 0xd6e8feb86659fd93ULL;
    x ^= x >> 32;
    x *= 0xd6e8feb86659fd93ULL;
    x ^= x >> 32;
    return x;
}
static inline uint64_t hcomb(uint64_t a, uint64_t b) { return h64(a ^ (b + 0x9e3779b97f4a7c15ULL + (a << 6) + (a >> 2))); }
static inline uint64_t hstr(str_t s) {
    uint64_t h = 0x84222325cbf29ce4ULL ^ (uint64_t)s.n;
    const char *p = s.p;
    int64_t n = s.n;
    while (n >= 8) {
        uint64_t w;
        memcpy(&w, p, 8);
        h = (h ^ w) * 0x9E3779B97F4A7C15ULL;
        h ^= h >> 29;
        p += 8;
        n -= 8;
    }
    if (n) {
        uint64_t w = 0;
        memcpy(&w, p, (size_t)n);
        h = (h ^ w) * 0x9E3779B97F4A7C15ULL;
        h ^= h >> 29;
    }
    return h64(h);
}
static inline uint64_t hi128(i128 x) { return hcomb((uint64_t)x, (uint64_t)((unsigned __int128)x >> 64)); }
static inline uint64_t hdbl(double x) { if (x == 0) x = 0; uint64_t u; memcpy(&u, &x, 8); return h64(u); }

static inline int str_eq(str_t a, str_t b) {
    if (a.n != b.n) return 0;
    if (a.n <= 16) {
        for (int64_t i = 0; i < a.n; i++)
            if (a.p[i] != b.p[i]) return 0;
        return 1;
    }
    return memcmp(a.p, b.p, (size_t)a.n) == 0;
}
static inline int str_cmp(str_t a, str_t b) {
    int64_t n = a.n < b.n ? a.n : b.n;
    int c = n ? memcmp(a.p, b.p, (size_t)n) : 0;
    if (c) return c;
    return (a.n > b.n) - (a.n < b.n);
}
static inline int str_prefix(str_t a, const char *p, int64_t n) { return a.n >= n && memcmp(a.p, p, (size_t)n) == 0; }
static inline int str_suffix(str_t a, const char *p, int64_t n) { return a.n >= n && memcmp(a.p + a.n - n, p, (size_t)n) == 0; }
static inline int str_contains(str_t a, const char *p, int64_t n) { return memmem(a.p, (size_t)a.n, p, (size_t)n) != NULL; }

static int like_match(str_t a, const char *p, int64_t m) {
    const char *s = a.p;
    int64_t n = a.n, si = 0, pi = 0, star = -1, mark = 0;
    while (si < n) {
        if (pi < m && (p[pi] == '_' || p[pi] == s[si])) { si++; pi++; }
        else if (pi < m && p[pi] == '%') { star = pi++; mark = si; }
        else if (star >= 0) { pi = star + 1; si = ++mark; }
        else return 0;
    }
    while (pi < m && p[pi] == '%') pi++;
    return pi == m;
}

static inline int64_t str_len(str_t a) {
    int64_t c = 0;
    for (int64_t i = 0; i < a.n; i++) c += ((unsigned char)a.p[i] & 0xC0) != 0x80;
    return c;
}

static str_t str_substr(str_t a, int64_t start, int64_t len) {
    if (len < 0) len = 0;
    int64_t b = start - 1, e;
    if (start <= 0) { e = b + len; b = 0; if (e < 0) e = 0; } else e = b + len;
    if (b > a.n) b = a.n;
    if (e > a.n) e = a.n;
    if (e < b) e = b;
    str_t r = {a.p + b, e - b};
    return r;
}

static str_t str_case(str_t a, int up) {
    char *b = arena_alloc((size_t)a.n);
    for (int64_t i = 0; i < a.n; i++) {
        char c = a.p[i];
        if (up && c >= 'a' && c <= 'z') c = (char)(c - 32);
        if (!up && c >= 'A' && c <= 'Z') c = (char)(c + 32);
        b[i] = c;
    }
    str_t r = {b, a.n};
    return r;
}

static str_t str_concat(str_t a, str_t b) {
    char *p = arena_alloc((size_t)(a.n + b.n));
    memcpy(p, a.p, (size_t)a.n);
    memcpy(p + a.n, b.p, (size_t)b.n);
    str_t r = {p, a.n + b.n};
    return r;
}

static const int64_t P10I[19] = {1LL, 10LL, 100LL, 1000LL, 10000LL, 100000LL, 1000000LL, 10000000LL, 100000000LL, 1000000000LL, 10000000000LL, 100000000000LL, 1000000000000LL, 10000000000000LL, 100000000000000LL, 1000000000000000LL, 10000000000000000LL, 100000000000000000LL, 1000000000000000000LL};

static inline i128 p10q(int k) { i128 r = 1; while (k-- > 0) r *= 10; return r; }
static inline i128 dec_down(i128 v, int k) {
    i128 p = p10q(k);
    i128 q = v / p, r = v % p;
    if (r < 0) r = -r;
    if (r * 2 >= p) q += v < 0 ? -1 : 1;
    return q;
}
static inline i128 dec_floor(i128 v, int k) { i128 p = p10q(k); i128 q = v / p; if (v % p < 0) q--; return q; }
static inline i128 dec_ceil(i128 v, int k) { i128 p = p10q(k); i128 q = v / p; if (v % p > 0) q++; return q; }
static inline double dec_to_dbl(i128 v, int k) { return (double)v / P10D[k]; }
static inline i128 dbl_to_dec(double v, int k) { return (i128)round(v * P10D[k]); }
static inline double avg_dd(i128 sum, int64_t cnt, int k) { double v = (double)sum; if (k) v /= P10D[k]; return v / (double)cnt; }
static inline double avg_db(i128 sum, int64_t cnt, int k) { return (double)sum / ((double)cnt * P10D[k]); }
static inline double avg_ld(i128 sum, int64_t cnt, int k) { long double d = (long double)cnt; if (k) d *= (long double)P10I[k]; return (double)((long double)sum / d); }
static inline double round_dbl(double v, int64_t n) {
    if (n >= 0) { double m = pow(10.0, (double)n); double r = round(v * m) / m; return isinf(r) || isnan(r) ? v : r; }
    double m = pow(10.0, (double)-n); return round(v / m) * m;
}

static char *ob;
static size_t obn, obcap;
static __attribute__((cold)) void ob_flush(void) { if (obn) fwrite(ob, 1, obn, stdout); obn = 0; }
static inline void ob_need(size_t n) {
    if (obn + n > obcap) {
        if (g_format == 0) ob_flush();
        if (obn + n > obcap) { obcap = (obn + n) * 2 + 65536; ob = xrealloc(ob, obcap); }
    }
}
static inline void ob_put(const char *s, size_t n) { ob_need(n); memcpy(ob + obn, s, n); obn += n; }
static inline void ob_ch(char c) { ob_need(1); ob[obn++] = c; }

static __attribute__((cold)) void ob_u128(unsigned __int128 v) {
    char b[48];
    int i = 48;
    do { b[--i] = (char)('0' + (int)(v % 10)); v /= 10; } while (v);
    ob_put(b + i, (size_t)(48 - i));
}
static __attribute__((cold)) void out_int(i128 v) { if (v < 0) { ob_ch('-'); ob_u128((unsigned __int128)0 - (unsigned __int128)v); } else ob_u128((unsigned __int128)v); }
static __attribute__((cold)) void out_dec(i128 v, int scale) {
    unsigned __int128 a = v < 0 ? (unsigned __int128)0 - (unsigned __int128)v : (unsigned __int128)v;
    if (v < 0) ob_ch('-');
    unsigned __int128 p = 1;
    for (int i = 0; i < scale; i++) p *= 10;
    ob_u128(a / p);
    if (scale) {
        unsigned __int128 f = a % p;
        char b[48];
        for (int i = scale - 1; i >= 0; i--) { b[i] = (char)('0' + (int)(f % 10)); f /= 10; }
        ob_ch('.');
        ob_put(b, (size_t)scale);
    }
}
static __attribute__((cold)) int fmt_dbl(char *out, double v) {
    if (isnan(v)) return sprintf(out, "nan");
    if (isinf(v)) return sprintf(out, v < 0 ? "-inf" : "inf");
    if (v == 0) return sprintf(out, signbit(v) ? "-0.0" : "0.0");
    char buf[48];
    for (int prec = 15; prec <= 17; prec++) {
        snprintf(buf, sizeof buf, "%.*e", prec - 1, v);
        if (strtod(buf, NULL) == v) break;
    }
    const char *p = buf;
    int neg = *p == '-';
    if (neg) p++;
    char dig[24];
    int nd = 0;
    while (*p && *p != 'e') { if (*p != '.') dig[nd++] = *p; p++; }
    int ex = atoi(p + 1);
    while (nd > 1 && dig[nd - 1] == '0') nd--;
    char *o = out;
    if (neg) *o++ = '-';
    if (ex >= -4 && ex < 16) {
        if (ex < 0) {
            *o++ = '0'; *o++ = '.';
            for (int i = 0; i < -ex - 1; i++) *o++ = '0';
            for (int i = 0; i < nd; i++) *o++ = dig[i];
        } else {
            int ip = ex + 1;
            for (int i = 0; i < ip; i++) *o++ = i < nd ? dig[i] : '0';
            *o++ = '.';
            if (nd > ip) for (int i = ip; i < nd; i++) *o++ = dig[i];
            else *o++ = '0';
        }
    } else {
        *o++ = dig[0];
        if (nd > 1) { *o++ = '.'; for (int i = 1; i < nd; i++) *o++ = dig[i]; }
        *o++ = 'e';
        *o++ = ex < 0 ? '-' : '+';
        int a = ex < 0 ? -ex : ex;
        if (a < 10) *o++ = '0';
        o += sprintf(o, "%d", a);
    }
    *o = 0;
    return (int)(o - out);
}
static __attribute__((cold)) void out_dbl(double v) { char b[64]; int n = fmt_dbl(b, v); ob_put(b, (size_t)n); }
static __attribute__((cold)) void out_date(int32_t z) {
    int y, m, d;
    civil_from_days(z, &y, &m, &d);
    char b[32];
    int n;
    if (y >= 0 && y <= 9999) n = sprintf(b, "%04d-%02d-%02d", y, m, d);
    else n = sprintf(b, "%d-%02d-%02d", y, m, d);
    ob_put(b, (size_t)n);
}
static __attribute__((cold)) void out_ts(int32_t z) { out_date(z); ob_put(" 00:00:00", 9); }
static __attribute__((cold)) void out_bool(int v) { if (v) ob_put("true", 4); else ob_put("false", 5); }
static __attribute__((cold)) void out_str(str_t s) {
    if (g_format == 1) { ob_put(s.p, (size_t)s.n); return; }
    int q = s.n == 0;
    for (int64_t i = 0; i < s.n && !q; i++) { char c = s.p[i]; if (c == ',' || c == '"' || c == '\n' || c == '\r' || c == '#') q = 1; }
    if (!q) { ob_put(s.p, (size_t)s.n); return; }
    ob_ch('"');
    for (int64_t i = 0; i < s.n; i++) { if (s.p[i] == '"') ob_ch('"'); ob_ch(s.p[i]); }
    ob_ch('"');
}

static size_t *g_cells;
static size_t g_ncells, g_capcells;
static int g_ncols;
static const char **g_colnames;
static const char **g_coltypes;
static const int *g_colright;

static __attribute__((cold)) void out_begin(int ncols, const char **names, const char **types, const int *right) {
    g_ncols = ncols;
    g_colnames = names;
    g_coltypes = types;
    g_colright = right;
    if (g_format == 0) {
        for (int i = 0; i < ncols; i++) {
            if (i) ob_ch(',');
            str_t s = {names[i], (int64_t)strlen(names[i])};
            out_str(s);
        }
        ob_ch('\n');
    }
}
static inline void out_sep(int i) {
    if (g_format == 0) { if (i) ob_ch(','); return; }
    if (g_ncells == g_capcells) { g_capcells = g_capcells * 2 + 1024; g_cells = xrealloc(g_cells, g_capcells * sizeof(size_t)); }
    g_cells[g_ncells++] = obn;
}
static inline void out_eol(void) { if (g_format == 0) ob_ch('\n'); }

static __attribute__((cold)) size_t disp_w(const char *s, size_t n) { size_t c = 0; for (size_t i = 0; i < n; i++) c += ((unsigned char)s[i] & 0xC0) != 0x80; return c; }
static __attribute__((cold)) void rep(FILE *o, const char *s, size_t n) { for (size_t i = 0; i < n; i++) fputs(s, o); }
static __attribute__((cold)) void tbl_line(FILE *o, size_t *w, const char *l, const char *m, const char *r) {
    fputs(l, o);
    for (int i = 0; i < g_ncols; i++) { rep(o, "\xe2\x94\x80", w[i] + 2); fputs(i + 1 < g_ncols ? m : r, o); }
    fputc('\n', o);
}
static __attribute__((cold)) void tbl_cell(FILE *o, const char *s, size_t n, size_t w, int right) {
    size_t d = disp_w(s, n);
    fputs("\xe2\x94\x82 ", o);
    if (right) rep(o, " ", w - d);
    fwrite(s, 1, n, o);
    if (!right) rep(o, " ", w - d);
    fputc(' ', o);
}
static __attribute__((cold)) void out_end(void) {
    if (g_format == 0) { ob_flush(); fflush(stdout); return; }
    int nc = g_ncols;
    size_t nrows = nc ? g_ncells / (size_t)nc : 0;
    size_t *w = xcalloc((size_t)nc, sizeof(size_t));
    for (int i = 0; i < nc; i++) {
        size_t a = disp_w(g_colnames[i], strlen(g_colnames[i])), b = disp_w(g_coltypes[i], strlen(g_coltypes[i]));
        w[i] = a > b ? a : b;
    }
    for (size_t r = 0; r < nrows; r++)
        for (int i = 0; i < nc; i++) {
            size_t k = r * (size_t)nc + (size_t)i;
            size_t e = k + 1 < g_ncells ? g_cells[k + 1] : obn;
            size_t d = disp_w(ob + g_cells[k], e - g_cells[k]);
            if (d > w[i]) w[i] = d;
        }
    FILE *o = stdout;
    tbl_line(o, w, "\xe2\x94\x8c", "\xe2\x94\xac", "\xe2\x94\x90");
    for (int i = 0; i < nc; i++) tbl_cell(o, g_colnames[i], strlen(g_colnames[i]), w[i], 0);
    fputs("\xe2\x94\x82\n", o);
    for (int i = 0; i < nc; i++) tbl_cell(o, g_coltypes[i], strlen(g_coltypes[i]), w[i], 0);
    fputs("\xe2\x94\x82\n", o);
    tbl_line(o, w, "\xe2\x94\x9c", "\xe2\x94\xbc", "\xe2\x94\xa4");
    for (size_t r = 0; r < nrows; r++) {
        for (int i = 0; i < nc; i++) {
            size_t k = r * (size_t)nc + (size_t)i;
            size_t e = k + 1 < g_ncells ? g_cells[k + 1] : obn;
            tbl_cell(o, ob + g_cells[k], e - g_cells[k], w[i], g_colright[i]);
        }
        fputs("\xe2\x94\x82\n", o);
    }
    tbl_line(o, w, "\xe2\x94\x94", "\xe2\x94\xb4", "\xe2\x94\x98");
    fprintf(o, "  %zu rows\n", nrows);
    fflush(o);
}

#if HAVE_X86
static int has_avx2(void) {
    unsigned a, b, c, d;
    if (!__get_cpuid(1, &a, &b, &c, &d)) return 0;
    if (!(c & (1u << 27)) || !(c & (1u << 28))) return 0;
    unsigned lo, hi;
    __asm__ volatile("xgetbv" : "=a"(lo), "=d"(hi) : "c"(0));
    if ((lo & 6) != 6) return 0;
    if (!__get_cpuid_count(7, 0, &a, &b, &c, &d)) return 0;
    return (b & (1u << 5)) && (b & (1u << 3)) && (b & (1u << 8));
}
#endif

static __attribute__((cold)) void usage(const char *prog, int nfiles, file_t **files) {
    fprintf(stderr, "usage: %s [-t threads] [--format csv|table] [--time] [--simd avx2|sse2|swar]", prog);
    for (int i = 0; i < nfiles; i++) fprintf(stderr, " [%s]", files[i]->path);
    fputc('\n', stderr);
    exit(2);
}

static __attribute__((cold)) void rt_init(int argc, char **argv, file_t **files, int nfiles) {
    g_t0 = now_sec();
    long nc = sysconf(_SC_NPROCESSORS_ONLN);
    g_nthreads = nc > 0 ? (int)nc : 1;
    const char *env = getenv("SQL2BIN_THREADS");
    if (env && atoi(env) > 0) g_nthreads = atoi(env);
#if HAVE_X86
    g_simd = has_avx2() ? 2 : 1;
#else
    g_simd = 0;
#endif
    int pos = 0;
    for (int i = 1; i < argc; i++) {
        const char *a = argv[i];
        if (!strcmp(a, "-t") && i + 1 < argc) g_nthreads = atoi(argv[++i]);
        else if (!strcmp(a, "--format") && i + 1 < argc) {
            const char *f = argv[++i];
            if (!strcmp(f, "csv")) g_format = 0;
            else if (!strcmp(f, "table")) g_format = 1;
            else usage(argv[0], nfiles, files);
        } else if (!strcmp(a, "--time")) g_timing = 1;
        else if (!strcmp(a, "--simd") && i + 1 < argc) {
            const char *s = argv[++i];
            if (!strcmp(s, "swar")) g_simd = 0;
            else if (!strcmp(s, "sse2") && HAVE_X86) g_simd = 1;
            else if (!strcmp(s, "avx2") && g_simd == 2) g_simd = 2;
            else die("simd mode %s not available on this cpu", s);
        } else if (!strcmp(a, "-h") || !strcmp(a, "--help")) usage(argv[0], nfiles, files);
        else if (a[0] == '-' && a[1]) usage(argv[0], nfiles, files);
        else if (pos < nfiles) files[pos++]->path = a;
        else usage(argv[0], nfiles, files);
    }
    if (g_nthreads < 1) g_nthreads = 1;
    if (g_nthreads > 256) g_nthreads = 256;
    obcap = 1 << 16;
    ob = xmalloc(obcap);
}

static inline int p_bool(const char *s, const char *e, const char *col) {
    unquote(&s, &e);
    if (e - s == 4 && strncasecmp(s, "true", 4) == 0) return 1;
    if (e - s == 5 && strncasecmp(s, "false", 5) == 0) return 0;
    bad_value("boolean", col, s, e);
    return 0;
}

static inline int64_t i_div(int64_t a, int64_t b) { if (b == 0) die("integer division by zero"); return a / b; }
static inline int64_t i_mod(int64_t a, int64_t b) { if (b == 0) die("integer modulo by zero"); return a % b; }
static inline i128 h_div(i128 a, i128 b) { if (b == 0) die("integer division by zero"); return a / b; }
static inline i128 h_mod(i128 a, i128 b) { if (b == 0) die("integer modulo by zero"); return a % b; }

static str_t s_from_int(i128 v) { char b[48]; int i = 48; unsigned __int128 a = v < 0 ? (unsigned __int128)0 - (unsigned __int128)v : (unsigned __int128)v; do { b[--i] = (char)('0' + (int)(a % 10)); a /= 10; } while (a); if (v < 0) b[--i] = '-'; char *p = arena_alloc((size_t)(48 - i)); memcpy(p, b + i, (size_t)(48 - i)); return (str_t){p, 48 - i}; }
static str_t s_from_dec(i128 v, int scale) {
    unsigned __int128 a = v < 0 ? (unsigned __int128)0 - (unsigned __int128)v : (unsigned __int128)v;
    unsigned __int128 pw = 1;
    for (int i = 0; i < scale; i++) pw *= 10;
    str_t ip = s_from_int((i128)(a / pw));
    int neg = v < 0;
    char *p = arena_alloc((size_t)(ip.n + scale + 2));
    int64_t n = 0;
    if (neg) p[n++] = '-';
    memcpy(p + n, ip.p, (size_t)ip.n);
    n += ip.n;
    if (scale) {
        p[n++] = '.';
        unsigned __int128 f = a % pw;
        for (int i = scale - 1; i >= 0; i--) { p[n + i] = (char)('0' + (int)(f % 10)); f /= 10; }
        n += scale;
    }
    return (str_t){p, n};
}
static str_t s_from_dbl(double v) { char b[64]; int n = fmt_dbl(b, v); char *p = arena_alloc((size_t)n); memcpy(p, b, (size_t)n); return (str_t){p, n}; }
static str_t s_from_date(int32_t z) { int y, m, d; civil_from_days(z, &y, &m, &d); char *p = arena_alloc(16); int n = sprintf(p, "%04d-%02d-%02d", y, m, d); return (str_t){p, n}; }
static str_t s_from_bool(int v) { return v ? (str_t){"true", 4} : (str_t){"false", 5}; }
static str_t s_from_ts(int32_t z) { str_t d = s_from_date(z); char *p = arena_alloc((size_t)d.n + 9); memcpy(p, d.p, (size_t)d.n); memcpy(p + d.n, " 00:00:00", 9); return (str_t){p, d.n + 9}; }

static __attribute__((cold)) void overflow(void) { die("numeric overflow in arithmetic"); }
static inline int64_t ck_mul(int64_t a, int64_t b) { int64_t r; if (__builtin_mul_overflow(a, b, &r)) overflow(); return r; }
static inline int64_t ck_add(int64_t a, int64_t b) { int64_t r; if (__builtin_add_overflow(a, b, &r)) overflow(); return r; }
static inline int64_t ck_sub(int64_t a, int64_t b) { int64_t r; if (__builtin_sub_overflow(a, b, &r)) overflow(); return r; }
