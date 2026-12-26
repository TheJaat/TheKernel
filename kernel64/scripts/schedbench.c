/* schedbench.c - the threads and scheduling benchmark (MaK-WSL/sched's K67
 * and K95, journal entry 116). It measures; it does not judge: every line
 * is a number for the journal, and the next scheduling item is measured
 * against it, on the same machine, before and after.
 *
 *   schedbench all CPUS      every measurement below; CPUS is how many CPUs
 *                            the machine was booted with (TheTaaJ's sysconf
 *                            does not know), only printed with the results
 *   schedbench split CPUS    only the wake split (below): for `trace -w`
 *                            to take its wakes apart with nothing else
 *                            waking (K252)
 *   schedbench switch ROUNDS  only yield, yieldfp, handoff and pipe,
 *                            ROUNDS times: the switch's cost before and
 *                            after a change to it, interleaved boots
 *                            (K254, k254-fpu-2)
 *   schedbench exit          returns at once: what "spawn" starts
 *   schedbench busy FROM TO [NICE]
 *                            waits until FROM, spins until TO (both in
 *                            nanoseconds of the monotonic clock), then
 *                            prints the CPU time it got in between: what
 *                            "fair" starts four of; at nice NICE if given
 *
 * The measurements, each printed as "schedbench: NAME VALUE UNIT ...":
 *
 *   yield     two threads taking turns with sched_yield: the cost of a
 *             switch between two threads of one process (on one CPU each
 *             yield is a switch; on more, a yield may find nobody waiting)
 *   yieldfp   (switch only) the same, each thread writing a vector register
 *             between its yields: the switch saves what the thread
 *             changed (XSAVEOPT's modified optimization skips nothing)
 *   gone      nanosleep of no time: a wait whose deadline is already
 *             gone when the kernel sees it - median and 99th centile of
 *             GONE, in ns (K254: answered at once, with no timer set)
 *   handoff   two threads passing a turn back and forth through a mutex
 *             and a condition: a wake-up through the kernel's futexes, and
 *             the woken thread's way back to a CPU - one way, in ns
 *   pipe      (K251, M6) a byte sent back and forth between two threads
 *             through two pipes: a round trip of POSIX's own way between
 *             two parts of a program - on TheTaaJ through its channels and
 *             libc, on Linux through its kernel's pipes - median and 99th
 *             centile of PIPES, in ns. The same source on both systems
 *             (tools/schedbench-linux), so IPC has a Linux figure beside
 *             it (entry 379 had none)
 *   create    pthread_create and pthread_join of a thread that returns
 *   spawn     posix_spawn of a program that exits at once, and waitpid
 *   spawn steps   the same, taken apart (K212's first step): what a
 *             program can see of a start from outside libc and init -
 *             finding the file on PATH, reading it (mapped and every page
 *             touched, as posix_spawn reads it into a memory object),
 *             posix_spawnp's call as a whole, and its return to waitpid's;
 *             then a start with a pipe for the child's stdout, through
 *             which the child says when its main began and when it
 *             returned. Medians of SPAWNS
 *   images    (images-1) a program file rewritten in place, the same
 *             size, runs its new contents: libc keeps the files it has
 *             read, and must not start a kept one that has changed; and
 *             (k212-shared-images-1) a second spawner's starts of the
 *             same file, given the file service's image, and read itself
 *   load PATH [ARGS...]   (by hand, K265) how long a big program's file
 *             takes to read, and to start and finish with ARGS
 *   wake      wake-to-run latency: the time from pthread_cond_signal to
 *             the woken thread running, median, 99th centile and worst
 *   scale     a fixed amount of arithmetic shared among 1, 2, 4 and 8
 *             threads: the time each took, and the speed-up over one
 *   fair      four busy programs over the same two seconds: the CPU time
 *             each got (they print it themselves: "schedbench: busy ...
 *             cpu"). The window is the same for all four - they are started
 *             one after another, and a window from each one's own start
 *             would give the first more time alone
 *
 * And since K20 (priorities and affinity, journal entry 124):
 *
 *   nice      as fair, two of the four at nice 10: on one or two CPUs the
 *             two at nice 0 get the CPUs and the two at 10 next to nothing
 *             (priorities are strict)
 *   pinned    two busy threads for one second, pinned to CPU 0, then the
 *             same two free: pinned, they share one CPU
 *   loaded    wake-to-run latency with every CPU busy, the busy programs
 *             at nice 0 (the woken thread waits its turn) and at nice 10
 *             (it takes a CPU at once)
 *
 * The clock is CLOCK_MONOTONIC (the CPU's counter, to the nanosecond);
 * CPU time is CLOCK_PROCESS_CPUTIME_ID (journal entry 114). */

#include <errno.h>
#include <fcntl.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <pthread.h>
#include <sched.h>
#include <sys/resource.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

extern char **environ;

static long long now_ns(void)
{
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (long long)t.tv_sec * 1000000000LL + t.tv_nsec;
}

static long long cpu_ns(void)
{
    struct timespec t;
    clock_gettime(CLOCK_PROCESS_CPUTIME_ID, &t);
    return (long long)t.tv_sec * 1000000000LL + t.tv_nsec;
}

/* ---- gone: a wait whose deadline has passed ---------------------------- */

#define GONE 2000

static int by_value(const void *a, const void *b);

static void bench_gone(void)
{
    static long long took[GONE];
    struct timespec none = { 0, 0 };
    for (int n = 0; n < GONE; n++) {
        long long from = now_ns();
        nanosleep(&none, NULL);
        took[n] = now_ns() - from;
    }
    qsort(took, GONE, sizeof took[0], by_value);
    printf("schedbench: gone %lld ns median, 99%% %lld ns (nanosleep of no time, %d times)\n",
           took[GONE / 2], took[GONE * 99 / 100], GONE);
}

/* ---- yield: two threads taking turns ---------------------------------- */

#define YIELDS 20000
static volatile int yield_go;

static void *yielder(void *unused)
{
    (void)unused;
    while (!yield_go)
        sched_yield();
    for (int i = 0; i < YIELDS; i++)
        sched_yield();
    return NULL;
}

static void bench_yield(void)
{
    pthread_t other;
    yield_go = 0;
    pthread_create(&other, NULL, yielder, NULL);
    long long start = now_ns();
    yield_go = 1;
    for (int i = 0; i < YIELDS; i++)
        sched_yield();
    pthread_join(other, NULL);
    long long took = now_ns() - start;
    printf("schedbench: yield %lld ns each (2 threads, %d yields each)\n", took / (2LL * YIELDS), YIELDS);
}

/* The same, each thread changing a vector register (XMM1, AArch64's v1) between yields (k254-fpu-2): with
 * XSAVEOPT the plain yield's threads change no vector register, so their
 * switch writes none; here every switch writes the SSE part. */
#if defined(__x86_64__)
#define CHANGE_VECTOR(v) __asm__ volatile("movq %0, %%xmm1" : : "r"((long)(v)) : "xmm1")
#elif defined(__aarch64__)
#define CHANGE_VECTOR(v) __asm__ volatile("fmov d1, %0" : : "r"((long)(v)) : "v1")
#else
#define CHANGE_VECTOR(v) ((void)(v))
#endif

static void *yielder_fp(void *unused)
{
    (void)unused;
    while (!yield_go)
        sched_yield();
    for (long i = 0; i < YIELDS; i++) {
        CHANGE_VECTOR(i + 1);
        sched_yield();
    }
    return NULL;
}

static void bench_yield_fp(void)
{
    pthread_t other;
    yield_go = 0;
    pthread_create(&other, NULL, yielder_fp, NULL);
    long long start = now_ns();
    yield_go = 1;
    for (long i = 0; i < YIELDS; i++) {
        CHANGE_VECTOR(-i - 1);
        sched_yield();
    }
    pthread_join(other, NULL);
    long long took = now_ns() - start;
    printf("schedbench: yieldfp %lld ns each (2 threads, %d yields each, a vector register changed)\n", took / (2LL * YIELDS), YIELDS);
}

/* ---- handoff: a turn passed through a mutex and a condition ----------- */

#define HANDOFFS 2000
static pthread_mutex_t turn_lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t turn_changed = PTHREAD_COND_INITIALIZER;
static int turn; /* 0: main's turn, 1: the other's */

static void *handoff_partner(void *unused)
{
    (void)unused;
    for (int i = 0; i < HANDOFFS; i++) {
        pthread_mutex_lock(&turn_lock);
        while (turn != 1)
            pthread_cond_wait(&turn_changed, &turn_lock);
        turn = 0;
        pthread_cond_signal(&turn_changed);
        pthread_mutex_unlock(&turn_lock);
    }
    return NULL;
}

static void bench_handoff(void)
{
    pthread_t other;
    turn = 0;
    pthread_create(&other, NULL, handoff_partner, NULL);
    long long start = now_ns();
    for (int i = 0; i < HANDOFFS; i++) {
        pthread_mutex_lock(&turn_lock);
        turn = 1;
        pthread_cond_signal(&turn_changed);
        while (turn != 0)
            pthread_cond_wait(&turn_changed, &turn_lock);
        pthread_mutex_unlock(&turn_lock);
    }
    long long took = now_ns() - start;
    pthread_join(other, NULL);
    printf("schedbench: handoff %lld ns one way (%d round trips)\n", took / (2LL * HANDOFFS), HANDOFFS);
}

/* ---- pipe: a byte there and back through two pipes (K251) ------------- */

#define PIPES 2000
static int pipe_there[2], pipe_back[2];

static void *pipe_partner(void *unused)
{
    (void)unused;
    char byte;
    for (int i = 0; i < PIPES + 1; i++) {
        if (read(pipe_there[0], &byte, 1) != 1 || write(pipe_back[1], &byte, 1) != 1)
            break;
    }
    return NULL;
}

static void bench_pipe(void)
{
    static long long took[PIPES];
    if (pipe(pipe_there) != 0 || pipe(pipe_back) != 0) {
        printf("schedbench: pipe not measured: pipe() failed (errno %d)\n", errno);
        return;
    }
    pthread_t other;
    pthread_create(&other, NULL, pipe_partner, NULL);
    char byte = 'x';
    int done = 0;
    /* One round first, not counted: the partner's first wait, and both
     * pipes' first use. */
    for (int i = 0; i < PIPES + 1; i++) {
        long long start = now_ns();
        if (write(pipe_there[1], &byte, 1) != 1 || read(pipe_back[0], &byte, 1) != 1)
            break;
        if (i > 0)
            took[done++] = now_ns() - start;
    }
    pthread_join(other, NULL);
    close(pipe_there[0]);
    close(pipe_there[1]);
    close(pipe_back[0]);
    close(pipe_back[1]);
    if (done < PIPES) {
        printf("schedbench: pipe not measured: a read or write failed after %d round trips\n", done);
        return;
    }
    qsort(took, PIPES, sizeof took[0], by_value);
    printf("schedbench: pipe %lld ns round trip, 99th %lld ns (%d round trips, 2 threads, 1 byte)\n",
           took[PIPES / 2], took[PIPES * 99 / 100], PIPES);
}

/* ---- create: a thread made and joined ---------------------------------- */

#define CREATES 200

static void *returns(void *unused)
{
    return unused;
}

static void bench_create(void)
{
    long long start = now_ns();
    for (int i = 0; i < CREATES; i++) {
        pthread_t t;
        if (pthread_create(&t, NULL, returns, NULL) != 0) {
            printf("schedbench: create failed at %d: errno %d\n", i, errno);
            return;
        }
        pthread_join(t, NULL);
    }
    long long took = now_ns() - start;
    printf("schedbench: create %lld us each (%d threads, made and joined)\n", took / CREATES / 1000, CREATES);
}

/* ---- spawn: a program started and waited for --------------------------- */

#define SPAWNS 20

static pid_t start(char *const argv[])
{
    pid_t pid = -1;
    if (posix_spawnp(&pid, "schedbench", NULL, NULL, argv, environ) != 0)
        return -1;
    return pid;
}

static void bench_spawn(void)
{
    char *argv[] = {"schedbench", "exit", NULL};
    long long start_ns = now_ns();
    for (int i = 0; i < SPAWNS; i++) {
        int status;
        pid_t pid = start(argv);
        if (pid < 0 || waitpid(pid, &status, 0) != pid) {
            printf("schedbench: spawn failed at %d\n", i);
            return;
        }
    }
    long long took = now_ns() - start_ns;
    printf("schedbench: spawn %lld us each (%d programs, started and waited for)\n", took / SPAWNS / 1000, SPAWNS);
}

/* ---- spawn steps: a start taken apart (K212) ---------------------------
 *
 * posix_spawnp, as TheTaaJ's libc does it (libc/src/spawn.rs): each PATH
 * directory asked for the file until one has it; its size; a memory
 * object made and the file read into it (READ_INTO), then sealed; the
 * request to init, which asks the kernel (spawn_image: the ELF checked,
 * page tables made, the writable parts copied) and answers with the
 * process. This program cannot time the steps inside libc and init
 * without changing them, so it times what it can do itself the same way
 * - the PATH search with stat, the file mapped and every page touched -
 * and what it can see from outside: the call as a whole, its return to
 * waitpid's, and, in a start with a pipe for the child's stdout, the
 * child's main reached and its return to waitpid's (the child writes
 * the times; CLOCK_MONOTONIC is one clock for all programs). "init and
 * kernel" is the call less the search and the read. Mapping asks for a
 * page at a time where READ_INTO asks once, so the read is over-counted
 * and that rest is "at least". (read() into a buffer was tried first: it
 * took 3-4 ms for a file the whole call starts in 1.3-2.6, so it says
 * nothing of READ_INTO - `load` prints it, for K265.) */

static int by_value(const void *a, const void *b);

static long long median(long long *values, int count)
{
    qsort(values, count, sizeof values[0], by_value);
    return values[count / 2];
}

/* The file posix_spawnp would start for NAME, found the way it looks:
 * the first PATH directory where it is a regular file. */
static int find_on_path(const char *name, char *found, size_t room)
{
    const char *path = getenv("PATH");
    if (path == NULL)
        path = "/:/bin"; /* libc's search_path() with no PATH: the root, then /bin */
    while (*path) {
        const char *end = strchr(path, ':');
        size_t length = end ? (size_t)(end - path) : strlen(path);
        struct stat info;
        int slash = length > 0 && path[length - 1] != '/';
        snprintf(found, room, "%.*s%s%s", (int)length, path, slash ? "/" : "", name);
        if (stat(found, &info) == 0 && S_ISREG(info.st_mode))
            return 0;
        path += length + (end ? 1 : 0);
    }
    return -1;
}

/* The whole file read, as posix_spawn reads it into a memory object -
 * which C cannot ask for (READ_INTO is libc's), so: by read() into a
 * buffer (`mapped` 0), or mapped and each page touched (`mapped` 1: a
 * fault and a request to the file service for each page). The bytes
 * are added so the reads happen. -1 if it cannot be read. */
static long long read_whole(const char *file, long long *size_out, int mapped)
{
    int fd = open(file, O_RDONLY);
    if (fd < 0)
        return -1;
    struct stat info;
    if (fstat(fd, &info) != 0 || info.st_size <= 0) {
        close(fd);
        return -1;
    }
    long page = sysconf(_SC_PAGESIZE);
    unsigned sum = 0;
    if (mapped) {
        const volatile unsigned char *bytes = mmap(NULL, (size_t)info.st_size, PROT_READ, MAP_PRIVATE, fd, 0);
        close(fd);
        if (bytes == MAP_FAILED)
            return -1;
        for (long long at = 0; at < info.st_size; at += page)
            sum += bytes[at];
        munmap((void *)bytes, (size_t)info.st_size);
    } else {
        unsigned char *bytes = malloc((size_t)info.st_size);
        long long got = 0;
        ssize_t n;
        while (bytes && got < info.st_size && (n = read(fd, bytes + got, (size_t)(info.st_size - got))) > 0)
            got += n;
        close(fd);
        if (bytes == NULL || got != info.st_size) {
            free(bytes);
            return -1;
        }
        for (long long at = 0; at < got; at += page)
            sum += bytes[at];
        free(bytes);
    }
    if (size_out)
        *size_out = info.st_size;
    return sum;
}

/* The child's half: the time main was reached, written at once, then
 * the time it is about to return. Written with write(), not stdio: a
 * buffer flushed at exit would be counted in "exit to waitpid". */
static int stamp(void)
{
    char line[32];
    long long entered = now_ns();
    int n = snprintf(line, sizeof line, "%lld\n", entered);
    write(1, line, (size_t)n);
    long long leaving = now_ns();
    n = snprintf(line, sizeof line, "%lld\n", leaving);
    write(1, line, (size_t)n);
    return 0;
}

static void bench_spawn_steps(void)
{
    long long find[SPAWNS], reading[SPAWNS], call[SPAWNS], rest[SPAWNS], after[SPAWNS];
    long long piped[SPAWNS], to_main[SPAWNS], to_wait[SPAWNS];
    char file[256];
    long long size = 0;
    char *quits[] = {"schedbench", "exit", NULL};
    char *stamps[] = {"schedbench", "stamp", NULL};
    for (int i = 0; i < SPAWNS; i++) {
        /* The plain start, as `spawn` above: its pieces. */
        long long t0 = now_ns();
        if (find_on_path("schedbench", file, sizeof file) != 0) {
            printf("schedbench: spawn steps: schedbench not found on PATH\n");
            return;
        }
        long long t1 = now_ns();
        if (read_whole(file, &size, 1) < 0) {
            printf("schedbench: spawn steps: %s could not be mapped\n", file);
            return;
        }
        long long t2 = now_ns();
        pid_t pid = -1;
        int failed = posix_spawnp(&pid, "schedbench", NULL, NULL, quits, environ);
        long long t3 = now_ns();
        int status;
        if (failed != 0 || pid < 0 || waitpid(pid, &status, 0) != pid) {
            printf("schedbench: spawn failed at step %d\n", i);
            return;
        }
        long long t4 = now_ns();
        find[i] = t1 - t0;
        reading[i] = t2 - t1;
        call[i] = t3 - t2;
        rest[i] = call[i] - find[i] - reading[i];
        after[i] = t4 - t3;

        /* The same start with a pipe for its stdout, to hear from the
         * child: when its main began, and when it returned. */
        int ends[2];
        posix_spawn_file_actions_t actions;
        if (pipe(ends) != 0 || posix_spawn_file_actions_init(&actions) != 0) {
            printf("schedbench: spawn steps: no pipe\n");
            return;
        }
        posix_spawn_file_actions_adddup2(&actions, ends[1], 1);
        posix_spawn_file_actions_addclose(&actions, ends[0]);
        long long t5 = now_ns();
        failed = posix_spawnp(&pid, "schedbench", &actions, NULL, stamps, environ);
        long long t6 = now_ns();
        posix_spawn_file_actions_destroy(&actions);
        close(ends[1]);
        char line[64] = {0};
        size_t got = 0;
        ssize_t n;
        while (got < sizeof line - 1 && (n = read(ends[0], line + got, sizeof line - 1 - got)) > 0)
            got += (size_t)n;
        close(ends[0]);
        if (failed != 0 || pid < 0 || waitpid(pid, &status, 0) != pid) {
            printf("schedbench: spawn failed at step %d\n", i);
            return;
        }
        long long t7 = now_ns();
        long long entered = 0, leaving = 0;
        if (sscanf(line, "%lld %lld", &entered, &leaving) != 2 || entered < t5 || leaving < entered) {
            printf("schedbench: spawn steps: the child's times did not come (\"%s\")\n", line);
            return;
        }
        piped[i] = t6 - t5;
        to_main[i] = entered - t5;
        to_wait[i] = t7 - leaving;
    }
    printf("schedbench: spawn steps: find %lld us, read %lld us, call %lld us (init and kernel at least %lld us), "
           "call to waitpid %lld us; with a pipe: call %lld us, to the child's main %lld us, exit to waitpid %lld us "
           "(medians of %d; the file %lld KiB)\n",
           median(find, SPAWNS) / 1000, median(reading, SPAWNS) / 1000, median(call, SPAWNS) / 1000,
           median(rest, SPAWNS) / 1000, median(after, SPAWNS) / 1000, median(piped, SPAWNS) / 1000,
           median(to_main, SPAWNS) / 1000, median(to_wait, SPAWNS) / 1000, SPAWNS, size / 1024);
}

/* ---- load: a big program's file read, and the program run (K265) ----- */

/* ---- images: a program file rewritten in place runs its new contents --- */

/* images-1 (K212): libc keeps each program file it has read, sealed, for
 * the next start of the same unchanged file (taaj::images) - "unchanged"
 * by the file's change stamp, size and change time. The danger is a
 * start that runs a kept image of a file since rewritten. So: this file
 * copied, started, the copy rewritten with one byte of this marker
 * changed - the same size - and started again. The marker's last letter
 * is the exit status's: A 11, B 12. Once in the file: the search below
 * uses this very array as its needle, and nothing else spells it.
 * Volatile: read from the file's bytes at every start, not folded by the
 * compiler to the 'A' it was written with. */
const volatile char images_marker[] = "images-marker-A";
#define IMAGES_COPY "images-copy"
/* TheTaaJ's libc (spawn.rs): starts served from a kept image so far.
 * Not on Linux (tools/schedbench-linux builds this file with glibc):
 * there the check is skipped, said so, and the rest still builds - since
 * images-1 the Linux build failed to link here (m6, 2026-12-23). Not a
 * weak symbol: in a static link a weak reference does not pull its
 * object out of libc's archive, and TheTaaJ's check could quietly
 * become no check. */
#ifndef __linux__
unsigned long long __taaj_spawn_images_hits(void);
/* k212-shared-images-1: starts given the file service's image of the
 * program (one for every spawner), not read by this process. */
unsigned long long __taaj_spawn_images_shared(void);
#endif

static int marker(void)
{
    return images_marker[sizeof images_marker - 2] == 'B' ? 12 : 11;
}

#define SECOND_SPAWNERS 3
/* Each second spawner's starts: the first, and the fourth - by then
 * whatever a process sets up at its first path requests (its private
 * root, j115-13, after three) is done in both kinds alike. */
#define SECOND_STARTS 4

#ifndef __linux__ /* images' helpers: TheTaaJ's check only (above) */
/* Started, waited for: its exit status (-1 if it could not be), and the
 * time from posix_spawn's call to its return in `took_us`. */
static int run_copy_in(char **environment, long long *took_us)
{
    char *argv[] = {IMAGES_COPY, "marker", NULL};
    pid_t pid;
    int status;
    long long start = now_ns();
    int failed = posix_spawn(&pid, IMAGES_COPY, NULL, NULL, argv, environment);
    *took_us = (now_ns() - start) / 1000;
    if (failed != 0 || waitpid(pid, &status, 0) != pid || !WIFEXITED(status))
        return -1;
    return WEXITSTATUS(status);
}

static int run_copy(long long *took_us)
{
    return run_copy_in(environ, took_us);
}

static int write_copy(const unsigned char *bytes, size_t size)
{
    FILE *out = fopen(IMAGES_COPY, "wb");
    if (out == NULL)
        return -1;
    size_t wrote = fwrite(bytes, 1, size, out);
    return fclose(out) == 0 && wrote == size ? 0 : -1;
}

/* Starts by this process not read by it: from its own kept image, or
 * given the file service's (k212-shared-images-1). */
static unsigned long long served(void)
{
    return __taaj_spawn_images_hits() + __taaj_spawn_images_shared();
}

/* k212-shared-images-1: `images-copy second shared|own` - a second
 * spawner: a new process, its own cache empty, starting the program its
 * parent has started already - SECOND_STARTS times. `shared`: as every start is now,
 * given the file service's image (kept there by the parent's starts).
 * `own`: with TAAJ_SPAWN_SHARED=0 in the new program's environment, so
 * libc reads the file itself and keeps it, as every start did before:
 * the first start is what a second spawner's first start cost, the
 * later ones from its own kept image. Each kind's starts are a new
 * process's first to fourth, so the two are measured alike. Each must run
 * the program (exit status 11). TAAJ_SPAWN_TIMES=1 in the environment
 * too: libc says each start's steps on stderr. */
static int second_spawner(const char *mode)
{
    int own = strcmp(mode, "own") == 0;
    long long took[SECOND_STARTS] = {0};
    int count = 0;
    while (environ[count] != NULL)
        count++;
    char **environment = malloc(((size_t)count + 3) * sizeof *environment);
    if (environment == NULL)
        return 1;
    memcpy(environment, environ, (size_t)count * sizeof *environment);
    environment[count] = "TAAJ_SPAWN_TIMES=1";
    environment[count + 1] = own ? "TAAJ_SPAWN_SHARED=0" : NULL;
    environment[count + 2] = NULL;
    int ok = 1;
    for (int i = 0; i < SECOND_STARTS; i++)
        ok &= run_copy_in(environment, &took[i]) == 11;
    free(environment);
    if (!ok) {
        printf("schedbench: images: failed - a second spawner's start did not run the program\n");
        return 1;
    }
    printf("schedbench: images: a second spawner, %s: first start %lld us, fourth %lld us (the file service's image %llu, "
           "its own kept %llu)\n",
           own ? "reading itself" : "the file service's image", took[0], took[SECOND_STARTS - 1], __taaj_spawn_images_shared(),
           __taaj_spawn_images_hits());
    return 0;
}
#endif

#ifndef __linux__
/* k212-images-2: a program file past one MAP (4 MiB): schedbench and
 * zeros after it, BIG_SIZE bytes in all - asked of the file service in
 * two pieces (taaj::images, SHARED_PIECES) and composed into one image.
 * Started twice, rewritten in place at the same size with the marker
 * changed, started again: each start given the file service's image,
 * and the last one the new contents. The pieces are looked at again by
 * change stamp: a stale piece beside a new one would run A. */
#define IMAGES_BIG "images-big"
#define BIG_SIZE ((size_t)6 << 20)

static int run_big(void)
{
    char *argv[] = {IMAGES_BIG, "marker", NULL};
    pid_t pid;
    int status;
    if (posix_spawn(&pid, IMAGES_BIG, NULL, NULL, argv, environ) != 0 || waitpid(pid, &status, 0) != pid || !WIFEXITED(status))
        return -1;
    return WEXITSTATUS(status);
}

static int write_big(const unsigned char *bytes)
{
    FILE *out = fopen(IMAGES_BIG, "wb");
    if (out == NULL)
        return -1;
    size_t wrote = fwrite(bytes, 1, BIG_SIZE, out);
    return fclose(out) == 0 && wrote == BIG_SIZE ? 0 : -1;
}

/* `bytes`, `size` of them: schedbench's own, its marker's last letter
 * at `at`. */
static void bench_images_big(const unsigned char *bytes, size_t size, size_t at)
{
    unsigned char *big = size < BIG_SIZE ? calloc(BIG_SIZE, 1) : NULL;
    if (big == NULL) {
        printf("schedbench: images: big failed - no room for the copy\n");
        return;
    }
    memcpy(big, bytes, size);
    big[at] = 'A';
    unsigned long long before = __taaj_spawn_images_shared();
    int ok = write_big(big) == 0 && run_big() == 11 && run_big() == 11;
    big[at] = 'B';
    ok = ok && write_big(big) == 0 && run_big() == 12;
    unsigned long long shared = __taaj_spawn_images_shared() - before;
    unlink(IMAGES_BIG);
    free(big);
    if (ok)
        printf("schedbench: images: a program of %zu bytes, past one MAP, ran its new contents (the file service's image %llu of 3)\n",
               BIG_SIZE, shared);
    else
        printf("schedbench: images: big failed - a program past one MAP did not run its contents each time\n");
}
#endif

static void bench_images(void)
{
#ifdef __linux__
    printf("schedbench: images: not measured here (TheTaaJ's libc only)\n");
#else
    char file[256];
    struct stat info;
    if (find_on_path("schedbench", file, sizeof file) != 0 || stat(file, &info) != 0 || info.st_size <= 0) {
        printf("schedbench: images: failed - schedbench not found\n");
        return;
    }
    size_t size = (size_t)info.st_size;
    unsigned char *bytes = malloc(size);
    FILE *in = fopen(file, "rb");
    size_t got = in && bytes ? fread(bytes, 1, size, in) : 0;
    if (in)
        fclose(in);
    size_t needle = sizeof images_marker - 1;
    unsigned char *at = got == size ? memmem(bytes, size, (const void *)images_marker, needle) : NULL;
    if (at == NULL || memmem(at + 1, size - (size_t)(at + 1 - bytes), (const void *)images_marker, needle) != NULL) {
        printf("schedbench: images: failed - the marker is not in the file once\n");
        free(bytes);
        return;
    }
    /* Before the change: started until a start is served from the kept
     * image (the first start keeps it - or, if the file service still
     * had the new file mapped and the seal was refused, the second). A
     * cache that kept nothing fails here, not only one that kept wrong.
     * After it: the first start must be read, not served, and run B;
     * then one is served again. Exit statuses must say A, then B.
     * Since k212-shared-images-1 "served" is either way a start is not
     * read by this process: its own kept image, or the file service's
     * (kept there, for every spawner, and forgotten when the file is
     * written). On TheTaaJ's disks the second is what serves; the first
     * only where the service keeps no images, or is full. Either way a
     * stale image runs A after the change. */
    long long first_us = 0, kept_us = 0, changed_us = 0, again_us = 0, took;
    int statuses_ok = 0, kept = 0, changed_read = 0, kept_again = 0, seconds_ok = 1;
    unsigned long long shared_before = __taaj_spawn_images_shared();
    if (write_copy(bytes, size) == 0) {
        statuses_ok = run_copy(&first_us) == 11;
        for (int i = 0; i < 3 && !kept; i++) {
            unsigned long long was = served();
            statuses_ok &= run_copy(&took) == 11;
            if (served() > was) {
                kept = 1;
                kept_us = took;
            }
        }
        /* k212-shared-images-1: second spawners, each a new process
         * (it says its own line, and fails the check if its starts did
         * not run the program), the two kinds in turn. Before the change:
         * they start the same file. */
        for (int i = 0; i < 2 * SECOND_SPAWNERS; i++) {
            char *argv[] = {IMAGES_COPY, "second", i % 2 ? "own" : "shared", NULL};
            pid_t pid;
            int status;
            if (posix_spawn(&pid, IMAGES_COPY, NULL, NULL, argv, environ) != 0 || waitpid(pid, &status, 0) != pid ||
                !WIFEXITED(status) || WEXITSTATUS(status) != 0)
                seconds_ok = 0;
        }
        at[needle - 1] = 'B';
        if (write_copy(bytes, size) == 0) {
            /* Not this process's own kept image: it was read, or given
             * the file service's - which forgot its copy at the write. A
             * stale one, from either, runs A: the exit status says. */
            unsigned long long hits = __taaj_spawn_images_hits();
            statuses_ok &= run_copy(&changed_us) == 12;
            changed_read = __taaj_spawn_images_hits() == hits;
            for (int i = 0; i < 3 && !kept_again; i++) {
                unsigned long long was = served();
                statuses_ok &= run_copy(&took) == 12;
                if (served() > was) {
                    kept_again = 1;
                    again_us = took;
                }
            }
        } else {
            statuses_ok = 0;
        }
    }
    unlink(IMAGES_COPY);
    unsigned long long shared = __taaj_spawn_images_shared() - shared_before;
    bench_images_big(bytes, size, (size_t)(at - bytes) + needle - 1);
    free(bytes);
    if (statuses_ok && kept && changed_read && kept_again && seconds_ok)
        printf("schedbench: images: a program file rewritten in place ran its new contents (posix_spawn: read %lld us, "
               "kept %lld us, after the change %lld us, kept again %lld us; the file service's image %llu times)\n",
               first_us, kept_us, changed_us, again_us, shared);
    else
        printf("schedbench: images: failed - right program each time %d, served from a kept image %d, "
               "read again after the change %d, kept again %d, second spawners %d (want 1 1 1 1 1)\n",
               statuses_ok, kept, changed_read, kept_again, seconds_ok);
#endif
}

static int load(int argc, char **argv)
{
    long long size = 0, t0 = now_ns();
    if (read_whole(argv[2], &size, 0) < 0) {
        printf("schedbench: load: %s could not be read\n", argv[2]);
        return 1;
    }
    long long t1 = now_ns();
    if (read_whole(argv[2], &size, 1) < 0) {
        printf("schedbench: load: %s could not be mapped\n", argv[2]);
        return 1;
    }
    long long t2 = now_ns();
    pid_t pid = -1;
    if (posix_spawn(&pid, argv[2], NULL, NULL, argv + 2, environ) != 0) {
        printf("schedbench: load: %s could not be started\n", argv[2]);
        return 1;
    }
    long long t3 = now_ns();
    int status;
    waitpid(pid, &status, 0);
    long long t4 = now_ns();
    printf("schedbench: load %s: %lld KiB; read() in %lld ms, mapped and touched in %lld ms; "
           "posix_spawn returned in %lld ms, the program done in %lld ms\n",
           argv[2], size / 1024, (t1 - t0) / 1000000, (t2 - t1) / 1000000, (t3 - t2) / 1000000, (t4 - t2) / 1000000);
    (void)argc;
    return 0;
}

/* ---- wake: from the signal to the woken thread running ----------------- */

#define WAKES 200
static pthread_mutex_t wake_lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t wake_up = PTHREAD_COND_INITIALIZER;
static pthread_cond_t woken = PTHREAD_COND_INITIALIZER;
static long long signalled_at, ran_at;
static int wake_round, wake_seen;

static void *sleeper_n(void *rounds)
{
    for (int round = 1; round <= (int)(long)rounds; round++) {
        pthread_mutex_lock(&wake_lock);
        while (wake_round < round)
            pthread_cond_wait(&wake_up, &wake_lock);
        ran_at = now_ns();
        wake_seen = round;
        pthread_cond_signal(&woken);
        pthread_mutex_unlock(&wake_lock);
    }
    return NULL;
}

static int by_value(const void *a, const void *b)
{
    long long x = *(const long long *)a, y = *(const long long *)b;
    return (x > y) - (x < y);
}

static void bench_wake(void)
{
    static long long samples[WAKES];
    pthread_t other;
    wake_round = wake_seen = 0;
    pthread_create(&other, NULL, sleeper_n, (void *)(long)WAKES);
    for (int round = 1; round <= WAKES; round++) {
        /* Long enough for the sleeper to be asleep again, off its CPU. */
        struct timespec gap = {0, 2000000};
        nanosleep(&gap, NULL);
        pthread_mutex_lock(&wake_lock);
        wake_round = round;
        signalled_at = now_ns();
        pthread_cond_signal(&wake_up);
        while (wake_seen < round)
            pthread_cond_wait(&woken, &wake_lock);
        samples[round - 1] = ran_at - signalled_at;
        pthread_mutex_unlock(&wake_lock);
    }
    pthread_join(other, NULL);
    qsort(samples, WAKES, sizeof samples[0], by_value);
    printf("schedbench: wake median %lld us, 99%% %lld us, worst %lld us (%d wake-ups)\n", samples[WAKES / 2] / 1000,
           samples[WAKES * 99 / 100] / 1000, samples[WAKES - 1] / 1000, WAKES);
}

/* ---- scale: the same arithmetic on 1, 2, 4 and 8 threads --------------- */

#define WORK 400000000ULL /* multiply-adds in all */

struct share {
    unsigned long long count;
    unsigned long long result;
};

static void *crunch(void *arg)
{
    struct share *s = arg;
    unsigned long long x = 1;
    for (unsigned long long i = 0; i < s->count; i++)
        x = x * 6364136223846793005ULL + 1442695040888963407ULL;
    s->result = x;
    return NULL;
}

static long long run_shared(int threads)
{
    pthread_t t[8];
    struct share shares[8];
    long long start = now_ns();
    for (int i = 0; i < threads; i++) {
        shares[i].count = WORK / threads;
        pthread_create(&t[i], NULL, crunch, &shares[i]);
    }
    for (int i = 0; i < threads; i++)
        pthread_join(t[i], NULL);
    return now_ns() - start;
}

static void bench_scale(void)
{
    long long one = run_shared(1);
    printf("schedbench: scale 1 thread %lld ms\n", one / 1000000);
    for (int threads = 2; threads <= 8; threads *= 2) {
        long long took = run_shared(threads);
        printf("schedbench: scale %d threads %lld ms, %lld.%02lld times one\n", threads, took / 1000000, one / took,
               (one * 100 / took) % 100);
    }
}

/* ---- fair: four busy programs, the CPU time each got ------------------- */

static void bench_fair(void)
{
    char from[24], to[24];
    long long begin = now_ns() + 300000000LL; /* time for all four to start */
    snprintf(from, sizeof from, "%lld", begin);
    snprintf(to, sizeof to, "%lld", begin + 2000000000LL);
    char *argv[] = {"schedbench", "busy", from, to, NULL};
    pid_t pids[4];
    for (int i = 0; i < 4; i++)
        pids[i] = start(argv);
    for (int i = 0; i < 4; i++) {
        int status;
        if (pids[i] > 0)
            waitpid(pids[i], &status, 0);
    }
    printf("schedbench: fair done (4 programs over the same 2 s; their lines say what each got)\n");
}

/* ---- K20: nice, pinned, loaded ------------------------------------------ */

/* Starts `count` busy programs over [from, to], the first `at_nice` of
 * them at nice `level`; returns how many started. */
static int start_busy(pid_t *pids, int count, long long from, long long to, int at_nice, int level)
{
    char a[24], b[24], n[8];
    snprintf(a, sizeof a, "%lld", from);
    snprintf(b, sizeof b, "%lld", to);
    snprintf(n, sizeof n, "%d", level);
    int started = 0;
    for (int i = 0; i < count; i++) {
        char *with_nice[] = {"schedbench", "busy", a, b, n, NULL};
        char *without[] = {"schedbench", "busy", a, b, NULL};
        pids[i] = start(i < at_nice ? with_nice : without);
        started += pids[i] > 0;
    }
    return started;
}

static void wait_all(pid_t *pids, int count)
{
    for (int i = 0; i < count; i++) {
        int status;
        if (pids[i] > 0)
            waitpid(pids[i], &status, 0);
    }
}

static void bench_nice(void)
{
    pid_t pids[4];
    long long begin = now_ns() + 300000000LL;
    start_busy(pids, 4, begin, begin + 2000000000LL, 2, 10);
    wait_all(pids, 4);
    printf("schedbench: nice done (4 programs over the same 2 s, two at nice 10)\n");
}

struct spinner {
    long long until;
    int pinned;
};

static void *spin_thread(void *arg)
{
    struct spinner *s = arg;
    if (s->pinned) {
        cpu_set_t one;
        CPU_ZERO(&one);
        CPU_SET(0, &one);
        pthread_setaffinity_np(pthread_self(), sizeof one, &one);
    }
    volatile unsigned long spins = 0;
    while (now_ns() < s->until)
        spins++;
    return NULL;
}

/* Two threads spinning for a second; the process's CPU time in that
 * second, in ms. */
static long long spin_pair(int pinned)
{
    pthread_t t[2];
    struct spinner s = {now_ns() + 1000000000LL, pinned};
    long long cpu0 = cpu_ns();
    for (int i = 0; i < 2; i++)
        pthread_create(&t[i], NULL, spin_thread, &s);
    for (int i = 0; i < 2; i++)
        pthread_join(t[i], NULL);
    return (cpu_ns() - cpu0) / 1000000;
}

/* A child takes its parent's nice (K190, journal entry 130): at nice 7,
 * this program starts one that says its priority in its exit code. */
static void bench_inherit(void)
{
    char *argv[] = {"schedbench", "priority", NULL};
    setpriority(PRIO_PROCESS, 0, 7);
    int status = 0;
    pid_t pid = start(argv);
    int ok = pid > 0 && waitpid(pid, &status, 0) == pid && WIFEXITED(status);
    setpriority(PRIO_PROCESS, 0, 0);
    if (ok)
        printf("schedbench: inherit: a child of a program at nice 7 runs at nice %d\n", WEXITSTATUS(status));
    else
        printf("schedbench: inherit failed\n");
}

static void bench_pinned(int cpus)
{
    if (cpus < 2) {
        printf("schedbench: pinned skipped (one CPU)\n");
        return;
    }
    long long pinned = spin_pair(1), free = spin_pair(0);
    printf("schedbench: pinned 2 threads to CPU 0: %lld ms cpu in 1000 ms; free: %lld ms cpu\n", pinned, free);
}

/* Wake-to-run latency while `count` busy programs at nice `level` fill
 * every CPU: the median and worst of 100, in us. */
static void loaded_wake(int count, int level)
{
    pid_t pids[16];
    long long begin = now_ns() + 300000000LL;
    /* 4 s: 100 wake-ups 2 ms apart, even if each waits out a 20 ms slice. */
    start_busy(pids, count, begin, begin + 4000000000LL, count, level);
    while (now_ns() < begin + 100000000LL) {
        struct timespec nap = {0, 10000000};
        nanosleep(&nap, NULL);
    }
    enum { N = 100 };
    static long long samples[N];
    pthread_t other;
    wake_round = wake_seen = 0;
    pthread_create(&other, NULL, sleeper_n, (void *)(long)N);
    for (int round = 1; round <= N; round++) {
        struct timespec gap = {0, 2000000};
        nanosleep(&gap, NULL);
        pthread_mutex_lock(&wake_lock);
        wake_round = round;
        signalled_at = now_ns();
        pthread_cond_signal(&wake_up);
        while (wake_seen < round)
            pthread_cond_wait(&woken, &wake_lock);
        samples[round - 1] = ran_at - signalled_at;
        pthread_mutex_unlock(&wake_lock);
    }
    pthread_join(other, NULL);
    wait_all(pids, count); /* they end with their window */
    qsort(samples, N, sizeof samples[0], by_value);
    printf("schedbench: loaded wake, %d busy at nice %d: median %lld us, worst %lld us\n", count, level,
           samples[N / 2] / 1000, samples[N - 1] / 1000);
}

/* ---- K252: where a loaded wake-up's time goes ---------------------------
 *
 * With every CPU busy, a woken thread takes a CPU from a busy program
 * (EEVDF's wake-up preemption, sched.rs `offer_from`). If that CPU is
 * not the waker's, the kernel interrupts it (an IPI) and it switches. To
 * see what that costs, the waker is pinned to CPU 0 and the sleeper to
 * CPU 0 (the same: no interrupt - it runs when the waker blocks) or to
 * CPU 1 (another: an interrupt and a switch there), with the CPUs busy
 * and with them idle. Same programs, same kernel: only the placement
 * differs. */

static int pin_to;

static void pin(int cpu, int cpus)
{
    cpu_set_t set;
    CPU_ZERO(&set);
    if (cpu >= 0)
        CPU_SET(cpu, &set);
    else
        for (int c = 0; c < cpus && c < CPU_SETSIZE; c++)
            CPU_SET(c, &set);
    pthread_setaffinity_np(pthread_self(), sizeof set, &set);
}

static void *pinned_sleeper(void *rounds)
{
    pin(pin_to, 0);
    return sleeper_n(rounds);
}

/* 100 wake-ups 2 ms apart from CPU 0 to a thread on `to`: the median
 * and worst, in us, through `median_us` and `worst_us`. */
static void wakes_to(int to, int cpus, long long *median_us, long long *worst_us)
{
    enum { N = 100 };
    static long long samples[N];
    pthread_t other;
    pin(0, cpus);
    pin_to = to;
    wake_round = wake_seen = 0;
    pthread_create(&other, NULL, pinned_sleeper, (void *)(long)N);
    for (int round = 1; round <= N; round++) {
        struct timespec gap = {0, 2000000};
        nanosleep(&gap, NULL);
        pthread_mutex_lock(&wake_lock);
        wake_round = round;
        signalled_at = now_ns();
        pthread_cond_signal(&wake_up);
        while (wake_seen < round)
            pthread_cond_wait(&woken, &wake_lock);
        samples[round - 1] = ran_at - signalled_at;
        pthread_mutex_unlock(&wake_lock);
    }
    pthread_join(other, NULL);
    pin(-1, cpus);
    qsort(samples, N, sizeof samples[0], by_value);
    *median_us = samples[N / 2] / 1000;
    *worst_us = samples[N - 1] / 1000;
}

static void wake_split(int cpus)
{
    if (cpus < 2) {
        printf("schedbench: wake split skipped (one CPU)\n");
        return;
    }
    long long idle_m, idle_w, same_m, same_w, other_m, other_w;
    wakes_to(1, cpus, &idle_m, &idle_w);
    pid_t pids[16];
    int count = cpus > 16 ? 16 : cpus;
    long long begin = now_ns() + 300000000LL;
    /* 3 s: two rounds of 100 wake-ups 2 ms apart, with time to spare. */
    start_busy(pids, count, begin, begin + 3000000000LL, 0, 0);
    while (now_ns() < begin + 100000000LL) {
        struct timespec nap = {0, 10000000};
        nanosleep(&nap, NULL);
    }
    wakes_to(0, cpus, &same_m, &same_w);
    wakes_to(1, cpus, &other_m, &other_w);
    wait_all(pids, count);
    printf("schedbench: wake split, %d busy: same CPU median %lld us, worst %lld us; other CPU median %lld us, "
           "worst %lld us; other CPU, none busy: median %lld us, worst %lld us\n",
           count, same_m, same_w, other_m, other_w, idle_m, idle_w);
}

/* ---- K253: POSIX's real-time calls ------------------------------------
 *
 * SCHED_FIFO and SCHED_RR are the kernel's real-time class (priorities
 * -20 to -1), POSIX's 1..99 mapped onto it, within the caller's ceiling.
 * A program the shell starts has the default ceiling, so every
 * real-time request must be EPERM here - and nothing may change; a bad
 * priority is EINVAL whatever the ceiling; SCHED_OTHER keeps working.
 * (The mapping itself, both ways, is checked on the host: abi's tests.)
 * k253-rr-1: sched_rr_get_interval says the slice threads of one
 * priority take turns at (printed: schedbench-test.sh requires TheTaaJ's
 * 20 ms), and pthread_setschedprio changes a priority within its policy. */
static void bench_realtime(void)
{
    struct sched_param fifo = {50}, low = {0}, high = {100}, other = {0}, got = {-1};
    int policy = -1, failures = 0;
#define EXPECT(what, ok)                                                                                               \
    do {                                                                                                               \
        if (!(ok)) {                                                                                                   \
            printf("schedbench: realtime: %s failed (errno %d)\n", what, errno);                                       \
            failures++;                                                                                                \
        }                                                                                                              \
    } while (0)
    EXPECT("min/max", sched_get_priority_min(SCHED_FIFO) == 1 && sched_get_priority_max(SCHED_FIFO) == 99 &&
                          sched_get_priority_min(SCHED_RR) == 1 && sched_get_priority_max(SCHED_RR) == 99 &&
                          sched_get_priority_max(SCHED_OTHER) == 0);
    errno = 0;
    EXPECT("FIFO above the ceiling is EPERM", sched_setscheduler(0, SCHED_FIFO, &fifo) == -1 && errno == EPERM);
    errno = 0;
    EXPECT("RR above the ceiling is EPERM", sched_setscheduler(0, SCHED_RR, &fifo) == -1 && errno == EPERM);
    errno = 0;
    EXPECT("priority 0 for FIFO is EINVAL", sched_setscheduler(0, SCHED_FIFO, &low) == -1 && errno == EINVAL);
    errno = 0;
    EXPECT("priority 100 for FIFO is EINVAL", sched_setscheduler(0, SCHED_FIFO, &high) == -1 && errno == EINVAL);
    EXPECT("pthread FIFO is EPERM", pthread_setschedparam(pthread_self(), SCHED_FIFO, &fifo) == EPERM);
    EXPECT("SCHED_OTHER is set", sched_setscheduler(0, SCHED_OTHER, &other) == 0);
    EXPECT("still SCHED_OTHER", sched_getscheduler(0) == SCHED_OTHER);
    EXPECT("its priority 0", sched_getparam(0, &got) == 0 && got.sched_priority == 0);
    EXPECT("pthread reads SCHED_OTHER, 0",
           pthread_getschedparam(pthread_self(), &policy, &got) == 0 && policy == SCHED_OTHER && got.sched_priority == 0);
    setpriority(PRIO_PROCESS, 0, 5);
    EXPECT("SCHED_OTHER keeps nice 5", sched_setscheduler(0, SCHED_OTHER, &other) == 0 && getpriority(PRIO_PROCESS, 0) == 5);
    setpriority(PRIO_PROCESS, 0, 0);
    struct timespec slice = {-1, -1};
    EXPECT("an RR interval", sched_rr_get_interval(0, &slice) == 0 && slice.tv_sec == 0 && slice.tv_nsec > 0);
    EXPECT("pthread_setschedprio 0 in SCHED_OTHER", pthread_setschedprio(pthread_self(), 0) == 0);
    EXPECT("pthread_setschedprio 50 in SCHED_OTHER is EINVAL", pthread_setschedprio(pthread_self(), 50) == EINVAL);
#undef EXPECT
    if (failures == 0)
        printf("schedbench: realtime: FIFO and RR 1..99, EPERM above the ceiling, EINVAL out of range, SCHED_OTHER kept, "
               "RR interval %ld ms (K253)\n",
               slice.tv_nsec / 1000000);
}

static int busy(long long from, long long to)
{
    while (now_ns() < from) {
        struct timespec nap = {0, 1000000};
        nanosleep(&nap, NULL);
    }
    long long cpu0 = cpu_ns();
    volatile unsigned long spins = 0;
    /* Busy in its own code, as a computing program is: the clock looked
     * at only every 20000 spins (some microseconds). TheTaaJ has no
     * vDSO, so each look is a system call; looked at every spin, a busy
     * CPU made a million a second - a load unlike Linux's, whose
     * clock_gettime stays in the program - and `trace -w` lost nearly
     * every event to them (K252, wakeparts-1). */
    for (;;) {
        for (int n = 0; n < 20000; n++)
            spins++;
        if (now_ns() >= to)
            break;
    }
    printf("schedbench: busy %lld ms, %lld ms cpu at nice %d\n", (to - from) / 1000000, (cpu_ns() - cpu0) / 1000000,
           getpriority(PRIO_PROCESS, 0));
    return 0;
}

int main(int argc, char **argv)
{
    if (argc >= 2 && strcmp(argv[1], "exit") == 0)
        return 0;
    if (argc >= 2 && strcmp(argv[1], "marker") == 0)
        return marker();
#ifndef __linux__
    if (argc >= 3 && strcmp(argv[1], "second") == 0)
        return second_spawner(argv[2]);
#endif
    if (argc >= 2 && strcmp(argv[1], "stamp") == 0)
        return stamp();
    if (argc >= 3 && strcmp(argv[1], "load") == 0)
        return load(argc, argv);
    if (argc >= 2 && strcmp(argv[1], "priority") == 0)
        return getpriority(PRIO_PROCESS, 0);
    if (argc >= 4 && strcmp(argv[1], "busy") == 0) {
        if (argc >= 5)
            setpriority(PRIO_PROCESS, 0, atoi(argv[4]));
        return busy(atoll(argv[2]), atoll(argv[3]));
    }
    if (argc >= 3 && strcmp(argv[1], "split") == 0) {
        wake_split(atoi(argv[2]));
        return 0;
    }
    if (argc >= 3 && strcmp(argv[1], "switch") == 0) {
        for (int round = atoi(argv[2]); round > 0; round--) {
            bench_yield();
            bench_yield_fp();
            bench_handoff();
            bench_pipe();
        }
        return 0;
    }
    if (argc >= 3 && strcmp(argv[1], "all") == 0) {
        long long cpu0 = cpu_ns(), start = now_ns();
        printf("schedbench: on %s CPUs\n", argv[2]);
        bench_yield();
        bench_gone();
        bench_handoff();
        bench_pipe();
        bench_create();
        bench_spawn();
        bench_spawn_steps();
        bench_images();
        bench_wake();
        bench_scale();
        bench_fair();
        int cpus = atoi(argv[2]);
        bench_nice();
        bench_inherit();
        bench_pinned(cpus);
        int count = cpus < 1 ? 1 : cpus > 16 ? 16 : cpus;
        loaded_wake(count, 0);
        loaded_wake(count, 10);
        wake_split(cpus);
        bench_realtime();
        printf("schedbench: done in %lld ms, %lld ms cpu\n", (now_ns() - start) / 1000000, (cpu_ns() - cpu0) / 1000000);
        return 0;
    }
    printf("usage: schedbench all CPUS | switch ROUNDS | split CPUS | exit | stamp | busy FROM TO [NICE] | load PATH [ARGS...]\n");
    return 2;
}
