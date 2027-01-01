/* pages.c - memory for big programs, part 1 (The-Jat's step G): pages
 * a program can put out of reach and back (mprotect), give back
 * (madvise MADV_DONTNEED, munmap of part of a mapping), a heap that
 * gives freed memory back, and system calls racing a thread that takes
 * their buffer away; and, in part 2, shared file mappings that are
 * written back, with pread and pwrite. pages-test.sh boots TheTaaJ and
 * runs
 *
 *   with programs pages    the checks; "pages: N checks, all passed"
 *
 * which starts pages again as a child, to be
 *   pages exit-shared      maps p.exit shared, writes "by exit" at 3
 *                          and exits without unmapping it
 *   pages cow              writes its initialised data, which is still
 *                          its sealed file's (K87): each page written is
 *                          copied then, and holds what was written; a
 *                          read() into it is copied the same way
 *   pages used             writes to p.used what it held at the start
 *                          of main: started by posix_spawn, from a
 *                          sealed file, its code is the file's (J29) */

#include <errno.h>
#include <fcntl.h>
#include <link.h>
#include <pthread.h>
#include <setjmp.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <spawn.h>
#include <sys/random.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

extern char **environ;

/* The machine's page: sysconf's, set first thing in main
 * (k161-pagesize-2). It was 4096: with 16 or 64 KiB pages every
 * mprotect and madvise below was off a page's start (EINVAL). */
static long P = 4096;
#define MIB (1024L * 1024)

uint64_t __taaj_memory_used(void);

static int checks, failures;

/* A failure says errno as the calls since the last check left it:
 * errno is cleared after every check, so a check that made no failing
 * call says 0, never an older check's error (stack-night-2's pages64
 * printed the negative-offset check's EINVAL beside a read's byte). */
static void check(int held, const char *what)
{
    checks++;
    if (!held) {
        failures++;
        printf("pages: failed: %s (errno %d)\n", what, errno);
    }
    errno = 0;
}

/* ---- touching, and catching the fault ---------------------------- */

static sigjmp_buf back;
static volatile int faulted;

static void on_fault(int signal)
{
    (void)signal;
    faulted = 1;
    siglongjmp(back, 1);
}

/* Whether reading (or writing, if `write`) the byte at `at` faults.
 * A fault is caught and the program goes on. */
static int faults(volatile char *at, int write)
{
    faulted = 0;
    if (sigsetjmp(back, 1) == 0) {
        if (write)
            *at = 'w';
        else
            (void)*at;
    }
    return faulted;
}

static long used(void)
{
    return (long)__taaj_memory_used();
}

/* Whether every byte of `length` at `at` is `value`. */
static int all(const char *at, long length, char value)
{
    for (long i = 0; i < length; i++)
        if (at[i] != value)
            return 0;
    return 1;
}

/* ---- J26: mprotect ------------------------------------------------- */

static void protect_checks(void)
{
    char *p = mmap(NULL, 16 * P, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    check(p != MAP_FAILED, "16 pages mapped");
    if (p == MAP_FAILED)
        return;
    for (long n = 0; n < 16; n++)
        memset(p + n * P, 'a' + (int)n, P);

    check(mprotect(p + 3 * P, P, PROT_NONE) == 0, "a page out of reach");
    check(faults(p + 3 * P, 0), "reading it faults");
    check(faults(p + 3 * P + 100, 1), "writing it faults");
    check(!faults(p + 3 * P - 1, 0) && !faults(p + 4 * P, 1), "its neighbours do not");
    char buffer[16];
    errno = 0;
    check(getrandom(p + 3 * P, 16, 0) == -1 && errno == EFAULT, "a system call refuses it (EFAULT)");
    check(mprotect(p + 3 * P, P, PROT_READ | PROT_WRITE) == 0, "back in reach");
    check(all(p + 3 * P, P, 'a' + 3), "with its bytes kept");
    check(!faults(p + 3 * P, 1), "and writable");

    check(mprotect(p + 5 * P, 2 * P, PROT_READ) == 0, "two pages read-only");
    check(!faults(p + 5 * P, 0) && !faults(p + 7 * P - 1, 0), "read");
    check(faults(p + 5 * P, 1) && faults(p + 6 * P + 9, 1), "but not written");
    errno = 0;
    check(getrandom(p + 6 * P, 16, 0) == -1 && errno == EFAULT, "nor written by a system call");
    int ends[2];
    check(pipe(ends) == 0 && write(ends[1], p + 5 * P, 16) == 16 && read(ends[0], buffer, 16) == 16
              && all(buffer, 16, 'a' + 5),
          "though a system call may read from them");
    close(ends[0]);
    close(ends[1]);
    check(all(p + 5 * P, P, 'a' + 5) && all(p + 6 * P, P, 'a' + 6), "their bytes as they were");

    check(mprotect(p + 8 * P, 8 * P, PROT_READ | PROT_WRITE) == 0 && mprotect(p, 16 * P, PROT_READ | PROT_WRITE) == 0,
          "all of it writable again");
    check(!faults(p + 5 * P, 1) && !faults(p + 3 * P, 1), "every page");

    errno = 0;
    check(mprotect(p, P, PROT_READ | PROT_EXEC) == -1 && errno == EACCES, "PROT_EXEC is refused (EACCES)");
    errno = 0;
    check(mprotect(p + 1, P, PROT_READ) == -1 && errno == EINVAL, "an address not on a page (EINVAL)");
    int on_stack;
    errno = 0;
    check(mprotect((void *)((uintptr_t)&on_stack & ~(P - 1)), P, PROT_READ) == -1 && errno == ENOMEM,
          "the main stack is not mapped memory (ENOMEM)");
    check(mprotect(p + 15 * P, 2 * P, PROT_READ) == -1 && errno == ENOMEM, "nor is past a mapping's end");
    check(munmap(p, 16 * P) == 0, "unmapped");

    /* Address space first, memory later: what a JIT or a big arena
     * does with PROT_NONE. An untouched page out of reach, then in. */
    char *later = mmap(NULL, 64 * P, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    check(later != MAP_FAILED, "a PROT_NONE mapping");
    if (later != MAP_FAILED) {
        check(faults(later, 0) && faults(later + 63 * P, 1), "out of reach");
        check(mprotect(later, 8 * P, PROT_READ | PROT_WRITE) == 0, "part of it brought in");
        check(!faults(later + 7 * P, 1) && all(later, P, 0), "zeros, and writable");
        check(faults(later + 8 * P, 0), "the rest still out of reach");
        check(munmap(later, 64 * P) == 0, "unmapped");
    }
    char *readable = mmap(NULL, 4 * P, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    check(readable != MAP_FAILED && all(readable, 4 * P, 0), "a PROT_READ mapping reads as zeros");
    check(readable != MAP_FAILED && faults(readable + P, 1), "and cannot be written");
    if (readable != MAP_FAILED)
        munmap(readable, 4 * P);
}

/* ---- J27: madvise and munmap give memory back ---------------------- */

static void discard_checks(void)
{
    long size = 64 * MIB;
    long before = used();
    char *m = mmap(NULL, size, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    check(m != MAP_FAILED, "64 MiB mapped");
    if (m == MAP_FAILED)
        return;
    memset(m, 'x', size);
    long touched = used();
    check(touched - before >= size, "touched, it counts");
    /* Filled in 2 MiB pages (K91): one page of one made read-only splits
     * it, and only that page changes. */
    char *inside = m + 4 * MIB + P;
    check(mprotect(inside, P, PROT_READ) == 0 && inside[0] == 'x', "one page inside a big one read-only");
    check(faults(inside, 1) && !faults(inside - P, 1) && !faults(inside + P, 1), "it alone refuses a write");
    /* The split took one page table, now counted (map-limit-1) and kept
     * until the end: nothing more than that. */
    check(mprotect(inside, P, PROT_READ | PROT_WRITE) == 0 && !faults(inside, 1) && used() - touched >= 0 &&
              used() - touched <= P,
          "writable again; nothing more counted but the split's table");
    touched = used();
    check(madvise(m + 16 * MIB, 16 * MIB, MADV_DONTNEED) == 0, "16 MiB of it given back");
    check(touched - used() >= 16 * MIB && touched - used() < 17 * MIB, "16 MiB less counted");
    check(all(m + 16 * MIB, 16 * MIB, 0) && all(m + 15 * MIB, MIB, 'x') && all(m + 32 * MIB, MIB, 'x'),
          "zeros there next time, the rest as it was");
    check(madvise(m, size, MADV_WILLNEED) == 0 && madvise(m, size, MADV_SEQUENTIAL) == 0, "other advice is fine");

    long now = used();
    check(munmap(m + 40 * MIB, 8 * MIB) == 0, "8 MiB of it unmapped");
    check(now - used() >= 8 * MIB, "8 MiB less counted");
    check(faults(m + 40 * MIB, 0) && faults(m + 48 * MIB - 1, 1), "out of reach, as unmapped memory is");
    check(!faults(m + 48 * MIB, 1) && !faults(m + 40 * MIB - 1, 1), "the rest is not");
    check(munmap(m, size) == 0, "all of it unmapped");
    check(used() - before < MIB, "and all of it counted no more");
    errno = 0;
    check(madvise(m + 1, P, MADV_DONTNEED) == -1 && errno == EINVAL, "madvise on an address not on a page (EINVAL)");
}

/* ---- K92: the shared zero page ---------------------------------------- */

static void zero_checks(void)
{
    long size = 16 * MIB;
    char *m = mmap(NULL, size, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    check(m != MAP_FAILED, "16 MiB mapped, to be read first");
    if (m == MAP_FAILED)
        return;
    long before = used();
    check(all(m, size, 0), "read before written: zeros");
    long looked = used();
    /* The page tables for 16 MiB: 8 or 9 of 4 KiB, 2 of 16 KiB, 2 of 64
     * KiB - under 16 pages at any size (k161-pagesize-2: 64 KiB at 4 KiB
     * pages, as before). */
    check(looked - before < 16 * P, "reading 16 MiB took no frames, only page tables");
    m[5 * P + 7] = 'z';
    check(used() - looked == P && m[5 * P + 7] == 'z' && all(m + 4 * P, P, 0) && all(m + 6 * P, P, 0),
          "a write gives its page alone a frame; its neighbours still read zeros");
    check(mprotect(m, 4 * P, PROT_READ) == 0 && faults(m + 2 * P, 1) && m[2 * P] == 0,
          "a page of zeros made read-only refuses a write");
    check(mprotect(m, 4 * P, PROT_READ | PROT_WRITE) == 0 && !faults(m + 2 * P, 1) && m[2 * P] == 'w',
          "writable again, the write gets a frame");
    int fd = open("p.zero", O_WRONLY | O_CREAT | O_TRUNC, 0644);
    int wrote = fd >= 0 && write(fd, "kernel", 6) == 6;
    if (fd >= 0)
        close(fd);
    fd = open("p.zero", O_RDONLY);
    check(wrote && fd >= 0 && read(fd, m + 9 * P, 6) == 6 && memcmp(m + 9 * P, "kernel", 6) == 0 && m[10 * P] == 0,
          "read() into a page of zeros: the kernel's write gets a frame too");
    if (fd >= 0)
        close(fd);
    unlink("p.zero");
    long held = used();
    check(munmap(m, size) == 0 && held - used() == 3 * P, "unmapped: the three written pages given back, nothing for the zero page");
    char *again = mmap(NULL, size, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    check(again != MAP_FAILED && all(again, size, 0) && munmap(again, size) == 0,
          "and the zero page is still zeros, for the next");
}

/* ---- J31: the heap gives freed memory back -------------------------- */

static void heap_checks(void)
{
    long before = used();
    char *big = malloc(32 * MIB);
    check(big != NULL, "32 MiB from malloc");
    if (big != NULL) {
        memset(big, 'b', 32 * MIB);
        check(used() - before >= 32 * MIB, "touched, it counts");
        free(big);
        check(used() - before < MIB, "freed, it goes back");
    }

    /* Small blocks: 48 bytes each (64 with malloc's header), 200 000
     * of them - some 12.5 MiB, in 64 KiB pieces of their own size. */
    enum { COUNT = 200000 };
    static char *blocks[COUNT];
    before = used();
    int got = 1;
    for (int i = 0; i < COUNT; i++) {
        blocks[i] = malloc(48);
        if (blocks[i] == NULL) {
            got = 0;
            break;
        }
        memset(blocks[i], 's', 48);
    }
    check(got, "200 000 small blocks");
    long full = used();
    check(full - before >= 12 * MIB, "they count");
    for (int i = 0; i < COUNT; i++)
        free(blocks[i]);
    check(full - used() >= 11 * MIB, "freed, their pieces go back");
    /* Taken again: as many, and the memory comes back with them. */
    for (int i = 0; i < COUNT && got; i++)
        got = (blocks[i] = malloc(48)) != NULL;
    check(got, "and they can be had again");
    for (int i = 0; i < COUNT; i++)
        free(blocks[i]);
}

/* ---- J30: a system call copying into a page another thread takes away */

static char *target;
static volatile int stop;

static void *taker(void *unused)
{
    (void)unused;
    while (!stop) {
        madvise(target, P, MADV_DONTNEED);
        mprotect(target, P, PROT_NONE);
        mprotect(target, P, PROT_READ | PROT_WRITE);
    }
    return NULL;
}

static void race_checks(void)
{
    target = mmap(NULL, P, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    check(target != MAP_FAILED, "a page to race over");
    if (target == MAP_FAILED)
        return;
    pthread_t thread;
    check(pthread_create(&thread, NULL, taker, NULL) == 0, "a thread taking it away, over and over");
    long done = 0, refused = 0;
    for (int i = 0; i < 20000; i++) {
        ssize_t n = getrandom(target, 64, 0);
        if (n == 64)
            done++;
        else if (n == -1 && errno == EFAULT)
            refused++;
    }
    stop = 1;
    pthread_join(thread, NULL);
    check(done + refused == 20000, "every copy either went in or was refused, whole");
    check(done > 0, "some went in");
    printf("pages: %ld copies went in, %ld were refused\n", done, refused);
    munmap(target, P);
}

/* ---- J28: shared file mappings, written back; pread and pwrite ----- */

/* Makes `name` hold `size` bytes of `fill`. */
static int make_file(const char *name, long size, char fill)
{
    int fd = open(name, O_WRONLY | O_CREAT | O_TRUNC, 0644);
    if (fd < 0)
        return -1;
    static char block[4096];
    memset(block, fill, sizeof block);
    for (long done = 0; done < size;) {
        long n = size - done < (long)sizeof block ? size - done : (long)sizeof block;
        if (write(fd, block, (size_t)n) != n) {
            close(fd);
            return -1;
        }
        done += n;
    }
    return close(fd);
}

/* The byte at `offset` of `name`, read anew; -1 if it cannot be. */
static int byte_at(const char *name, long offset)
{
    int fd = open(name, O_RDONLY);
    unsigned char byte;
    int got = fd >= 0 && pread(fd, &byte, 1, offset) == 1;
    if (fd >= 0)
        close(fd);
    return got ? byte : -1;
}

static long size_of(const char *name)
{
    struct stat status;
    return stat(name, &status) == 0 ? (long)status.st_size : -1;
}

static void shared_checks(void)
{
    /* pread and pwrite first: mmap's write-back is made of them. */
    check(make_file("p.file", 3 * P + 100, 'f') == 0, "a file of three pages and 100 bytes");
    int fd = open("p.file", O_RDWR);
    check(fd >= 0, "opened to read and write");
    char got[4] = {0};
    check(lseek(fd, 7, SEEK_SET) == 7, "its place set to 7");
    check(pwrite(fd, "PW", 2, 2 * P) == 2 && pread(fd, got, 2, 2 * P) == 2 && memcmp(got, "PW", 2) == 0,
          "pwrite and pread at 2 pages in");
    check(lseek(fd, 0, SEEK_CUR) == 7, "and the place is still 7");
    int ends[2];
    errno = 0;
    check(pipe(ends) == 0 && pread(ends[0], got, 1, 0) == -1 && errno == ESPIPE, "pread on a pipe: ESPIPE");
    close(ends[0]);
    close(ends[1]);
    errno = 0;
    check(pwrite(fd, "x", 1, -1) == -1 && errno == EINVAL, "a negative offset: EINVAL");

    char *m = mmap(NULL, 4 * P, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    check(m != MAP_FAILED, "mapped shared and writable");
    if (m == MAP_FAILED)
        return;
    check(m[0] == 'f' && m[2 * P] == 'P' && m[3 * P + 99] == 'f' && m[3 * P + 100] == 0, "the file's bytes, then zeros");
    m[10] = 'X';
    m[2 * P + 5] = 'Y';
    m[3 * P + 200] = 'Z'; /* past the end of the file */
    /* read() sees a shared mapping's write at once, before any msync,
     * as on Linux (j79-shared-1: the file service writes the mapping's
     * pages back before it serves a request on the file). */
    check(byte_at("p.file", 10) == 'X' && byte_at("p.file", 2 * P + 5) == 'Y', "read() sees the mapping's writes before msync");
    check(msync(m, 4 * P, MS_SYNC) == 0, "msync");
    check(byte_at("p.file", 10) == 'X' && byte_at("p.file", 2 * P + 5) == 'Y', "in the file after it");
    check(size_of("p.file") == 3 * P + 100, "and the file no longer for what was past its end");
    m[20] = 'U';
    close(fd); /* the mapping keeps a descriptor of its own */
    check(munmap(m, 4 * P) == 0, "unmapped, after its descriptor was closed");
    /* msync's promise: what it wrote is the file's, with no mapping
     * left and the file opened again (byte_at opens it each time). */
    check(byte_at("p.file", 10) == 'X' && byte_at("p.file", 2 * P + 5) == 'Y', "msync's bytes are the file's after munmap, opened again");
    check(byte_at("p.file", 20) == 'U', "the change reached the file all the same");

    fd = open("p.file", O_RDWR);
    char *second = fd >= 0 ? mmap(NULL, P, PROT_READ | PROT_WRITE, MAP_SHARED, fd, P) : MAP_FAILED;
    check(second != MAP_FAILED && second[0] == 'f', "a page from one page in");
    if (second != MAP_FAILED) {
        second[1] = 'O';
        check(munmap(second, P) == 0 && byte_at("p.file", P + 1) == 'O', "written back to its place in the file");
    }
    if (fd >= 0)
        close(fd);
    errno = 0;
    check(msync(m, P, MS_SYNC) == -1 && errno == ENOMEM, "msync of what is no longer mapped: ENOMEM");

    char *private = MAP_FAILED;
    fd = open("p.file", O_RDONLY);
    if (fd >= 0)
        private = mmap(NULL, P, PROT_READ | PROT_WRITE, MAP_PRIVATE, fd, 0);
    check(private != MAP_FAILED, "a private mapping");
    if (private != MAP_FAILED) {
        private[0] = 'Q';
        check(munmap(private, P) == 0 && byte_at("p.file", 0) == 'f', "is never written back");
    }
    if (fd >= 0)
        close(fd);

    /* Written back when the program exits, as on Unix. */
    check(make_file("p.exit", 2 * P, 'e') == 0, "a file for a child to map");
    pid_t child;
    char *argv[] = {"pages", "exit-shared", NULL};
    int status = 0;
    check(posix_spawnp(&child, "pages", NULL, NULL, argv, environ) == 0 && waitpid(child, &status, 0) == child
              && WIFEXITED(status) && WEXITSTATUS(status) == 0,
          "a child mapped it, wrote and exited");
    check(byte_at("p.exit", 3) == 'b' && byte_at("p.exit", 9) == 't' && byte_at("p.exit", 10) == 'e',
          "and what it wrote is in the file");
    unlink("p.file");
    unlink("p.exit");
}

/* K201: a private mapping of a file is copy-on-write - the file's
 * bytes read once into a sealed object, whose pages two such mappings
 * share until one writes a page: that page, and only it, becomes the
 * writer's own copy. */
static void private_checks(void)
{
    check(make_file("p.priv", 4 * P, 'v') == 0, "a file of four pages");
    int fd = open("p.priv", O_RDWR);
    check(fd >= 0, "opened");
    if (fd < 0)
        return;
    char *a = mmap(NULL, 4 * P, PROT_READ | PROT_WRITE, MAP_PRIVATE, fd, 0);
    check(a != MAP_FAILED && a[0] == 'v' && a[4 * P - 1] == 'v', "mapped privately: the file's bytes");
    long before_b = used();
    char *b = mmap(NULL, 4 * P, PROT_READ | PROT_WRITE, MAP_PRIVATE, fd, 0);
    check(b != MAP_FAILED && b != a && b[0] == 'v' && b[3 * P] == 'v', "mapped again");
    long b_cost = used() - before_b;
    if (a == MAP_FAILED || b == MAP_FAILED)
        return;
    check(b_cost < 4 * P, "the second mapping shares the first's pages");
    long before = used();
    a[5] = 'A';
    long one = used() - before;
    check(one == P, "a page written costs one page");
    check(a[5] == 'A' && a[6] == 'v' && b[5] == 'v', "the writer sees its write; the other mapping does not");
    check(byte_at("p.priv", 5) == 'v', "nor does the file");
    b[P] = 'B';
    check(b[P] == 'B' && a[P] == 'v' && a[5] == 'A', "and the other way round");
    printf("pages: private file mapping: the second cost %ld KiB, a written page %ld KiB\n", b_cost / 1024, one / 1024);

    char *r = mmap(NULL, 4 * P, PROT_READ, MAP_PRIVATE, fd, 0);
    check(r != MAP_FAILED && r[5] == 'v', "a read-only private mapping");
    if (r != MAP_FAILED) {
        check(faults(r + 5, 1), "a write to it faults");
        check(munmap(r, 4 * P) == 0, "unmapped");
    }
    errno = 0;
    check(mprotect(a, P, PROT_READ) == -1 && errno == EACCES, "mprotect to other than it was mapped: EACCES");
    check(mprotect(a, P, PROT_READ | PROT_WRITE) == 0, "to the same: done");

    /* The file changed: a new mapping reads it again. */
    check(pwrite(fd, "N", 1, 7) == 1, "the file changed");
    char *c = mmap(NULL, 4 * P, PROT_READ | PROT_WRITE, MAP_PRIVATE, fd, 0);
    check(c != MAP_FAILED && c[7] == 'N' && b[7] == 'v', "a new mapping sees the change; the old ones do not");
    close(fd);
    check(munmap(a, 4 * P) == 0 && munmap(b, 4 * P) == 0, "unmapped, after the descriptor was closed");
    if (c != MAP_FAILED) {
        c[0] = 'C';
        check(c[7] == 'N' && munmap(c, 4 * P) == 0, "the last one written and unmapped");
    }
    unlink("p.priv");
}

/* J79: a private mapping of a file is the file service's sealed copy,
 * counted against the service - the same copy for every program that
 * maps the same bytes of the same file, unchanged since. */
static void service_copy_checks(void)
{
    check(make_file("p.copy", 64 * P, 's') == 0, "a file of 64 pages");
    int fd = open("p.copy", O_RDONLY);
    check(fd >= 0, "opened to read");
    if (fd < 0)
        return;
    long before = used();
    char *a = mmap(NULL, 64 * P, PROT_READ, MAP_PRIVATE, fd, 0);
    long cost = used() - before;
    check(a != MAP_FAILED && a[0] == 's' && a[64 * P - 1] == 's', "mapped: the file's bytes");
    check(cost < 16 * P, "the file service's copy: not counted against this program");
    pid_t child;
    char *argv[] = {"pages", "map-copy", NULL};
    int status = 0;
    check(posix_spawnp(&child, "pages", NULL, NULL, argv, environ) == 0 && waitpid(child, &status, 0) == child
              && WIFEXITED(status) && WEXITSTATUS(status) == 0,
          "another program mapping the same bytes is given the same copy");
    /* Changed: the next mapping is a new copy; the first keeps its own. */
    int writer = open("p.copy", O_WRONLY);
    check(writer >= 0 && pwrite(writer, "T", 1, P + 3) == 1, "the file changed");
    if (writer >= 0)
        close(writer);
    char *b = mmap(NULL, 64 * P, PROT_READ | PROT_WRITE, MAP_PRIVATE, fd, 0);
    check(b != MAP_FAILED && b[P + 3] == 'T' && a != MAP_FAILED && a[P + 3] == 's', "a new mapping sees the change; the old one does not");
    if (b != MAP_FAILED) {
        b[0] = 'W';
        check(b[0] == 'W' && a[0] == 's' && byte_at("p.copy", 0) == 's', "a copy-on-write page written: the writer's own");
        munmap(b, 64 * P);
    }
    /* Shorter, within the same last page: the file's bytes to the page's
     * end, not zeros - whichever mapping made the copy. */
    char *c = mmap(NULL, 100, PROT_READ, MAP_PRIVATE, fd, 0);
    char *d = mmap(NULL, 200, PROT_READ, MAP_PRIVATE, fd, 0);
    check(c != MAP_FAILED && d != MAP_FAILED && c[150] == 's' && d[150] == 's' && d[P - 1] == 's', "the last page holds the file's bytes to its end");
    if (c != MAP_FAILED)
        munmap(c, 100);
    if (d != MAP_FAILED)
        munmap(d, 200);
    if (a != MAP_FAILED)
        munmap(a, 64 * P);
    close(fd);
    printf("pages: the file service's copy: the first mapping cost %ld KiB\n", cost / 1024);
    unlink("p.copy");
}

/* The child of J79's check: maps p.copy as its parent did. Exits 0 if
 * the bytes are the file's and the mapping cost it next to nothing. */
static int map_copy(void)
{
    int fd = open("p.copy", O_RDONLY);
    if (fd < 0)
        return 1;
    long before = used();
    char *m = mmap(NULL, 64 * P, PROT_READ, MAP_PRIVATE, fd, 0);
    long cost = used() - before;
    int right = m != MAP_FAILED && m[0] == 's' && m[32 * P] == 's' && m[64 * P - 1] == 's';
    printf("pages: another program's mapping of the same bytes cost it %ld KiB; %s\n", cost / 1024, right ? "the file's bytes" : "WRONG bytes");
    close(fd);
    return right && cost < 16 * P ? 0 : 1;
}

/* Initialised data over three pages, which a program started from a
 * sealed file shares with it until it writes them (K87). Three of the
 * largest page, on a boundary of one (k161-pagesize-2): the loader
 * shares only pages wholly the file's, and three 4 KiB pages lay inside
 * one or two 16 or 64 KiB pages shared with other data and .bss - every
 * one copied at the start, and the first write cost nothing. */
#define COW_PAGE 65536
static char cow_data[3 * COW_PAGE] __attribute__((aligned(COW_PAGE))) = {'c', 'o', 'w'};

/* The child of K87's check: writes the data, a page at a time; then
 * read()s a file into it. Exits 0 if all held. */
static int cow(void)
{
    long before = used();
    int right = cow_data[0] == 'c' && cow_data[2] == 'w' && cow_data[P] == 0;
    cow_data[0] = 'C';
    long after_one = used();
    cow_data[P] = 'D';
    cow_data[2 * P + 5] = 'E';
    right = right && cow_data[0] == 'C' && cow_data[1] == 'o' && cow_data[P] == 'D' && cow_data[2 * P + 5] == 'E';
    int fd = open("p.cow", O_RDONLY);
    right = right && fd >= 0 && read(fd, cow_data + 100, 5) == 5 && memcmp(cow_data + 100, "fresh", 5) == 0;
    if (fd >= 0)
        close(fd);
    printf("pages: cow: a written page of the file's data cost %ld KiB; %s\n", (after_one - before) / 1024,
           right ? "every byte as written" : "WRONG bytes");
    return right && after_one > before ? 0 : 1;
}

/* What this program held at the start of main (J29's check). */
static uint64_t used_at_start;

/* The pages this program's loaded segments cover, from its own program
 * headers: those it may write (data and zeroed data) and those it may not
 * (code and constants). */
static unsigned long writable_pages, readonly_pages;
static int count_segments(struct dl_phdr_info *info, size_t size, void *unused)
{
    (void)size;
    (void)unused;
    if (info->dlpi_name && info->dlpi_name[0])
        return 0;
    for (int i = 0; i < info->dlpi_phnum; i++) {
        const ElfW(Phdr) *ph = &info->dlpi_phdr[i];
        if (ph->p_type != PT_LOAD || ph->p_memsz == 0)
            continue;
        unsigned long start = ph->p_vaddr & ~(unsigned long)(P - 1);
        unsigned long end = (ph->p_vaddr + ph->p_memsz + P - 1) & ~(unsigned long)(P - 1);
        if (ph->p_flags & PF_W)
            writable_pages += (end - start) / P;
        else
            readonly_pages += (end - start) / P;
    }
    return 1;
}

/* J29: a child started by posix_spawn - which seals the program file it
 * read - has the file's pages as its code and constants, not copies. The
 * shell seals too now, so this one is no unshared copy to compare with;
 * the child is measured against its own program headers instead. What it
 * holds at the start of main is within 64 KiB (SHARE_SLACK) of its writable pages
 * (they are counted when it starts, so the comparison means something;
 * not every last one - night-c1: 1616 KiB held, 1620 writable), and at
 * least 64 KiB under what a copy of every segment would hold. */
/* The slack of those comparisons: 16 pages of 4 KiB. In bytes, not
 * pages (k161-pagesize-2): with 64 KiB pages 16 pages were 1 MiB, more
 * than the program's whole code (7 pages, 448 KiB), and the check said
 * "nothing to measure sharing by". */
#define SHARE_SLACK (16 * 4096L)

static void sharing_checks(void)
{
    unlink("p.used");
    pid_t child;
    char *argv[] = {"pages", "used", NULL};
    int status = 0;
    int ran = posix_spawnp(&child, "pages", NULL, NULL, argv, environ) == 0 && waitpid(child, &status, 0) == child
              && WIFEXITED(status) && WEXITSTATUS(status) == 0;
    unsigned long child_used = 0;
    FILE *f = fopen("p.used", "r");
    if (f) {
        if (fscanf(f, "%lu", &child_used) != 1)
            child_used = 0;
        fclose(f);
    }
    writable_pages = readonly_pages = 0;
    dl_iterate_phdr(count_segments, NULL);
    unsigned long copy = (writable_pages + readonly_pages) * P;
    printf("pages: held at the start of main: %lu KiB started by the shell, %lu KiB by posix_spawn;"
           " the program's segments: %lu KiB writable, %lu KiB code and constants\n",
           (unsigned long)(used_at_start / 1024), child_used / 1024, writable_pages * P / 1024,
           readonly_pages * P / 1024);
    /* Less cow_data: initialised and never written by this child, it is
     * the file's pages, shared and not counted (K87) - 192 KiB since it
     * is three of the largest page (k161-pagesize-2). */
    unsigned long writable = writable_pages * P - sizeof cow_data;
    if (!ran || child_used == 0)
        printf("pages: the child started by posix_spawn did not run or did not say what it held\n");
    else if (readonly_pages * P < SHARE_SLACK)
        printf("pages: only %lu pages of code and constants in the program headers: nothing to measure sharing by\n",
               readonly_pages);
    else if (child_used + SHARE_SLACK < writable)
        printf("pages: the child held %lu KiB, more than 64 KiB under its %lu KiB writable (by %lu KiB):"
               " its data is not counted at the start, so the sharing cannot be measured\n",
               child_used / 1024, writable / 1024, (writable - child_used) / 1024);
    else if (child_used + SHARE_SLACK > copy)
        printf("pages: the child held %lu KiB, not 64 KiB under a copy of every segment, %lu KiB (%lu KiB too many):"
               " its code is not shared\n",
               child_used / 1024, copy / 1024, (child_used + SHARE_SLACK - copy) / 1024);
    check(ran && child_used > 0 && readonly_pages * P >= SHARE_SLACK && child_used + SHARE_SLACK >= writable
              && child_used + SHARE_SLACK <= copy,
          "a child from a sealed file has its code shared with it");
    unlink("p.used");

    /* K87: its data too, until written. */
    int fd = open("p.cow", O_WRONLY | O_CREAT | O_TRUNC, 0644);
    if (fd >= 0) {
        if (write(fd, "fresh", 5) != 5)
            failures++, printf("pages: failed: p.cow not written\n");
        close(fd);
    }
    char *cow_argv[] = {"pages", "cow", NULL};
    status = 0;
    check(posix_spawnp(&child, "pages", NULL, NULL, cow_argv, environ) == 0 && waitpid(child, &status, 0) == child
              && WIFEXITED(status) && WEXITSTATUS(status) == 0,
          "a child's data shared with its file is copied when written, by it or by read()");
    unlink("p.cow");
}

static int write_used(void)
{
    FILE *f = fopen("p.used", "w");
    if (!f)
        return 1;
    fprintf(f, "%lu\n", (unsigned long)used_at_start);
    return fclose(f) != 0;
}

/* The child: maps p.exit, writes, and exits without unmapping. */
static int exit_shared(void)
{
    int fd = open("p.exit", O_RDWR);
    char *m = fd >= 0 ? mmap(NULL, 2 * P, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0) : MAP_FAILED;
    if (m == MAP_FAILED)
        return 1;
    memcpy(m + 3, "by exit", 7);
    return 0;
}

int main(int argc, char **argv)
{
    used_at_start = __taaj_memory_used();
    P = sysconf(_SC_PAGESIZE);
    if (argc > 1 && strcmp(argv[1], "exit-shared") == 0)
        return exit_shared();
    if (argc > 1 && strcmp(argv[1], "used") == 0)
        return write_used();
    if (argc > 1 && strcmp(argv[1], "cow") == 0)
        return cow();
    if (argc > 1 && strcmp(argv[1], "map-copy") == 0)
        return map_copy();

    struct sigaction action;
    memset(&action, 0, sizeof action);
    action.sa_handler = on_fault;
    sigaction(SIGSEGV, &action, NULL);

    protect_checks();
    discard_checks();
    zero_checks();
    heap_checks();
    race_checks();
    shared_checks();
    private_checks();
    service_copy_checks();
    sharing_checks();
    if (failures == 0)
        printf("pages: %d checks, all passed\n", checks);
    else
        printf("pages: %d of %d checks failed\n", failures, checks);
    return failures != 0;
}
